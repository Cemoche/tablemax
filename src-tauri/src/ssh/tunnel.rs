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
//! fingerprint; a changed or unverifiable key always blocks the connection.
//!
//! The bytes of every channel are counted, in each direction, into the tunnel's
//! [`Traffic`] (the workspace's, #112): the database protocol's bytes, not the SSH overhead.
//!
//! Secrets (password, passphrase) never appear in `Debug` output or error messages.
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, AuthResult, Handle, Msg};
use russh::keys::agent::AgentIdentity;
use russh::keys::{PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{ChannelStream, Disconnect};

use super::agent::{DynAgent, connect_agent};
use super::known_hosts::{HostKeyVerdict, KnownHosts, preferred_host_key_algorithms};
use super::socks::{SocksHop, SocksServer};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::traffic::{Counted, Traffic};

/// TCP connect + SSH key exchange must finish within this delay; so must each channel
/// (the SSH server reaching the database host).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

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
    /// OpenSSH agent's pipe and Pageant).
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
}

pub struct HostKeyPolicy {
    pub known_hosts: KnownHosts,
    /// Fingerprint the user confirmed after a `HostKeyUnknown` error. Only trusts an
    /// unknown key with exactly this fingerprint; never overrides a changed key.
    pub accept_fingerprint: Option<String>,
}

fn auth_err(message: &str) -> AppError {
    AppError::new(ErrorKind::Auth, message)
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
    known_hosts: KnownHosts,
    accept_fingerprint: Option<String>,
    refusal: Arc<Mutex<Option<AppError>>>,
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
    fn decide(&self, server: &PublicKeyOrCertificate) -> Result<(), AppError> {
        let label = || host_label(&self.host, self.port);
        // For a host certificate only the underlying key is pinned (no CA trust).
        let key = server.public_key();
        match self.known_hosts.verify(&self.host, self.port, &key) {
            HostKeyVerdict::Known => Ok(()),
            HostKeyVerdict::Unknown { fingerprint }
                if self.accept_fingerprint.as_deref() == Some(fingerprint.as_str()) =>
            {
                self.known_hosts.trust(&self.host, self.port, &key)
            }
            HostKeyVerdict::Unknown { fingerprint } => {
                Err(AppError::new(ErrorKind::HostKeyUnknown, fingerprint).with_host(label()))
            }
            HostKeyVerdict::Changed { fingerprint } => {
                Err(AppError::new(ErrorKind::HostKeyChanged, fingerprint).with_host(label()))
            }
            HostKeyVerdict::Unverifiable { reason } => Err(AppError::new(
                ErrorKind::Connection,
                format!("cannot verify the SSH host key: {reason}"),
            )),
        }
    }
}

impl client::Handler for TunnelHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        match self.decide(server) {
            Ok(()) => Ok(true),
            Err(e) => {
                *self.refusal.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
                Ok(false)
            }
        }
    }
}

/// Authentication material checked before any network traffic, so a missing secret is
/// reported without connecting.
enum Credentials {
    Password(String),
    Key(Box<PrivateKey>),
    Agent(DynAgent),
}

fn load_key(path: &Path, passphrase: Option<&str>) -> AppResult<PrivateKey> {
    let passphrase = passphrase.filter(|p| !p.is_empty());
    match russh::keys::load_secret_key(path, passphrase) {
        Ok(key) => Ok(key),
        Err(russh::keys::Error::KeyIsEncrypted) => Err(auth_err("ssh passphrase required")),
        Err(russh::keys::Error::IO(e)) => Err(AppError::new(
            ErrorKind::Io,
            format!("cannot read SSH key {}: {e}", path.display()),
        )),
        // A wrong passphrase surfaces as a decryption/format error: if the key is
        // encrypted, ask for the passphrase again.
        Err(e) => match russh::keys::load_secret_key(path, None) {
            Err(russh::keys::Error::KeyIsEncrypted) => Err(auth_err("ssh passphrase required")),
            _ => Err(AppError::new(
                ErrorKind::Invalid,
                format!("unusable SSH key {}: {e}", path.display()),
            )),
        },
    }
}

async fn credentials(auth: &SshAuthMaterial) -> AppResult<Credentials> {
    match auth {
        SshAuthMaterial::Password(p) if p.is_empty() => Err(auth_err("ssh password required")),
        SshAuthMaterial::Password(p) => Ok(Credentials::Password(p.clone())),
        SshAuthMaterial::Key { path, passphrase } => Ok(Credentials::Key(Box::new(load_key(
            path,
            passphrase.as_deref(),
        )?))),
        SshAuthMaterial::Agent => Ok(Credentials::Agent(connect_agent().await?)),
    }
}

async fn authenticate(
    h: &mut Handle<TunnelHandler>,
    target: &SshTarget,
    creds: Credentials,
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
        Credentials::Agent(mut agent) => {
            let identities = agent
                .request_identities()
                .await
                .map_err(|_| auth_err("ssh agent not available"))?;
            let hash = h
                .best_supported_rsa_hash()
                .await
                .map_err(|e| ssh_err(target, e))?
                .flatten();
            let mut success = false;
            for id in identities {
                // Certificates held by the agent are not offered (plain keys only).
                let AgentIdentity::PublicKey { key, .. } = id else {
                    continue;
                };
                let res = h
                    .authenticate_publickey_with(user, key, hash, &mut agent)
                    .await
                    .map_err(|e| ssh_err(target, e))?;
                if let AuthResult::Success = res {
                    success = true;
                    break;
                }
            }
            success
        }
    };
    if success {
        Ok(())
    } else {
        Err(auth_err("ssh authentication failed"))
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
        if let Some(server) = slot.as_ref() {
            return Ok(server.hop());
        }
        let server = SocksServer::start(self.forward.clone()).await?;
        let hop = server.hop();
        *slot = Some(server);
        Ok(hop)
    }

    /// The bytes that went through the tunnel (read = from the database server).
    pub fn traffic(&self) -> &Arc<Traffic> {
        &self.forward.traffic
    }

    /// False once closed, or when the SSH session has ended.
    pub fn is_alive(&self) -> bool {
        !self.forward.is_closed() && !self.forward.session.is_closed()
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

    let refusal = Arc::new(Mutex::new(None));
    let handler = TunnelHandler {
        host: target.host.clone(),
        port: target.port,
        known_hosts: KnownHosts {
            system: policy.known_hosts.system.clone(),
            app: policy.known_hosts.app.clone(),
        },
        accept_fingerprint: policy.accept_fingerprint.clone(),
        refusal: refusal.clone(),
    };
    // Ask for the key type known_hosts records for this server, as OpenSSH does.
    let recorded = policy
        .known_hosts
        .host_key_algorithms(&target.host, target.port);
    let config = Arc::new(client::Config {
        preferred: russh::Preferred {
            key: Cow::Owned(preferred_host_key_algorithms(&recorded)),
            ..Default::default()
        },
        inactivity_timeout: None,
        keepalive_interval: Some(Duration::from_secs(30)),
        keepalive_max: 3,
        nodelay: true,
        ..Default::default()
    });
    let connected = tokio::time::timeout(
        CONNECT_TIMEOUT,
        client::connect(config, (target.host.as_str(), target.port), handler),
    )
    .await
    .map_err(|_| ssh_err(target, "connection timed out"))?;
    let mut session = match connected {
        Ok(h) => h,
        Err(e) => {
            let refused = refusal.lock().unwrap_or_else(|p| p.into_inner()).take();
            return Err(refused.unwrap_or_else(|| ssh_err(target, e)));
        }
    };

    if let Err(e) = authenticate(&mut session, target, creds).await {
        let _ = session
            .disconnect(Disconnect::ByApplication, "", "en")
            .await;
        return Err(e);
    }

    Ok(Arc::new(SshTunnel {
        forward: Forward {
            session: Arc::new(session),
            remote_host: remote_host.into(),
            remote_port,
            traffic,
            closed: Arc::default(),
        },
        socks: tokio::sync::Mutex::new(None),
    }))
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
            .then_some("russh decodes only RSA keys in an encrypted legacy PEM file")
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
                                    std::fs::copy(&path, keep.join(&name)).unwrap();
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
