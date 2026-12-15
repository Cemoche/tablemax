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

use russh::client::{self, AuthResult, Handle, Msg};
use russh::keys::agent::AgentIdentity;
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{ChannelStream, Disconnect};
use tokio::net::TcpStream;

use super::agent::{DynAgent, connect_agent};
use super::known_hosts::{HostKeyVerdict, KnownHosts, preferred_host_key_algorithms};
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
    /// Reads and writes the `known_hosts` files: off the async runtime.
    async fn decide(&self, server: &PublicKeyOrCertificate) -> Result<(), AppError> {
        // For a host certificate only the underlying key is pinned (no CA trust).
        let key = server.public_key();
        let (known_hosts, host, port) = (self.known_hosts.clone(), self.host.clone(), self.port);
        let accept = self.accept_fingerprint.clone();
        blocking(move || {
            let label = || host_label(&host, port);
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
                HostKeyVerdict::Changed { fingerprint } => {
                    Err(AppError::new(ErrorKind::HostKeyChanged, fingerprint).with_host(label()))
                }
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
}

/// Authentication material checked before any network traffic, so a missing secret is
/// reported without connecting.
enum Credentials {
    Password(String),
    Key(Box<PrivateKey>),
    Agent(DynAgent),
}

/// Reads and decodes the key at `path` (blocking: see [`credentials`]), the file read
/// once, at most [`KEY_FILE_MAX`] bytes, never from a FIFO or a directory.
fn load_key(path: &Path, passphrase: Option<&str>) -> AppResult<PrivateKey> {
    let passphrase = passphrase.filter(|p| !p.is_empty());
    let cannot_read = |e: &dyn std::fmt::Display| {
        AppError::new(
            ErrorKind::Io,
            format!("cannot read SSH key {}: {e}", path.display()),
        )
    };
    let text = super::read_text_file(path, KEY_FILE_MAX).map_err(|e| cannot_read(&e))?;
    // Told before any passphrase is asked for: no passphrase can make such a key load.
    if let Some(refusal) = unsupported_key(&text) {
        let what = match refusal {
            Unsupported::Convert(what) => format!(
                "{what}; convert it to the OpenSSH format with ssh-keygen -p -f \"{}\"",
                path.display()
            ),
            Unsupported::Type(what) => what.to_owned(),
        };
        return Err(AppError::new(
            ErrorKind::Invalid,
            format!("unsupported SSH key {}: {what}", path.display()),
        ));
    }
    let unusable = |e: &russh::keys::Error| {
        AppError::new(
            ErrorKind::Invalid,
            format!("unusable SSH key {}: {e}", path.display()),
        )
    };
    let required = || auth_err("ssh passphrase required");
    let pkcs8_encrypted = pem_label(&text) == Some("ENCRYPTED PRIVATE KEY");
    match russh::keys::decode_secret_key(&text, passphrase) {
        Ok(key) => Ok(key),
        Err(russh::keys::Error::KeyIsEncrypted) => Err(required()),
        Err(russh::keys::Error::IO(e)) => Err(cannot_read(&e)),
        // Decrypted, and then a key type russh does not use (a DSA key in PKCS#8).
        Err(e @ russh::keys::Error::UnknownAlgorithm(_)) => Err(unusable(&e)),
        // russh reads an encrypted PKCS#8 key without a passphrase as a plain one.
        Err(_) if pkcs8_encrypted && passphrase.is_none() => Err(required()),
        // A wrong passphrase surfaces as a decryption or format error (the formats with
        // a cipher russh cannot use, or a key type it cannot read once decrypted, are
        // refused above): if the key is encrypted, ask for the passphrase again. A
        // passphrase given for a key that is not encrypted is not needed.
        Err(e) => match russh::keys::decode_secret_key(&text, None) {
            Ok(key) if passphrase.is_some() => Ok(key),
            Err(russh::keys::Error::KeyIsEncrypted) => Err(required()),
            _ if pkcs8_encrypted => Err(required()),
            _ => Err(unusable(&e)),
        },
    }
}

/// The label of the key file's first PEM boundary (`-----BEGIN <label>-----`), or None
/// (a PuTTY file, not a key).
fn pem_label(text: &str) -> Option<&str> {
    text.lines().find_map(|l| {
        l.trim_end()
            .strip_prefix("-----BEGIN ")?
            .strip_suffix("-----")
    })
}

/// Why a key file can never load, whatever the passphrase (#583).
#[derive(Debug, PartialEq)]
enum Unsupported {
    /// A format russh cannot read but `ssh-keygen -p` rewrites in the OpenSSH format.
    Convert(String),
    /// A key type russh does not use at all.
    Type(&'static str),
}

/// The formats russh 0.66 cannot read, recognised from the file's PEM boundary and
/// headers before any decryption, so that the user is told so instead of being asked for
/// a passphrase that cannot work (#583):
/// - an encrypted legacy PEM key (`Proc-Type: 4,ENCRYPTED`) other than RSA with
///   `DEK-Info: AES-128-CBC`: russh decrypts only AES-128-CBC, and then reads the result
///   only as an RSA (PKCS#1) key; an ECDSA key (`EC PRIVATE KEY`, what
///   `ssh-keygen -m PEM -t ecdsa -N …` writes) decrypts and then fails as PKCS#1;
/// - an OpenSSH key encrypted with `3des-cbc` (`ssh-keygen -Z 3des-cbc`), the one cipher of
///   OpenSSH's list russh is built without (its decryption failure looks like a wrong
///   passphrase);
/// - a DSA key in any of those forms (russh is built without DSA, OpenSSH 10 dropped it).
fn unsupported_key(text: &str) -> Option<Unsupported> {
    let label = pem_label(text)?;
    if label == "DSA PRIVATE KEY" {
        return Some(Unsupported::Type("DSA keys are not supported"));
    }
    if label == "OPENSSH PRIVATE KEY" {
        let key = russh::keys::ssh_key::PrivateKey::from_openssh(text).ok()?;
        return match key.algorithm() {
            russh::keys::Algorithm::Dsa => Some(Unsupported::Type("DSA keys are not supported")),
            _ if key.cipher().as_str() == "3des-cbc" => Some(Unsupported::Convert(
                "an OpenSSH key encrypted with 3des-cbc".to_owned(),
            )),
            _ => None,
        };
    }
    let headers = text
        .lines()
        .skip_while(|l| !l.starts_with("-----BEGIN "))
        .skip(1)
        .take_while(|l| l.contains(':'));
    let mut encrypted = false;
    let mut cipher = None;
    for line in headers {
        if let Some(v) = line.strip_prefix("Proc-Type:") {
            encrypted |= v.trim().ends_with(",ENCRYPTED");
        } else if let Some(v) = line.strip_prefix("DEK-Info:") {
            cipher = v.trim().split(',').next().map(str::to_owned);
        }
    }
    if !encrypted {
        return None;
    }
    let what = match label {
        "RSA PRIVATE KEY" if cipher.as_deref() == Some("AES-128-CBC") => return None,
        "RSA PRIVATE KEY" => {
            // A header of the file, said back: only a cipher name's characters.
            let cipher = cipher
                .filter(|c| {
                    c.len() <= 32 && c.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                })
                .unwrap_or_else(|| "an unknown cipher".to_owned());
            format!("a legacy PEM RSA key encrypted with {cipher}")
        }
        "EC PRIVATE KEY" => "an encrypted legacy PEM ECDSA key".to_owned(),
        _ => "an encrypted legacy PEM key".to_owned(),
    };
    Some(Unsupported::Convert(what))
}

async fn credentials(auth: &SshAuthMaterial) -> AppResult<Credentials> {
    match auth {
        SshAuthMaterial::Password(p) if p.is_empty() => Err(auth_err("ssh password required")),
        SshAuthMaterial::Password(p) => Ok(Credentials::Password(p.clone())),
        SshAuthMaterial::Key { path, passphrase } => {
            let (path, passphrase) = (path.clone(), passphrase.clone());
            let key = blocking(move || load_key(&path, passphrase.as_deref())).await?;
            Ok(Credentials::Key(Box::new(key)))
        }
        SshAuthMaterial::Agent => Ok(Credentials::Agent(connect_agent().await?)),
    }
}

async fn authenticate(
    h: &mut Handle<TunnelHandler>,
    target: &SshTarget,
    creds: Credentials,
    agent_signing: &AtomicBool,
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
        Credentials::Agent(agent) => return agent_auth(h, target, agent, agent_signing).await,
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
/// next one. Stops when the server closes the connection (too many failures). The error
/// never names a key: neither its comment nor its fingerprint.
async fn agent_auth(
    h: &mut Handle<TunnelHandler>,
    target: &SshTarget,
    mut agent: DynAgent,
    agent_signing: &AtomicBool,
) -> AppResult<()> {
    let identities = agent
        .request_identities()
        .await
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
        match offer_agent_key(h, target, key, hash, &mut agent, agent_signing).await {
            AgentAttempt::Accepted => return Ok(()),
            AgentAttempt::Refused => {}
            AgentAttempt::NotSigned => unsigned = true,
        }
        if h.is_closed() {
            // OpenSSH closes after `MaxAuthTries` failures, russh after
            // `max_auth_attempts`: any more keys would not be looked at.
            return Err(auth_err(&format!(
                "ssh authentication failed: too many authentication failures (the SSH server \
                 closed the connection after {offered} of the agent's keys)"
            )));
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

/// How the server and the agent took one key.
enum AgentAttempt {
    Accepted,
    /// The server refused it, or the session ended (the caller checks).
    Refused,
    /// The server would take it but the agent did not sign: nothing was sent.
    NotSigned,
}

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
    agent_signing: &AtomicBool,
) -> AgentAttempt {
    let (not_signed, mut gave_up) = tokio::sync::oneshot::channel();
    let mut signer = Unsigned {
        agent,
        not_signed: Some(not_signed),
        signing: agent_signing,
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
        Ok(()) = &mut gave_up => AgentAttempt::NotSigned,
    }
}

/// The agent as russh's signer, a signature that fails turned into "nothing to send"
/// (see [`offer_agent_key`]); `signing` says whether the agent is being waited for.
struct Unsigned<'a> {
    agent: &'a mut DynAgent,
    not_signed: Option<tokio::sync::oneshot::Sender<()>>,
    signing: &'a AtomicBool,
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
        let signed =
            russh::Signer::auth_sign(&mut *self.agent, key, hash_alg, to_sign.clone()).await;
        self.signing.store(false, Ordering::SeqCst);
        match signed {
            Ok(signed) => Ok(signed),
            // The agent's reason is not kept: it could name the key.
            Err(_) => {
                if let Some(not_signed) = self.not_signed.take() {
                    let _ = not_signed.send(());
                }
                Ok(to_sign)
            }
        }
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
    // Ask for the key type known_hosts records for this server, as OpenSSH does.
    let recorded = {
        let (known_hosts, host, port) =
            (policy.known_hosts.clone(), target.host.clone(), target.port);
        blocking(move || Ok(known_hosts.host_key_algorithms(&host, port))).await?
    };
    let refusal = Arc::new(Mutex::new(None));
    let handler = TunnelHandler {
        host: target.host.clone(),
        port: target.port,
        known_hosts: policy.known_hosts.clone(),
        accept_fingerprint: policy.accept_fingerprint.clone(),
        refusal: refusal.clone(),
    };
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
    let agent_signing = AtomicBool::new(false);
    let opening = handshake(target, creds, config, handler, &refusal, &agent_signing);
    match tokio::time::timeout(deadline, opening).await {
        Ok(opened) => opened,
        Err(_) if agent_signing.load(Ordering::SeqCst) => {
            Err(auth_err("ssh agent did not answer in time"))
        }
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
    if let Err(e) = authenticate(&mut session, target, creds, agent_signing).await {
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

    /// A throwaway key `ssh-keygen` writes in `dir` with `args` and `passphrase` (empty:
    /// not encrypted), or None when this `ssh-keygen` cannot write that kind (DSA is gone
    /// from OpenSSH 10). Panics when `ssh-keygen` is missing.
    fn keygen(dir: &Path, name: &str, args: &str, passphrase: &str) -> Option<PathBuf> {
        let path = dir.join(name);
        let out = std::process::Command::new("ssh-keygen")
            .args(["-q", "-C", "", "-N", passphrase])
            .args(args.split(' '))
            .arg("-f")
            .arg(&path)
            .output()
            .expect("ssh-keygen must be installed (package openssh-client)");
        out.status.success().then_some(path)
    }

    /// How `load_key` must answer a key file.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Expect {
        /// The right passphrase loads it; none, an empty one or a wrong one ask again.
        Loads,
        /// Refused at once as a format TableMax cannot read, whatever the passphrase:
        /// never asks for one.
        Unsupported,
        /// Read (decrypted first when encrypted: the passphrase is asked for, as PKCS#8
        /// says what it holds only once decrypted), then refused for its key type (DSA).
        UnusableType,
    }

    /// The keys of [`ssh_keygen_formats_load_or_are_refused_clearly`]: label, `ssh-keygen`
    /// options, then how the key loads without a passphrase and encrypted (`fixture-pass`).
    /// Ed25519 has only the OpenSSH format (`-m PEM` / `-m PKCS8` write that one too).
    const FORMAT_TABLE: &[(&str, &str, Expect, Expect)] = &[
        (
            "openssh rsa-2048",
            "-t rsa -b 2048 -a 1",
            Expect::Loads,
            Expect::Loads,
        ),
        (
            "openssh ecdsa-256",
            "-t ecdsa -b 256 -a 1",
            Expect::Loads,
            Expect::Loads,
        ),
        (
            "openssh ecdsa-384",
            "-t ecdsa -b 384 -a 1",
            Expect::Loads,
            Expect::Loads,
        ),
        (
            "openssh ecdsa-521",
            "-t ecdsa -b 521 -a 1",
            Expect::Loads,
            Expect::Loads,
        ),
        (
            "openssh ed25519",
            "-t ed25519 -a 1",
            Expect::Loads,
            Expect::Loads,
        ),
        (
            "openssh dsa",
            "-t dsa -a 1",
            Expect::Unsupported,
            Expect::Unsupported,
        ),
        (
            "openssh ed25519 3des-cbc",
            "-t ed25519 -a 1 -Z 3des-cbc",
            Expect::Loads,
            Expect::Unsupported,
        ),
        (
            "pem rsa-2048",
            "-t rsa -b 2048 -m PEM",
            Expect::Loads,
            Expect::Loads,
        ),
        (
            "pem ecdsa-256",
            "-t ecdsa -b 256 -m PEM",
            Expect::Loads,
            Expect::Unsupported,
        ),
        (
            "pem ecdsa-384",
            "-t ecdsa -b 384 -m PEM",
            Expect::Loads,
            Expect::Unsupported,
        ),
        (
            "pem ecdsa-521",
            "-t ecdsa -b 521 -m PEM",
            Expect::Loads,
            Expect::Unsupported,
        ),
        (
            "pem dsa",
            "-t dsa -m PEM",
            Expect::Unsupported,
            Expect::Unsupported,
        ),
        (
            "pkcs8 rsa-2048",
            "-t rsa -b 2048 -m PKCS8",
            Expect::Loads,
            Expect::Loads,
        ),
        (
            "pkcs8 ecdsa-256",
            "-t ecdsa -b 256 -m PKCS8",
            Expect::Loads,
            Expect::Loads,
        ),
        (
            "pkcs8 ecdsa-384",
            "-t ecdsa -b 384 -m PKCS8",
            Expect::Loads,
            Expect::Loads,
        ),
        (
            "pkcs8 ecdsa-521",
            "-t ecdsa -b 521 -m PKCS8",
            Expect::Loads,
            Expect::Loads,
        ),
        (
            "pkcs8 dsa",
            "-t dsa -m PKCS8",
            Expect::UnusableType,
            Expect::UnusableType,
        ),
    ];

    /// #583: every format `ssh-keygen` writes, per algorithm, without a passphrase and
    /// encrypted, with no passphrase, an empty one, a wrong one and the right one: the key
    /// loads (and is the one of its `.pub` file), the passphrase is asked for again, or the
    /// key is refused with a fixed, actionable message, never by asking for a passphrase
    /// that cannot work. Keys made at test time, in a temporary directory.
    #[test]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "needs OpenSSH's ssh-keygen built with OpenSSL (-m PEM / -m PKCS8)"
    )]
    fn ssh_keygen_formats_load_or_are_refused_clearly() {
        const RIGHT: &str = "fixture-pass";
        const WRONG: &str = "wrong-pass";
        let dir = tempfile::tempdir().unwrap();
        let mut report = Vec::new();
        for &(label, args, plain, encrypted) in FORMAT_TABLE {
            for (passphrase, expect) in [("", plain), (RIGHT, encrypted)] {
                let enc = if passphrase.is_empty() {
                    "plain"
                } else {
                    "encrypted"
                };
                let name = format!("{}-{enc}", label.replace(' ', "_"));
                let Some(path) = keygen(dir.path(), &name, args, passphrase) else {
                    report.push(format!(
                        "{label} {enc}: skipped, this ssh-keygen cannot write it"
                    ));
                    continue;
                };
                let public = std::fs::read_to_string(path.with_extension("pub")).unwrap();
                let public = PublicKey::from_openssh(&public).unwrap();
                for given in [None, Some(""), Some(WRONG), Some(RIGHT)] {
                    let case = format!("{label} {enc}, passphrase {given:?}");
                    let res = load_key(&path, given);
                    if let Err(e) = &res {
                        for secret in [RIGHT, WRONG] {
                            assert!(
                                !e.message.contains(secret),
                                "{case}: passphrase in the error"
                            );
                        }
                    }
                    let needs = passphrase == RIGHT && given != Some(RIGHT);
                    match (expect, needs) {
                        (Expect::Loads, false) => {
                            let key = res.unwrap_or_else(|e| panic!("{case}: {e:?}"));
                            assert_eq!(key.public_key().key_data(), public.key_data(), "{case}");
                        }
                        (Expect::Loads | Expect::UnusableType, true) => {
                            let e = res.expect_err(&case);
                            assert_eq!(e.kind, ErrorKind::Auth, "{case}: {}", e.message);
                            assert_eq!(e.message, "ssh passphrase required", "{case}");
                        }
                        (Expect::UnusableType, false) => {
                            let e = res.expect_err(&case);
                            assert_eq!(e.kind, ErrorKind::Invalid, "{case}: {}", e.message);
                            assert!(
                                e.message.starts_with("unusable SSH key "),
                                "{case}: {}",
                                e.message
                            );
                        }
                        (Expect::Unsupported, _) => {
                            let e = res.expect_err(&case);
                            assert_eq!(e.kind, ErrorKind::Invalid, "{case}: {}", e.message);
                            assert!(
                                e.message.starts_with(&format!(
                                    "unsupported SSH key {}: ",
                                    path.display()
                                )),
                                "{case}: {}",
                                e.message
                            );
                        }
                    }
                }
                report.push(format!("{label} {enc}: {expect:?}"));
            }
        }
        println!("{}", report.join("\n"));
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
        let path = keygen(dir.path(), "ec", "-t ecdsa -b 256 -m PEM", "fixture-pass").unwrap();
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

    /// Opens a session to the test server with the fake agent's `keys`, the server taking
    /// `accepted` ones.
    async fn agent_login(
        keys: &[(PrivateKey, Signs)],
        accepted: &[&PrivateKey],
        max_auth_attempts: usize,
        deadline: Duration,
    ) -> (AppResult<Handle<TunnelHandler>>, TestServer) {
        let server = TestServer {
            keys: accepted.iter().map(|k| k.public_key().clone()).collect(),
            ..Default::default()
        };
        let (addr, host_key) = ssh_server(server.clone(), max_auth_attempts).await;
        let dir = tempfile::tempdir().unwrap();
        let creds = Credentials::Agent(fake_agent(keys.to_vec()).await);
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
             closed the connection after 4 of the agent's keys)"
        );
        assert!(started.elapsed() < Duration::from_secs(5), "no hang");
        assert_eq!(server.seen().offered, 3, "nothing offered after the limit");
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
                    Credentials::Agent(fake_agent(vec![(accepted.clone(), Signs::Yes)]).await)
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
