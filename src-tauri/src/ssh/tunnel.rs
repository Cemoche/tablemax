//! SSH tunnel (russh): one SSH session per tunnel and one `direct-tcpip` channel per
//! database connection, so every connection of a workspace (browsing, SQL tabs, cancel
//! requests) shares the session.
//!
//! The tunnel is not a forwarder on a local port (#151): a port that forwards whatever
//! connects to it lets any local process, or another local user, reach the database host
//! behind the SSH server. The app's own code asks for each channel ([`SshTunnel::open_stream`])
//! and hands the stream to the driver: PostgreSQL takes it as its connection; MySQL /
//! MariaDB, whose driver only dials TCP, get a relay for that one connection
//! (`relay::OneShot`). Only MongoDB, whose driver opens connections whenever it wants,
//! keeps a loopback end for as long as the tunnel exists: a SOCKS5 hop that asks for a
//! secret of this process ([`SshTunnel::socks_hop`], `ssh::socks`).
//!
//! The host key is checked against `KnownHosts` during the key exchange, before any
//! secret is sent: unknown keys are only trusted when the user confirmed the exact
//! fingerprint; a changed, revoked or unverifiable key always blocks the connection.
//!
//! Opening a tunnel (TCP connect, key exchange, authentication) has one deadline,
//! [`HANDSHAKE_TIMEOUT`]; an opening that is abandoned, at the deadline or because its
//! caller stopped waiting, leaves no connection behind. The files it reads (private key,
//! `known_hosts`) are read off the async runtime, bounded in size.
//!
//! With the agent, every key it holds is offered in turn (at most [`MAX_AGENT_KEYS`]),
//! including after one it could not sign with; a server that closes the connection after
//! too many refused keys is said as such. Authentication never moves to another method
//! than the configured one.
//!
//! The bytes of every channel are counted, in each direction, into the tunnel's
//! [`Traffic`] (the workspace's, #112): the database protocol's bytes, not the SSH overhead.
//!
//! Secrets (password, passphrase) never appear in `Debug` output or error messages.
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use russh::client::{self, AuthResult, DisconnectReason, Handle, Msg};
use russh::keys::agent::AgentIdentity;
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{ChannelStream, Disconnect};
use tokio::net::TcpStream;
use zeroize::Zeroizing;

use super::agent::{DynAgent, connect_agent};
use super::known_hosts::{
    HostKeyCheck, HostKeySettings, HostKeyVerdict, KnownHosts, preferred_host_key_algorithms,
};
use super::socks::{SocksHop, SocksServer};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::manager::blocking;
use crate::traffic::{Counted, Traffic};

/// Each channel (the SSH server reaching the database host) must open within this delay.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// TCP connect, banner, key exchange and authentication together must finish within this
/// delay, or the attempt is abandoned: "the SSH server did not answer in time"
/// (Connection), or "ssh agent did not answer in time" (Auth) when the agent was signing.
/// Below the manager's `SSH_OPEN_TIMEOUT`, which also covers reading the secret and
/// `~/.ssh/config`, so this more precise error is the one the user sees.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);

/// Each request to the SSH agent (its identities, each signature) must be answered within
/// this delay (#455): a locked or prompting agent ends the authentication with "ssh agent
/// did not answer in time", and nothing more is asked on that connection. Below
/// [`HANDSHAKE_TIMEOUT`], and long enough to confirm a key's use or touch a hardware key.
pub const AGENT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Most keys of the agent offered to the server, in the agent's order. Servers stop
/// earlier anyway (OpenSSH's `MaxAuthTries` is 6 by default).
pub const MAX_AGENT_KEYS: usize = 16;

/// A private key file larger than this is not read: real keys take a few KiB.
const KEY_FILE_MAX: u64 = 1024 * 1024;

/// One connection to the tunnel's target: an SSH channel, its bytes counted.
pub type TunnelStream = Counted<ChannelStream<Msg>>;

#[derive(Clone)]
pub enum SshAuthMaterial {
    Password(String),
    Key {
        path: PathBuf,
        passphrase: Option<String>,
    },
    /// The running agent (`ssh::agent`: `SSH_AUTH_SOCK` on Unix; on Windows also the
    /// OpenSSH agent's pipe and Pageant's pipe).
    Agent,
}

impl std::fmt::Debug for SshAuthMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SshAuthMaterial::Password(_) => f.write_str("Password(<redacted>)"),
            SshAuthMaterial::Key { path, passphrase } => f
                .debug_struct("Key")
                .field("path", path)
                .field("passphrase", &passphrase.as_ref().map(|_| "<redacted>"))
                .finish(),
            SshAuthMaterial::Agent => f.write_str("Agent"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SshTarget {
    /// Resolved host name (after `~/.ssh/config`), also the `known_hosts` name.
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuthMaterial,
    /// What `~/.ssh/config` sets about the host key: known_hosts files, `HostKeyAlias`.
    pub host_keys: HostKeySettings,
}

pub struct HostKeyPolicy {
    pub known_hosts: KnownHosts,
    /// Fingerprint the user confirmed after a `HostKeyUnknown` error. Only trusts an
    /// unknown key with exactly this fingerprint; never overrides a changed key.
    pub accept_fingerprint: Option<String>,
}

fn auth_err(message: &str) -> AppError {
    AppError::new(ErrorKind::Auth, message).from_ssh()
}

fn ssh_err(target: &SshTarget, e: impl std::fmt::Display) -> AppError {
    AppError::new(
        ErrorKind::Connection,
        format!("ssh {}:{}: {e}", target.host, target.port),
    )
}

/// Checks the server key during the key exchange and keeps the reason of a refusal,
/// which russh would otherwise report as a generic `UnknownKey`.
struct TunnelHandler {
    host: String,
    port: u16,
    known_hosts: HostKeyCheck,
    accept_fingerprint: Option<String>,
    refusal: Arc<Mutex<Option<AppError>>>,
    /// Set when the server's disconnect message is about authentication failures.
    auth_refused: Arc<AtomicBool>,
}

/// `host:port` as the host-key prompt shows it (`[v6]:port` for an IPv6 address).
fn host_label(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

impl TunnelHandler {
    /// Reads and writes the `known_hosts` files: off the async runtime.
    async fn decide(&self, server: &PublicKeyOrCertificate) -> Result<(), AppError> {
        // For a host certificate only the underlying key is pinned (no CA trust).
        let key = server.public_key();
        let (known_hosts, host, port) = (self.known_hosts.clone(), self.host.clone(), self.port);
        let accept = self.accept_fingerprint.clone();
        blocking(move || {
            // With `HostKeyAlias`, the name the key is checked and stored under.
            let label = || match known_hosts.alias() {
                Some(alias) => alias.to_string(),
                None => host_label(&host, port),
            };
            match known_hosts.verify(&host, port, &key) {
                HostKeyVerdict::Known => Ok(()),
                HostKeyVerdict::Unknown { fingerprint }
                    if accept.as_deref() == Some(fingerprint.as_str()) =>
                {
                    known_hosts.trust(&host, port, &key)
                }
                HostKeyVerdict::Unknown { fingerprint } => {
                    Err(AppError::new(ErrorKind::HostKeyUnknown, fingerprint).with_host(label()))
                }
                HostKeyVerdict::Changed {
                    fingerprint,
                    offending,
                } => Err(AppError::new(ErrorKind::HostKeyChanged, fingerprint)
                    .with_host(label())
                    .with_offending(offending)),
                HostKeyVerdict::Revoked { reason } => Err(AppError::new(
                    ErrorKind::Connection,
                    format!("the SSH host key is revoked: {reason}"),
                )),
                HostKeyVerdict::Unverifiable { reason } => Err(AppError::new(
                    ErrorKind::Connection,
                    format!("cannot verify the SSH host key: {reason}"),
                )),
            }
        })
        .await
    }
}

impl client::Handler for TunnelHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        match self.decide(server).await {
            Ok(()) => Ok(true),
            Err(e) => {
                *self.refusal.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
                Ok(false)
            }
        }
    }

    async fn disconnected(
        &mut self,
        reason: DisconnectReason<Self::Error>,
    ) -> Result<(), Self::Error> {
        match reason {
            DisconnectReason::ReceivedDisconnect(info) => {
                // The server's text is only matched, never shown.
                let about_auth = matches!(info.reason_code, Disconnect::NoMoreAuthMethodsAvailable)
                    || info
                        .message
                        .to_ascii_lowercase()
                        .contains("too many authentication");
                if about_auth {
                    self.auth_refused.store(true, Ordering::SeqCst);
                }
                Ok(())
            }
            DisconnectReason::Error(e) => Err(e),
        }
    }
}

/// Authentication material checked before any network traffic, so a missing secret is
/// reported without connecting.
enum Credentials {
    Password(String),
    Key(Box<PrivateKey>),
    /// The agent, and how long each request to it may take ([`AGENT_REQUEST_TIMEOUT`]).
    Agent { agent: DynAgent, bound: Duration },
}

/// Reads and decodes the key at `path` (blocking: see [`credentials`]), the file read
/// once, at most [`KEY_FILE_MAX`] bytes, never from a FIFO or a directory.
///
/// The passphrase is asked for ("ssh passphrase required") only when the key is encrypted
/// and none was given, or when the library's error positively means "wrong passphrase"
/// ([`KeyShape::wrong_passphrase`]); any other failure is `Invalid`, so that no key can
/// make the prompt come back forever (#583). A format russh cannot read is refused before
/// any passphrase is asked for ([`KeyShape::refusal`]), with what to do about it.
fn load_key(path: &Path, passphrase: Option<&str>) -> AppResult<PrivateKey> {
    let passphrase = passphrase.filter(|p| !p.is_empty());
    let cannot_read = |e: &dyn std::fmt::Display| {
        AppError::new(
            ErrorKind::Io,
            format!("cannot read SSH key {}: {e}", path.display()),
        )
    };
    let text = super::read_text_file(path, KEY_FILE_MAX).map_err(|e| cannot_read(&e))?;
    let shape = KeyShape::of(&text);
    if let Some(refusal) = &shape.refusal {
        return Err(AppError::new(ErrorKind::Invalid, refusal.message(path)));
    }
    let unusable = |e: &russh::keys::Error, after_passphrase: bool| {
        let why = match e {
            russh::keys::Error::UnknownAlgorithm(oid) => format!("unsupported key type ({oid})"),
            _ if after_passphrase => {
                format!("unsupported or damaged key, or a wrong passphrase ({e})")
            }
            _ => format!("unsupported or damaged key ({e})"),
        };
        AppError::new(
            ErrorKind::Invalid,
            format!("unusable SSH key {}: {why}", path.display()),
        )
    };
    let required = || auth_err("ssh passphrase required");
    match russh::keys::decode_secret_key(&text, passphrase) {
        Ok(key) => Ok(key),
        Err(russh::keys::Error::IO(e)) => Err(cannot_read(&e)),
        // Only without a passphrase: an encrypted OpenSSH or legacy PEM key.
        Err(russh::keys::Error::KeyIsEncrypted) => Err(required()),
        Err(e) if passphrase.is_some() && shape.wrong_passphrase(&e) => Err(required()),
        // russh reads an encrypted PKCS#8 key given no passphrase as a plain one.
        Err(_) if passphrase.is_none() && shape.label == Some(PKCS8_ENCRYPTED) => Err(required()),
        Err(e) => match passphrase {
            // A passphrase given for a key that is not encrypted is not needed (an
            // encrypted key never decodes without one).
            Some(_) => russh::keys::decode_secret_key(&text, None).map_err(|_| unusable(&e, true)),
            None => Err(unusable(&e, false)),
        },
    }
}

const OPENSSH: &str = "OPENSSH PRIVATE KEY";
const RSA: &str = "RSA PRIVATE KEY";
const EC: &str = "EC PRIVATE KEY";
const PKCS8: &str = "PRIVATE KEY";
const PKCS8_ENCRYPTED: &str = "ENCRYPTED PRIVATE KEY";

/// The labels russh 0.66 decodes (`russh::keys::decode_secret_key`), whose BEGIN line it
/// matches exactly, as a whole line.
const RUSSH_LABELS: [&str; 5] = [OPENSSH, RSA, PKCS8_ENCRYPTED, PKCS8, EC];

/// The legacy PEM encryption russh decrypts: `DEK-Info: AES-128-CBC,<iv>`. On that line
/// alone, whatever the label, it decrypts and then reads the result as RSA (PKCS#1).
const RUSSH_DEK_INFO: &str = "DEK-Info: AES-128-CBC,";

/// Whether russh decrypts an OpenSSH key encrypted with `cipher` (ssh-cipher with its
/// `aes` and `chacha20poly1305` features, as ssh-key's `encryption` turns them on): every
/// cipher of OpenSSH's list but `3des-cbc`. With one of them, `ssh_key::Error::Crypto` is a
/// failed check of the decrypted key (or of the AEAD tag): the passphrase is wrong.
fn russh_decrypts(cipher: russh::keys::ssh_key::Cipher) -> bool {
    use russh::keys::ssh_key::Cipher;
    matches!(
        cipher,
        Cipher::Aes128Ctr
            | Cipher::Aes192Ctr
            | Cipher::Aes256Ctr
            | Cipher::Aes128Cbc
            | Cipher::Aes192Cbc
            | Cipher::Aes256Cbc
            | Cipher::Aes128Gcm
            | Cipher::Aes256Gcm
            | Cipher::ChaCha20Poly1305
    )
}

/// What a key file says before any decryption (#583), read as russh reads it: the first
/// PEM block whose label it knows ([`RUSSH_LABELS`]), up to the next `-----END ` line, its
/// header lines and its base64 body (lines of base64 characters only, joined). Only
/// parsing (PEM, the OpenSSH key's clear part, the PKCS#8 encryption scheme), no
/// decryption.
#[derive(Debug, Default)]
struct KeyShape {
    /// The block russh decodes; None: no such block (or a PuTTY file).
    label: Option<&'static str>,
    /// Why no passphrase can make the key load.
    refusal: Option<Refusal>,
    /// An encrypted OpenSSH key with a cipher russh has ([`russh_decrypts`]).
    openssh_cipher_known: bool,
    /// An RSA key in legacy PEM with [`RUSSH_DEK_INFO`]: what russh decrypts.
    legacy_rsa_aes: bool,
}

/// Why a key file can never load, whatever the passphrase.
#[derive(Debug, PartialEq)]
enum Refusal {
    /// A format russh cannot read but `ssh-keygen -p -o` rewrites in the OpenSSH format.
    Convert(String),
    /// A key type russh does not use at all.
    Type(&'static str),
    /// A file that fails the same way whatever the passphrase (damaged), or whose
    /// key derivation would cost more than [`KDF_LIMITS`] allows: "unusable SSH key".
    Damaged(String),
}

const NO_DSA: &str = "DSA keys are not supported";

impl Refusal {
    /// The error message: the file, what it is, and what to do.
    fn message(&self, path: &Path) -> String {
        let what = match self {
            Refusal::Convert(what) => format!(
                "{what}; keep a copy of the file first (it is rewritten in place), then convert \
                 it to the OpenSSH format with: ssh-keygen -p -o -f {}",
                shell_quoted(path)
            ),
            Refusal::Type(what) => (*what).to_owned(),
            Refusal::Damaged(what) => {
                return format!("unusable SSH key {}: {what}", path.display());
            }
        };
        format!("unsupported SSH key {}: {what}", path.display())
    }
}

/// `path` as one argument of the user's shell, to paste: single quotes, in which nothing
/// is expanded. POSIX shells: a `'` is written `'\''`. Windows: PowerShell, the default
/// terminal, where a `'` is written `''` (double quotes would still expand `$(…)`, and `$`
/// and `(` may be part of a Windows file name); cmd.exe users must adapt the quoting.
fn shell_quoted(path: &Path) -> String {
    let path = path.display().to_string();
    if cfg!(windows) {
        format!("'{}'", path.replace('\'', "''"))
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

/// russh's base64 line rule (`is_base64_char`).
fn is_base64_line(line: &str) -> bool {
    line.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '/' || c == '+' || c == '=')
}

impl KeyShape {
    fn of(text: &str) -> KeyShape {
        if text.trim().starts_with("PuTTY-User-Key-File-") {
            return KeyShape::default();
        }
        let mut lines = text.lines();
        let Some(label) = lines.by_ref().find_map(|l| {
            let label = l.strip_prefix("-----BEGIN ")?.strip_suffix("-----")?;
            RUSSH_LABELS.into_iter().find(|known| *known == label)
        }) else {
            // russh reads no block of this file; a DSA one is said as such.
            let dsa = text.lines().any(|l| {
                l.strip_prefix("-----BEGIN ")
                    .and_then(|l| l.strip_suffix("-----"))
                    == Some("DSA PRIVATE KEY")
            });
            return KeyShape {
                refusal: dsa.then_some(Refusal::Type(NO_DSA)),
                ..KeyShape::default()
            };
        };
        let mut headers = Vec::new();
        let mut body = String::new();
        for line in lines.take_while(|l| !l.starts_with("-----END ")) {
            if is_base64_line(line) {
                body.push_str(line);
            } else {
                headers.push(line);
            }
        }
        let mut shape = KeyShape {
            label: Some(label),
            ..KeyShape::default()
        };
        let aes128_dek = headers.iter().any(|h| h.starts_with(RUSSH_DEK_INFO));
        let legacy_encrypted = aes128_dek
            || headers.iter().any(|h| {
                h.starts_with("DEK-Info:")
                    || h.strip_prefix("Proc-Type:")
                        .is_some_and(|v| v.trim().ends_with(",ENCRYPTED"))
            });
        if legacy_encrypted {
            if label == RSA && aes128_dek {
                shape.legacy_rsa_aes = true;
                // AES-CBC ciphertext is whole 16-byte blocks: anything else fails to unpad
                // with every passphrase.
                if data_encoding::BASE64_MIME
                    .decode(body.as_bytes())
                    .is_ok_and(|der| der.is_empty() || der.len() % 16 != 0)
                {
                    shape.refusal = Some(Refusal::Damaged(
                        "the encrypted key is not a whole number of AES blocks (the file is \
                         damaged)"
                            .to_owned(),
                    ));
                }
            } else {
                shape.refusal = Some(Refusal::Convert(legacy_pem(label, &headers)));
            }
            return shape;
        }
        let Ok(der) = data_encoding::BASE64_MIME.decode(body.as_bytes()) else {
            return shape;
        };
        match label {
            OPENSSH => {
                let Ok(key) = russh::keys::ssh_key::PrivateKey::from_bytes(&der) else {
                    return shape;
                };
                let cipher = key.cipher();
                if key.algorithm() == russh::keys::Algorithm::Dsa {
                    shape.refusal = Some(Refusal::Type(NO_DSA));
                } else if cipher.is_some() && !russh_decrypts(cipher) {
                    shape.refusal = Some(Refusal::Convert(format!(
                        "an OpenSSH key encrypted with {}",
                        cipher.as_str()
                    )));
                } else if cipher.is_some()
                    && matches!(
                        key.kdf(),
                        russh::keys::ssh_key::Kdf::Bcrypt { salt, rounds }
                            if salt.is_empty() || *rounds == 0
                    )
                {
                    // bcrypt-pbkdf refuses them, which reads as a wrong passphrase.
                    shape.refusal = Some(Refusal::Damaged(
                        "the key's bcrypt salt is empty or its rounds are 0 (the file is damaged)"
                            .to_owned(),
                    ));
                } else {
                    shape.openssh_cipher_known = cipher.is_some();
                }
            }
            PKCS8_ENCRYPTED => shape.refusal = pkcs8_scheme_refusal(&der),
            _ => {}
        }
        shape
    }

    /// Whether `e`, russh's answer to a key decrypted with a passphrase, positively
    /// means "wrong passphrase". The values, per format:
    /// - OpenSSH: `SshKey(ssh_key::Error::Crypto)`: the check numbers of the decrypted
    ///   key differ, or the AEAD tag fails; only with a cipher russh has (with another one
    ///   the same value says "unsupported cipher");
    /// - legacy PEM RSA, AES-128-CBC: `Unpad(_)`, the padding of the decrypted key;
    /// - PKCS#8: `Pkcs8(EncryptedPrivateKey(pkcs5::Error::DecryptFailed))`, the padding
    ///   (CBC) or the tag (GCM).
    ///
    /// Noise decrypted with a wrong passphrase sometimes has a valid padding (about 1 time
    /// in 256 for the CBC modes): it then fails as a key and is refused as damaged, never
    /// asked again.
    fn wrong_passphrase(&self, e: &russh::keys::Error) -> bool {
        use pkcs8::pkcs5;
        use russh::keys::Error;
        match e {
            Error::SshKey(russh::keys::ssh_key::Error::Crypto) => self.openssh_cipher_known,
            Error::Unpad(_) => self.legacy_rsa_aes,
            Error::Pkcs8(pkcs8::Error::EncryptedPrivateKey(pkcs5::Error::DecryptFailed)) => {
                self.label == Some(PKCS8_ENCRYPTED)
            }
            _ => false,
        }
    }
}

/// What an encrypted legacy PEM key russh cannot read is, in words.
fn legacy_pem(label: &str, headers: &[&str]) -> String {
    match label {
        EC => "an encrypted legacy PEM ECDSA key".to_owned(),
        RSA => {
            // A header of the file, said back: only a cipher name's characters.
            let cipher = headers
                .iter()
                .find_map(|h| h.strip_prefix("DEK-Info:"))
                .and_then(|v| v.trim().split(',').next())
                .filter(|c| {
                    !c.is_empty()
                        && c.len() <= 32
                        && c.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                })
                .unwrap_or("an unknown cipher");
            format!("a legacy PEM RSA key encrypted with {cipher}")
        }
        _ => "an encrypted legacy PEM key".to_owned(),
    }
}

/// The most an encrypted PKCS#8 key may make its key derivation cost, read from its
/// parameters before the passphrase is asked for: a crafted file could otherwise make
/// scrypt allocate `128·r·N·p` bytes (the scrypt crate only checks for overflow), which
/// aborts the app, or PBKDF2 run for hours (#684's review). OpenSSL's defaults (scrypt
/// N = 2^14, r = 8, p = 1: 16 MiB; PBKDF2: 2048 iterations) are far below.
const KDF_LIMITS: KdfLimits = KdfLimits {
    scrypt_max_n: 1 << 20,
    scrypt_max_memory: 256 * 1024 * 1024,
    pbkdf2_max_iterations: 10_000_000,
};

struct KdfLimits {
    scrypt_max_n: u64,
    /// `128·r·N·p` bytes.
    scrypt_max_memory: u64,
    pbkdf2_max_iterations: u32,
}

/// Why the key derivation `kdf` costs more than [`KDF_LIMITS`] allows, if it does.
fn kdf_cost_refusal(kdf: &pkcs8::pkcs5::pbes2::Kdf) -> Option<String> {
    use pkcs8::pkcs5::pbes2::Kdf;
    let out_of_range =
        |what: String| format!("the key's key-derivation cost is out of range ({what})");
    match kdf {
        Kdf::Scrypt(p) => {
            let (n, r, par) = (p.cost_parameter, p.block_size, p.parallelization);
            let memory = 128u64
                .checked_mul(u64::from(r))
                .and_then(|m| m.checked_mul(n))
                .and_then(|m| m.checked_mul(u64::from(par)));
            let over = n > KDF_LIMITS.scrypt_max_n
                || memory.is_none_or(|m| m > KDF_LIMITS.scrypt_max_memory);
            over.then(|| out_of_range(format!("scrypt N={n}, r={r}, p={par}")))
        }
        Kdf::Pbkdf2(p) if p.iteration_count > KDF_LIMITS.pbkdf2_max_iterations => Some(
            out_of_range(format!("PBKDF2, {} iterations", p.iteration_count)),
        ),
        _ => None,
    }
}

/// Why an encrypted PKCS#8 key (`der`, its `EncryptedPrivateKeyInfo`) cannot be
/// decrypted here, read from its encryption scheme: russh decrypts PBES2 with PBKDF2
/// (HMAC-SHA-224/256/384/512) or scrypt, and AES (CBC or GCM). PBES1, PKCS#12 schemes,
/// PBKDF2-HMAC-SHA1 (OpenSSL 1.x's default) and DES are refused (`Convert`); so is a key
/// derivation over [`KDF_LIMITS`] (`Damaged`). None: decryptable.
fn pkcs8_scheme_refusal(der: &[u8]) -> Option<Refusal> {
    use pkcs8::pkcs5::{EncryptionScheme, pbes2};
    let convert = |what: &str| {
        Some(Refusal::Convert(format!(
            "a PKCS#8 key encrypted with {what}"
        )))
    };
    let Ok(info) = pkcs8::EncryptedPrivateKeyInfoRef::try_from(der) else {
        return convert("a scheme TableMax cannot decrypt");
    };
    let EncryptionScheme::Pbes2(params) = &info.encryption_algorithm else {
        return convert("PBES1");
    };
    let kdf_ok = match &params.kdf {
        pbes2::Kdf::Pbkdf2(p) => match p.prf {
            pbes2::Pbkdf2Prf::HmacWithSha1 => return convert("PBKDF2-HMAC-SHA1"),
            pbes2::Pbkdf2Prf::HmacWithSha224
            | pbes2::Pbkdf2Prf::HmacWithSha256
            | pbes2::Pbkdf2Prf::HmacWithSha384
            | pbes2::Pbkdf2Prf::HmacWithSha512 => true,
            _ => false,
        },
        pbes2::Kdf::Scrypt(_) => true,
        _ => false,
    };
    let cipher_ok = matches!(
        params.encryption,
        pbes2::EncryptionScheme::Aes128Cbc { .. }
            | pbes2::EncryptionScheme::Aes192Cbc { .. }
            | pbes2::EncryptionScheme::Aes256Cbc { .. }
            | pbes2::EncryptionScheme::Aes128Gcm { .. }
            | pbes2::EncryptionScheme::Aes256Gcm { .. }
    );
    if !(kdf_ok && cipher_ok) {
        return convert("a scheme TableMax cannot decrypt");
    }
    kdf_cost_refusal(&params.kdf).map(Refusal::Damaged)
}

async fn credentials(auth: &SshAuthMaterial) -> AppResult<Credentials> {
    match auth {
        SshAuthMaterial::Password(p) if p.is_empty() => Err(auth_err("ssh password required")),
        SshAuthMaterial::Password(p) => Ok(Credentials::Password(p.clone())),
        SshAuthMaterial::Key { path, passphrase } => {
            // The passphrase copy moved to the blocking thread is wiped when it ends.
            let (path, passphrase) = (path.clone(), passphrase.clone().map(Zeroizing::new));
            let key = blocking(move || load_key(&path, passphrase.as_ref().map(|p| p.as_str())))
                .await?;
            Ok(Credentials::Key(Box::new(key)))
        }
        SshAuthMaterial::Agent => Ok(Credentials::Agent {
            agent: connect_agent().await?,
            bound: AGENT_REQUEST_TIMEOUT,
        }),
    }
}

async fn authenticate(
    h: &mut Handle<TunnelHandler>,
    target: &SshTarget,
    creds: Credentials,
    agent_signing: &AtomicBool,
    auth_refused: &AtomicBool,
) -> AppResult<()> {
    let user = target.user.as_str();
    let success = match creds {
        Credentials::Password(pw) => h
            .authenticate_password(user, pw)
            .await
            .map_err(|e| ssh_err(target, e))?
            .success(),
        Credentials::Key(key) => {
            // Only used for RSA keys (rsa-sha2-256/512 when the server supports them).
            let hash = h
                .best_supported_rsa_hash()
                .await
                .map_err(|e| ssh_err(target, e))?
                .flatten();
            h.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(*key), hash))
                .await
                .map_err(|e| ssh_err(target, e))?
                .success()
        }
        Credentials::Agent { agent, bound } => {
            return agent_auth(h, target, agent, bound, agent_signing, auth_refused).await;
        }
    };
    if success {
        Ok(())
    } else {
        Err(auth_err("ssh authentication failed"))
    }
}

/// The agent's plain keys (certificates are not offered), at most [`MAX_AGENT_KEYS`] of
/// them, and how many it holds.
fn agent_keys(identities: Vec<AgentIdentity>) -> (Vec<PublicKey>, usize) {
    let plain: Vec<PublicKey> = identities
        .into_iter()
        .filter_map(|id| match id {
            AgentIdentity::PublicKey { key, .. } => Some(key),
            AgentIdentity::Certificate { .. } => None,
        })
        .collect();
    let held = plain.len();
    (plain.into_iter().take(MAX_AGENT_KEYS).collect(), held)
}

/// Offers the agent's keys one by one until the server accepts one. A key the agent cannot
/// sign with (locked, confirmation refused, hardware key absent) is passed over for the
/// next one. Stops when the server closes the connection (too many failures), and when a
/// request to the agent is not answered within `bound`. The error never names a key:
/// neither its comment nor its fingerprint.
async fn agent_auth(
    h: &mut Handle<TunnelHandler>,
    target: &SshTarget,
    mut agent: DynAgent,
    bound: Duration,
    agent_signing: &AtomicBool,
    auth_refused: &AtomicBool,
) -> AppResult<()> {
    // The handshake's deadline must name the agent here too, not the server (#549).
    agent_signing.store(true, Ordering::SeqCst);
    let identities = tokio::time::timeout(bound, agent.request_identities()).await;
    agent_signing.store(false, Ordering::SeqCst);
    let identities = identities
        .map_err(|_| auth_err(AGENT_SILENT))?
        .map_err(|_| auth_err("ssh agent not available"))?;
    let (keys, held) = agent_keys(identities);
    let hash = h
        .best_supported_rsa_hash()
        .await
        .map_err(|e| ssh_err(target, e))?
        .flatten();
    let mut offered = 0;
    let mut unsigned = false;
    for key in keys {
        offered += 1;
        match offer_agent_key(h, target, key, hash, &mut agent, bound, agent_signing).await {
            AgentAttempt::Accepted => return Ok(()),
            AgentAttempt::Refused => {}
            AgentAttempt::NotSigned => unsigned = true,
            // A late answer would be read as the next request's: nothing more is asked.
            AgentAttempt::Stalled => return Err(auth_err(AGENT_SILENT)),
        }
        if h.is_closed() {
            // OpenSSH closes after `MaxAuthTries` failures, russh after
            // `max_auth_attempts`: any more keys would not be looked at.
            return Err(session_ended(h, target, auth_refused).await);
        }
    }
    Err(if offered == 0 {
        auth_err("ssh authentication failed: the SSH agent has no key to offer")
    } else if unsigned {
        auth_err(
            "ssh authentication failed: the SSH agent did not sign with a key the server \
             accepts (the key is locked, or its use was not confirmed)",
        )
    } else if held > offered {
        auth_err(&format!(
            "ssh authentication failed: the SSH server refused the first {offered} of the \
             agent's {held} keys"
        ))
    } else {
        auth_err("ssh authentication failed")
    })
}

/// The error of a session that ended while the agent's keys were offered: the server's
/// disconnect message about authentication failures ("too many", Auth), or any other end
/// (a crash, a network drop: Connection). The key count is not given: how many the server
/// looked at depends on timing (#549).
async fn session_ended(
    h: &mut Handle<TunnelHandler>,
    target: &SshTarget,
    auth_refused: &AtomicBool,
) -> AppError {
    // The handler sees the disconnect message when the session task ends, a moment after
    // the handle reports it closed.
    let _ = tokio::time::timeout(Duration::from_secs(1), &mut *h).await;
    if auth_refused.load(Ordering::SeqCst) {
        auth_err(
            "ssh authentication failed: too many authentication failures (the SSH server \
             closed the connection while the agent's keys were being offered)",
        )
    } else {
        ssh_err(
            target,
            "the SSH server closed the connection during authentication",
        )
    }
}

/// How the server and the agent took one key.
enum AgentAttempt {
    Accepted,
    /// The server refused it, or the session ended (the caller checks).
    Refused,
    /// The server would take it but the agent did not sign: nothing was sent.
    NotSigned,
    /// The agent did not answer within its bound: nothing was sent.
    Stalled,
}

/// The error of an agent request that was not answered in time.
const AGENT_SILENT: &str = "ssh agent did not answer in time";

/// Offers `key`. russh's session waits for the signature once the server said it would
/// accept the key, and russh has no way to say "no signature": a failed signature is
/// handed back as the unsigned request, which russh then does not send, and this attempt
/// is abandoned so that the next key can be offered on the same session. Nothing reaches
/// the server for it (the server never asked for anything more).
async fn offer_agent_key(
    h: &mut Handle<TunnelHandler>,
    target: &SshTarget,
    key: PublicKey,
    hash: Option<HashAlg>,
    agent: &mut DynAgent,
    bound: Duration,
    agent_signing: &AtomicBool,
) -> AgentAttempt {
    let (not_signed, mut gave_up) = tokio::sync::oneshot::channel();
    let mut signer = Unsigned {
        agent,
        not_signed: Some(not_signed),
        signing: agent_signing,
        bound,
    };
    let user = target.user.as_str();
    tokio::select! {
        biased;
        result = h.authenticate_publickey_with(user, key, hash, &mut signer) => match result {
            Ok(AuthResult::Success) => AgentAttempt::Accepted,
            // A failure, or russh could not reach its session (it ended).
            Ok(AuthResult::Failure { .. }) | Err(_) => AgentAttempt::Refused,
        },
        // russh enqueued the unsigned request before this is seen (same poll), and now
        // waits for an answer the server will never send.
        Ok(stalled) = &mut gave_up => if stalled {
            AgentAttempt::Stalled
        } else {
            AgentAttempt::NotSigned
        },
    }
}

/// The agent as russh's signer, a signature that fails turned into "nothing to send"
/// (see [`offer_agent_key`]); `signing` says whether the agent is being waited for, at most
/// `bound` (the sender then says `true`: stalled).
struct Unsigned<'a> {
    agent: &'a mut DynAgent,
    not_signed: Option<tokio::sync::oneshot::Sender<bool>>,
    signing: &'a AtomicBool,
    bound: Duration,
}

impl russh::Signer for Unsigned<'_> {
    type Error = russh::AgentAuthError;

    async fn auth_sign(
        &mut self,
        key: &AgentIdentity,
        hash_alg: Option<HashAlg>,
        to_sign: Vec<u8>,
    ) -> Result<Vec<u8>, Self::Error> {
        self.signing.store(true, Ordering::SeqCst);
        let signing = russh::Signer::auth_sign(&mut *self.agent, key, hash_alg, to_sign.clone());
        let signed = tokio::time::timeout(self.bound, signing).await;
        self.signing.store(false, Ordering::SeqCst);
        let stalled = match signed {
            Ok(Ok(signed)) => return Ok(signed),
            // The agent's reason is not kept: it could name the key.
            Ok(Err(_)) => false,
            Err(_) => true,
        };
        if let Some(not_signed) = self.not_signed.take() {
            let _ = not_signed.send(stalled);
        }
        Ok(to_sign)
    }
}

/// What a tunnel's channels are opened with: the SSH session and the one `host:port`
/// (as the SSH server resolves it) they lead to. Shared with the SOCKS hop.
#[derive(Clone)]
pub(super) struct Forward {
    session: Arc<Handle<TunnelHandler>>,
    remote_host: Arc<str>,
    remote_port: u16,
    traffic: Arc<Traffic>,
    /// Set by [`SshTunnel::close`]: no channel is opened any more.
    closed: Arc<AtomicBool>,
}

impl Forward {
    pub(super) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// A new channel to the target, within [`CONNECT_TIMEOUT`].
    ///
    /// The channel is opened by a task of its own, which outlives a caller that stops
    /// waiting (its future is dropped, or the delay is over): russh only closes a
    /// channel that became a stream, so an open abandoned half-way would leave the
    /// channel, and the SSH server's connection to the target, open for the life of the
    /// tunnel. The task closes what nobody is waiting for any more.
    pub(super) async fn open_stream(&self) -> AppResult<TunnelStream> {
        if self.is_closed() {
            return Err(closed_tunnel());
        }
        let unreachable = |why: &dyn std::fmt::Display| {
            AppError::new(
                ErrorKind::Connection,
                format!(
                    "cannot connect to {} through the SSH tunnel: {why}",
                    host_label(&self.remote_host, self.remote_port)
                ),
            )
        };
        let (opened, open) = tokio::sync::oneshot::channel();
        let (session, host, port) = (
            self.session.clone(),
            self.remote_host.to_string(),
            u32::from(self.remote_port),
        );
        tokio::spawn(async move {
            // The originator is informative only (RFC 4254 §7.2): there is no local
            // socket. Not bounded here: the answer ends the wait, or the session's end.
            let channel = session
                .channel_open_direct_tcpip(host, port, "127.0.0.1", 0)
                .await;
            // A stream closes its channel when dropped, here if the caller is gone.
            let _ = opened.send(channel.map(russh::Channel::into_stream));
        });
        match tokio::time::timeout(CONNECT_TIMEOUT, open).await {
            Ok(Ok(Ok(stream))) => Ok(Counted::new(stream, self.traffic.clone())),
            Ok(Ok(Err(e))) => Err(unreachable(&e)),
            Ok(Err(_)) => Err(unreachable(&"the SSH session ended")),
            Err(_) => Err(unreachable(&"connection timed out")),
        }
    }
}

fn closed_tunnel() -> AppError {
    AppError::new(ErrorKind::Connection, "the SSH tunnel is closed")
}

pub struct SshTunnel {
    forward: Forward,
    /// The SOCKS hop, started by the first [`SshTunnel::socks_hop`] (MongoDB only) and
    /// kept until the tunnel is dropped.
    socks: tokio::sync::Mutex<Option<SocksServer>>,
    /// Why the SOCKS hop stopped accepting connections, if it did.
    socks_failure: Arc<OnceLock<AppError>>,
}

impl SshTunnel {
    /// A new connection to the tunnel's target, on a channel of its own. This is the only
    /// way in for PostgreSQL, MySQL and MariaDB: nothing listens for them.
    pub async fn open_stream(&self) -> AppResult<TunnelStream> {
        self.forward.open_stream().await
    }

    /// The tunnel's loopback SOCKS5 end and the secret it asks for, for a driver that
    /// cannot be handed a stream and connects at any time (MongoDB). Started on the first
    /// call. See `ssh::socks` for what it refuses.
    ///
    /// Whoever uses it keeps the tunnel (its `Arc`) for as long as its driver may dial
    /// that end: the port is released when the tunnel is dropped, not when it is closed,
    /// so a driver that still knows the port never finds another program there.
    pub async fn socks_hop(&self) -> AppResult<SocksHop> {
        let mut slot = self.socks.lock().await;
        if self.forward.is_closed() {
            return Err(closed_tunnel());
        }
        if let Some(stopped) = self.socks_failure.get() {
            return Err(stopped.clone());
        }
        if let Some(server) = slot.as_ref() {
            return Ok(server.hop());
        }
        let server = SocksServer::start(self.forward.clone(), self.socks_failure.clone()).await?;
        let hop = server.hop();
        *slot = Some(server);
        Ok(hop)
    }

    /// The bytes that went through the tunnel (read = from the database server).
    pub fn traffic(&self) -> &Arc<Traffic> {
        &self.forward.traffic
    }

    /// False once closed, when the SSH session has ended, or when its SOCKS hop stopped
    /// accepting connections (the workspace then opens a new tunnel).
    pub fn is_alive(&self) -> bool {
        !self.forward.is_closed()
            && !self.forward.session.is_closed()
            && self.socks_failure.get().is_none()
    }

    /// Ends the SSH session, and with it every connection that goes through the tunnel.
    /// A SOCKS end keeps its port and drops whatever connects from now on.
    pub async fn close(&self) {
        self.forward.closed.store(true, Ordering::SeqCst);
        let _ = self
            .forward
            .session
            .disconnect(Disconnect::ByApplication, "", "en")
            .await;
    }
}

/// Opens an SSH session to `target`, whose channels lead to `remote_host:remote_port`
/// (resolved by the SSH server), counting into a traffic of its own
/// ([`SshTunnel::traffic`]). Nothing listens locally.
pub async fn open_tunnel(
    target: &SshTarget,
    remote_host: &str,
    remote_port: u16,
    policy: &HostKeyPolicy,
) -> AppResult<Arc<SshTunnel>> {
    open_counted_tunnel(target, remote_host, remote_port, policy, Arc::default()).await
}

/// [`open_tunnel`], counting the channels' bytes into `traffic` (a workspace's counter,
/// which outlives a tunnel that dies and is reopened).
pub async fn open_counted_tunnel(
    target: &SshTarget,
    remote_host: &str,
    remote_port: u16,
    policy: &HostKeyPolicy,
    traffic: Arc<Traffic>,
) -> AppResult<Arc<SshTunnel>> {
    let creds = credentials(&target.auth).await?;
    let session = establish(target, creds, policy, HANDSHAKE_TIMEOUT).await?;
    Ok(Arc::new(SshTunnel {
        forward: Forward {
            session: Arc::new(session),
            remote_host: remote_host.into(),
            remote_port,
            traffic,
            closed: Arc::default(),
        },
        socks: tokio::sync::Mutex::new(None),
        socks_failure: Arc::default(),
    }))
}

/// Connects to `target`, checks its host key against `policy` and authenticates with
/// `creds`, all within `deadline` (see [`HANDSHAKE_TIMEOUT`]).
async fn establish(
    target: &SshTarget,
    creds: Credentials,
    policy: &HostKeyPolicy,
    deadline: Duration,
) -> AppResult<Handle<TunnelHandler>> {
    // The files and the name the ssh config gives for this host's key; a user file it
    // names that cannot be expanded fails before anything is sent.
    let check = policy
        .known_hosts
        .for_host(&target.host_keys)
        .map_err(|reason| {
            AppError::new(
                ErrorKind::Connection,
                format!("cannot verify the SSH host key: {reason}"),
            )
        })?;
    // Ask for the key type known_hosts records for this server, as OpenSSH does.
    let recorded = {
        let (check, host, port) = (check.clone(), target.host.clone(), target.port);
        blocking(move || Ok(check.host_key_algorithms(&host, port))).await?
    };
    // A `HostKeyAlgorithms` of the ssh config that restricts the list is honoured.
    let mut algorithms = preferred_host_key_algorithms(&recorded);
    if let Some(spec) = &target.host_keys.algorithms {
        algorithms = crate::ssh::config::restrict_host_key_algorithms(spec, algorithms)
            .map_err(|reason| AppError::new(ErrorKind::Invalid, reason))?;
    }
    let refusal = Arc::new(Mutex::new(None));
    let auth_refused = Arc::new(AtomicBool::new(false));
    let handler = TunnelHandler {
        host: target.host.clone(),
        port: target.port,
        known_hosts: check,
        accept_fingerprint: policy.accept_fingerprint.clone(),
        refusal: refusal.clone(),
        auth_refused: auth_refused.clone(),
    };
    let config = Arc::new(client::Config {
        preferred: russh::Preferred {
            key: Cow::Owned(algorithms),
            ..Default::default()
        },
        inactivity_timeout: None,
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        nodelay: true,
        ..Default::default()
    });
    let agent_signing = AtomicBool::new(false);
    let opening = handshake(
        target,
        creds,
        config,
        handler,
        &refusal,
        &agent_signing,
        &auth_refused,
    );
    match tokio::time::timeout(deadline, opening).await {
        Ok(opened) => opened,
        Err(_) if agent_signing.load(Ordering::SeqCst) => Err(auth_err(AGENT_SILENT)),
        Err(_) => Err(ssh_err(target, "the SSH server did not answer in time")),
    }
}

/// [`establish`] without its deadline.
async fn handshake(
    target: &SshTarget,
    creds: Credentials,
    config: Arc<client::Config>,
    handler: TunnelHandler,
    refusal: &Mutex<Option<AppError>>,
    agent_signing: &AtomicBool,
    auth_refused: &AtomicBool,
) -> AppResult<Handle<TunnelHandler>> {
    let tcp = TcpStream::connect((target.host.as_str(), target.port))
        .await
        .map_err(|e| ssh_err(target, e))?;
    let _ = tcp.set_nodelay(true);
    let (tcp, abandon) = Abandon::guard(tcp).map_err(|e| ssh_err(target, e))?;
    let mut session = match client::connect_stream(config, tcp, handler).await {
        Ok(h) => h,
        Err(e) => {
            let refused = refusal.lock().unwrap_or_else(|p| p.into_inner()).take();
            return Err(refused.unwrap_or_else(|| ssh_err(target, e)));
        }
    };
    if let Err(e) = authenticate(&mut session, target, creds, agent_signing, auth_refused).await {
        let _ = session
            .disconnect(Disconnect::ByApplication, "", "en")
            .await;
        return Err(e);
    }
    abandon.disarm();
    Ok(session)
}

/// A second handle on the TCP connection to the SSH server, which shuts the connection
/// down when dropped unless the tunnel opened: an opening abandoned at the deadline, or
/// by a caller that stopped waiting, leaves nothing behind. Dropping russh's futures is
/// not enough: during the key exchange its session task does not watch its handle, and
/// would keep the connection (and itself) until the server closes it.
struct Abandon(Option<std::net::TcpStream>);

impl Abandon {
    /// `tcp` back for russh, and the guard holding another handle on the same socket.
    fn guard(tcp: TcpStream) -> std::io::Result<(TcpStream, Abandon)> {
        let tcp = tcp.into_std()?;
        let other = tcp.try_clone()?;
        Ok((TcpStream::from_std(tcp)?, Abandon(Some(other))))
    }

    /// The tunnel is open: the connection is russh's alone (closing this other handle
    /// does not end it).
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for Abandon {
    fn drop(&mut self) {
        if let Some(tcp) = self.0.take() {
            let _ = tcp.shutdown(std::net::Shutdown::Both);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_labels() {
        assert_eq!(host_label("db.example", 22), "db.example:22");
        assert_eq!(host_label("127.0.0.1", 2222), "127.0.0.1:2222");
        assert_eq!(host_label("::1", 22), "[::1]:22");
    }

    #[test]
    fn debug_redacts_secrets() {
        let pw = format!("{:?}", SshAuthMaterial::Password("s3cret-pw".into()));
        assert!(
            !pw.contains("s3cret-pw") && pw.contains("<redacted>"),
            "{pw}"
        );
        let key = SshAuthMaterial::Key {
            path: "/k/id".into(),
            passphrase: Some("s3cret-pass".into()),
        };
        let target = format!(
            "{:?}",
            SshTarget {
                host: "h".into(),
                port: 22,
                user: "u".into(),
                auth: key,
                host_keys: Default::default(),
            }
        );
        assert!(!target.contains("s3cret-pass"), "{target}");
        assert!(
            target.contains("/k/id") && target.contains("<redacted>"),
            "{target}"
        );
    }

    /// Fake keys of `tests/fixtures/ssh-keys/` (README there).
    fn key_fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/ssh-keys")
            .join(name)
    }

    #[test]
    fn ecdsa_key_with_a_short_scalar_loads() {
        // #516: about 1 P-256 key in 512 that ssh-keygen writes has a 31-byte scalar.
        let key = load_key(&key_fixture("ecdsa-p256-short-scalar"), None)
            .unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(
            key.algorithm(),
            russh::keys::Algorithm::Ecdsa {
                curve: russh::keys::EcdsaCurve::NistP256
            }
        );
        // The scalar, padded back to 32 bytes, is the one of the public key.
        let data = b"tablemax #516";
        let signature: russh::keys::ssh_key::Signature =
            russh::keys::signature::Signer::try_sign(&key, data).unwrap();
        russh::keys::signature::Verifier::verify(key.public_key(), data, &signature)
            .expect("a signature of the loaded key checks out with its public key");
    }

    #[test]
    fn encrypted_ecdsa_key_with_a_short_scalar_loads() {
        let path = key_fixture("ecdsa-p256-short-scalar-enc");
        for passphrase in [None, Some(""), Some("wrong")] {
            let e = load_key(&path, passphrase).expect_err("must ask for the passphrase");
            assert_eq!(e.kind, ErrorKind::Auth, "{passphrase:?}: {}", e.message);
            assert_eq!(e.message, "ssh passphrase required", "{passphrase:?}");
        }
        let key = load_key(&path, Some("fixture-pass")).unwrap_or_else(|e| panic!("{e:?}"));
        let plain = load_key(&key_fixture("ecdsa-p256-short-scalar"), None).unwrap();
        assert_eq!(key.public_key(), plain.public_key());
    }

    #[test]
    fn unusable_key_error_names_the_file_without_key_material() {
        let text = std::fs::read_to_string(key_fixture("ecdsa-p256-short-scalar")).unwrap();
        let body: Vec<&str> = text
            .lines()
            .skip_while(|l| !l.starts_with("-----BEGIN"))
            .filter(|l| !l.starts_with("-----"))
            .collect();
        assert!(body.len() > 3, "fixture body");
        // Valid base64 of the right length, wrong content: the key no longer parses.
        let broken = text.replace(body[2], &"A".repeat(body[2].len()));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("id_broken");
        std::fs::write(&path, broken).unwrap();
        let e = load_key(&path, None).expect_err("a broken key must be refused");
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        let prefix = format!("unusable SSH key {}: ", path.display());
        assert!(e.message.starts_with(&prefix), "{}", e.message);
        for line in &body {
            for window in line.as_bytes().windows(12) {
                let window = std::str::from_utf8(window).unwrap();
                assert!(!e.message.contains(window), "key material in the error");
            }
        }
    }

    /// How a throwaway key of the format table is made: `ssh-keygen` options, or `openssl`:
    /// the command that writes the key (`genpkey …`, `ecparam …`), then the options of
    /// `openssl pkcs8 -topk8` for the encrypted file (the plain one: `-nocrypt`).
    #[derive(Clone, Copy, Debug)]
    enum Make {
        Keygen(&'static str),
        Openssl(&'static str, &'static str),
    }

    /// Runs `cmd` (a key generator); Err with its stderr when it fails. Panics when the
    /// program is missing.
    fn run_tool(cmd: &mut std::process::Command) -> Result<(), String> {
        let out = cmd
            .output()
            .unwrap_or_else(|e| panic!("{cmd:?} must be installed (openssh-client, openssl): {e}"));
        if out.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).into_owned())
        }
    }

    /// A throwaway key `ssh-keygen` writes in `dir` with `args` and `passphrase` (empty:
    /// not encrypted). None when this `ssh-keygen` cannot write it and `may_skip` (DSA, gone
    /// from OpenSSH 10), with its stderr printed; any other failure panics.
    fn keygen(
        dir: &Path,
        name: &str,
        args: &str,
        passphrase: &str,
        may_skip: bool,
    ) -> Option<PathBuf> {
        let path = dir.join(name);
        let res = run_tool(
            std::process::Command::new("ssh-keygen")
                .args(["-q", "-C", "", "-N", passphrase])
                .args(args.split(' '))
                .arg("-f")
                .arg(&path),
        );
        match res {
            Ok(()) => Some(path),
            Err(stderr) if may_skip => {
                println!("{name}: skipped, ssh-keygen cannot write it: {stderr}");
                None
            }
            Err(stderr) => panic!("ssh-keygen {args} failed: {stderr}"),
        }
    }

    /// `openssl pkcs8 -topk8 <args>` of the key `src`, written to `dir/name`.
    fn openssl_pkcs8(dir: &Path, src: &Path, name: &str, args: &str, passphrase: &str) -> PathBuf {
        let path = dir.join(name);
        let mut cmd = std::process::Command::new("openssl");
        cmd.args(["pkcs8", "-topk8", "-in"])
            .arg(src)
            .arg("-out")
            .arg(&path);
        if passphrase.is_empty() {
            cmd.arg("-nocrypt");
        } else {
            cmd.args(args.split(' '))
                .args(["-passout", &format!("pass:{passphrase}")]);
        }
        run_tool(&mut cmd).unwrap_or_else(|e| panic!("openssl pkcs8 -topk8 {args}: {e}"));
        path
    }

    /// How `load_key` must answer a key file.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Expect {
        /// The right passphrase loads it (a plain key loads whatever is given); none or an
        /// empty one asks for it, a wrong one asks again.
        Loads,
        /// Refused at once as a format TableMax cannot read, with what to do, whatever the
        /// passphrase: never asks for one.
        Unsupported,
        /// A plain key read and then refused: `Invalid` "unusable SSH key …".
        Unusable,
        /// An encrypted key whose format says what it holds only once decrypted (PKCS#8):
        /// asks for the passphrase, again after a wrong one, then refuses what it finds
        /// with the right one (`Invalid`, never another prompt).
        AsksThenRefused,
    }

    /// The keys of [`key_formats_load_ask_or_are_refused_clearly`]: label, how it is made,
    /// how it loads without a passphrase and encrypted (`fixture-pass`), and whether the
    /// tool may be unable to make it (DSA only). Ed25519 has only the OpenSSH format with
    /// ssh-keygen (`-m PEM` / `-m PKCS8` write that one too): its PKCS#8 form comes from
    /// openssl. Every PKCS#8 encryption scheme openssl writes is there: what russh can
    /// decrypt (PBES2, PBKDF2 with SHA-2 or scrypt, AES) loads, the rest is refused at once.
    const FORMAT_TABLE: &[(&str, Make, Expect, Expect, bool)] = {
        use Expect::*;
        use Make::*;
        &[
            (
                "openssh rsa-2048",
                Keygen("-t rsa -b 2048 -a 1"),
                Loads,
                Loads,
                false,
            ),
            (
                "openssh ecdsa-256",
                Keygen("-t ecdsa -b 256 -a 1"),
                Loads,
                Loads,
                false,
            ),
            (
                "openssh ecdsa-384",
                Keygen("-t ecdsa -b 384 -a 1"),
                Loads,
                Loads,
                false,
            ),
            (
                "openssh ecdsa-521",
                Keygen("-t ecdsa -b 521 -a 1"),
                Loads,
                Loads,
                false,
            ),
            (
                "openssh ed25519",
                Keygen("-t ed25519 -a 1"),
                Loads,
                Loads,
                false,
            ),
            (
                "openssh 3des-cbc",
                Keygen("-t ed25519 -a 1 -Z 3des-cbc"),
                Loads,
                Unsupported,
                false,
            ),
            (
                "openssh dsa",
                Keygen("-t dsa -a 1"),
                Unsupported,
                Unsupported,
                true,
            ),
            (
                "pem rsa-2048",
                Keygen("-t rsa -b 2048 -m PEM"),
                Loads,
                Loads,
                false,
            ),
            (
                "pem ecdsa-256",
                Keygen("-t ecdsa -b 256 -m PEM"),
                Loads,
                Unsupported,
                false,
            ),
            (
                "pem ecdsa-384",
                Keygen("-t ecdsa -b 384 -m PEM"),
                Loads,
                Unsupported,
                false,
            ),
            (
                "pem ecdsa-521",
                Keygen("-t ecdsa -b 521 -m PEM"),
                Loads,
                Unsupported,
                false,
            ),
            (
                "pem dsa",
                Keygen("-t dsa -m PEM"),
                Unsupported,
                Unsupported,
                true,
            ),
            (
                "pkcs8 rsa-2048",
                Keygen("-t rsa -b 2048 -m PKCS8"),
                Loads,
                Loads,
                false,
            ),
            (
                "pkcs8 ecdsa-256",
                Keygen("-t ecdsa -b 256 -m PKCS8"),
                Loads,
                Loads,
                false,
            ),
            (
                "pkcs8 ecdsa-384",
                Keygen("-t ecdsa -b 384 -m PKCS8"),
                Loads,
                Loads,
                false,
            ),
            (
                "pkcs8 ecdsa-521",
                Keygen("-t ecdsa -b 521 -m PKCS8"),
                Loads,
                Loads,
                false,
            ),
            (
                "pkcs8 dsa",
                Keygen("-t dsa -m PKCS8"),
                Unusable,
                AsksThenRefused,
                true,
            ),
            (
                "openssl ed25519",
                Openssl("genpkey -algorithm ed25519", "-v2 aes-256-cbc"),
                Loads,
                Loads,
                false,
            ),
            (
                "openssl scrypt",
                Openssl(P256, "-scrypt"),
                Loads,
                Loads,
                false,
            ),
            (
                "openssl sha512 aes-128",
                Openssl(P256, "-v2 aes-128-cbc -v2prf hmacWithSHA512"),
                Loads,
                Loads,
                false,
            ),
            (
                "openssl pbkdf2-sha1",
                Openssl(P256, "-v2 aes-256-cbc -v2prf hmacWithSHA1"),
                Loads,
                Unsupported,
                false,
            ),
            (
                "openssl pbes2 3des",
                Openssl(P256, "-v2 des3"),
                Loads,
                Unsupported,
                false,
            ),
            (
                "openssl pbes2 des",
                Openssl(P256, "-provider legacy -provider default -v2 des"),
                Loads,
                Unsupported,
                false,
            ),
            (
                "openssl pbes1 md5-des",
                Openssl(P256, "-provider legacy -provider default -v1 PBE-MD5-DES"),
                Loads,
                Unsupported,
                false,
            ),
            (
                "openssl pkcs12 sha1-3des",
                Openssl(P256, "-v1 PBE-SHA1-3DES"),
                Loads,
                Unsupported,
                false,
            ),
            (
                "openssl ec explicit",
                Openssl(
                    "ecparam -name prime256v1 -param_enc explicit -genkey -noout",
                    "-v2 aes-256-cbc",
                ),
                Unusable,
                AsksThenRefused,
                false,
            ),
        ]
    };
    const P256: &str = "genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256";

    const RIGHT: &str = "fixture-pass";
    const WRONGS: [&str; 3] = ["wrong-pass", "wrong-pass-2", "wrong-pass-3"];

    /// "ssh passphrase required".
    fn asks(e: &AppError) -> bool {
        e.kind == ErrorKind::Auth && e.message == "ssh passphrase required"
    }

    /// Checks `load_key`'s answers for `path` against `expect`, for no passphrase, an empty
    /// one, wrong ones and the right one; `public`: the key it must load, when known.
    fn check_key(
        case: &str,
        path: &Path,
        encrypted: bool,
        expect: Expect,
        public: Option<&PublicKey>,
    ) {
        let mut wrong_asked = false;
        let givens = [None, Some("")]
            .into_iter()
            .chain(WRONGS.map(Some))
            .chain([Some(RIGHT)]);
        for given in givens {
            let case = format!("{case}, passphrase {given:?}");
            let res = load_key(path, given);
            if let Err(e) = &res {
                for secret in WRONGS.iter().chain([&RIGHT]) {
                    assert!(
                        !e.message.contains(secret),
                        "{case}: passphrase in the error"
                    );
                }
            }
            let unusable = |e: &AppError| {
                e.kind == ErrorKind::Invalid
                    && e.message
                        .starts_with(&format!("unusable SSH key {}: ", path.display()))
            };
            let wrong = given.is_some_and(|g| WRONGS.contains(&g));
            match (expect, encrypted, given) {
                (Expect::Loads, true, Some(RIGHT)) | (Expect::Loads, false, _) => {
                    let key = res.unwrap_or_else(|e| panic!("{case}: {e:?}"));
                    if let Some(public) = public {
                        assert_eq!(key.public_key().key_data(), public.key_data(), "{case}");
                    }
                }
                (Expect::Unusable, false, _) | (Expect::AsksThenRefused, true, Some(RIGHT)) => {
                    let e = res.expect_err(&case);
                    assert!(unusable(&e), "{case}: {e:?}");
                }
                (Expect::Loads | Expect::AsksThenRefused, true, _) if wrong => {
                    // A wrong passphrase decrypts to noise; about 1 time in 256 the noise has a
                    // valid padding and is refused as a damaged key instead of asked again.
                    let e = res.expect_err(&case);
                    assert!(asks(&e) || unusable(&e), "{case}: {e:?}");
                    wrong_asked |= asks(&e);
                }
                (Expect::Loads | Expect::AsksThenRefused, true, _) => {
                    let e = res.expect_err(&case);
                    assert!(asks(&e), "{case}: {e:?}");
                }
                (Expect::Unsupported, _, _) => {
                    let e = res.expect_err(&case);
                    assert_eq!(e.kind, ErrorKind::Invalid, "{case}: {}", e.message);
                    let prefix = format!("unsupported SSH key {}: ", path.display());
                    assert!(e.message.starts_with(&prefix), "{case}: {}", e.message);
                }
                (Expect::Unusable, true, _) | (Expect::AsksThenRefused, false, _) => {
                    unreachable!("{case}: not a shape of the table")
                }
            }
        }
        if encrypted && matches!(expect, Expect::Loads | Expect::AsksThenRefused) {
            assert!(wrong_asked, "{case}: no wrong passphrase was asked again");
        }
    }

    /// #583: every format `ssh-keygen` and `openssl` write, per algorithm, without a
    /// passphrase and encrypted, with no passphrase, an empty one, wrong ones and the right
    /// one: the key loads (and is the one of its `.pub` file, or of its plain form), the
    /// passphrase is asked for (again), or the key is refused with a fixed message, never by
    /// asking for a passphrase that cannot work. Keys made at test time, in a temporary
    /// directory (OpenSSL's legacy provider for the DES rows: Ubuntu's libssl3 has it).
    #[test]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "needs OpenSSH's ssh-keygen and openssl built with OpenSSL 3 (legacy provider)"
    )]
    fn key_formats_load_ask_or_are_refused_clearly() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let mut report = Vec::new();
        for &(label, make, plain, encrypted, may_skip) in FORMAT_TABLE {
            let stem = label.replace(' ', "_");
            match make {
                Make::Keygen(args) => {
                    for (pass, expect) in [("", plain), (RIGHT, encrypted)] {
                        let name =
                            format!("{stem}-{}", if pass.is_empty() { "plain" } else { "enc" });
                        let Some(path) = keygen(d, &name, args, pass, may_skip) else {
                            report.push(format!("{label}: skipped"));
                            continue;
                        };
                        let public = std::fs::read_to_string(path.with_extension("pub")).unwrap();
                        let public = PublicKey::from_openssh(&public).unwrap();
                        check_key(
                            &format!("{label} {name}"),
                            &path,
                            !pass.is_empty(),
                            expect,
                            Some(&public),
                        );
                        report.push(format!("{name}: {expect:?}"));
                    }
                }
                Make::Openssl(key_cmd, args) => {
                    let src = d.join(format!("{stem}.src"));
                    run_tool(
                        std::process::Command::new("openssl")
                            .args(key_cmd.split(' '))
                            .arg("-out")
                            .arg(&src),
                    )
                    .unwrap_or_else(|e| panic!("openssl {key_cmd}: {e}"));
                    let plain_path = openssl_pkcs8(d, &src, &format!("{stem}-plain"), args, "");
                    let public = load_key(&plain_path, None)
                        .ok()
                        .map(|k| k.public_key().clone());
                    check_key(
                        &format!("{label} plain"),
                        &plain_path,
                        false,
                        plain,
                        public.as_ref(),
                    );
                    let enc_path = openssl_pkcs8(d, &src, &format!("{stem}-enc"), args, RIGHT);
                    check_key(
                        &format!("{label} enc"),
                        &enc_path,
                        true,
                        encrypted,
                        public.as_ref(),
                    );
                    report.push(format!("{stem}: {plain:?} / {encrypted:?}"));
                }
            }
        }
        println!("{}", report.join("\n"));
    }

    /// #583: an OpenSSH key encrypted with each cipher this OpenSSH offers (`ssh -Q
    /// cipher`) loads, and asks again after a wrong passphrase; only `3des-cbc`, which russh
    /// is built without, is refused at once.
    #[test]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "needs OpenSSH's ssh and ssh-keygen"
    )]
    fn every_openssh_cipher_loads_or_is_refused_clearly() {
        let out = std::process::Command::new("ssh")
            .args(["-Q", "cipher"])
            .output()
            .expect("ssh must be installed (package openssh-client)");
        let ciphers = String::from_utf8(out.stdout).unwrap();
        let ciphers: Vec<&str> = ciphers.lines().filter(|c| !c.is_empty()).collect();
        assert!(ciphers.len() >= 6, "ssh -Q cipher: {ciphers:?}");
        let dir = tempfile::tempdir().unwrap();
        for (i, cipher) in ciphers.iter().enumerate() {
            let args = format!("-t ed25519 -a 1 -Z {cipher}");
            let path = keygen(dir.path(), &format!("c{i}"), &args, RIGHT, false).unwrap();
            let public = std::fs::read_to_string(path.with_extension("pub")).unwrap();
            let public = PublicKey::from_openssh(&public).unwrap();
            let expect = if *cipher == "3des-cbc" {
                Expect::Unsupported
            } else {
                Expect::Loads
            };
            check_key(cipher, &path, true, expect, Some(&public));
        }
    }

    /// #583, review of #684: files whose shape the first version of the check did not see,
    /// still read by russh: a block of another label (parameters, a certificate) before the
    /// key, blank lines or text after an OpenSSH key, a `DEK-Info` without `Proc-Type`. Each
    /// is refused at once, whatever the passphrase.
    #[test]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "needs OpenSSH's ssh-keygen built with OpenSSL (-m PEM)"
    )]
    fn reshaped_key_files_are_refused_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let read = |p: &Path| std::fs::read_to_string(p).unwrap();
        let ec = read(&keygen(d, "ec", "-t ecdsa -b 256 -m PEM", RIGHT, false).unwrap());
        let tdes = read(&keygen(d, "tdes", "-t ed25519 -a 1 -Z 3des-cbc", RIGHT, false).unwrap());
        let params =
            "-----BEGIN EC PARAMETERS-----\nBggqhkjOPQMBBw==\n-----END EC PARAMETERS-----\n";
        let cert = "-----BEGIN CERTIFICATE-----\nMAA=\n-----END CERTIFICATE-----\n";
        let no_proc_type: String = ec
            .lines()
            .filter(|l| !l.starts_with("Proc-Type:"))
            .map(|l| format!("{l}\n"))
            .collect();
        assert!(no_proc_type.contains("DEK-Info: AES-128-CBC,"), "fixture");
        let mut shapes = vec![
            ("params then legacy ecdsa", format!("{params}{ec}")),
            ("certificate then legacy ecdsa", format!("{cert}{ec}")),
            ("legacy ecdsa without Proc-Type", no_proc_type),
            ("3des-cbc and a blank line", format!("{tdes}\n\n")),
            (
                "3des-cbc and text after it",
                format!("{tdes}comment line\n"),
            ),
        ];
        if let Some(dsa) = keygen(d, "dsa", "-t dsa -a 1", RIGHT, true) {
            shapes.push((
                "encrypted dsa and a blank line",
                format!("{}\n", read(&dsa)),
            ));
        }
        for (i, (label, text)) in shapes.into_iter().enumerate() {
            let path = d.join(format!("shape-{i}"));
            std::fs::write(&path, text).unwrap();
            check_key(label, &path, true, Expect::Unsupported, None);
        }
    }

    /// The DER body of the key file `text` (its base64 lines, joined).
    fn body_der(text: &str) -> Vec<u8> {
        let body: String = text
            .lines()
            .filter(|l| !l.is_empty() && is_base64_line(l))
            .collect();
        data_encoding::BASE64_MIME.decode(body.as_bytes()).unwrap()
    }

    /// A key file shaped like `original` (its lines before the body, its last line) with
    /// `der` as its body.
    fn rearmored(original: &str, der: &[u8]) -> String {
        let mut text = String::new();
        for line in original
            .lines()
            .take_while(|l| l.is_empty() || !is_base64_line(l))
        {
            text.push_str(line);
            text.push('\n');
        }
        let body = data_encoding::BASE64.encode(der);
        for chunk in body.as_bytes().chunks(64) {
            text.push_str(std::str::from_utf8(chunk).unwrap());
            text.push('\n');
        }
        text.push_str(original.lines().last().unwrap());
        text.push('\n');
        text
    }

    /// `path` is refused as an unusable key at once, whatever the passphrase: no prompt,
    /// no key derivation run.
    fn assert_unusable_at_once(case: &str, path: &Path, about: &str) {
        for given in [None, Some(""), Some(WRONGS[0]), Some(RIGHT)] {
            let start = std::time::Instant::now();
            let e = load_key(path, given).expect_err(case);
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "{case}: {:?}",
                start.elapsed()
            );
            assert_eq!(
                e.kind,
                ErrorKind::Invalid,
                "{case} {given:?}: {}",
                e.message
            );
            let prefix = format!("unusable SSH key {}: ", path.display());
            assert!(
                e.message.starts_with(&prefix),
                "{case} {given:?}: {}",
                e.message
            );
            assert!(e.message.contains(about), "{case} {given:?}: {}", e.message);
        }
    }

    /// #684's review: an encrypted PKCS#8 key whose key derivation would cost more than
    /// `KDF_LIMITS` (scrypt N over 2^20 or 128·r·N·p over 256 MiB, PBKDF2 over 10^7
    /// iterations) is refused from its parameters before any passphrase is asked for,
    /// without running the derivation. The bounds are checked on parsed parameters (running
    /// scrypt at the limit, 256 MiB, takes long in a debug build); the refusals on files made
    /// at test time by openssl, their parameters re-encoded.
    #[test]
    #[cfg_attr(not(target_os = "linux"), ignore = "needs openssl")]
    fn kdf_cost_over_the_limits_is_refused_before_any_prompt() {
        use pkcs8::der::Encode;
        use pkcs8::pkcs5::{EncryptionScheme, pbes2::Kdf};
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let src = d.join("src");
        run_tool(
            std::process::Command::new("openssl")
                .args(P256.split(' '))
                .arg("-out")
                .arg(&src),
        )
        .unwrap();
        let kdf_of = |text: &str| {
            let info =
                pkcs8::EncryptedPrivateKeyInfoOwned::try_from(body_der(text).as_slice()).unwrap();
            let EncryptionScheme::Pbes2(params) = info.encryption_algorithm else {
                panic!("PBES2")
            };
            params.kdf
        };
        let scrypt_text =
            std::fs::read_to_string(openssl_pkcs8(d, &src, "s", "-scrypt", RIGHT)).unwrap();
        let pbkdf2_text =
            std::fs::read_to_string(openssl_pkcs8(d, &src, "p", "-v2 aes-256-cbc", RIGHT)).unwrap();
        let scrypt = |n: u64, r: u16, p: u16| {
            let mut kdf = kdf_of(&scrypt_text);
            let Kdf::Scrypt(s) = &mut kdf else {
                panic!("scrypt")
            };
            (s.cost_parameter, s.block_size, s.parallelization) = (n, r, p);
            kdf
        };
        let pbkdf2 = |iterations: u32| {
            let mut kdf = kdf_of(&pbkdf2_text);
            let Kdf::Pbkdf2(p) = &mut kdf else {
                panic!("PBKDF2")
            };
            p.iteration_count = iterations;
            kdf
        };
        assert_eq!(
            kdf_cost_refusal(&kdf_of(&scrypt_text)),
            None,
            "openssl's default"
        );
        assert_eq!(
            kdf_cost_refusal(&kdf_of(&pbkdf2_text)),
            None,
            "openssl's default"
        );
        let bounds = [
            (scrypt(1 << 20, 2, 1), false), // N at the limit, 256 MiB: at the limit
            (scrypt(1 << 14, 8, 16), false), // 128·8·2^14·16 = 256 MiB: at the limit
            (scrypt(1 << 21, 1, 1), true),
            (scrypt(1 << 20, 4, 1), true),
            (scrypt(1 << 40, 8, 1), true),
            (scrypt(1 << 10, 8, 2049), true),
            (scrypt(u64::MAX, u16::MAX, u16::MAX), true),
            (pbkdf2(10_000_000), false),
            (pbkdf2(10_000_001), true),
            (pbkdf2(u32::MAX), true),
        ];
        for (i, (kdf, refused)) in bounds.iter().enumerate() {
            assert_eq!(
                kdf_cost_refusal(kdf).is_some(),
                *refused,
                "bound {i}: {kdf:?}"
            );
        }
        for (i, (kdf, base)) in [
            (scrypt(1 << 40, 8, 1), &scrypt_text),
            (scrypt(1 << 20, 8, 1), &scrypt_text),
            (pbkdf2(u32::MAX), &pbkdf2_text),
        ]
        .into_iter()
        .enumerate()
        {
            let mut info =
                pkcs8::EncryptedPrivateKeyInfoOwned::try_from(body_der(base).as_slice()).unwrap();
            let EncryptionScheme::Pbes2(params) = &mut info.encryption_algorithm else {
                panic!("PBES2")
            };
            params.kdf = kdf;
            let path = d.join(format!("costly-{i}"));
            std::fs::write(&path, rearmored(base, &info.to_der().unwrap())).unwrap();
            assert_unusable_at_once(
                &format!("costly {i}"),
                &path,
                "key-derivation cost is out of range",
            );
        }
    }

    /// #684's review: encrypted files damaged so that every passphrase fails the same way
    /// (which reads as a wrong passphrase) are refused at once: a legacy PEM RSA body that
    /// is not whole AES blocks, an OpenSSH key with an empty bcrypt salt or 0 rounds.
    #[test]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "needs OpenSSH's ssh-keygen (-m PEM)"
    )]
    fn damaged_encrypted_keys_are_refused_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
        let rsa = read(keygen(d, "rsa", "-t rsa -b 2048 -m PEM", RIGHT, false).unwrap());
        let der = body_der(&rsa);
        let cut = d.join("rsa-cut");
        std::fs::write(&cut, rearmored(&rsa, &der[..der.len() - 5])).unwrap();
        assert_unusable_at_once("legacy rsa cut", &cut, "damaged");

        let ed = read(keygen(d, "ed", "-t ed25519 -a 1", RIGHT, false).unwrap());
        let der = body_der(&ed);
        // `openssh-key-v1\0`, then strings: the cipher, the KDF, the KDF options (a string
        // salt and a u32 rounds).
        let string = |at: &mut usize| {
            let len = u32::from_be_bytes(der[*at..*at + 4].try_into().unwrap()) as usize;
            let range = *at + 4..*at + 4 + len;
            *at = range.end;
            range
        };
        let mut at = 15;
        string(&mut at);
        string(&mut at);
        let options = string(&mut at);
        let salt_len =
            u32::from_be_bytes(der[options.start..options.start + 4].try_into().unwrap());
        assert_eq!(salt_len, 16, "bcrypt salt of ssh-keygen");
        let rounds = &der[options.end - 4..options.end];
        let forge = |salt: &[u8], rounds: &[u8]| {
            let mut out = der[..options.start - 4].to_vec();
            out.extend(u32::try_from(8 + salt.len()).unwrap().to_be_bytes());
            out.extend(u32::try_from(salt.len()).unwrap().to_be_bytes());
            out.extend(salt);
            out.extend(rounds);
            out.extend(&der[options.end..]);
            out
        };
        let salt = &der[options.start + 4..options.start + 20];
        for (name, forged) in [
            ("empty salt", forge(&[], rounds)),
            ("0 rounds", forge(salt, &[0, 0, 0, 0])),
        ] {
            let path = d.join(name.replace(' ', "-"));
            std::fs::write(&path, rearmored(&ed, &forged)).unwrap();
            assert_unusable_at_once(name, &path, "SSH key");
        }
    }

    /// The conversion command of a refusal pastes as one argument in the user's shell,
    /// whatever the file name (#684's review): nothing in it is expanded.
    #[test]
    fn refusal_quotes_the_path_for_the_shell() {
        let path = Path::new("/home/demo/my key's $(x) `y` \"z\"");
        let message = Refusal::Convert("an encrypted legacy PEM ECDSA key".into()).message(path);
        let command = message.split_once("with: ").unwrap().1;
        if cfg!(windows) {
            assert_eq!(
                command,
                r#"ssh-keygen -p -o -f '/home/demo/my key''s $(x) `y` "z"'"#
            );
        } else {
            assert_eq!(
                command,
                r#"ssh-keygen -p -o -f '/home/demo/my key'\''s $(x) `y` "z"'"#
            );
        }
        assert!(message.starts_with(&format!("unsupported SSH key {}: ", path.display())));
        assert!(
            message.contains("keep a copy of the file first"),
            "{message}"
        );
        assert_eq!(
            Refusal::Type(NO_DSA).message(Path::new("/k")),
            "unsupported SSH key /k: DSA keys are not supported"
        );
    }

    /// #583, the cause: russh (0.66) reads an encrypted legacy PEM file whatever its label
    /// as an RSA key. It decrypts an ECDSA key with the right passphrase, then fails to read
    /// it as PKCS#1, while without a passphrase it says the key is encrypted: before #583,
    /// `load_key` read that pair as "wrong passphrase" and asked again, forever.
    #[test]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "needs OpenSSH's ssh-keygen built with OpenSSL (-m PEM)"
    )]
    fn russh_reads_an_encrypted_legacy_pem_key_as_rsa_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = keygen(dir.path(), "ec", "-t ecdsa -b 256 -m PEM", RIGHT, false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(matches!(
            russh::keys::decode_secret_key(&text, None),
            Err(russh::keys::Error::KeyIsEncrypted)
        ));
        let e = russh::keys::decode_secret_key(&text, Some("fixture-pass"))
            .expect_err("russh cannot read an encrypted legacy PEM ECDSA key");
        assert!(matches!(e, russh::keys::Error::Pkcs1(_)), "{e:?}");
    }

    // ---- An SSH server in this process (russh), an agent, and silent servers ----

    use std::net::{Ipv4Addr, SocketAddr};

    use russh::keys::Algorithm;
    use russh::keys::agent::client::AgentClient;
    use russh::keys::signature::Signer as _;
    use russh::keys::ssh_encoding::Encode;
    use russh::keys::ssh_key::Signature;
    use russh::server::Auth;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// What the test server was asked.
    #[derive(Default)]
    struct Seen {
        /// Methods of the authentication requests the server looked at, in order.
        methods: Vec<&'static str>,
        /// Public keys offered (probes and signed requests alike).
        offered: usize,
        /// Some password was received (never which).
        password: bool,
    }

    /// The server side: which keys and which password it takes; `stall` never answers an
    /// authentication request.
    #[derive(Clone, Default)]
    struct TestServer {
        keys: Vec<PublicKey>,
        password: Option<&'static str>,
        stall: bool,
        /// Ends the session at the first public key offered, with no disconnect message
        /// (a crash, a network drop).
        hang_up: bool,
        seen: Arc<Mutex<Seen>>,
    }

    impl TestServer {
        fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
            self.seen.lock().unwrap()
        }

        async fn answer(&self, method: &'static str, accepted: bool) -> Auth {
            self.seen.lock().unwrap().methods.push(method);
            if self.stall {
                std::future::pending::<()>().await;
            }
            if accepted {
                Auth::Accept
            } else {
                Auth::reject()
            }
        }
    }

    impl russh::server::Handler for TestServer {
        type Error = russh::Error;

        async fn auth_password(&mut self, _: &str, password: &str) -> Result<Auth, Self::Error> {
            self.seen.lock().unwrap().password = true;
            let accepted = self.password == Some(password);
            Ok(self.answer("password", accepted).await)
        }

        async fn auth_publickey_offered(
            &mut self,
            _: &str,
            offer: russh::server::PublicKeyOffer<'_>,
        ) -> Result<Auth, Self::Error> {
            self.seen.lock().unwrap().offered += 1;
            if self.hang_up {
                return Err(russh::Error::Inconsistent);
            }
            let accepted = self.keys.contains(offer.public_key);
            Ok(self.answer("publickey", accepted).await)
        }

        async fn auth_publickey(
            &mut self,
            _: &str,
            key: russh::server::VerifiedPublicKey<'_>,
        ) -> Result<Auth, Self::Error> {
            let accepted = self.keys.contains(key.public_key);
            Ok(self.answer("publickey", accepted).await)
        }
    }

    fn ed25519() -> PrivateKey {
        PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap()
    }

    /// Serves `server` on a loopback port; `max_auth_attempts` as russh counts them (0: no
    /// limit). The host key it presents is returned.
    async fn ssh_server(server: TestServer, max_auth_attempts: usize) -> (SocketAddr, PublicKey) {
        let host_key = ed25519();
        let public = host_key.public_key().clone();
        let config = Arc::new(russh::server::Config {
            keys: vec![host_key],
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            max_auth_attempts,
            ..Default::default()
        });
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let (config, server) = (config.clone(), server.clone());
                tokio::spawn(async move {
                    if let Ok(session) = russh::server::run_stream(config, sock, server).await {
                        let _ = session.await;
                    }
                });
            }
        });
        (addr, public)
    }

    fn target_at(addr: SocketAddr, auth: SshAuthMaterial) -> SshTarget {
        SshTarget {
            host: "127.0.0.1".into(),
            port: addr.port(),
            user: "u".into(),
            auth,
            host_keys: Default::default(),
        }
    }

    /// A policy whose app known_hosts trusts `host_key` for `addr` (`None`: knows nothing).
    fn policy(
        dir: &tempfile::TempDir,
        addr: SocketAddr,
        host_key: Option<&PublicKey>,
    ) -> HostKeyPolicy {
        let known_hosts = KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        };
        if let Some(key) = host_key {
            known_hosts.trust("127.0.0.1", addr.port(), key).unwrap();
        }
        HostKeyPolicy {
            known_hosts,
            accept_fingerprint: None,
        }
    }

    /// How a key of the fake agent answers a signature request.
    #[derive(Clone, Copy, PartialEq)]
    enum Signs {
        Yes,
        /// SSH_AGENT_FAILURE, as an agent whose user refused the confirmation.
        No,
        /// No answer at all.
        Never,
    }

    fn put_string(out: &mut Vec<u8>, bytes: &[u8]) {
        out.extend((bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(bytes);
    }

    fn take_string<'a>(bytes: &mut &'a [u8]) -> &'a [u8] {
        let len = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        let (s, rest) = bytes[4..].split_at(len);
        *bytes = rest;
        s
    }

    /// An SSH agent (draft-miller-ssh-agent) holding `keys` in this order, each signing as
    /// told; Ed25519 keys only.
    async fn fake_agent(keys: Vec<(PrivateKey, Signs)>) -> DynAgent {
        let (ours, mut theirs) = tokio::io::duplex(1 << 16);
        let blob = |k: &PrivateKey| k.public_key().key_data().encode_vec().unwrap();
        tokio::spawn(async move {
            while let Ok(len) = theirs.read_u32().await {
                let mut body = vec![0u8; len as usize];
                if theirs.read_exact(&mut body).await.is_err() {
                    return;
                }
                let reply = match body.split_first() {
                    // REQUEST_IDENTITIES -> IDENTITIES_ANSWER
                    Some((&11, _)) => {
                        let mut r = vec![12];
                        r.extend((keys.len() as u32).to_be_bytes());
                        for (k, _) in &keys {
                            put_string(&mut r, &blob(k));
                            put_string(&mut r, b"tablemax-fake");
                        }
                        r
                    }
                    // SIGN_REQUEST -> SIGN_RESPONSE, or FAILURE
                    Some((&13, mut rest)) => {
                        let wanted = take_string(&mut rest).to_vec();
                        let data = take_string(&mut rest);
                        match keys.iter().find(|(k, _)| blob(k) == wanted) {
                            Some((k, Signs::Yes)) => {
                                let signature: Signature = k.try_sign(data).unwrap();
                                let mut r = vec![14];
                                put_string(&mut r, &signature.encode_vec().unwrap());
                                r
                            }
                            Some((_, Signs::Never)) => std::future::pending().await,
                            _ => vec![5],
                        }
                    }
                    _ => vec![5],
                };
                let mut frame = (reply.len() as u32).to_be_bytes().to_vec();
                frame.extend(reply);
                if theirs.write_all(&frame).await.is_err() {
                    return;
                }
            }
        });
        AgentClient::connect(ours).dynamic()
    }

    /// An agent that reads one request and answers it with `reply` as it is (`None`:
    /// never answers).
    fn raw_agent(reply: Option<Vec<u8>>) -> DynAgent {
        let (ours, mut theirs) = tokio::io::duplex(1 << 16);
        tokio::spawn(async move {
            let Ok(len) = theirs.read_u32().await else { return };
            let mut body = vec![0u8; len as usize];
            if theirs.read_exact(&mut body).await.is_err() {
                return;
            }
            match reply {
                Some(reply) => {
                    let _ = theirs.write_all(&reply).await;
                    std::future::pending::<()>().await;
                }
                None => std::future::pending().await,
            }
        });
        AgentClient::connect(ours).dynamic()
    }

    /// Opens a session to the test server with the fake agent's `keys`, the server taking
    /// `accepted` ones.
    async fn agent_login(
        keys: &[(PrivateKey, Signs)],
        accepted: &[&PrivateKey],
        max_auth_attempts: usize,
        deadline: Duration,
    ) -> (AppResult<Handle<TunnelHandler>>, TestServer) {
        let agent = fake_agent(keys.to_vec()).await;
        agent_login_with(agent, accepted, max_auth_attempts, AGENT_REQUEST_TIMEOUT, deadline).await
    }

    /// [`agent_login`] with any agent and any bound on each of its requests.
    async fn agent_login_with(
        agent: DynAgent,
        accepted: &[&PrivateKey],
        max_auth_attempts: usize,
        bound: Duration,
        deadline: Duration,
    ) -> (AppResult<Handle<TunnelHandler>>, TestServer) {
        let server = TestServer {
            keys: accepted.iter().map(|k| k.public_key().clone()).collect(),
            ..Default::default()
        };
        let (addr, host_key) = ssh_server(server.clone(), max_auth_attempts).await;
        let dir = tempfile::tempdir().unwrap();
        let creds = Credentials::Agent { agent, bound };
        let res = establish(
            &target_at(addr, SshAuthMaterial::Agent),
            creds,
            &policy(&dir, addr, Some(&host_key)),
            deadline,
        )
        .await;
        (res, server)
    }

    fn auth_message(res: AppResult<Handle<TunnelHandler>>) -> String {
        let e = res.err().expect("authentication must fail");
        assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
        e.message
    }

    /// The first key the agent holds is one the server takes but the agent will not sign
    /// with: the next key is tried and logs in (the loop used to stop there with a
    /// Connection error).
    #[tokio::test]
    async fn a_key_the_agent_cannot_sign_with_is_passed_over() {
        let (refusing, signing) = (ed25519(), ed25519());
        let keys = [(refusing.clone(), Signs::No), (signing.clone(), Signs::Yes)];
        let (res, server) = agent_login(&keys, &[&refusing, &signing], 0, HANDSHAKE_TIMEOUT).await;
        let session = res.expect("the second key logs in");
        assert!(!session.is_closed());
        assert_eq!(
            server.seen().methods,
            ["publickey", "publickey", "publickey"]
        );
    }

    #[tokio::test]
    async fn an_agent_that_cannot_sign_says_so() {
        let refusing = ed25519();
        let (res, server) = agent_login(
            &[(refusing.clone(), Signs::No)],
            &[&refusing],
            0,
            HANDSHAKE_TIMEOUT,
        )
        .await;
        assert_eq!(
            auth_message(res),
            "ssh authentication failed: the SSH agent did not sign with a key the server \
             accepts (the key is locked, or its use was not confirmed)"
        );
        assert!(!server.seen().password, "never falls back to a password");
    }

    /// A server that closes the connection after a few refused keys (OpenSSH's
    /// `MaxAuthTries`): said as too many failures, at once, and the keys after that are
    /// never offered.
    #[tokio::test]
    async fn too_many_failures_is_said_and_stops_the_offers() {
        let keys: Vec<_> = (0..6).map(|_| (ed25519(), Signs::Yes)).collect();
        let started = std::time::Instant::now();
        let (res, server) = agent_login(&keys, &[], 3, HANDSHAKE_TIMEOUT).await;
        assert_eq!(
            auth_message(res),
            "ssh authentication failed: too many authentication failures (the SSH server \
             closed the connection while the agent's keys were being offered)"
        );
        assert!(started.elapsed() < Duration::from_secs(5), "no hang");
        assert_eq!(server.seen().offered, 3, "nothing offered after the limit");
    }

    /// A session that ends during the agent's authentication without a word about
    /// failures (a crash, a network drop) is the connection's, not "too many failures"
    /// (#549).
    #[tokio::test]
    async fn a_session_that_just_ends_is_a_connection_error() {
        let agent = fake_agent(vec![(ed25519(), Signs::Yes), (ed25519(), Signs::Yes)]).await;
        let server = TestServer {
            hang_up: true,
            ..Default::default()
        };
        let (addr, host_key) = ssh_server(server, 0).await;
        let dir = tempfile::tempdir().unwrap();
        let creds = Credentials::Agent {
            agent,
            bound: AGENT_REQUEST_TIMEOUT,
        };
        let e = establish(
            &target_at(addr, SshAuthMaterial::Agent),
            creds,
            &policy(&dir, addr, Some(&host_key)),
            HANDSHAKE_TIMEOUT,
        )
        .await
        .err()
        .expect("the session ended");
        assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
        assert!(
            !e.message.contains("too many authentication failures"),
            "{}",
            e.message
        );
    }

    /// An agent that never lists its keys, with the request bound longer than the
    /// handshake deadline: the deadline still names the agent, not the server (#549).
    #[tokio::test]
    async fn a_silent_identities_request_is_named_at_the_deadline() {
        let (res, _) = agent_login_with(
            raw_agent(None),
            &[],
            0,
            AGENT_REQUEST_TIMEOUT,
            Duration::from_millis(800),
        )
        .await;
        assert_eq!(auth_message(res), "ssh agent did not answer in time");
    }

    #[tokio::test]
    async fn the_agent_keys_offered_are_bounded() {
        let keys: Vec<_> = (0..MAX_AGENT_KEYS + 3)
            .map(|_| (ed25519(), Signs::Yes))
            .collect();
        let (res, server) = agent_login(&keys, &[], 0, HANDSHAKE_TIMEOUT).await;
        assert_eq!(
            auth_message(res),
            format!(
                "ssh authentication failed: the SSH server refused the first {MAX_AGENT_KEYS} \
                 of the agent's {} keys",
                MAX_AGENT_KEYS + 3
            )
        );
        assert_eq!(server.seen().offered, MAX_AGENT_KEYS);
    }

    #[tokio::test]
    async fn refused_agent_keys_keep_the_plain_message() {
        let (res, _) = agent_login(&[(ed25519(), Signs::Yes)], &[], 0, HANDSHAKE_TIMEOUT).await;
        assert_eq!(auth_message(res), "ssh authentication failed");
        let (res, _) = agent_login(&[], &[], 0, HANDSHAKE_TIMEOUT).await;
        assert_eq!(
            auth_message(res),
            "ssh authentication failed: the SSH agent has no key to offer"
        );
    }

    /// An agent that never answers the signature request: the deadline says it is the
    /// agent, not the server.
    #[tokio::test]
    async fn an_agent_that_never_signs_is_named_at_the_deadline() {
        let stuck = ed25519();
        let (res, _) = agent_login(
            &[(stuck.clone(), Signs::Never)],
            &[&stuck],
            0,
            Duration::from_millis(800),
        )
        .await;
        assert_eq!(auth_message(res), "ssh agent did not answer in time");
    }

    /// A signature that does not come is bounded on its own (#455), well before the
    /// handshake deadline, and no other key is offered on the agent's connection after it
    /// (a late answer would be read as the next request's).
    #[tokio::test]
    async fn a_stalled_signature_is_bounded_and_ends_the_offers() {
        let (stuck, next) = (ed25519(), ed25519());
        let agent = fake_agent(vec![(stuck.clone(), Signs::Never), (next.clone(), Signs::Yes)]).await;
        let started = std::time::Instant::now();
        let (res, server) = agent_login_with(
            agent,
            &[&stuck, &next],
            0,
            Duration::from_millis(500),
            HANDSHAKE_TIMEOUT,
        )
        .await;
        assert_eq!(auth_message(res), "ssh agent did not answer in time");
        assert!(started.elapsed() < Duration::from_secs(10), "bounded by the request, not the deadline");
        assert_eq!(server.seen().offered, 1, "nothing offered after a stalled signature");
    }

    /// An agent that never lists its keys: bounded on its own too.
    #[tokio::test]
    async fn a_silent_identities_request_is_bounded() {
        let started = std::time::Instant::now();
        let (res, _) =
            agent_login_with(raw_agent(None), &[], 0, Duration::from_millis(500), HANDSHAKE_TIMEOUT)
                .await;
        assert_eq!(auth_message(res), "ssh agent did not answer in time");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A reply announcing more than the agent client reads (russh's `MAX_AGENT_FRAME_LEN`,
    /// 256 KiB, as OpenSSH's client) is refused from its header, before anything of that
    /// size is allocated or read: pinned here so that a russh bump that drops it fails.
    #[tokio::test]
    async fn an_oversized_agent_reply_is_refused() {
        for announced in [256 * 1024 + 1_u32, u32::MAX] {
            let mut reply = announced.to_be_bytes().to_vec();
            reply.push(12); // IDENTITIES_ANSWER, then nothing more ever comes
            let started = std::time::Instant::now();
            let (res, _) = agent_login_with(
                raw_agent(Some(reply)),
                &[],
                0,
                AGENT_REQUEST_TIMEOUT,
                HANDSHAKE_TIMEOUT,
            )
            .await;
            assert_eq!(auth_message(res), "ssh agent not available", "{announced}");
            assert!(started.elapsed() < Duration::from_secs(5), "refused at once: {announced}");
        }
    }

    #[test]
    fn the_agent_request_bound_fits_in_the_handshake() {
        assert!(AGENT_REQUEST_TIMEOUT < HANDSHAKE_TIMEOUT);
    }

    /// A deadline error, and the server's end of the connection closed soon after (the
    /// abandoned opening left nothing behind).
    async fn assert_timed_out_and_hung_up(
        res: AppResult<Handle<TunnelHandler>>,
        closed: tokio::sync::oneshot::Receiver<()>,
    ) {
        let e = res.err().expect("a silent server must time out");
        assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
        assert!(
            e.message
                .ends_with(": the SSH server did not answer in time"),
            "{}",
            e.message
        );
        tokio::time::timeout(Duration::from_secs(5), closed)
            .await
            .expect("the connection must be closed after the deadline")
            .unwrap();
    }

    /// A TCP server that accepts one connection, sends `banner` (maybe nothing), reads what
    /// the client sends and says when the client closed the connection.
    async fn silent_server(
        banner: &'static [u8],
    ) -> (SocketAddr, tokio::sync::oneshot::Receiver<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (closed, on_close) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            sock.write_all(banner).await.unwrap();
            let mut buf = [0u8; 4096];
            while matches!(sock.read(&mut buf).await, Ok(n) if n > 0) {}
            let _ = closed.send(());
        });
        (addr, on_close)
    }

    async fn open_with_password(
        addr: SocketAddr,
        deadline: Duration,
    ) -> AppResult<Handle<TunnelHandler>> {
        let dir = tempfile::tempdir().unwrap();
        let auth = SshAuthMaterial::Password("s3cret-pw".into());
        let creds = credentials(&auth).await.unwrap();
        establish(
            &target_at(addr, auth),
            creds,
            &policy(&dir, addr, None),
            deadline,
        )
        .await
    }

    #[tokio::test]
    async fn a_server_that_never_speaks_times_out() {
        let (addr, closed) = silent_server(b"").await;
        let started = std::time::Instant::now();
        let res = open_with_password(addr, Duration::from_millis(500)).await;
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_timed_out_and_hung_up(res, closed).await;
    }

    /// Banner sent, then nothing: russh is in its key exchange, where its session task
    /// does not watch its handle; the connection is still closed at the deadline.
    #[tokio::test]
    async fn a_server_that_stalls_after_its_banner_times_out() {
        let (addr, closed) = silent_server(b"SSH-2.0-OpenSSH_9.6\r\n").await;
        let res = open_with_password(addr, Duration::from_millis(500)).await;
        assert_timed_out_and_hung_up(res, closed).await;
    }

    /// Key exchange done, then no answer to the password: a timeout (Connection), never a
    /// misleading "authentication failed".
    #[tokio::test]
    async fn a_server_that_stalls_in_authentication_times_out() {
        let server = TestServer {
            password: Some("s3cret-pw"),
            stall: true,
            ..Default::default()
        };
        let (addr, host_key) = ssh_server(server.clone(), 0).await;
        let dir = tempfile::tempdir().unwrap();
        let auth = SshAuthMaterial::Password("s3cret-pw".into());
        let creds = credentials(&auth).await.unwrap();
        let e = establish(
            &target_at(addr, auth),
            creds,
            &policy(&dir, addr, Some(&host_key)),
            Duration::from_millis(800),
        )
        .await
        .err()
        .expect("a stalled authentication must time out");
        assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
        assert!(
            e.message.ends_with("the SSH server did not answer in time"),
            "{}",
            e.message
        );
        assert!(!e.message.contains("s3cret-pw"));
        assert_eq!(server.seen().methods, ["password"]);
    }

    /// The host key is checked before anything is sent for authentication: an unknown key
    /// stops the opening with no password, key or agent signature sent.
    #[tokio::test]
    async fn an_unknown_host_key_stops_before_any_authentication() {
        let accepted = ed25519();
        let server = TestServer {
            keys: vec![accepted.public_key().clone()],
            password: Some("s3cret-pw"),
            ..Default::default()
        };
        let (addr, host_key) = ssh_server(server.clone(), 0).await;
        let dir = tempfile::tempdir().unwrap();
        for auth in [
            SshAuthMaterial::Password("s3cret-pw".into()),
            SshAuthMaterial::Agent,
        ] {
            let creds = match auth {
                SshAuthMaterial::Agent => {
                    Credentials::Agent {
                        agent: fake_agent(vec![(accepted.clone(), Signs::Yes)]).await,
                        bound: AGENT_REQUEST_TIMEOUT,
                    }
                }
                _ => credentials(&auth).await.unwrap(),
            };
            let e = establish(
                &target_at(addr, auth),
                creds,
                &policy(&dir, addr, None),
                HANDSHAKE_TIMEOUT,
            )
            .await
            .err()
            .expect("an unknown host key must stop the opening");
            assert_eq!(e.kind, ErrorKind::HostKeyUnknown);
            assert_eq!(e.message, crate::ssh::known_hosts::fingerprint(&host_key));
        }
        let seen = server.seen();
        assert!(seen.methods.is_empty() && !seen.password && seen.offered == 0);
    }

    /// Each method stays the configured one: a refused password is not followed by keys,
    /// refused agent keys are not followed by a password, and the secret is in no error.
    #[tokio::test]
    async fn authentication_never_moves_to_another_method() {
        let server = TestServer {
            password: Some("right-pw"),
            ..Default::default()
        };
        let (addr, host_key) = ssh_server(server.clone(), 0).await;
        let dir = tempfile::tempdir().unwrap();
        let auth = SshAuthMaterial::Password("s3cret-wrong-pw".into());
        let creds = credentials(&auth).await.unwrap();
        let e = establish(
            &target_at(addr, auth),
            creds,
            &policy(&dir, addr, Some(&host_key)),
            HANDSHAKE_TIMEOUT,
        )
        .await
        .err()
        .unwrap();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Auth, "ssh authentication failed")
        );
        assert_eq!(server.seen().methods, ["password"]);

        let (res, server) =
            agent_login(&[(ed25519(), Signs::Yes)], &[], 0, HANDSHAKE_TIMEOUT).await;
        assert!(res.is_err());
        let seen = server.seen();
        assert!(!seen.password && seen.methods.iter().all(|m| *m == "publickey"));
    }

    #[tokio::test]
    async fn a_password_login_succeeds() {
        let server = TestServer {
            password: Some("s3cret-pw"),
            ..Default::default()
        };
        let (addr, host_key) = ssh_server(server, 0).await;
        let dir = tempfile::tempdir().unwrap();
        let auth = SshAuthMaterial::Password("s3cret-pw".into());
        let creds = credentials(&auth).await.unwrap();
        let session = establish(
            &target_at(addr, auth),
            creds,
            &policy(&dir, addr, Some(&host_key)),
            HANDSHAKE_TIMEOUT,
        )
        .await
        .unwrap();
        assert!(!session.is_closed());
    }

    // ---- Key files ----

    fn key_error(path: &Path) -> AppError {
        load_key(path, None).expect_err("not a usable key")
    }

    /// #685: the key file's text is wiped on drop. Type-level: `read_text_file` answers a
    /// `Zeroizing<String>`, so a plain `String` copy cannot come out of it by accident.
    #[test]
    fn key_file_text_is_held_in_a_zeroizing_buffer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("id_text");
        std::fs::write(&path, "not-a-real-key\n").unwrap();
        let text: Zeroizing<String> = super::super::read_text_file(&path, KEY_FILE_MAX).unwrap();
        assert_eq!(text.as_str(), "not-a-real-key\n");
        // Not UTF-8: the same error as `read_to_string`, nothing returned.
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        let e = super::super::read_text_file(&path, KEY_FILE_MAX).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn key_files_are_read_bounded_and_regular_only() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent");
        let e = key_error(&missing);
        assert_eq!(e.kind, ErrorKind::Io);
        assert!(
            e.message.starts_with("cannot read SSH key "),
            "{}",
            e.message
        );
        // A directory.
        let e = key_error(dir.path());
        assert_eq!(e.kind, ErrorKind::Io, "{}", e.message);
        // Several hundred MiB (sparse): refused after reading 1 MiB + 1 byte.
        let huge = dir.path().join("huge");
        std::fs::File::create(&huge)
            .unwrap()
            .set_len(512 * 1024 * 1024)
            .unwrap();
        let e = key_error(&huge);
        assert_eq!(e.kind, ErrorKind::Io);
        assert!(e.message.ends_with("larger than 1 MiB"), "{}", e.message);
        // A real key still loads.
        let key = ed25519();
        let plain = dir.path().join("id_plain");
        std::fs::write(
            &plain,
            key.to_openssh(russh::keys::ssh_key::LineEnding::LF)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            load_key(&plain, None).unwrap().public_key(),
            key.public_key()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_fifo_in_place_of_the_key_does_not_hang() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fifo");
        let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path; mkfifo only creates the node.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let auth = SshAuthMaterial::Key {
            path,
            passphrase: Some("s3cret-pass".into()),
        };
        let res = tokio::time::timeout(Duration::from_secs(5), credentials(&auth))
            .await
            .expect("a FIFO must not block");
        let e = res.err().expect("a FIFO is not a key");
        assert_eq!(e.kind, ErrorKind::Io);
        assert!(e.message.ends_with("not a regular file"), "{}", e.message);
        assert!(!e.message.contains("s3cret-pass"));
    }

    /// Keys `ssh-keygen` writes: label, options, encrypted (passphrase `key-pass`), keys per
    /// 1000 rounds (RSA keys are slow to generate). `-a 1`: one KDF round, same key shape.
    const KEYGEN_SHAPES: &[(&str, &str, bool, usize)] = &[
        ("ecdsa-256 openssh", "-t ecdsa -b 256", false, 1000),
        ("ecdsa-256 openssh enc", "-t ecdsa -b 256 -a 1", true, 1000),
        ("ecdsa-256 pem", "-t ecdsa -b 256 -m PEM", false, 1000),
        ("ecdsa-256 pem enc", "-t ecdsa -b 256 -m PEM", true, 20),
        ("ecdsa-256 pkcs8", "-t ecdsa -b 256 -m PKCS8", false, 1000),
        ("ecdsa-384 openssh", "-t ecdsa -b 384", false, 1000),
        ("ecdsa-384 openssh enc", "-t ecdsa -b 384 -a 1", true, 1000),
        ("ecdsa-384 pem", "-t ecdsa -b 384 -m PEM", false, 1000),
        ("ecdsa-384 pem enc", "-t ecdsa -b 384 -m PEM", true, 20),
        ("ecdsa-521 openssh", "-t ecdsa -b 521", false, 1000),
        ("ecdsa-521 openssh enc", "-t ecdsa -b 521 -a 1", true, 1000),
        ("ecdsa-521 pem", "-t ecdsa -b 521 -m PEM", false, 1000),
        ("ecdsa-521 pem enc", "-t ecdsa -b 521 -m PEM", true, 20),
        ("ed25519 openssh", "-t ed25519", false, 1000),
        ("ed25519 openssh enc", "-t ed25519 -a 1", true, 1000),
        ("rsa-2048 openssh", "-t rsa -b 2048", false, 100),
        ("rsa-2048 openssh enc", "-t rsa -b 2048 -a 1", true, 50),
        ("rsa-2048 pem", "-t rsa -b 2048 -m PEM", false, 100),
        ("rsa-2048 pem enc", "-t rsa -b 2048 -m PEM", true, 50),
        ("rsa-3072 openssh", "-t rsa -b 3072", false, 30),
        ("rsa-3072 pem", "-t rsa -b 3072 -m PEM", false, 30),
        ("rsa-4096 openssh", "-t rsa -b 4096", false, 10),
        ("rsa-4096 pem", "-t rsa -b 4096 -m PEM", false, 10),
    ];

    /// Shapes that do not load yet, for another reason than #516: reported, not failed.
    fn keygen_known_gap(label: &str) -> Option<&'static str> {
        (label.starts_with("ecdsa") && label.ends_with("pem enc"))
            .then_some("russh decodes only RSA keys in an encrypted legacy PEM file: refused, #583")
    }

    /// Property test (#516): every private key `ssh-keygen` writes loads, per algorithm and
    /// size, in the OpenSSH, legacy PEM and PKCS#8 formats, with and without a passphrase.
    /// Needs `ssh-keygen` and takes minutes, so it is ignored; run it with
    /// `cargo test --manifest-path src-tauri/Cargo.toml --lib every_ssh_keygen_key_loads -- --ignored --nocapture`
    /// `TABLEMAX_KEYGEN_ROUNDS=<n>` (default 1000) scales the number of keys of each shape,
    /// `TABLEMAX_KEYGEN_ONLY=<text>` keeps the shapes whose label contains the text, and
    /// `TABLEMAX_KEYGEN_KEEP=<dir>` copies the keys that fail to load there. The keys are
    /// throwaway, generated in a temporary directory; errors are printed without their path.
    /// Before the fix: 11 of 5000 P-256 keys failed ("length invalid"), 6 of 5000 encrypted
    /// ones ("ssh passphrase required" with the right passphrase).
    #[test]
    #[ignore = "slow: generates thousands of keys with ssh-keygen"]
    fn every_ssh_keygen_key_loads() {
        use std::collections::BTreeMap;
        use std::process::Command;
        use std::sync::atomic::AtomicUsize;

        let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let rounds: usize = env("TABLEMAX_KEYGEN_ROUNDS").map_or(1000, |v| v.parse().unwrap());
        let only = env("TABLEMAX_KEYGEN_ONLY").unwrap_or_default();
        let keep = env("TABLEMAX_KEYGEN_KEEP").map(PathBuf::from);
        let dir = tempfile::tempdir().unwrap();
        let mut failed = Vec::new();
        for &(label, args, encrypted, per_1000) in
            KEYGEN_SHAPES.iter().filter(|s| s.0.contains(only.as_str()))
        {
            let passphrase = encrypted.then_some("key-pass");
            let n = (rounds * per_1000).div_ceil(1000);
            let errors = Mutex::new(BTreeMap::<String, usize>::new());
            let next = AtomicUsize::new(0);
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| {
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            if i >= n {
                                break;
                            }
                            let name = format!("{}-{i}", label.replace(' ', "_"));
                            let path = dir.path().join(&name);
                            let out = Command::new("ssh-keygen")
                                .args(["-q", "-C", "", "-N", passphrase.unwrap_or("")])
                                .args(args.split(' '))
                                .arg("-f")
                                .arg(&path)
                                .output()
                                .expect("ssh-keygen must be installed");
                            assert!(out.status.success(), "{label}: ssh-keygen failed");
                            if let Err(e) = load_key(&path, passphrase) {
                                let what = e.message.replace(&path.display().to_string(), "<key>");
                                *errors
                                    .lock()
                                    .unwrap()
                                    .entry(format!("{:?}: {what}", e.kind))
                                    .or_default() += 1;
                                if let Some(keep) = &keep {
                                    std::fs::copy(&path, keep.join(name)).unwrap();
                                }
                            }
                            let _ = std::fs::remove_file(&path);
                            let _ = std::fs::remove_file(path.with_extension("pub"));
                        }
                    });
                }
            });
            let errors = errors.into_inner().unwrap();
            let count: usize = errors.values().sum();
            let gap = keygen_known_gap(label);
            let note = gap.map_or(String::new(), |g| format!(" (known gap: {g})"));
            println!("{label:<22} {count:>5}/{n:<5} failed{note} {errors:?}");
            if count > 0 && gap.is_none() {
                failed.push((label, count, n));
            }
        }
        assert!(failed.is_empty(), "keys that did not load: {failed:?}");
    }
}
