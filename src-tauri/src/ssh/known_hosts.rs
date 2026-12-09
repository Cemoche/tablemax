//! Host key verification against the system and app `known_hosts` files.
//!
//! The files are read with blocking I/O: the tunnel calls this module through
//! `spawn_blocking`. Each file is read once per check, through one handle and at most
//! [`KNOWN_HOSTS_MAX`] bytes (`ssh::read_text_file`), then parsed in memory the way russh
//! parses it.
use std::borrow::Cow;
use std::path::{Path, PathBuf};

use data_encoding::BASE64_MIME;
use hmac::{Hmac, KeyInit, Mac};
use russh::keys::{Algorithm, HashAlg, PublicKey};
use sha1::Sha1;

use crate::error::{AppError, AppResult, ErrorKind};

/// A `known_hosts` file larger than this is not read, and the host key is then
/// unverifiable (never trusted): about 30,000 entries of RSA keys, 100,000 of Ed25519 ones.
pub const KNOWN_HOSTS_MAX: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum HostKeyVerdict {
    Known,
    Unknown {
        fingerprint: String,
    },
    /// A file records another key of the presented key's algorithm for the host
    /// without the presented one, or the host has recorded keys and none is the
    /// presented one (whatever their algorithm): never trusted.
    Changed {
        fingerprint: String,
    },
    /// A known_hosts file could not be read or parsed, so the key cannot be
    /// checked. Fail closed: never offer to trust. Task 3 maps this to
    /// `ErrorKind::Connection` with the message
    /// "cannot verify the SSH host key: <reason>".
    Unverifiable {
        reason: String,
    },
}

/// Paths only, no secret: `Clone` (and no `Debug` needed).
#[derive(Clone)]
pub struct KnownHosts {
    /// `~/.ssh/known_hosts`, read only.
    pub system: Option<PathBuf>,
    /// `<app_data_dir>/known_hosts`, the only file ever written.
    pub app: PathBuf,
}

/// `SHA256:...` fingerprint, same format as `ssh-keygen -lf`.
pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// The client's host key algorithms (russh defaults) with those of the keys recorded
/// for the host first, like OpenSSH: a server known by its ECDSA key is asked for
/// that key rather than its Ed25519 one, which would read as a changed key. An
/// `ssh-rsa` entry brings every RSA signature variant forward.
pub fn preferred_host_key_algorithms(recorded: &[Algorithm]) -> Vec<Algorithm> {
    let rsa = |a: &Algorithm| matches!(a, Algorithm::Rsa { .. });
    let is_recorded = |a: &Algorithm| recorded.iter().any(|r| r == a || (rsa(r) && rsa(a)));
    let (first, rest): (Vec<Algorithm>, Vec<Algorithm>) = russh::Preferred::DEFAULT
        .key
        .iter()
        .cloned()
        .partition(is_recorded);
    first.into_iter().chain(rest).collect()
}

/// What one file says about the presented key.
enum FileVerdict {
    /// The file marks the presented key `@revoked` (the reason names the line).
    Revoked(String),
    /// The file records the presented key for the host, whatever else it records for
    /// it (OpenSSH accepts any recorded key: one name may stand for several servers).
    Known,
    /// Nothing recorded for the host.
    Unknown,
    /// Keys recorded for the host, none the presented one, one of them of its type.
    Changed,
    /// Keys recorded for the host, all of other types than the presented one.
    OtherTypes,
    Unverifiable(String),
}

impl FileVerdict {
    fn revoked(&self) -> Option<&str> {
        match self {
            FileVerdict::Revoked(reason) => Some(reason.as_str()),
            _ => None,
        }
    }

    fn unverifiable(&self) -> Option<&str> {
        match self {
            FileVerdict::Unverifiable(reason) => Some(reason.as_str()),
            _ => None,
        }
    }
}

/// The text of `path`, `None` when it does not exist. Any other failure (no permission,
/// not a regular file, larger than [`KNOWN_HOSTS_MAX`], not UTF-8) is the reason the host
/// key cannot be checked, naming the file.
fn read_file(path: &Path) -> Result<Option<String>, String> {
    match super::read_text_file(path, KNOWN_HOSTS_MAX) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// The line number of `text` that marks `key` `@revoked`, whatever the line's host
/// pattern (stricter than OpenSSH, which applies it). Fields may be separated by spaces
/// or tabs. A line whose key does not parse is skipped: it cannot hold the presented
/// key, which did parse.
fn revoked_line(text: &str, key: &PublicKey) -> Option<usize> {
    let revokes = |line: &str| {
        let mut fields = line.split([' ', '\t']).filter(|f| !f.is_empty());
        fields.next() == Some("@revoked")
            && fields
                .nth(2)
                .and_then(|b64| russh::keys::parse_public_key_base64(b64).ok())
                .is_some_and(|k| k.key_data() == key.key_data())
    };
    text.lines().position(revokes).map(|i| i + 1)
}

/// Whether `pattern` (a known_hosts line's first field: names separated by commas, each
/// plain or hashed `|1|salt|hash`) names `host`, exactly as russh's private
/// `match_hostname` decides.
fn matches_host(host: &str, pattern: &str) -> bool {
    pattern.split(',').any(|entry| {
        if !entry.starts_with("|1|") {
            return host == entry;
        }
        let mut parts = entry.split('|').skip(2);
        let mut decoded = || parts.next().map(|p| BASE64_MIME.decode(p.as_bytes()));
        let (Some(Ok(salt)), Some(Ok(hash))) = (decoded(), decoded()) else {
            return false;
        };
        <Hmac<Sha1> as KeyInit>::new_from_slice(&salt)
            .is_ok_and(|mac| mac.chain_update(host).verify_slice(&hash).is_ok())
    })
}

/// The keys `text` records for `host:port`, read line by line as russh's
/// `known_host_keys_path` reads a file: a line starting with `#` is skipped, fields are
/// separated by single spaces (first the host names, third the key), and a key that does
/// not parse on a line naming the host fails the whole file. The same reading, from text
/// read once and bounded (`known_host_keys_path` reads a file whole, whatever its size or
/// type, and takes a file it cannot open for an empty one).
///
/// Marker lines never count as keys of the host: russh takes `@revoked` /
/// `@cert-authority` for the host pattern, which never matches. `revoked_line` reads
/// the `@revoked` lines; a `@cert-authority` key is not a host key (host certificates
/// are not trusted through a CA: only their underlying key is pinned).
fn host_keys_in(text: &str, host: &str, port: u16) -> Result<Vec<PublicKey>, russh::keys::Error> {
    let host_port: Cow<str> = if port == 22 {
        Cow::Borrowed(host)
    } else {
        Cow::Owned(format!("[{host}]:{port}"))
    };
    let mut keys = Vec::new();
    // `split_inclusive` gives the lines `read_line` gives, line ends included.
    for line in text.split_inclusive('\n') {
        if line.starts_with('#') {
            continue;
        }
        let mut fields = line.split(' ');
        let (hosts, key) = (fields.next(), fields.nth(1));
        if let (Some(hosts), Some(key)) = (hosts, key)
            && matches_host(&host_port, hosts)
        {
            keys.push(russh::keys::parse_public_key_base64(key)?);
        }
    }
    Ok(keys)
}

/// The keys `path` records for `host:port` (none when the file does not exist).
fn recorded_keys(path: &Path, host: &str, port: u16) -> Result<Vec<PublicKey>, String> {
    match read_file(path)? {
        Some(text) => {
            host_keys_in(&text, host, port).map_err(|e| format!("{}: {e}", path.display()))
        }
        None => Ok(Vec::new()),
    }
}

/// russh's `check_known_hosts_path` reads a recorded key of another algorithm as
/// unknown: compare with every recorded key of the host instead.
fn check_file(path: &Path, host: &str, port: u16, key: &PublicKey) -> FileVerdict {
    let text = match read_file(path) {
        Ok(Some(text)) => text,
        Ok(None) => return FileVerdict::Unknown,
        Err(reason) => return FileVerdict::Unverifiable(reason),
    };
    if let Some(line) = revoked_line(&text, key) {
        return FileVerdict::Revoked(format!(
            "{}:{line} marks key {} as @revoked",
            path.display(),
            fingerprint(key)
        ));
    }
    let keys = match host_keys_in(&text, host, port) {
        Ok(keys) => keys,
        Err(e) => return FileVerdict::Unverifiable(format!("{}: {e}", path.display())),
    };
    // Parsed RSA keys are all `Rsa { hash: None }`; ECDSA curves are distinct
    // algorithms, as in OpenSSH.
    let presented = key.algorithm();
    if keys.is_empty() {
        FileVerdict::Unknown
    } else if keys.iter().any(|k| k.key_data() == key.key_data()) {
        FileVerdict::Known
    } else if keys.iter().any(|k| k.algorithm() == presented) {
        FileVerdict::Changed
    } else {
        FileVerdict::OtherTypes
    }
}

impl KnownHosts {
    /// Checks the presented key against both files taken together, so that how the
    /// keys are split between them does not raise a false alarm. Refused (Unverifiable,
    /// never a trust prompt) when any file marks it `@revoked`, whatever the host
    /// pattern. Known when some file records the key and no file records another key of
    /// its type without it. Keys of other types alone do not contradict a file that
    /// records the presented key; when no file does, they make it Changed (the client
    /// asks for the recorded types first).
    ///
    /// On the entries it reads, this never accepts a key OpenSSH would refuse: OpenSSH
    /// accepts any recorded key of the host that is not revoked. russh does not match
    /// every entry OpenSSH does (wildcard or negated host patterns, another letter case,
    /// fields separated by tabs): such entries are not read.
    pub fn verify(&self, host: &str, port: u16, key: &PublicKey) -> HostKeyVerdict {
        let verdicts: Vec<FileVerdict> = self
            .system
            .iter()
            .chain(std::iter::once(&self.app))
            .map(|p| check_file(p, host, port, key))
            .collect();
        let fingerprint = fingerprint(key);
        let any = |want: fn(&FileVerdict) -> bool| verdicts.iter().any(want);
        // Revoked > Changed > Unverifiable > Known > OtherTypes (Changed) > Unknown. An
        // unreadable file may record the presented key, so it outranks OtherTypes but
        // not a same-type conflict.
        let revoked: Vec<&str> = verdicts.iter().filter_map(FileVerdict::revoked).collect();
        if !revoked.is_empty() {
            return HostKeyVerdict::Unverifiable {
                reason: revoked.join("; "),
            };
        }
        if any(|v| matches!(v, FileVerdict::Changed)) {
            return HostKeyVerdict::Changed { fingerprint };
        }
        let reasons: Vec<&str> = verdicts
            .iter()
            .filter_map(FileVerdict::unverifiable)
            .collect();
        if !reasons.is_empty() {
            return HostKeyVerdict::Unverifiable {
                reason: reasons.join("; "),
            };
        }
        if any(|v| matches!(v, FileVerdict::Known)) {
            HostKeyVerdict::Known
        } else if any(|v| matches!(v, FileVerdict::OtherTypes)) {
            HostKeyVerdict::Changed { fingerprint }
        } else {
            HostKeyVerdict::Unknown { fingerprint }
        }
    }

    /// Algorithms of the keys recorded for `host:port` in both files, in file order,
    /// without duplicates. Unreadable files are skipped (`verify` reports them).
    pub fn host_key_algorithms(&self, host: &str, port: u16) -> Vec<Algorithm> {
        let mut out: Vec<Algorithm> = Vec::new();
        let files = self.system.iter().chain(std::iter::once(&self.app));
        for key in files.flat_map(|p| recorded_keys(p, host, port).unwrap_or_default()) {
            let alg = key.algorithm();
            if !out.contains(&alg) {
                out.push(alg);
            }
        }
        out
    }

    /// Appends the key to the app file. Never touches the system file. The file (and a
    /// missing folder) is created owner-only before russh opens it, which would create it
    /// readable by all; a symbolic link in its place is refused rather than written
    /// through.
    pub fn trust(&self, host: &str, port: u16, key: &PublicKey) -> AppResult<()> {
        let io = |e: std::io::Error| AppError::new(ErrorKind::Io, e.to_string());
        if let Some(parent) = self.app.parent() {
            crate::private_fs::create_private_dir_all(parent).map_err(io)?;
        }
        crate::private_fs::ensure_regular_file(&self.app).map_err(io)?;
        russh::keys::known_hosts::learn_known_hosts_path(host, port, key, &self.app)
            .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::{Algorithm, PrivateKey};

    fn key() -> PublicKey {
        PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
            .unwrap()
            .public_key()
            .clone()
    }

    fn kh(dir: &Path) -> KnownHosts {
        KnownHosts {
            system: None,
            app: dir.join("app").join("known_hosts"),
        }
    }

    #[test]
    fn unknown_then_trusted_then_known() {
        let dir = tempfile::tempdir().unwrap();
        let (kh, k) = (kh(dir.path()), key());
        match kh.verify("db.example", 22, &k) {
            HostKeyVerdict::Unknown { fingerprint } => assert!(fingerprint.starts_with("SHA256:")),
            other => panic!("expected Unknown, got {other:?}"),
        }
        kh.trust("db.example", 22, &k).unwrap();
        assert_eq!(kh.verify("db.example", 22, &k), HostKeyVerdict::Known);
    }

    #[cfg(unix)]
    #[test]
    fn app_file_is_created_owner_only_and_never_through_a_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let dir = tempfile::tempdir().unwrap();
        let (kh, k) = (kh(dir.path()), key());
        kh.trust("db.example", 22, &k).unwrap();
        assert_eq!(mode(&kh.app), 0o600);
        assert_eq!(mode(kh.app.parent().unwrap()), 0o700);
        // A symbolic link in its place is refused and its target left untouched.
        let target = dir.path().join("target");
        std::fs::write(&target, "").unwrap();
        std::fs::remove_file(&kh.app).unwrap();
        std::os::unix::fs::symlink(&target, &kh.app).unwrap();
        assert_eq!(kh.trust("db.example", 22, &k).unwrap_err().kind, ErrorKind::Io);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "");
        // A dangling one too: nothing is created where it points.
        std::fs::remove_file(&target).unwrap();
        assert_eq!(kh.trust("db.example", 22, &k).unwrap_err().kind, ErrorKind::Io);
        assert!(!target.exists());
    }

    #[test]
    fn changed_host_key_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let (kh, k1, k2) = (kh(dir.path()), key(), key());
        kh.trust("db.example", 22, &k1).unwrap();
        let before = std::fs::read_to_string(&kh.app).unwrap();
        assert_eq!(
            kh.verify("db.example", 22, &k2),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&k2)
            }
        );
        assert_eq!(std::fs::read_to_string(&kh.app).unwrap(), before);
    }

    #[test]
    fn system_file_is_read_and_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys_known_hosts");
        let k = key();
        russh::keys::known_hosts::learn_known_hosts_path("db.example", 22, &k, &sys).unwrap();
        let before = std::fs::read_to_string(&sys).unwrap();
        let kh = KnownHosts {
            system: Some(sys.clone()),
            ..kh(dir.path())
        };
        assert_eq!(kh.verify("db.example", 22, &k), HostKeyVerdict::Known);
        let other = key();
        kh.trust("other.example", 22, &other).unwrap();
        assert_eq!(std::fs::read_to_string(&sys).unwrap(), before);
        assert!(
            std::fs::read_to_string(&kh.app)
                .unwrap()
                .contains("other.example")
        );
    }

    #[test]
    fn non_default_port_entries() {
        let dir = tempfile::tempdir().unwrap();
        let (kh, k) = (kh(dir.path()), key());
        kh.trust("db.example", 2222, &k).unwrap();
        assert_eq!(kh.verify("db.example", 2222, &k), HostKeyVerdict::Known);
        assert!(matches!(
            kh.verify("db.example", 22, &k),
            HostKeyVerdict::Unknown { .. }
        ));
    }

    #[test]
    fn garbage_matching_line_is_unverifiable_even_if_app_knows_key() {
        let dir = tempfile::tempdir().unwrap();
        let k = key();
        let sys = dir.path().join("sys");
        std::fs::write(&sys, "db.example ssh-ed25519 !!!notbase64!!!\n").unwrap();
        let kh = KnownHosts {
            system: Some(sys.clone()),
            ..kh(dir.path())
        };
        kh.trust("db.example", 22, &k).unwrap();
        match kh.verify("db.example", 22, &k) {
            HostKeyVerdict::Unverifiable { reason } => assert!(reason.contains("sys")),
            other => panic!("expected Unverifiable, got {other:?}"),
        }
    }

    #[test]
    fn missing_system_file_is_nothing_known() {
        let dir = tempfile::tempdir().unwrap();
        let k = key();
        let kh = KnownHosts {
            system: Some(dir.path().join("absent")),
            ..kh(dir.path())
        };
        assert!(matches!(
            kh.verify("h", 22, &k),
            HostKeyVerdict::Unknown { .. }
        ));
        kh.trust("h", 22, &k).unwrap();
        assert_eq!(kh.verify("h", 22, &k), HostKeyVerdict::Known);
    }

    /// A fixed RSA public key (generating one is slow in debug builds).
    const RSA_PUB: &str = "AAAAB3NzaC1yc2EAAAADAQABAAABAQDXkbuvYN3N6Sx24+wNWKlKIMFDAMvbnZ2lJckza6l9AZWH8UxTznFEOdlyalb+9mh5hkV9B3hKfJnchBcezO9PGTNyBqJEem1kQPQSF+nlU6f2zMFFD1VQ/JCtHoLifzDhu/J/a9CT8OVnsvfBP3NQtkNh5WSgo14o0B8Q/tiu4itnsEEaJ58k4Pvb/vXkdX68Ec/LH/6625KwY/2wEAW4KaxqtEIfbyW70xGmSAFvWOi3Ec/NhBuX7x//ejyD6b9SyCALEaYk9Fvrdg6EfEFflJ5QXSZQ3P62qCZuq/6Ryu3UoJ1FSR90saBo93nDI4lnjT8oUp1LxuU5UpnjY8AV";

    fn rsa_key() -> PublicKey {
        russh::keys::parse_public_key_base64(RSA_PUB).unwrap()
    }

    fn ecdsa_key() -> PublicKey {
        let alg = Algorithm::Ecdsa {
            curve: russh::keys::EcdsaCurve::NistP256,
        };
        PrivateKey::random(&mut rand::rng(), alg)
            .unwrap()
            .public_key()
            .clone()
    }

    #[test]
    fn key_of_another_algorithm_than_the_recorded_one_is_changed() {
        let dir = tempfile::tempdir().unwrap();
        let (kh, recorded) = (kh(dir.path()), key());
        kh.trust("db.example", 22, &recorded).unwrap();
        let before = std::fs::read_to_string(&kh.app).unwrap();
        let presented = rsa_key();
        assert_eq!(
            kh.verify("db.example", 22, &presented),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&presented)
            }
        );
        assert_eq!(std::fs::read_to_string(&kh.app).unwrap(), before);
        // Same in the system file.
        let sys = dir.path().join("sys");
        std::fs::write(&sys, format!("db.example ssh-rsa {RSA_PUB}\n")).unwrap();
        let kh = KnownHosts {
            system: Some(sys),
            app: dir.path().join("none"),
        };
        let ed = key();
        assert_eq!(
            kh.verify("db.example", 22, &ed),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&ed)
            }
        );
    }

    #[test]
    fn any_recorded_key_of_the_host_matches() {
        let dir = tempfile::tempdir().unwrap();
        let (kh, ed, ec) = (kh(dir.path()), key(), ecdsa_key());
        kh.trust("db.example", 22, &ed).unwrap();
        kh.trust("db.example", 22, &ec).unwrap();
        assert_eq!(kh.verify("db.example", 22, &ec), HostKeyVerdict::Known);
        assert_eq!(kh.verify("db.example", 22, &ed), HostKeyVerdict::Known);
        // Another host's keys say nothing about this one.
        assert!(matches!(
            kh.verify("other.example", 22, &ec),
            HostKeyVerdict::Unknown { .. }
        ));
    }

    #[test]
    fn recorded_algorithms_of_both_files() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys");
        std::fs::write(&sys, format!("db.example ssh-rsa {RSA_PUB}\n")).unwrap();
        let kh = KnownHosts {
            system: Some(sys),
            ..kh(dir.path())
        };
        kh.trust("db.example", 22, &ecdsa_key()).unwrap();
        kh.trust("other.example", 22, &key()).unwrap();
        assert_eq!(
            kh.host_key_algorithms("db.example", 22),
            vec![
                Algorithm::Rsa { hash: None },
                Algorithm::Ecdsa {
                    curve: russh::keys::EcdsaCurve::NistP256
                }
            ]
        );
        assert!(kh.host_key_algorithms("nowhere.example", 22).is_empty());
    }

    #[test]
    fn preferred_algorithms_put_the_recorded_ones_first() {
        let default: Vec<Algorithm> = russh::Preferred::DEFAULT.key.to_vec();
        assert_eq!(preferred_host_key_algorithms(&[]), default);
        let p256 = Algorithm::Ecdsa {
            curve: russh::keys::EcdsaCurve::NistP256,
        };
        let prefs = preferred_host_key_algorithms(std::slice::from_ref(&p256));
        assert_eq!(prefs[0], p256);
        assert_eq!(prefs[1], Algorithm::Ed25519);
        assert_eq!(prefs.len(), default.len());
        // An ssh-rsa entry prefers every RSA signature variant, strongest first.
        let prefs = preferred_host_key_algorithms(&[Algorithm::Rsa { hash: None }]);
        assert_eq!(
            prefs[..3],
            [
                Algorithm::Rsa {
                    hash: Some(HashAlg::Sha512)
                },
                Algorithm::Rsa {
                    hash: Some(HashAlg::Sha256)
                },
                Algorithm::Rsa { hash: None },
            ]
        );
        assert_eq!(prefs[3], Algorithm::Ed25519);
    }

    // Unix only: the file is made unreadable with mode 000, which Windows does not have.
    #[cfg(unix)]
    #[test]
    fn unreadable_file_is_unverifiable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (kh, k) = (kh(dir.path()), key());
        kh.trust("db.example", 22, &k).unwrap();
        std::fs::set_permissions(&kh.app, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&kh.app).is_ok() {
            eprintln!("skipped: running as root, chmod 000 does not deny reads");
            return;
        }
        let verdict = kh.verify("db.example", 22, &k);
        std::fs::set_permissions(&kh.app, std::fs::Permissions::from_mode(0o600)).unwrap();
        match verdict {
            HostKeyVerdict::Unverifiable { reason } => {
                assert!(reason.contains("known_hosts"), "{reason}")
            }
            other => panic!("expected Unverifiable, got {other:?}"),
        }
    }

    // Windows variant of the test above (no chmod there): another program holds the file
    // open without sharing, so it cannot be opened for reading.
    #[cfg(windows)]
    #[test]
    fn unreadable_file_is_unverifiable() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (kh, k) = (kh(dir.path()), key());
        kh.trust("db.example", 22, &k).unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&kh.app)
            .unwrap();
        let verdict = kh.verify("db.example", 22, &k);
        drop(held);
        match verdict {
            HostKeyVerdict::Unverifiable { reason } => {
                assert!(reason.contains("known_hosts"), "{reason}")
            }
            other => panic!("expected Unverifiable, got {other:?}"),
        }
    }

    #[test]
    fn changed_in_either_file_wins_over_known_in_the_other() {
        let dir = tempfile::tempdir().unwrap();
        let (k1, k2) = (key(), key());
        let sys = dir.path().join("sys");
        let kh = KnownHosts {
            system: Some(sys.clone()),
            ..kh(dir.path())
        };
        // system has k1, app has k2; presented k2 -> system Changed, app Known
        russh::keys::known_hosts::learn_known_hosts_path("h", 22, &k1, &sys).unwrap();
        kh.trust("h", 22, &k2).unwrap();
        assert_eq!(
            kh.verify("h", 22, &k2),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&k2)
            }
        );
        // presented k1 -> system Known, app Changed
        assert_eq!(
            kh.verify("h", 22, &k1),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&k1)
            }
        );
    }

    /// `KnownHosts` with a system file holding `sys` and an app file holding `app`
    /// (each a list of keys recorded for `db.example:22`).
    fn two_files(dir: &Path, sys: &[&PublicKey], app: &[&PublicKey]) -> KnownHosts {
        let kh = KnownHosts {
            system: Some(dir.join("sys")),
            ..kh(dir)
        };
        for k in sys {
            let path = kh.system.as_ref().unwrap();
            russh::keys::known_hosts::learn_known_hosts_path("db.example", 22, k, path).unwrap();
        }
        for k in app {
            kh.trust("db.example", 22, k).unwrap();
        }
        kh
    }

    #[test]
    fn other_algorithm_in_one_file_does_not_hide_the_key_known_by_the_other() {
        let (ed, rsa) = (key(), rsa_key());
        // System file: RSA; app file: the presented Ed25519 key.
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&rsa], &[&ed]);
        assert_eq!(kh.verify("db.example", 22, &ed), HostKeyVerdict::Known);
        assert_eq!(kh.verify("db.example", 22, &rsa), HostKeyVerdict::Known);
        // The other way round.
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&ed], &[&rsa]);
        assert_eq!(kh.verify("db.example", 22, &ed), HostKeyVerdict::Known);
        assert_eq!(kh.verify("db.example", 22, &rsa), HostKeyVerdict::Known);
        // ECDSA curves are distinct algorithms, like in OpenSSH.
        let p384 = PrivateKey::random(
            &mut rand::rng(),
            Algorithm::Ecdsa {
                curve: russh::keys::EcdsaCurve::NistP384,
            },
        )
        .unwrap()
        .public_key()
        .clone();
        let p256 = ecdsa_key();
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&p384], &[&p256]);
        assert_eq!(kh.verify("db.example", 22, &p256), HostKeyVerdict::Known);
    }

    #[test]
    fn same_algorithm_key_in_another_file_is_still_changed() {
        let (rsa, known, other) = (rsa_key(), key(), key());
        // System file: RSA + another Ed25519 key; app file: the presented Ed25519 key.
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&rsa, &other], &[&known]);
        let changed = HostKeyVerdict::Changed {
            fingerprint: fingerprint(&known),
        };
        assert_eq!(kh.verify("db.example", 22, &known), changed);
        // The other way round: the conflicting key in the app file.
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&known], &[&rsa, &other]);
        assert_eq!(kh.verify("db.example", 22, &known), changed);
    }

    #[test]
    fn key_recorded_nowhere_is_changed_when_both_files_record_other_algorithms() {
        let (rsa, ec, presented) = (rsa_key(), ecdsa_key(), key());
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&rsa], &[&ec]);
        let before = std::fs::read_to_string(&kh.app).unwrap();
        assert_eq!(
            kh.verify("db.example", 22, &presented),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&presented)
            }
        );
        assert_eq!(std::fs::read_to_string(&kh.app).unwrap(), before);
    }

    #[test]
    fn same_algorithm_keys_in_one_file_accept_any_of_them() {
        // One name, several servers (OpenSSH accepts any recorded key): unchanged.
        let (k1, k2) = (key(), key());
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&k1, &k2], &[]);
        assert_eq!(kh.verify("db.example", 22, &k1), HostKeyVerdict::Known);
        assert_eq!(kh.verify("db.example", 22, &k2), HostKeyVerdict::Known);
        // A third key of the same algorithm is a change.
        let k3 = key();
        assert_eq!(
            kh.verify("db.example", 22, &k3),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&k3)
            }
        );
    }

    #[test]
    fn unreadable_entry_and_other_algorithm_elsewhere_is_unverifiable() {
        // The unparsable system line may record the presented key: never Known, never
        // offered for trust.
        let (rsa, ed) = (rsa_key(), key());
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys");
        std::fs::write(&sys, "db.example ssh-ed25519 !!!notbase64!!!\n").unwrap();
        let kh = KnownHosts {
            system: Some(sys),
            ..kh(dir.path())
        };
        kh.trust("db.example", 22, &rsa).unwrap();
        assert!(matches!(
            kh.verify("db.example", 22, &ed),
            HostKeyVerdict::Unverifiable { .. }
        ));
        // A same-algorithm different key is a change whatever the other file holds.
        kh.trust("db.example", 22, &key()).unwrap();
        assert_eq!(
            kh.verify("db.example", 22, &ed),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&ed)
            }
        );
    }

    /// A marker line (`@revoked`, `@cert-authority`) for `key`.
    fn marker_line(marker: &str, hosts: &str, key: &PublicKey) -> String {
        format!("{marker} {hosts} {}\n", key.to_openssh().unwrap())
    }

    /// The verdict is a refusal naming the `@revoked` line (never a trust prompt).
    fn assert_revoked(verdict: &HostKeyVerdict, key: &PublicKey, line: &str) {
        match verdict {
            HostKeyVerdict::Unverifiable { reason } => {
                assert!(reason.contains(line), "{reason}");
                assert!(reason.contains("@revoked"), "{reason}");
                assert!(reason.contains(&fingerprint(key)), "{reason}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn revoked_key_alone_is_refused_and_never_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let k = key();
        let sys = dir.path().join("sys");
        // Whatever the host pattern, and with tabs between the fields.
        let line = marker_line("@revoked", "*", &k).replacen(' ', "\t", 2);
        std::fs::write(&sys, format!("# revoked keys\n{line}")).unwrap();
        let kh = KnownHosts {
            system: Some(sys),
            ..kh(dir.path())
        };
        let verdict = kh.verify("db.example", 22, &k);
        assert_revoked(&verdict, &k, "sys:2");
        // The tunnel trusts only `Unknown` with the accepted fingerprint: accepting this
        // one writes nothing to the app file.
        let accept = fingerprint(&k);
        assert!(!matches!(
            &verdict,
            HostKeyVerdict::Unknown { fingerprint } if *fingerprint == accept
        ));
        assert!(!kh.app.exists());
    }

    #[test]
    fn revoked_key_is_refused_even_if_the_other_file_trusts_it() {
        let dir = tempfile::tempdir().unwrap();
        let k = key();
        let kh = two_files(dir.path(), &[], &[&k]);
        std::fs::write(
            kh.system.as_ref().unwrap(),
            marker_line("@revoked", "db.example", &k),
        )
        .unwrap();
        assert_revoked(&kh.verify("db.example", 22, &k), &k, "sys:1");
    }

    #[test]
    fn revoked_key_with_other_algorithms_recorded_is_refused() {
        // System file: `@revoked K` and an RSA key of the host; app file: K.
        let dir = tempfile::tempdir().unwrap();
        let (k, rsa) = (key(), rsa_key());
        let kh = two_files(dir.path(), &[&rsa], &[&k]);
        let sys = kh.system.clone().unwrap();
        let recorded = std::fs::read_to_string(&sys).unwrap();
        let revoked = marker_line("@revoked", "db.example", &k);
        std::fs::write(&sys, format!("{revoked}{recorded}")).unwrap();
        assert_revoked(&kh.verify("db.example", 22, &k), &k, "sys:1");
        // Also when the app file revokes it.
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&k], &[&rsa]);
        let app = std::fs::read_to_string(&kh.app).unwrap();
        std::fs::write(&kh.app, format!("{app}{revoked}")).unwrap();
        let line = format!("known_hosts:{}", app.lines().count() + 1);
        assert_revoked(&kh.verify("db.example", 22, &k), &k, &line);
    }

    #[test]
    fn revoked_lines_of_other_keys_change_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (k, other) = (key(), key());
        let kh = two_files(dir.path(), &[], &[&k]);
        let lines = format!(
            "@revoked * ssh-ed25519 !!!notbase64!!!\n{}",
            marker_line("@revoked", "db.example", &other)
        );
        std::fs::write(kh.system.as_ref().unwrap(), lines).unwrap();
        assert_eq!(kh.verify("db.example", 22, &k), HostKeyVerdict::Known);
    }

    #[test]
    fn cert_authority_keys_are_not_host_keys() {
        let dir = tempfile::tempdir().unwrap();
        let (ca, k) = (key(), key());
        let kh = two_files(dir.path(), &[], &[]);
        let sys = kh.system.clone().unwrap();
        std::fs::write(&sys, marker_line("@cert-authority", "db.example", &ca)).unwrap();
        // The CA key presented as a host key is not known by its CA line...
        assert!(matches!(
            kh.verify("db.example", 22, &ca),
            HostKeyVerdict::Unknown { .. }
        ));
        // ...and a CA line does not contradict the host key trusted in the app file.
        kh.trust("db.example", 22, &k).unwrap();
        assert_eq!(kh.verify("db.example", 22, &k), HostKeyVerdict::Known);
    }

    /// A known_hosts line naming `host` hashed (`ssh-keygen -H`), with `salt`.
    fn hashed(host: &str, salt: &[u8]) -> String {
        let mac = <Hmac<Sha1> as KeyInit>::new_from_slice(salt)
            .unwrap()
            .chain_update(host)
            .finalize()
            .into_bytes();
        let b64 = data_encoding::BASE64;
        format!("|1|{}|{}", b64.encode(salt), b64.encode(&mac))
    }

    /// What russh's `known_host_keys_path` and `host_keys_in` read from `text`, as
    /// comparable values (keys in OpenSSH form, or the error).
    fn both_readings(
        dir: &Path,
        text: &str,
        host: &str,
        port: u16,
    ) -> (Result<Vec<String>, String>, Result<Vec<String>, String>) {
        let path = dir.join("differential");
        std::fs::write(&path, text).unwrap();
        let openssh = |k: &PublicKey| k.to_openssh().unwrap();
        let russh = russh::keys::known_hosts::known_host_keys_path(host, port, &path)
            .map(|keys| keys.iter().map(|(_, k)| openssh(k)).collect())
            .map_err(|e| e.to_string());
        let ours = host_keys_in(text, host, port)
            .map(|keys| keys.iter().map(openssh).collect())
            .map_err(|e| e.to_string());
        (russh, ours)
    }

    /// The in-memory reading gives what russh gives for the same file, line for line:
    /// plain, bracketed and hashed names, lists, comments, markers, separators russh does
    /// not split on, line ends, and keys that do not parse (on a line of the host or not).
    #[test]
    fn host_keys_are_read_as_russh_reads_them() {
        let dir = tempfile::tempdir().unwrap();
        let (k1, k2, ec) = (key(), key(), ecdsa_key());
        let (k1, k2, ec) = (
            k1.to_openssh().unwrap(),
            k2.to_openssh().unwrap(),
            ec.to_openssh().unwrap(),
        );
        let salt = [7u8; 20];
        let lines = [
            format!("db.example {k1}\n"),
            format!("[db.example]:2222 {k2}\n"),
            format!("other.example,db.example {ec}\n"),
            format!("{} {k2}\n", hashed("db.example", &salt)),
            format!("{} {k1}\n", hashed("[db.example]:2222", &[1, 2, 3])),
            format!("{},db.example {ec}\n", hashed("elsewhere", &salt)),
            "|1|!!!|!!! ssh-ed25519 AAAA\n".to_string(),
            format!("# db.example {k1}\n"),
            format!(" # db.example {k1}\n"),
            format!("db.example\t{}\n", k1.replace(' ', "\t")),
            format!("db.example {k1}\r\n"),
            format!("db.example {k1} a comment with spaces\n"),
            format!("@revoked db.example {k1}\n"),
            format!("@cert-authority db.example {k2}\n"),
            format!("db.example  {k1}\n"),
            "nowhere.example ssh-ed25519 !!!notbase64!!!\n".to_string(),
            "db.example ssh-ed25519 !!!notbase64!!!\n".to_string(),
            "db.example\n".to_string(),
            "db.example ssh-ed25519\n".to_string(),
            "\n".to_string(),
            String::new(),
            format!("db.example {k2}"),
        ];
        let queries = [
            ("db.example", 22),
            ("db.example", 2222),
            ("other.example", 22),
            ("elsewhere", 22),
            ("nowhere.example", 22),
            ("absent.example", 22),
        ];
        // Each line alone, then every pair in both orders (a file of two lines).
        let mut files: Vec<String> = lines.to_vec();
        for a in &lines {
            for b in &lines {
                files.push(format!("{a}{b}"));
            }
        }
        for text in &files {
            for (host, port) in queries {
                let (russh, ours) = both_readings(dir.path(), text, host, port);
                assert_eq!(ours, russh, "{host}:{port} in {text:?}");
            }
        }
    }

    /// A file that cannot be read safely is never taken for an empty one: the key cannot
    /// be verified, and nothing is offered for trust.
    #[test]
    fn oversized_or_irregular_files_are_unverifiable() {
        let dir = tempfile::tempdir().unwrap();
        let k = key();
        let sys = dir.path().join("sys");
        let kh = KnownHosts {
            system: Some(sys.clone()),
            ..kh(dir.path())
        };
        kh.trust("db.example", 22, &k).unwrap();
        // Several hundred MiB (sparse): refused after KNOWN_HOSTS_MAX + 1 bytes.
        std::fs::File::create(&sys)
            .unwrap()
            .set_len(512 * 1024 * 1024)
            .unwrap();
        match kh.verify("db.example", 22, &k) {
            HostKeyVerdict::Unverifiable { reason } => {
                assert!(reason.contains("sys: larger than 16 MiB"), "{reason}")
            }
            other => panic!("expected Unverifiable, got {other:?}"),
        }
        assert!(kh.host_key_algorithms("db.example", 22).len() == 1);
        // A directory in its place.
        std::fs::remove_file(&sys).unwrap();
        std::fs::create_dir(&sys).unwrap();
        assert!(matches!(
            kh.verify("db.example", 22, &k),
            HostKeyVerdict::Unverifiable { .. }
        ));
    }

    /// A FIFO in place of the system file answers at once (Unverifiable) instead of
    /// waiting forever for a writer.
    #[cfg(unix)]
    #[test]
    fn a_fifo_known_hosts_does_not_block() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys");
        let c_path = std::ffi::CString::new(sys.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path; mkfifo only creates the node.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let kh = KnownHosts {
            system: Some(sys),
            ..kh(dir.path())
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let k = key();
        std::thread::spawn(move || {
            let _ = tx.send(kh.verify("db.example", 22, &k));
        });
        let verdict = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("a FIFO must not block the check");
        match verdict {
            HostKeyVerdict::Unverifiable { reason } => {
                assert!(reason.ends_with("sys: not a regular file"), "{reason}")
            }
            other => panic!("expected Unverifiable, got {other:?}"),
        }
    }

    #[test]
    fn a_clone_checks_the_same_files() {
        let dir = tempfile::tempdir().unwrap();
        let (kh, k) = (kh(dir.path()), key());
        let copy = kh.clone();
        kh.trust("db.example", 22, &k).unwrap();
        assert_eq!(copy.verify("db.example", 22, &k), HostKeyVerdict::Known);
        assert_eq!(copy.app, kh.app);
    }
}
