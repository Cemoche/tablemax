//! The loopback SOCKS5 end of an SSH tunnel, for MongoDB only (#151).
//!
//! The MongoDB driver cannot be handed a stream and opens connections whenever it wants
//! (pool, monitors, reconnects), so its tunnel needs a local end that stays open. An open
//! port that forwards whatever connects would let any local process, or another local
//! user, reach the database host behind the SSH server. This end therefore speaks SOCKS5
//! (RFC 1928), which the driver supports, and:
//!
//! - only talks to this process: a connection whose other end is not a socket this
//!   process holds ([`crate::peer`]) is dropped unread, and so is one that cannot be
//!   checked;
//! - asks for a username and password (RFC 1929) that only this process knows: a random
//!   secret made for the tunnel, given to the driver in memory, never stored or logged.
//!   A connection that does not present it is closed before any SSH channel is opened;
//! - only does `CONNECT`, and only to the tunnel's own target: the address in the request
//!   is read and ignored, so even with the secret this is not a proxy to anywhere else;
//! - bounds the handshake in time and in number, so idle connections cannot pile up;
//! - retries a failing `accept` (out of file descriptors…) a few times, waiting longer each
//!   time (`relay::AcceptRetry`), then stops accepting and says why: the tunnel then
//!   reads as dead ([`super::tunnel::SshTunnel::is_alive`]), so the workspace opens a new
//!   one, and the reason is the error of whoever asks for the hop;
//! - keeps its port until the tunnel is dropped, which the driver's session waits for
//!   (it holds the tunnel): once the tunnel is closed everything that connects is
//!   dropped, but no other program can take the port and pose as the server to a driver
//!   that is still dialing it.
//!
//! What is left:
//!
//! - A port stays open on loopback for as long as the tunnel exists.
//! - The secret crosses loopback in clear text. A process allowed to capture loopback
//!   traffic can read it: `CAP_NET_RAW` on Linux (root, or for instance `dumpcap` for the
//!   members of the `wireshark` group), access to the BPF devices on macOS, a capture
//!   driver such as Npcap on Windows. That does not let it read this process's memory;
//!   but the secret alone opens nothing, since the connection must also come from a
//!   socket this process holds.
//! - The check of the connection's origin is the one of [`crate::peer`], with its limits
//!   (a socket shared with this process; with a real driver, only run on Linux).
//! - Another program can keep connecting: each connection costs one look at this
//!   process's sockets before it is dropped, which delays the driver's own connections.
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

use super::tunnel::Forward;
use crate::error::{AppError, AppResult, ErrorKind};
use crate::peer;
use crate::relay::{AcceptNext, AcceptRetry};
use crate::traffic::forward;

/// A client has this long to authenticate and send its request.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Handshakes in progress at once; connections beyond that are closed unread.
const MAX_HANDSHAKES: usize = 32;
/// The username the hop expects; the password is the secret.
const USER: &str = "tablemax";

const VERSION: u8 = 5;
const AUTH_VERSION: u8 = 1;
const METHOD_USER_PASS: u8 = 2;
const METHOD_NONE_ACCEPTABLE: u8 = 0xFF;
const CMD_CONNECT: u8 = 1;
const REPLY_OK: u8 = 0;
const REPLY_HOST_UNREACHABLE: u8 = 4;
const REPLY_COMMAND_NOT_SUPPORTED: u8 = 7;
const REPLY_ADDRESS_NOT_SUPPORTED: u8 = 8;

/// Where a driver finds a tunnel's SOCKS5 end, and what it must present there.
#[derive(Clone)]
pub struct SocksHop {
    pub addr: SocketAddr,
    pub user: String,
    pub password: String,
}

impl std::fmt::Debug for SocksHop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SocksHop")
            .field("addr", &self.addr)
            .field("user", &self.user)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// The running hop of one tunnel; dropping it stops the listener and every connection
/// that went through it. The tunnel keeps it for its whole life, closed or not: the port
/// stays this app's for as long as a driver may still dial it.
pub(super) struct SocksServer {
    hop: SocksHop,
    task: JoinHandle<()>,
}

impl Drop for SocksServer {
    fn drop(&mut self) {
        // The accept loop owns the connections' tasks: they end with it.
        self.task.abort();
    }
}

/// 244 random bits from the OS generator, as 64 hex digits.
fn new_secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

impl SocksServer {
    /// Serves `target`; `failure` is set if the hop stops accepting connections.
    pub(super) async fn start(
        target: Forward,
        failure: Arc<OnceLock<AppError>>,
    ) -> AppResult<SocksServer> {
        let io_err = |e: std::io::Error| {
            AppError::new(
                ErrorKind::Io,
                format!("cannot listen for the SSH tunnel: {e}"),
            )
        };
        // Not `TcpListener::bind`, which sets SO_REUSEADDR: the port is this hop's alone.
        let socket = TcpSocket::new_v4().map_err(io_err)?;
        socket
            .bind((Ipv4Addr::LOCALHOST, 0).into())
            .map_err(io_err)?;
        let listener = socket.listen(64).map_err(io_err)?;
        let hop = SocksHop {
            addr: listener.local_addr().map_err(io_err)?,
            user: USER.into(),
            password: new_secret(),
        };
        let task = tokio::spawn(serve(
            listener,
            target,
            hop.password.as_str().into(),
            failure,
        ));
        Ok(SocksServer { hop, task })
    }

    pub(super) fn hop(&self) -> SocksHop {
        self.hop.clone()
    }
}

async fn serve(
    listener: TcpListener,
    target: Forward,
    secret: Arc<str>,
    failure: Arc<OnceLock<AppError>>,
) {
    // Without its own address the hop can check no connection: it serves none.
    let Ok(local) = listener.local_addr() else {
        return std::future::pending().await;
    };
    let handshakes = Arc::new(Semaphore::new(MAX_HANDSHAKES));
    let mut clients = JoinSet::new();
    let mut retry = AcceptRetry::default();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((sock, from)) => {
                    retry.accepted();
                    // A closed tunnel leads nowhere; and too many clients that have not
                    // authenticated yet: closed unread.
                    if target.is_closed() {
                        continue;
                    }
                    // Another program, or nobody knows whose: closed unread.
                    if !matches!(peer::is_this_process(&sock, from, local).await, Ok(true)) {
                        continue;
                    }
                    if let Ok(permit) = handshakes.clone().try_acquire_owned() {
                        clients.spawn(client(sock, permit, target.clone(), secret.clone()));
                    }
                }
                Err(e) => match retry.failed(&e) {
                    AcceptNext::Now => {}
                    AcceptNext::After(wait) => tokio::time::sleep(wait).await,
                    AcceptNext::GiveUp => {
                        let _ = failure.set(AppError::new(
                            ErrorKind::Connection,
                            format!(
                                "the SSH tunnel's local end for MongoDB stopped accepting \
                                 connections: {e}"
                            ),
                        ));
                        break;
                    }
                },
            },
            Some(_) = clients.join_next(), if !clients.is_empty() => {}
        }
    }
    // The port stays this hop's until the tunnel is dropped (the task is aborted then);
    // the connections already through it go on.
    while clients.join_next().await.is_some() {}
    std::future::pending::<()>().await;
    drop(listener);
}

async fn client(
    mut sock: TcpStream,
    handshaking: OwnedSemaphorePermit,
    target: Forward,
    secret: Arc<str>,
) {
    let _ = sock.set_nodelay(true);
    let asked = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(&mut sock, &secret)).await;
    drop(handshaking);
    let Ok(Ok(())) = asked else {
        return;
    };
    // Only now, for a client that presented the secret, is a channel opened.
    match target.open_stream().await {
        Ok(mut server) => {
            if reply(&mut sock, REPLY_OK).await.is_ok() {
                let _ = forward(&mut sock, &mut server).await;
            }
        }
        Err(_) => {
            let _ = reply(&mut sock, REPLY_HOST_UNREACHABLE).await;
        }
    }
}

fn refused(why: &'static str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::PermissionDenied, why)
}

/// Compares without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

/// A SOCKS5 reply with an empty bound address (RFC 1928 §6).
async fn reply<S: AsyncWrite + Unpin>(s: &mut S, code: u8) -> std::io::Result<()> {
    s.write_all(&[VERSION, code, 0, 1, 0, 0, 0, 0, 0, 0]).await
}

async fn read_block<S: AsyncRead + Unpin>(s: &mut S, len: usize) -> std::io::Result<Vec<u8>> {
    let mut block = vec![0u8; len];
    s.read_exact(&mut block).await?;
    Ok(block)
}

/// The server side of the SOCKS5 exchange up to the request: `Ok` only for a client that
/// offered username/password, presented [`USER`] and `secret`, and asked to `CONNECT`.
/// The requested address is not used (see the module docs). The caller answers the
/// request once the target is reached.
async fn handshake<S>(s: &mut S, secret: &str) -> std::io::Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    // Method selection (RFC 1928 §3): username/password or nothing.
    let mut head = [0u8; 2];
    s.read_exact(&mut head).await?;
    if head[0] != VERSION {
        return Err(refused("not SOCKS5"));
    }
    let methods = read_block(s, usize::from(head[1])).await?;
    if !methods.contains(&METHOD_USER_PASS) {
        s.write_all(&[VERSION, METHOD_NONE_ACCEPTABLE]).await?;
        return Err(refused("no authentication offered"));
    }
    s.write_all(&[VERSION, METHOD_USER_PASS]).await?;

    // Username and password (RFC 1929).
    s.read_exact(&mut head).await?;
    if head[0] != AUTH_VERSION {
        return Err(refused("unknown authentication version"));
    }
    let user = read_block(s, usize::from(head[1])).await?;
    let len = s.read_u8().await?;
    let password = read_block(s, usize::from(len)).await?;
    // Both are compared whatever the first one gives.
    let known = same(&user, USER.as_bytes()) & same(&password, secret.as_bytes());
    if !known {
        s.write_all(&[AUTH_VERSION, 1]).await?;
        return Err(refused("wrong secret"));
    }
    s.write_all(&[AUTH_VERSION, 0]).await?;

    // The request (RFC 1928 §4): version, command, reserved, address type, address, port.
    let mut request = [0u8; 4];
    s.read_exact(&mut request).await?;
    if request[0] != VERSION {
        return Err(refused("not SOCKS5"));
    }
    let address_len = match request[3] {
        1 => 4,
        3 => usize::from(s.read_u8().await?),
        4 => 16,
        _ => {
            reply(s, REPLY_ADDRESS_NOT_SUPPORTED).await?;
            return Err(refused("unknown address type"));
        }
    };
    read_block(s, address_len + 2).await?;
    if request[1] != CMD_CONNECT {
        reply(s, REPLY_COMMAND_NOT_SUPPORTED).await?;
        return Err(refused("only CONNECT"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    /// The client's bytes up to and including its request: methods, credentials, a
    /// `CONNECT` to `db.example:27017`.
    fn client_bytes(methods: &[u8], user: &str, password: &str, command: u8) -> Vec<u8> {
        let mut b = vec![VERSION, methods.len() as u8];
        b.extend_from_slice(methods);
        b.extend_from_slice(&[AUTH_VERSION, user.len() as u8]);
        b.extend_from_slice(user.as_bytes());
        b.push(password.len() as u8);
        b.extend_from_slice(password.as_bytes());
        b.extend_from_slice(&[VERSION, command, 0, 3, 10]);
        b.extend_from_slice(b"db.example");
        b.extend_from_slice(&27017u16.to_be_bytes());
        b
    }

    /// Runs the handshake against a client that sends `sent` and nothing more; returns
    /// its outcome and everything the server answered.
    async fn run(sent: &[u8]) -> (std::io::Result<()>, Vec<u8>) {
        let (mut client, mut server) = tokio::io::duplex(4096);
        client.write_all(sent).await.unwrap();
        client.shutdown().await.unwrap();
        let outcome = handshake(&mut server, SECRET).await;
        drop(server);
        let mut answered = Vec::new();
        client.read_to_end(&mut answered).await.unwrap();
        (outcome, answered)
    }

    #[tokio::test]
    async fn the_secret_opens_a_connect() {
        let (outcome, answered) = run(&client_bytes(&[0, 2], USER, SECRET, CMD_CONNECT)).await;
        outcome.unwrap();
        // Method chosen, authentication accepted; the request's reply is the caller's.
        assert_eq!(answered, [VERSION, METHOD_USER_PASS, AUTH_VERSION, 0]);
        // IPv4 and IPv6 addresses are read the same way.
        for (kind, address) in [(1u8, vec![10u8, 0, 0, 5]), (4u8, vec![0u8; 16])] {
            let mut sent = client_bytes(&[2], USER, SECRET, CMD_CONNECT);
            sent.truncate(sent.len() - (2 + 11 + 2));
            sent.extend_from_slice(&[0, kind]);
            sent.extend_from_slice(&address);
            sent.extend_from_slice(&27017u16.to_be_bytes());
            let (outcome, _) = run(&sent).await;
            outcome.unwrap_or_else(|e| panic!("address type {kind}: {e}"));
        }
    }

    #[tokio::test]
    async fn a_client_without_the_secret_is_refused() {
        for (user, password) in [
            (USER, "0123456789abcdef0123456789abcdeX"),
            (USER, ""),
            (USER, "0123456789abcdef"),
            ("someone", SECRET),
            ("", SECRET),
        ] {
            let (outcome, answered) = run(&client_bytes(&[2], user, password, CMD_CONNECT)).await;
            assert!(outcome.is_err(), "{user:?} / {password:?}");
            assert_eq!(
                answered,
                [VERSION, METHOD_USER_PASS, AUTH_VERSION, 1],
                "{user:?} / {password:?}: authentication failure, then nothing"
            );
        }
    }

    #[tokio::test]
    async fn a_client_that_offers_no_authentication_is_refused() {
        // "No authentication" only (what an open SOCKS proxy would accept), GSSAPI, none.
        for methods in [&[0u8][..], &[1], &[]] {
            let (outcome, answered) = run(&client_bytes(methods, USER, SECRET, CMD_CONNECT)).await;
            assert!(outcome.is_err(), "{methods:?}");
            assert_eq!(answered, [VERSION, METHOD_NONE_ACCEPTABLE], "{methods:?}");
        }
    }

    #[tokio::test]
    async fn anything_but_socks5_is_closed_without_an_answer() {
        // A database client that dials the port directly, SOCKS4, HTTP.
        for sent in [
            &b"\x4a\x00\x00\x00\x0a8.0.36\x00"[..],
            b"\x04\x01\x69\x89\x0a\x00\x00\x05\x00",
            b"GET / HTTP/1.1\r\n\r\n",
        ] {
            let (outcome, answered) = run(sent).await;
            assert!(outcome.is_err());
            assert_eq!(answered, b"");
        }
    }

    #[tokio::test]
    async fn only_connect_is_served() {
        // BIND (2) and UDP ASSOCIATE (3), with the right secret.
        for command in [2u8, 3] {
            let (outcome, answered) = run(&client_bytes(&[2], USER, SECRET, command)).await;
            assert!(outcome.is_err(), "command {command}");
            assert_eq!(
                answered[4..],
                [VERSION, REPLY_COMMAND_NOT_SUPPORTED, 0, 1, 0, 0, 0, 0, 0, 0],
                "command {command}"
            );
        }
    }

    #[tokio::test]
    async fn a_client_that_stops_midway_gets_nothing_more() {
        let mut sent = client_bytes(&[2], USER, SECRET, CMD_CONNECT);
        sent.truncate(8);
        let (outcome, answered) = run(&sent).await;
        assert!(outcome.is_err());
        assert_eq!(answered, [VERSION, METHOD_USER_PASS]);
    }

    #[test]
    fn secrets_are_long_random_and_never_printed() {
        let (a, b) = (new_secret(), new_secret());
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()), "{a}");
        assert_ne!(a, b);
        let hop = SocksHop {
            addr: "127.0.0.1:1080".parse().unwrap(),
            user: USER.into(),
            password: a.clone(),
        };
        let shown = format!("{hop:?}");
        assert!(
            !shown.contains(&a) && shown.contains("<redacted>"),
            "{shown}"
        );
    }

    #[test]
    fn same_compares_whole_values() {
        assert!(same(b"abc", b"abc"));
        assert!(!same(b"abc", b"abd"));
        assert!(!same(b"abc", b"ab"));
        assert!(same(b"", b""));
    }
}
