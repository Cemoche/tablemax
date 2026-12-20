//! The connections to a database server that the app opens itself, instead of letting a
//! driver dial: a [`Route`] says where the server is (straight over TCP, or through the
//! workspace's SSH tunnel) and counts the connection's bytes into the workspace's
//! [`Traffic`] (#112).
//!
//! - PostgreSQL takes the stream as its connection ([`Route::connect`], then
//!   tokio-postgres' `connect_raw` / `cancel_query_raw`): no listener at all.
//! - mysql_async cannot be given a stream (it dials TCP or a Unix socket itself, and over
//!   a Unix socket it skips TLS and sends the password in clear text). Each MySQL / MariaDB
//!   connection (session, cancel, `Prefer` retry) therefore dials a [`OneShot`] relay
//!   opened just for it, which forwards that connection byte for byte (TLS stays end to
//!   end).
//!
//! # What a `OneShot` guarantees (#151)
//!
//! A port on loopback can be dialed by any local process, and by other local users. A
//! relay that forwarded whoever dials it would hand them a connection to the database
//! server from this machine or, through SSH, from the SSH server's network. So:
//!
//! - **Only a connection from this process is forwarded.** Before anything else is done
//!   with an accepted connection, the operating system is asked whether its other end is
//!   a socket this process holds ([`crate::peer`]). A connection from anywhere else is
//!   dropped unread: the server is not reached for it, and the relay keeps listening, so
//!   another program cannot take the driver's place nor keep it from connecting by
//!   getting there first.
//! - **A connection that is already gone is dropped like a foreign one.** One that was
//!   reset before the relay looked at it can no longer tell its own addresses: that is
//!   its end, not the driver's, and the relay keeps listening.
//! - **When this process's sockets cannot be listed, nothing is forwarded.** Then no
//!   connection can be told apart: the relay records why, drops the connection and
//!   forwards nothing more; the driver's attempt fails with that reason.
//! - **Exactly one.** The listener closes as soon as the driver's connection is in: the
//!   next connection of the same driver gets a relay and a port of its own.
//! - **The port is this relay's until then.** The listener is bound without
//!   `SO_REUSEADDR` and kept until the driver's connection is in, or until the
//!   `OneShot` is dropped (the driver failed or gave up): no other program can listen
//!   there while the driver may still dial it.
//!
//! What is left:
//!
//! - The check says which process holds the socket, not which code in it, and it holds
//!   for a socket another process shares with this one. On Linux the app is on the
//!   session bus, and D-Bus messages can carry descriptors: a process of the SAME user
//!   could keep its socket in this process's descriptor table and pass the check, if it
//!   also gets to the port before the driver. Not demonstrated; not possible from
//!   another user. A MySQL driver that accepts a stream would end it.
//! - Another program can still slow the driver down: every connection costs one look at
//!   this process's sockets before it is dropped, and the accept queue can be kept full.
//! - The operating systems the check exists for are listed in [`crate::peer`], with what
//!   was run on each.
//!
//! When the relay cannot reach the server, the driver only sees its local connection
//! close, so the relay keeps the reason ([`OneShot::take_failure`]); so it does when it
//! cannot accept connections (out of file descriptors…), which it retries a few times,
//! waiting longer each time ([`AcceptRetry`]), before it gives up, and when the
//! forwarding fails.
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpSocket, TcpStream, lookup_host};
use tokio::sync::oneshot;

use crate::error::{AppError, AppResult, ErrorKind};
use crate::peer;
use crate::ssh::tunnel::{SshTunnel, TunnelStream};
use crate::traffic::{Counted, Traffic, forward};

/// Bound on reaching the server (resolution and TCP connect), and on the driver dialing
/// a one-shot relay; the drivers give up after the same delay.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Connections a relay's listener may hold before they are accepted: the driver's must
/// find room behind those of other programs, which are accepted only to be dropped.
const BACKLOG: u32 = 128;

/// Failures of `accept` in a row after which a listener stops accepting (see
/// [`AcceptRetry`]).
pub const MAX_ACCEPT_FAILURES: u32 = 6;
/// The wait after the first failure of `accept`; it doubles after each failure in a row
/// (at most 800 ms, about 1.5 s in all before giving up).
const ACCEPT_RETRY_FIRST: Duration = Duration::from_millis(50);

/// The failures of a listener's `accept` in a row. A failure that only concerns one
/// connection (reset or aborted before it was accepted) is not counted: the next accept
/// is another connection. Any other one (out of file descriptors, of memory) comes back at
/// once on the next try, with the same connection still queued: waiting longer each time,
/// and giving up after [`MAX_ACCEPT_FAILURES`], keeps such a loop from spinning the CPU
/// or going on unseen.
#[derive(Debug, Default)]
pub struct AcceptRetry {
    failures: u32,
    /// The last lasting failure since the last accepted connection.
    last: Option<io::Error>,
}

/// What to do after a failed `accept`.
#[derive(Debug, PartialEq, Eq)]
pub enum AcceptNext {
    /// Accept again right away (the failure concerned one connection).
    Now,
    /// Accept again after this wait.
    After(Duration),
    /// Stop accepting: the failure lasts.
    GiveUp,
}

impl AcceptRetry {
    /// After a connection was accepted.
    pub fn accepted(&mut self) {
        self.failures = 0;
        self.last = None;
    }

    /// Why `accept` last failed for a reason that concerns the listener, when no
    /// connection was accepted since: what a driver still waiting is told.
    pub fn reason(&self) -> Option<&io::Error> {
        self.last.as_ref()
    }

    /// After `accept` failed with `e`.
    pub fn failed(&mut self, e: &io::Error) -> AcceptNext {
        if gone(e) {
            return AcceptNext::Now;
        }
        self.failures += 1;
        self.last = Some(io::Error::new(e.kind(), e.to_string()));
        if self.failures >= MAX_ACCEPT_FAILURES {
            return AcceptNext::GiveUp;
        }
        AcceptNext::After(ACCEPT_RETRY_FIRST.saturating_mul(1 << (self.failures - 1)))
    }
}

/// A connection to the server that counts its bytes.
pub enum ServerStream {
    /// Straight over TCP.
    Tcp(Counted<TcpStream>),
    /// On a channel of the workspace's SSH tunnel.
    Tunnel(TunnelStream),
}

/// Runs `$call` on the stream inside a pinned [`ServerStream`].
macro_rules! on_stream {
    ($self:expr, $stream:ident => $call:expr) => {
        match $self.get_mut() {
            ServerStream::Tcp($stream) => $call,
            ServerStream::Tunnel($stream) => $call,
        }
    };
}

impl AsyncRead for ServerStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        on_stream!(self, s => Pin::new(s).poll_read(cx, buf))
    }
}

impl AsyncWrite for ServerStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        on_stream!(self, s => Pin::new(s).poll_write(cx, buf))
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        on_stream!(self, s => Pin::new(s).poll_write_vectored(cx, bufs))
    }

    fn is_write_vectored(&self) -> bool {
        match self {
            ServerStream::Tcp(s) => s.is_write_vectored(),
            ServerStream::Tunnel(s) => s.is_write_vectored(),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        on_stream!(self, s => Pin::new(s).poll_flush(cx))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        on_stream!(self, s => Pin::new(s).poll_shutdown(cx))
    }
}

/// How the app reaches a server, and where the bytes are counted.
#[derive(Clone)]
pub struct Route {
    /// The server's host: what is dialed over TCP, and the name TLS checks.
    pub host: String,
    pub port: u16,
    /// The workspace's counter (through a tunnel, the tunnel counts into its own).
    pub traffic: Arc<Traffic>,
    /// Through this SSH tunnel, on a channel per connection, instead of TCP from here.
    /// The tunnel leads to the `host:port` it was opened for.
    pub tunnel: Option<Arc<SshTunnel>>,
}

impl Route {
    /// A new connection to the server. Over TCP, also the address reached (see
    /// [`Route::connect_again`]).
    pub async fn connect(&self) -> AppResult<(ServerStream, Option<SocketAddr>)> {
        if let Some(tunnel) = &self.tunnel {
            return Ok((ServerStream::Tunnel(tunnel.open_stream().await?), None));
        }
        let stream = connect_server(&self.host, self.port).await?;
        let addr = stream
            .peer_addr()
            .map_err(|e| AppError::new(ErrorKind::Connection, e.to_string()))?;
        Ok((self.counted(stream), Some(addr)))
    }

    /// Another connection to the server a session already reached at `addr` (what
    /// [`Route::connect`] returned): a cancel request must go to that very server, not
    /// to whatever `host` resolves to now (round-robin DNS). Through a tunnel the SSH
    /// server resolves the name each time.
    pub async fn connect_again(&self, addr: Option<SocketAddr>) -> AppResult<ServerStream> {
        match (&self.tunnel, addr) {
            (None, Some(addr)) => Ok(self.counted(connect_addr(&self.host, addr).await?)),
            _ => Ok(self.connect().await?.0),
        }
    }

    fn counted(&self, stream: TcpStream) -> ServerStream {
        ServerStream::Tcp(Counted::new(stream, self.traffic.clone()))
    }
}

/// `host:port` as an error shows it (`[v6]:port` for an IPv6 address).
fn host_label(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn unreachable(host: &str, port: u16, why: impl std::fmt::Display) -> AppError {
    AppError::new(
        ErrorKind::Connection,
        format!("cannot connect to {}: {why}", host_label(host, port)),
    )
}

/// One TCP connection to `addr`: keepalive on with the system's timing (tokio-postgres'
/// default), no Nagle delay.
async fn connect_one(addr: SocketAddr) -> std::io::Result<TcpStream> {
    let socket = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    socket.set_keepalive(true)?;
    let stream = socket.connect(addr).await?;
    // Best effort, as on the relay's own side: macOS refuses socket options with `EINVAL`
    // once the server reset the connection (#705), and failing here would name that
    // "Invalid argument" instead of letting the driver's first read report the reset.
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

/// `attempt` within [`CONNECT_TIMEOUT`], its failure said as "cannot connect to host:port".
async fn bounded(
    host: &str,
    port: u16,
    attempt: impl Future<Output = io::Result<TcpStream>>,
) -> AppResult<TcpStream> {
    match tokio::time::timeout(CONNECT_TIMEOUT, attempt).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(e)) => Err(unreachable(host, port, e)),
        Err(_) => Err(unreachable(host, port, "connection timed out")),
    }
}

/// Connects to `host:port`, trying each address in turn like the drivers do, within
/// [`CONNECT_TIMEOUT`].
pub async fn connect_server(host: &str, port: u16) -> AppResult<TcpStream> {
    bounded(host, port, async {
        let mut last = None;
        for addr in lookup_host((host, port)).await? {
            match connect_one(addr).await {
                Ok(stream) => return Ok(stream),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "no address found")
        }))
    })
    .await
}

/// Connects to `addr` (`host` names it in errors).
pub async fn connect_addr(host: &str, addr: SocketAddr) -> AppResult<TcpStream> {
    bounded(host, addr.port(), connect_one(addr)).await
}

type Failure = Arc<Mutex<Option<AppError>>>;

fn record(failure: &Failure, e: AppError) {
    failure
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get_or_insert(e);
}

/// What the driver is told when the relay could not accept connections.
fn cannot_accept(why: &io::Error) -> AppError {
    AppError::new(
        ErrorKind::Connection,
        format!("this app's local relay could not accept the connection: {why}"),
    )
}

/// What the driver is told when the relay could not find out whose connection it got.
fn unverified(why: io::Error) -> AppError {
    AppError::new(
        ErrorKind::Connection,
        format!(
            "cannot check that the connection to this app's local relay comes from this \
             app, so nothing was sent through it: {why}"
        ),
    )
}

/// A loopback relay for ONE connection, this process's (see the module docs).
pub struct OneShot {
    local_addr: SocketAddr,
    failure: Failure,
    /// Dropped with the `OneShot`: a listener still waiting closes at once.
    _cancel: oneshot::Sender<()>,
}

impl OneShot {
    /// Listens on a free loopback port; the first connection that comes from this
    /// process is forwarded to `route`'s server, then the listener is closed.
    pub async fn open(route: &Route) -> AppResult<OneShot> {
        let io_err = |e: std::io::Error| {
            AppError::new(ErrorKind::Io, format!("cannot listen for the relay: {e}"))
        };
        // Not `TcpListener::bind`: it sets SO_REUSEADDR, with which another socket could
        // be bound to the port as soon as the listener closes.
        let socket = TcpSocket::new_v4().map_err(io_err)?;
        socket
            .bind((Ipv4Addr::LOCALHOST, 0).into())
            .map_err(io_err)?;
        let listener = socket.listen(BACKLOG).map_err(io_err)?;
        let local_addr = listener.local_addr().map_err(io_err)?;
        let failure = Failure::default();
        let (cancel, cancelled) = oneshot::channel();
        tokio::spawn(relay_one(
            listener,
            route.clone(),
            failure.clone(),
            cancelled,
        ));
        Ok(OneShot {
            local_addr,
            failure,
            _cancel: cancel,
        })
    }

    /// Where the driver connects (`127.0.0.1:<port>`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Why the relay dropped the driver's connection, if it did: the server could not be
    /// reached, or the connection could not be checked (taken once).
    pub fn take_failure(&self) -> Option<AppError> {
        self.failure
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }
}

async fn relay_one(
    listener: TcpListener,
    route: Route,
    failure: Failure,
    mut cancelled: oneshot::Receiver<()>,
) {
    let waited = tokio::time::sleep(CONNECT_TIMEOUT);
    tokio::pin!(waited);
    let local = match listener.local_addr() {
        Ok(local) => local,
        Err(e) => {
            record(&failure, unverified(e));
            return hold(listener, cancelled).await;
        }
    };
    let mut retry = AcceptRetry::default();
    // The driver's connection: the first one whose other end this process holds.
    let mut sock = loop {
        let accepted = tokio::select! {
            // A connection already queued wins over a drop that came after it.
            biased;
            accepted = listener.accept() => accepted,
            // The `OneShot` was dropped: its driver no longer needs it.
            _ = &mut cancelled => return,
            // Nobody of this process came in time (the drivers give up after the same
            // delay): nothing will be forwarded any more.
            _ = &mut waited => {
                // Why the last accept failed: the driver's connection may be the one
                // left queued.
                if let Some(e) = retry.reason() {
                    record(&failure, cannot_accept(e));
                }
                return hold(listener, cancelled).await;
            }
        };
        let (sock, from) = match accepted {
            Ok(accepted) => {
                retry.accepted();
                accepted
            }
            Err(e) => {
                let next = retry.failed(&e);
                let wait = match next {
                    // A connection that was gone before it was accepted: the next one.
                    AcceptNext::Now => continue,
                    AcceptNext::After(wait) => wait,
                    AcceptNext::GiveUp => {
                        if let Some(e) = retry.reason() {
                            record(&failure, cannot_accept(e));
                        }
                        return hold(listener, cancelled).await;
                    }
                };
                tokio::select! {
                    biased;
                    _ = &mut cancelled => return,
                    () = tokio::time::sleep(wait) => continue,
                }
            }
        };
        // `from` and `local` as the listener knows them: a connection already reset can
        // no longer tell its addresses, and is dropped like any other that is not ours.
        match peer::is_this_process(&sock, from, local).await {
            Ok(true) => break sock,
            // Another program, or a connection already gone: dropped unread, and the
            // driver is still awaited.
            Ok(false) => {}
            // This process's sockets cannot be listed: no connection can be told apart.
            Err(e) => {
                // Recorded before `sock` drops, so the driver's error comes after it.
                record(&failure, unverified(e));
                drop(sock);
                return hold(listener, cancelled).await;
            }
        }
    };
    // One connection only: nothing else is accepted, whatever happens next. The
    // connection keeps being forwarded after its `OneShot` is dropped.
    drop(listener);
    let _ = sock.set_nodelay(true);
    match route.connect().await {
        Ok((mut server, _)) => {
            if let Err(e) = forward(&mut sock, &mut server).await {
                // Read by the driver's connect if it was still in progress.
                record(
                    &failure,
                    AppError::new(
                        ErrorKind::Connection,
                        format!("the connection through this app's local relay failed: {e}"),
                    ),
                );
            }
        }
        // Recorded before `sock` drops, so the driver's error comes after it.
        Err(e) => record(&failure, e),
    }
}

/// Connections of its tool a [`ToolRelay`] forwards at the same time: `pg_dump`,
/// `mysqldump` and `mariadb-dump` hold one (libpq's `sslmode=prefer` retry comes after the
/// first ended). More are dropped.
pub const TOOL_CONNECTIONS: usize = 4;

/// What the tool is told when its connection was refused because it did not come from its
/// own process (a wrapper that starts the real tool as another process).
pub const NOT_THE_TOOL: &str = "the connection to this app's local relay did not come from \
     the backup tool's own process, so it was refused (a wrapper that starts the tool as \
     another process cannot be used through SSH)";

/// The process a [`ToolRelay`] serves, as the app that started it knows it (a backup's
/// `child::ToolProbe`).
pub trait ToolProcess: Send + Sync + 'static {
    /// Its pid: it names the tool only until the tool is reaped.
    fn pid(&self) -> u32;
    /// Whether the tool was reaped (waited for): from then on its pid may name another
    /// process, another user's included. Only ever goes from false to true, under the same
    /// lock as the reap.
    fn reaped(&self) -> bool;
    /// Whether process `pid` is in the tool's own containment: on Windows its job object,
    /// to which only the app assigns processes (with their children), so the real tool
    /// behind a shim (Scoop, Chocolatey) counts. Elsewhere: no.
    fn contains(&self, _pid: u32) -> bool {
        false
    }
}

/// What a [`ToolRelay`] saw, for the job's error when its tool fails.
#[derive(Default)]
struct ToolSeen {
    failure: Option<AppError>,
    served: u32,
    refused: u32,
}

/// A loopback relay for an external program this process started (a backup's dump tool,
/// #316), forwarding its connections to `route`'s server through the workspace's SSH
/// tunnel.
///
/// The rules of the module docs, with one difference: the connection must come from the
/// TOOL's process, not from this one ([`peer::is_process`] with the tool's pid). So:
///
/// - **Bound before the tool starts, accepting nothing until [`ToolRelay::serve`]** names
///   the started tool's pid: a connection that comes earlier waits in the queue and is
///   checked like any other.
/// - **Only a connection whose other end the tool's process holds is forwarded**; any
///   other (another program, another user, this very process) is dropped unread, and the
///   relay keeps listening. Up to [`TOOL_CONNECTIONS`] at once.
/// - **When the tool's sockets cannot be read, nothing more is forwarded** (fail closed):
///   the reason is kept for the job's error, the port stays held, whatever connects is
///   closed.
/// - **It lives as long as the tool**: the job drops it as soon as the tool has exited;
///   dropping it closes the listener and ends every forwarded connection.
/// - Bound without `SO_REUSEADDR` (`TcpSocket`), like the others.
///
/// What it does not cover is said in `src-tauri/CLAUDE.md` ("Loopback listeners") and in
/// `backup::job`: the port is open for the whole dump (not a few seconds), and the check
/// names the tool's process, so whoever can act inside that process (its own user can
/// debug it) can use the relay.
pub struct ToolRelay {
    local_addr: SocketAddr,
    seen: Arc<Mutex<ToolSeen>>,
    pid: Option<oneshot::Sender<Arc<dyn ToolProcess>>>,
    task: tokio::task::JoinHandle<()>,
}

impl ToolRelay {
    /// Listens on a free loopback port for the tool about to start.
    pub async fn open(route: &Route) -> AppResult<ToolRelay> {
        let io_err = |e: std::io::Error| {
            AppError::new(ErrorKind::Io, format!("cannot listen for the relay: {e}"))
        };
        // Not `TcpListener::bind`: it sets SO_REUSEADDR.
        let socket = TcpSocket::new_v4().map_err(io_err)?;
        socket
            .bind((Ipv4Addr::LOCALHOST, 0).into())
            .map_err(io_err)?;
        let listener = socket.listen(BACKLOG).map_err(io_err)?;
        let local_addr = listener.local_addr().map_err(io_err)?;
        let seen = Arc::new(Mutex::new(ToolSeen::default()));
        let (pid, pid_rx) = oneshot::channel();
        let task = tokio::spawn(relay_tool(
            listener,
            local_addr,
            route.clone(),
            seen.clone(),
            pid_rx,
        ));
        Ok(ToolRelay {
            local_addr,
            seen,
            pid: Some(pid),
            task,
        })
    }

    /// Where the tool connects (`127.0.0.1:<port>`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Starts serving the connections of `tool` (the started tool). Once only; later calls
    /// do nothing. A connection is served only while `tool` is not reaped.
    pub fn serve(&mut self, tool: Arc<dyn ToolProcess>) {
        if let Some(tx) = self.pid.take() {
            let _ = tx.send(tool);
        }
    }

    /// Why the tool's connection did not work, if the relay knows: the server could not be
    /// reached through the tunnel, the connections could not be checked or accepted, or only connections of other processes came ([`NOT_THE_TOOL`]).
    pub fn failure(&self) -> Option<AppError> {
        let mut seen = self.seen.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(e) = seen.failure.take() {
            return Some(e);
        }
        (seen.served == 0 && seen.refused > 0)
            .then(|| AppError::new(ErrorKind::Connection, NOT_THE_TOOL))
    }
}

impl Drop for ToolRelay {
    /// The listener and every forwarded connection end with the task.
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn note(seen: &Mutex<ToolSeen>, f: impl FnOnce(&mut ToolSeen)) {
    f(&mut seen.lock().unwrap_or_else(|p| p.into_inner()));
}

async fn relay_tool(
    listener: TcpListener,
    local: SocketAddr,
    route: Route,
    seen: Arc<Mutex<ToolSeen>>,
    pid: oneshot::Receiver<Arc<dyn ToolProcess>>,
) {
    // Never fires: the port is held until the relay is dropped (the task aborted).
    let (_held, never) = oneshot::channel::<()>();
    // Nothing is accepted before the tool's pid is known.
    let Ok(tool) = pid.await else {
        return hold(listener, never).await;
    };
    let mut forwards = tokio::task::JoinSet::new();
    let mut retry = AcceptRetry::default();
    loop {
        while forwards.try_join_next().is_some() {}
        let (mut sock, from) = match listener.accept().await {
            Ok(accepted) => {
                retry.accepted();
                accepted
            }
            Err(e) => match retry.failed(&e) {
                AcceptNext::Now => continue,
                AcceptNext::After(wait) => {
                    tokio::time::sleep(wait).await;
                    continue;
                }
                AcceptNext::GiveUp => {
                    if let Some(e) = retry.reason() {
                        let e = cannot_accept(e);
                        note(&seen, |s| {
                            s.failure.get_or_insert(e);
                        });
                    }
                    // The connections already forwarded go on until the relay is dropped.
                    return hold_with(listener, never, forwards).await;
                }
            },
        };
        let in_job = {
            let tool = tool.clone();
            move |pid| tool.contains(pid)
        };
        // A `true` counts only if the tool was still not reaped AFTER it: `reaped` only goes
        // from false to true, under the lock of the reap, so the pid named the tool when the
        // socket was found. Once reaped, the pid may be another process's.
        let checked = peer::is_process_or(from, local, tool.pid(), in_job)
            .await
            .map(|holds| holds && !tool.reaped());
        match checked {
            Ok(true) if forwards.len() < TOOL_CONNECTIONS => {
                note(&seen, |s| s.served += 1);
                let (route, seen) = (route.clone(), seen.clone());
                forwards.spawn(async move {
                    let _ = sock.set_nodelay(true);
                    // The tunnel does not bound opening a channel: within the same
                    // `CONNECT_TIMEOUT` as the drivers (the dump tools of MySQL / MariaDB
                    // take no connect timeout of their own, pg_dump's is 10 s too).
                    let connected = match tokio::time::timeout(CONNECT_TIMEOUT, route.connect()).await {
                        Ok(connected) => connected,
                        Err(_) => Err(unreachable(&route.host, route.port, "connection timed out")),
                    };
                    match connected {
                        // A forwarding error is not kept: the tool often resets its side
                        // after the server refused it (its own message is the cause), and a
                        // connection broken on the way is reported by the tool itself.
                        Ok((mut server, _)) => {
                            let _ = forward(&mut sock, &mut server).await;
                        }
                        // Recorded before `sock` drops, so the tool's error comes after it.
                        Err(e) => note(&seen, |s| {
                            s.failure.get_or_insert(e);
                        }),
                    }
                });
            }
            // The tool's, beyond the limit: dropped.
            Ok(true) => {}
            // Another process, this one, or a connection already gone: dropped unread.
            Ok(false) => note(&seen, |s| s.refused += 1),
            // The tool's sockets cannot be read: no connection can be told apart.
            Err(e) => {
                let e = AppError::new(
                    ErrorKind::Connection,
                    format!(
                        "cannot check that the connection to this app's local relay comes from \
                         the backup tool, so nothing was sent through it: {e}"
                    ),
                );
                note(&seen, |s| {
                    s.failure.get_or_insert(e);
                });
                drop(sock);
                return hold_with(listener, never, forwards).await;
            }
        }
    }
}

/// [`hold`], keeping the connections already forwarded going meanwhile.
async fn hold_with(
    listener: TcpListener,
    never: oneshot::Receiver<()>,
    mut forwards: tokio::task::JoinSet<()>,
) {
    let held = hold(listener, never);
    tokio::pin!(held);
    loop {
        tokio::select! {
            () = &mut held => return,
            Some(_) = forwards.join_next() => {}
        }
    }
}

/// An `accept` failure that only says a queued connection ended before it was accepted.
fn gone(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset
    )
}

/// Keeps the port of a relay that forwards nothing any more until the driver is done
/// with it (the `OneShot` is dropped): no other program can listen there meanwhile, and
/// whatever still connects is closed at once (the driver, if it comes now, fails instead
/// of waiting). Accept failures are retried as in [`relay_one`]; once it gives up, the
/// port is only held.
async fn hold(listener: TcpListener, mut cancelled: oneshot::Receiver<()>) {
    let mut retry = AcceptRetry::default();
    loop {
        let late = tokio::select! {
            biased;
            _ = &mut cancelled => return,
            late = listener.accept() => late,
        };
        let wait = match late {
            Ok(_) => {
                retry.accepted();
                continue;
            }
            Err(e) => match retry.failed(&e) {
                AcceptNext::Now => continue,
                AcceptNext::After(wait) => wait,
                AcceptNext::GiveUp => {
                    let _ = cancelled.await;
                    return;
                }
            },
        };
        tokio::select! {
            biased;
            _ = &mut cancelled => return,
            () = tokio::time::sleep(wait) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traffic::Totals;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// An echo server on loopback that answers every byte with two, for any number of
    /// connections; counts the connections it accepted.
    async fn doubling_server() -> (SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = accepted.clone();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = listener.accept().await.unwrap();
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    loop {
                        let n = s.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        let mut out = buf[..n].to_vec();
                        out.extend_from_slice(&buf[..n]);
                        if s.write_all(&out).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        (addr, accepted)
    }

    fn route(port: u16, traffic: &Arc<Traffic>) -> Route {
        Route {
            host: "127.0.0.1".into(),
            port,
            traffic: traffic.clone(),
            tunnel: None,
        }
    }

    async fn open(server: SocketAddr) -> (OneShot, Arc<Traffic>) {
        let traffic = Arc::new(Traffic::default());
        let hop = OneShot::open(&route(server.port(), &traffic))
            .await
            .unwrap();
        (hop, traffic)
    }

    /// Sends one byte and reads the two the server answers.
    async fn exchange(c: &mut TcpStream, byte: u8) {
        c.write_all(&[byte]).await.unwrap();
        let mut two = [0u8; 2];
        c.read_exact(&mut two).await.unwrap();
        assert_eq!(two, [byte, byte]);
    }

    /// What is left to read on a connection the relay dropped: nothing (end of stream
    /// or a reset), within 5 s.
    async fn read_to_close(c: &mut TcpStream) -> Vec<u8> {
        let mut got = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), c.read_to_end(&mut got))
            .await
            .expect("the relay must close the connection");
        got
    }

    /// True once nothing accepts connections on `addr` any more (polled for 500 ms).
    async fn stops_listening(addr: SocketAddr) -> bool {
        for _ in 0..50 {
            if TcpStream::connect(addr).await.is_err() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    /// A connection to `addr` from another process, which sends `hello` and reads until
    /// the relay closes it: what it received.
    async fn foreign(addr: SocketAddr) -> Option<Vec<u8>> {
        tokio::task::spawn_blocking(move || crate::peer::foreign::connect(addr, b"hello"))
            .await
            .unwrap()
    }

    fn count(accepted: &Arc<std::sync::atomic::AtomicUsize>) -> usize {
        accepted.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Waits (at most 5 s) until the server read at least `bytes` through `traffic`, then a
    /// little more, for the reply to be forwarded to the client.
    async fn replied(traffic: &Arc<Traffic>, bytes: u64) {
        for _ in 0..500 {
            if traffic.totals().read >= bytes {
                tokio::time::sleep(Duration::from_millis(100)).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the server never answered through the relay");
    }

    /// A started process as a test knows it: a pid, a "reaped" flag the test sets.
    struct Started {
        pid: u32,
        reaped: std::sync::atomic::AtomicBool,
    }

    impl ToolProcess for Started {
        fn pid(&self) -> u32 {
            self.pid
        }

        fn reaped(&self) -> bool {
            self.reaped.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    fn started(pid: u32) -> Arc<Started> {
        Arc::new(Started {
            pid,
            reaped: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// #994 review: once the tool is reaped its pid may name another process (Windows
    /// recycles pids fast). A connection whose other end that pid holds is refused from then
    /// on, even though the system says the pid holds it.
    #[tokio::test]
    async fn tool_relay_refuses_the_pid_once_the_tool_is_reaped() {
        let (server, accepted) = doubling_server().await;
        let (mut relay, _) = tool_relay(server).await;
        let addr = relay.local_addr();
        // This process plays the process that got the pid after the reap.
        let tool = started(std::process::id());
        relay.serve(tool.clone());
        tool.reaped.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut late = TcpStream::connect(addr).await.unwrap();
        let _ = late.write_all(b"x").await;
        assert_eq!(read_to_close(&mut late).await, b"", "dropped unread");
        assert_eq!(count(&accepted), 0, "the server was never reached");
        assert!(relay.failure().is_some_and(|e| e.message == NOT_THE_TOOL));
    }

    /// #994 review: a tool installed behind a shim (Scoop, Chocolatey on Windows) connects
    /// from a process the shim started. On Windows that process is in the tool's job object
    /// (only the app assigns processes to it) and is served; elsewhere it is refused
    /// (`NOT_THE_TOOL`). The "tool" is the test binary run as a shim, through the job's own
    /// `child::Running`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_shim_s_real_tool_is_served_on_windows_only() {
        use crate::backup::child::{ChildSpec, Running, Scrubber, child_env};
        use crate::peer::foreign;
        let (server, accepted) = doubling_server().await;
        let (mut relay, traffic) = tool_relay(server).await;
        let addr = relay.local_addr();
        let dir = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let mut env = child_env(
            crate::backup::Platform::current(),
            exe.parent().unwrap(),
            dir.path(),
            &|k| std::env::var_os(k),
        );
        env.push((foreign::ADDR.into(), addr.to_string().into()));
        env.push((foreign::SEND.into(), "hello".into()));
        env.push((foreign::SHIM.into(), "1".into()));
        let spec = ChildSpec {
            program: exe,
            args: ["peer::tests::foreign_child", "--exact", "--ignored", "--nocapture"]
                .map(Into::into)
                .to_vec(),
            env,
            cwd: dir.path().to_path_buf(),
        };
        let running = Running::spawn(&spec).unwrap();
        let probe = running.probe().unwrap();
        relay.serve(Arc::new(probe));
        if cfg!(windows) {
            replied(&traffic, 10).await;
            assert_eq!(count(&accepted), 1, "the shim's real tool reached the server");
            assert!(relay.failure().is_none());
        } else {
            let mut refused = false;
            for _ in 0..500 {
                if relay.failure().is_some_and(|e| e.message == NOT_THE_TOOL) {
                    refused = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(refused, "the shim's child is not the tool here");
            assert_eq!(count(&accepted), 0);
        }
        // The forwarded connection ends with the relay; then the shim and its tool exit.
        drop(relay);
        let exit = tokio::time::timeout(
            Duration::from_secs(30),
            running.wait(&Scrubber::new(None), &mut |_| {}),
        )
        .await
        .expect("the shim ends")
        .unwrap();
        assert!(exit.success, "{:?}", exit.log);
    }

    async fn tool_relay(server: SocketAddr) -> (ToolRelay, Arc<Traffic>) {
        let traffic = Arc::new(Traffic::default());
        let relay = ToolRelay::open(&route(server.port(), &traffic)).await.unwrap();
        (relay, traffic)
    }

    /// #316: the relay of a backup forwards the started tool's connection, and drops unread
    /// those of another process and of this very process, before and after the tool's; it
    /// accepts nothing before it knows the tool's pid, and stops listening once dropped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tool_relay_forwards_only_the_tool_s_connections() {
        let (server, accepted) = doubling_server().await;
        let (mut relay, traffic) = tool_relay(server).await;
        let addr = relay.local_addr();
        assert!(addr.ip().is_loopback());
        // Connections that come before the tool's pid is known wait in the queue.
        let tool = crate::peer::foreign::spawn_connect(addr, b"hello");
        let early = tokio::spawn(foreign(addr));
        let mut own = TcpStream::connect(addr).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(count(&accepted), 0, "nothing is served before the tool's pid");
        relay.serve(started(tool.id()));
        replied(&traffic, 10).await;
        // Then checked: only the tool's reached the server.
        let _ = own.write_all(b"x").await;
        assert_eq!(read_to_close(&mut own).await, b"");
        assert_eq!(early.await.unwrap(), Some(Vec::new()));
        // Another process, while the tool's connection is forwarded.
        assert_eq!(foreign(addr).await, Some(Vec::new()));
        assert_eq!(count(&accepted), 1, "only the tool's connection reached the server");
        assert!(relay.failure().is_none());
        drop(relay);
        // Its forwarded connection ends with it, and nothing listens any more.
        let got = tokio::task::spawn_blocking(move || crate::peer::foreign::finish(tool)).await.unwrap();
        assert_eq!(got.as_deref(), Some(&b"hellohello"[..]));
        assert!(stops_listening(addr).await);
        assert_eq!(count(&accepted), 1);
    }

    /// The tool's sockets cannot be read: nothing is forwarded, the job is told why, the port
    /// stays held until the relay is dropped.
    #[tokio::test]
    async fn tool_relay_fails_closed_when_the_tool_cannot_be_read() {
        use crate::peer::tests::LISTING_FAILS_FOR;
        use std::sync::atomic::Ordering::SeqCst;
        let (server, accepted) = doubling_server().await;
        let (mut relay, _) = tool_relay(server).await;
        let addr = relay.local_addr();
        LISTING_FAILS_FOR.store(addr.port(), SeqCst);
        relay.serve(started(std::process::id()));
        let mut first = TcpStream::connect(addr).await.unwrap();
        assert_eq!(read_to_close(&mut first).await, b"");
        LISTING_FAILS_FOR.store(0, SeqCst);
        let e = relay.failure().expect("the job is told why");
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(e.message.contains("comes from the backup tool"), "{}", e.message);
        let mut late = TcpStream::connect(addr).await.unwrap();
        assert_eq!(read_to_close(&mut late).await, b"");
        assert_eq!(count(&accepted), 0);
        drop(relay);
        assert!(stops_listening(addr).await);
    }

    /// Only connections of other processes came: the job is told the tool's own process
    /// did not connect (a wrapper); a server the tunnel cannot reach is the route's error.
    #[tokio::test]
    async fn tool_relay_says_why_the_tool_got_nothing() {
        let (server, _) = doubling_server().await;
        let (mut relay, _) = tool_relay(server).await;
        // A process that has ended (and was reaped): it holds nothing.
        let ended = {
            let mut c = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--list", "--exact", "no_such_test"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let pid = c.id();
            c.wait().unwrap();
            pid
        };
        relay.serve(started(ended));
        let mut other = TcpStream::connect(relay.local_addr()).await.unwrap();
        assert_eq!(read_to_close(&mut other).await, b"");
        let e = relay.failure().expect("a reason");
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Connection, NOT_THE_TOOL));

        // A server nobody listens on.
        let closed = {
            let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            l.local_addr().unwrap()
        };
        let (mut relay, _) = tool_relay(closed).await;
        relay.serve(started(std::process::id()));
        let mut c = TcpStream::connect(relay.local_addr()).await.unwrap();
        assert_eq!(read_to_close(&mut c).await, b"");
        let e = relay.failure().expect("a reason");
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(e.message.starts_with("cannot connect to 127.0.0.1:"), "{}", e.message);
    }

    #[tokio::test]
    async fn one_shot_forwards_and_counts_exactly() {
        let (server, _) = doubling_server().await;
        let (hop, traffic) = open(server).await;
        assert!(hop.local_addr().ip().is_loopback());

        let mut c = TcpStream::connect(hop.local_addr()).await.unwrap();
        c.write_all(&[9u8; 10_000]).await.unwrap();
        let mut back = vec![0u8; 20_000];
        c.read_exact(&mut back).await.unwrap();
        assert!(back.iter().all(|b| *b == 9));
        assert_eq!(
            traffic.totals(),
            Totals {
                read: 20_000,
                written: 10_000
            }
        );
        assert!(hop.take_failure().is_none());
    }

    /// Once the driver's connection is in, nothing listens any more: a second
    /// connection to the relay's port is refused and never reaches the server, from
    /// this process or from another one.
    #[tokio::test]
    async fn one_shot_refuses_a_second_connection() {
        let (server, accepted) = doubling_server().await;
        let (hop, _) = open(server).await;
        let addr = hop.local_addr();
        let mut first = TcpStream::connect(addr).await.unwrap();
        exchange(&mut first, b'x').await;

        let second = TcpStream::connect(addr).await;
        assert!(
            second.is_err(),
            "the listener is closed after the driver's connection"
        );
        assert_eq!(foreign(addr).await, None, "refused for another process too");
        assert_eq!(count(&accepted), 1);
        // The driver's connection still works.
        exchange(&mut first, b'y').await;
    }

    /// The race for the port: another program connects BEFORE the driver does, as often
    /// as it likes. It is dropped unread, the server is not reached for it, and the
    /// driver, which comes later, connects as if nothing had happened.
    #[tokio::test]
    async fn a_connection_from_another_process_is_never_forwarded() {
        let (server, accepted) = doubling_server().await;
        let (hop, traffic) = open(server).await;
        let addr = hop.local_addr();
        for _ in 0..3 {
            assert_eq!(
                foreign(addr).await,
                Some(Vec::new()),
                "closed without a byte"
            );
        }
        // Long after it: nothing was dialed, counted or blamed on the driver.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(count(&accepted), 0, "the server was never dialed for them");
        assert_eq!(traffic.totals(), Totals::default());
        assert!(hop.take_failure().is_none());

        let mut driver = TcpStream::connect(addr).await.unwrap();
        exchange(&mut driver, b'x').await;
        assert_eq!(count(&accepted), 1);
        assert!(hop.take_failure().is_none());
    }

    /// A connection reset before the relay looked at it, from this process and from
    /// another one, is that connection's end only: the driver that comes next is
    /// forwarded, and is told of no failure.
    #[tokio::test]
    async fn a_connection_reset_before_the_relay_looks_does_not_stop_the_driver() {
        let (server, accepted) = doubling_server().await;
        let (hop, traffic) = open(server).await;
        let addr = hop.local_addr();
        // Reset while it still waits in the listener's queue: this runtime has one
        // thread, and the relay's task has not run yet.
        crate::peer::foreign::reset_from_here(addr);
        crate::peer::foreign::reset_from_here(addr);
        let other =
            tokio::task::spawn_blocking(move || crate::peer::foreign::connect_and_reset(addr));
        assert_eq!(other.await.unwrap(), Some(()), "the relay still listens");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(count(&accepted), 0);
        assert_eq!(traffic.totals(), Totals::default());
        assert!(hop.take_failure().is_none());

        let mut driver = TcpStream::connect(addr).await.unwrap();
        exchange(&mut driver, b'x').await;
        assert_eq!(count(&accepted), 1);
        assert!(hop.take_failure().is_none());
    }

    /// When this process's sockets cannot be listed, no connection can be told apart:
    /// nothing is forwarded, the driver is told why, and the port stays held.
    #[tokio::test]
    async fn when_the_sockets_cannot_be_listed_nothing_is_forwarded() {
        use crate::peer::tests::LISTING_FAILS_FOR;
        use std::sync::atomic::Ordering::SeqCst;
        let (server, accepted) = doubling_server().await;
        let (hop, traffic) = open(server).await;
        let addr = hop.local_addr();
        LISTING_FAILS_FOR.store(addr.port(), SeqCst);
        let mut driver = TcpStream::connect(addr).await.unwrap();
        let _ = driver.write_all(b"x").await;
        assert_eq!(read_to_close(&mut driver).await, b"");
        LISTING_FAILS_FOR.store(0, SeqCst);

        let e = hop.take_failure().expect("the driver is told why");
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(
            e.message.starts_with("cannot check that the connection"),
            "{}",
            e.message
        );
        assert_eq!(count(&accepted), 0);
        assert_eq!(traffic.totals(), Totals::default());
        // Nothing more is forwarded, even once the listing works again.
        let mut late = TcpStream::connect(addr).await.unwrap();
        assert_eq!(read_to_close(&mut late).await, b"");
        assert_eq!(count(&accepted), 0);
        drop(hop);
        assert!(stops_listening(addr).await);
    }

    /// Another program that keeps connecting while the driver dials: the driver's
    /// connection is the one that is forwarded, every time.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_driver_gets_through_whatever_else_connects() {
        let (server, accepted) = doubling_server().await;
        for round in 0..5 {
            let (hop, _) = open(server).await;
            let addr = hop.local_addr();
            let others: Vec<_> = (0..3).map(|_| tokio::spawn(foreign(addr))).collect();
            // In the middle of them, at a different moment each round.
            tokio::time::sleep(Duration::from_millis(round * 7)).await;
            let mut driver = TcpStream::connect(addr).await.unwrap();
            exchange(&mut driver, b'd').await;
            for other in others {
                // Dropped unread, or refused once the driver was in.
                let got = other.await.unwrap();
                assert!(got.as_ref().is_none_or(|bytes| bytes.is_empty()), "{got:?}");
            }
            exchange(&mut driver, b'e').await;
            assert!(hop.take_failure().is_none());
        }
        assert_eq!(count(&accepted), 5, "one server connection per driver");
    }

    /// While the relay waits for its driver nobody else can listen on its port, even
    /// with `SO_REUSEADDR` and after other programs came and went: the driver cannot be
    /// led to another program there.
    #[tokio::test]
    async fn the_port_stays_held_until_the_driver_is_in() {
        let (server, _) = doubling_server().await;
        let (hop, _) = open(server).await;
        let addr = hop.local_addr();
        let reuse = || {
            let s = TcpSocket::new_v4().unwrap();
            s.set_reuseaddr(true).unwrap();
            s.bind(addr)
        };
        assert!(reuse().is_err(), "held while it waits for the driver");
        assert_eq!(foreign(addr).await, Some(Vec::new()));
        assert!(reuse().is_err(), "still held: the driver has not come");
        let mut driver = TcpStream::connect(addr).await.unwrap();
        exchange(&mut driver, b'x').await;
    }

    /// A relay nobody of this process dialed in time forwards nothing any more, and
    /// still keeps its port from others until its driver is done.
    #[tokio::test(start_paused = true)]
    async fn one_shot_stops_forwarding_when_nobody_connects_in_time() {
        let (server, accepted) = doubling_server().await;
        let (hop, _) = open(server).await;
        let addr = hop.local_addr();
        tokio::time::sleep(CONNECT_TIMEOUT + Duration::from_secs(1)).await;
        // Let the relay task run its timeout branch.
        tokio::task::yield_now().await;
        tokio::time::resume();
        let mut late = TcpStream::connect(addr).await.unwrap();
        let _ = late.write_all(b"x").await;
        assert_eq!(read_to_close(&mut late).await, b"");
        assert_eq!(count(&accepted), 0);
        drop(hop);
        assert!(stops_listening(addr).await);
    }

    /// A `OneShot` dropped before its driver dials it (the driver's future was dropped)
    /// stops listening at once, not after the timeout.
    #[tokio::test]
    async fn dropping_a_one_shot_closes_its_listener() {
        let (server, accepted) = doubling_server().await;
        let (hop, _) = open(server).await;
        let addr = hop.local_addr();
        drop(hop);
        assert!(
            stops_listening(addr).await,
            "nothing listens once the OneShot is dropped"
        );
        assert_eq!(count(&accepted), 0);
    }

    /// Dropping the `OneShot` after its connection was accepted does not cut it.
    #[tokio::test]
    async fn dropping_a_one_shot_keeps_its_connection() {
        let (server, _) = doubling_server().await;
        let (hop, _) = open(server).await;
        let mut c = TcpStream::connect(hop.local_addr()).await.unwrap();
        exchange(&mut c, b'a').await;
        drop(hop);
        exchange(&mut c, b'b').await;
    }

    #[tokio::test]
    async fn connect_addr_dials_that_address() {
        let (server, accepted) = doubling_server().await;
        let s = connect_addr("db.example", server).await.unwrap();
        assert_eq!(s.peer_addr().unwrap(), server);
        drop(s);
        let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let gone = closed.local_addr().unwrap();
        drop(closed);
        let e = connect_addr("db.example", gone).await.unwrap_err();
        assert!(
            e.message
                .starts_with(&format!("cannot connect to db.example:{}: ", gone.port())),
            "{}",
            e.message
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// A cancel request goes to the address the session reached, counted like it.
    #[tokio::test]
    async fn route_connects_again_to_the_address_it_reached() {
        let (server, accepted) = doubling_server().await;
        let traffic = Arc::new(Traffic::default());
        let route = route(server.port(), &traffic);
        let (mut first, addr) = route.connect().await.unwrap();
        assert_eq!(addr, Some(server));
        let mut again = route.connect_again(addr).await.unwrap();
        for s in [&mut first, &mut again] {
            s.write_all(b"q").await.unwrap();
            let mut two = [0u8; 2];
            s.read_exact(&mut two).await.unwrap();
        }
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(
            traffic.totals(),
            Totals {
                read: 4,
                written: 2
            }
        );
    }

    #[tokio::test]
    async fn one_shot_keeps_why_the_server_was_unreachable() {
        // A port nothing listens on: bind one, note it, close it.
        let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);

        let traffic = Arc::new(Traffic::default());
        let hop = OneShot::open(&route(port, &traffic)).await.unwrap();
        let mut c = TcpStream::connect(hop.local_addr()).await.unwrap();
        // The driver side only sees its connection end.
        assert_eq!(read_to_close(&mut c).await, b"");
        let e = hop.take_failure().expect("the reason is kept");
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(
            e.message
                .starts_with(&format!("cannot connect to 127.0.0.1:{port}: ")),
            "{}",
            e.message
        );
        assert!(hop.take_failure().is_none(), "taken once");
        assert_eq!(traffic.totals(), Totals::default());
    }

    #[tokio::test]
    async fn connect_server_says_where_it_failed() {
        let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let e = connect_server("127.0.0.1", port).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(
            e.message
                .starts_with(&format!("cannot connect to 127.0.0.1:{port}: ")),
            "{}",
            e.message
        );
    }

    /// Lasting accept failures are retried less and less often, then given up; failures
    /// of one connection are not counted; a success starts over.
    #[test]
    fn accept_failures_back_off_then_give_up() {
        let lasting = io::Error::from_raw_os_error(24); // EMFILE / too many open files
        let mut retry = AcceptRetry::default();
        let waits: Vec<AcceptNext> = (0..MAX_ACCEPT_FAILURES)
            .map(|_| retry.failed(&lasting))
            .collect();
        let ms = |n| AcceptNext::After(Duration::from_millis(n));
        assert_eq!(
            waits,
            [
                ms(50),
                ms(100),
                ms(200),
                ms(400),
                ms(800),
                AcceptNext::GiveUp
            ]
        );
        let mut retry = AcceptRetry::default();
        for _ in 0..100 {
            let reset = io::Error::from(io::ErrorKind::ConnectionAborted);
            assert_eq!(retry.failed(&reset), AcceptNext::Now);
        }
        for _ in 0..MAX_ACCEPT_FAILURES - 1 {
            assert!(matches!(retry.failed(&lasting), AcceptNext::After(_)));
        }
        retry.accepted();
        assert_eq!(retry.failed(&lasting), ms(50));
    }

    /// The reason shown to the driver is the last lasting failure since the last accepted
    /// connection: a failure of one connection ("gone") says nothing about the listener,
    /// and a success clears what came before it (#549).
    #[test]
    fn accept_retry_keeps_only_a_current_lasting_reason() {
        let lasting = io::Error::from_raw_os_error(24);
        let reset = io::Error::from(io::ErrorKind::ConnectionAborted);
        let mut retry = AcceptRetry::default();
        assert!(retry.reason().is_none());
        retry.failed(&reset);
        assert!(retry.reason().is_none(), "a connection that was gone is no reason");
        retry.failed(&lasting);
        assert_eq!(retry.reason().unwrap().to_string(), lasting.to_string());
        retry.failed(&reset);
        assert_eq!(retry.reason().unwrap().to_string(), lasting.to_string());
        retry.accepted();
        assert!(retry.reason().is_none(), "an accepted connection clears the reason");
    }

    /// The relay's forwarding fails while the driver connects: the reason is kept for
    /// the driver's error.
    #[tokio::test]
    async fn one_shot_keeps_why_the_forwarding_failed() {
        // A server that resets the connection once the first bytes came through.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let mut first = [0u8; 1];
                let _ = s.read_exact(&mut first).await;
                let _ = s.set_zero_linger();
                drop(s);
            }
        });
        let traffic = Arc::new(Traffic::default());
        let hop = OneShot::open(&route(port, &traffic)).await.unwrap();
        let mut c = TcpStream::connect(hop.local_addr()).await.unwrap();
        // Keep writing until the relay gives up on the reset server.
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            while c.write_all(&[0u8; 1024]).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        let e = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(e) = hop.take_failure() {
                    return e;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the forwarding failure is kept");
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(
            e.message
                .starts_with("the connection through this app's local relay failed: "),
            "{}",
            e.message
        );
    }

    #[test]
    fn host_labels() {
        assert_eq!(host_label("db.example", 5432), "db.example:5432");
        assert_eq!(host_label("::1", 3306), "[::1]:3306");
    }
}
