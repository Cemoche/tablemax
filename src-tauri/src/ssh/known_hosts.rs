//! Host key verification against the system and app `known_hosts` files.
use std::path::{Path, PathBuf};

use russh::keys::{Algorithm, HashAlg, PublicKey};

use crate::error::{AppError, AppResult, ErrorKind};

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

/// Same key type: every RSA signature variant is one type, ECDSA curves are distinct
/// types (as in OpenSSH).
fn same_key_type(a: &Algorithm, b: &Algorithm) -> bool {
    matches!((a, b), (Algorithm::Rsa { .. }, Algorithm::Rsa { .. })) || a == b
}

/// What one file says about the presented key.
enum FileVerdict {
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

/// The keys `path` records for `host:port` (none when the file does not exist). The
/// file is opened first: russh reads a file it cannot open (e.g. permission denied) as
/// empty, which would turn a known host into a first contact.
///
/// Marker lines are ignored: russh takes `@revoked` / `@cert-authority` for the host
/// pattern, which never matches. A revoked key therefore reads as if its line were
/// absent (Unknown when nothing else is recorded for the host), and host certificates
/// are not supported.
fn recorded_keys(path: &Path, host: &str, port: u16) -> Result<Vec<PublicKey>, String> {
    let reason = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
    match std::fs::File::open(path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(reason(&e)),
    }
    match russh::keys::known_hosts::known_host_keys_path(host, port, path) {
        Ok(keys) => Ok(keys.into_iter().map(|(_, k)| k).collect()),
        Err(e) => Err(reason(&e)),
    }
}

/// russh's `check_known_hosts_path` reads a recorded key of another algorithm as
/// unknown: compare with every recorded key of the host instead.
fn check_file(path: &Path, host: &str, port: u16, key: &PublicKey) -> FileVerdict {
    let keys = match recorded_keys(path, host, port) {
        Ok(keys) => keys,
        Err(reason) => return FileVerdict::Unverifiable(reason),
    };
    let presented = key.algorithm();
    if keys.is_empty() {
        FileVerdict::Unknown
    } else if keys.iter().any(|k| k.key_data() == key.key_data()) {
        FileVerdict::Known
    } else if keys
        .iter()
        .any(|k| same_key_type(&k.algorithm(), &presented))
    {
        FileVerdict::Changed
    } else {
        FileVerdict::OtherTypes
    }
}

impl KnownHosts {
    /// Checks the presented key against both files taken together, so that how the
    /// keys are split between them does not raise a false alarm: Known when some file
    /// records the key and no file records another key of its type without it. Keys of
    /// other types alone do not contradict a file that records the presented key; when
    /// no file does, they make it Changed (the client asks for the recorded types
    /// first). Never more permissive than OpenSSH, which accepts any recorded key.
    pub fn verify(&self, host: &str, port: u16, key: &PublicKey) -> HostKeyVerdict {
        let verdicts: Vec<FileVerdict> = self
            .system
            .iter()
            .chain(std::iter::once(&self.app))
            .map(|p| check_file(p, host, port, key))
            .collect();
        let fingerprint = fingerprint(key);
        let any = |want: fn(&FileVerdict) -> bool| verdicts.iter().any(want);
        // Changed > Unverifiable > Known > OtherTypes (Changed) > Unknown. An unreadable
        // file may record the presented key, so it outranks OtherTypes but not a
        // same-type conflict.
        if any(|v| matches!(v, FileVerdict::Changed)) {
            return HostKeyVerdict::Changed { fingerprint };
        }
        let reasons: Vec<&str> = verdicts
            .iter()
            .filter_map(|v| match v {
                FileVerdict::Unverifiable(r) => Some(r.as_str()),
                _ => None,
            })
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
}
