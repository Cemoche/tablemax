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
//! - **Only the first connection is ever forwarded.** Any other one is dropped unread.
//! - **The port stays ours until the driver has its answer.** The listener is bound
//!   without `SO_REUSEADDR` and kept until [`OneShot::confirm`] (the driver connected) or
//!   until the `OneShot` is dropped (it failed or gave up), whatever happened to the
//!   connection meanwhile. Nobody can therefore listen on that port while the driver may
//!   still dial it: the driver cannot be led to talk to another program posing as the
//!   server.
//! - **Two connections before the confirmation end everything.** The relay cannot tell
//!   the driver's connection from another one, so if a second one arrives before the
//!   driver confirmed, both are dropped and the driver's attempt fails with an error
//!   that says so. A program that dials the port before the driver does is thus found
//!   out as soon as the driver's own connection arrives, which normally is before the
//!   server has even been reached: the relay looks for a second connection first, each
//!   time it runs, and forwards nothing after seeing one.
//! - A driver that got its handshake through this relay was the first connection: only
//!   that one is forwarded, and no other listener could have answered on the port.
//! - After the confirmation nothing listens any more: the next connection of the same
//!   driver gets a relay and a port of its own.
//!
//! What is left: a program that wins the race for the port is forwarded until the
//! driver's own connection shows up (microseconds to milliseconds later; for as long as
//! the driver's connect timeout if the driver never dials). It must still authenticate
//! to the database, and the user's attempt fails visibly.
//!
//! When the relay cannot reach the server, the driver only sees its local connection
//! close, so the relay keeps the reason ([`OneShot::take_failure`]).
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
use crate::ssh::tunnel::{SshTunnel, TunnelStream};
use crate::traffic::{Counted, Traffic, forward};

/// Bound on reaching the server (resolution and TCP connect), and on the driver dialing
/// a one-shot relay; the drivers give up after the same delay.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Connections a relay's listener may hold before they are accepted: enough to see a
/// second one next to the driver's.
const BACKLOG: u32 = 8;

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
    stream.set_nodelay(true)?;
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

/// What the driver is told when a second connection reached its relay.
fn intruded() -> AppError {
    AppError::new(
        ErrorKind::Connection,
        "another local program connected to the port opened for this database connection; \
         the connection was dropped to keep it private. Try again",
    )
}

/// The driver's "I am connected", carrying where the relay answers whether the
/// connection it forwards is still up.
type Confirmation = oneshot::Sender<bool>;

/// A loopback relay for ONE connection (see the module docs).
pub struct OneShot {
    local_addr: SocketAddr,
    failure: Failure,
    /// Sent by [`OneShot::confirm`]; dropped with the `OneShot`, which ends the relay.
    confirmation: oneshot::Sender<Confirmation>,
}

impl OneShot {
    /// Listens on a free loopback port; the first connection accepted is forwarded to
    /// `route`'s server. Call [`OneShot::confirm`] once the driver is connected: until
    /// then the relay holds the port and ends on a second connection, and dropping the
    /// `OneShot` drops the connection.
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
        let (confirmation, confirmed) = oneshot::channel();
        tokio::spawn(relay_one(
            listener,
            route.clone(),
            failure.clone(),
            confirmed,
        ));
        Ok(OneShot {
            local_addr,
            failure,
            confirmation,
        })
    }

    /// Where the driver connects (`127.0.0.1:<port>`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Why the relay dropped the connection, if it did: the server could not be reached,
    /// or a second connection arrived (taken once).
    pub fn take_failure(&self) -> Option<AppError> {
        self.failure
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
    }

    /// The driver is connected through this relay: the listener closes and the
    /// connection is forwarded until it ends. Fails when the relay already dropped it
    /// (see [`OneShot::take_failure`]); the driver's connection is then dead.
    pub async fn confirm(self) -> AppResult<()> {
        let (answer, answered) = oneshot::channel();
        if self.confirmation.send(answer).is_ok() && answered.await.unwrap_or(false) {
            return Ok(());
        }
        let failure = self
            .failure
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        Err(failure.unwrap_or_else(|| {
            AppError::new(
                ErrorKind::Connection,
                "the connection's relay closed before the connection was established",
            )
        }))
    }
}

/// How the wait for the driver's confirmation ended.
enum Unconfirmed {
    /// The driver confirmed: the forwarded connection is its own.
    Confirmed(Confirmation),
    /// The `OneShot` was dropped: the driver failed or gave up.
    GaveUp,
    /// A second connection arrived: one of the two is not the driver's.
    Second,
    /// The forwarded connection ended (closed, or the server could not be reached).
    Ended,
}

async fn relay_one(
    listener: TcpListener,
    route: Route,
    failure: Failure,
    mut confirmed: oneshot::Receiver<Confirmation>,
) {
    let accepted = tokio::select! {
        // A connection already queued wins over a drop that came after it.
        biased;
        a = tokio::time::timeout(CONNECT_TIMEOUT, listener.accept()) => a.ok().and_then(Result::ok),
        // Dropped: the driver no longer needs the relay. (Confirmed although nothing
        // connected: there is nothing to forward.)
        c = &mut confirmed => {
            if let Ok(answer) = c {
                let _ = answer.send(false);
            }
            return;
        }
    };
    let Some((mut sock, _)) = accepted else {
        // Nobody came in time (the drivers give up after the same delay): nothing will
        // be forwarded any more, and the port is kept from others until the driver is
        // done with the relay.
        return hold(listener, confirmed, None).await;
    };
    let _ = sock.set_nodelay(true);
    // The one connection that is forwarded. Not started before the first look for a
    // second connection below.
    let mut forwarding = Box::pin(async {
        match route.connect().await {
            Ok((mut server, _)) => {
                let _ = forward(&mut sock, &mut server).await;
            }
            // Recorded before `sock` drops, so the driver's error comes after it.
            Err(e) => record(&failure, e),
        }
    });
    let end = tokio::select! {
        // In this order: a second connection is seen before another byte is forwarded.
        biased;
        _ = listener.accept() => Unconfirmed::Second,
        c = &mut confirmed => c.map_or(Unconfirmed::GaveUp, Unconfirmed::Confirmed),
        _ = &mut forwarding => Unconfirmed::Ended,
    };
    match end {
        Unconfirmed::Confirmed(answer) => {
            drop(listener);
            let _ = answer.send(true);
            forwarding.await;
            return;
        }
        Unconfirmed::GaveUp => return,
        Unconfirmed::Second => record(&failure, intruded()),
        Unconfirmed::Ended => {}
    }
    // The connection closes now, so its driver fails at once; the port stays held until
    // the driver is done with it.
    drop(forwarding);
    drop(sock);
    hold(listener, confirmed, Some(&failure)).await;
}

/// Keeps a relay's port once it forwards nothing any more, until the driver is done with
/// the relay: nobody else can listen there meanwhile, and whatever still connects is
/// closed at once (the driver, if it comes now, fails instead of waiting). `had_one`:
/// a connection was accepted before, so one that comes now makes two, and the driver is
/// told (unless it already has a reason).
async fn hold(
    listener: TcpListener,
    mut confirmed: oneshot::Receiver<Confirmation>,
    had_one: Option<&Failure>,
) {
    loop {
        tokio::select! {
            biased;
            c = &mut confirmed => {
                if let Ok(answer) = c {
                    let _ = answer.send(false);
                }
                return;
            }
            late = listener.accept() => match (late, had_one) {
                (Ok(_), Some(failure)) => record(failure, intruded()),
                (Ok(_), None) => {}
                // Per-connection failures (e.g. too many open files): back off a little.
                (Err(_), _) => tokio::time::sleep(Duration::from_millis(100)).await,
            },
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
        hop.confirm().await.unwrap();
    }

    /// Once the driver's connection is confirmed, nothing listens any more: a second
    /// connection to the relay's port is refused and never reaches the server.
    #[tokio::test]
    async fn confirmed_one_shot_stops_listening() {
        let (server, accepted) = doubling_server().await;
        let (hop, _) = open(server).await;
        let addr = hop.local_addr();
        let mut first = TcpStream::connect(addr).await.unwrap();
        exchange(&mut first, b'x').await;
        hop.confirm().await.unwrap();

        let second = TcpStream::connect(addr).await;
        assert!(second.is_err(), "the listener is closed once confirmed");
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 1);
        // The confirmed connection keeps being forwarded.
        exchange(&mut first, b'y').await;
    }

    /// The race: another program dials the port before the driver does. The driver's own
    /// connection then makes two, so both are dropped, nothing is forwarded to either
    /// and the driver is told why.
    #[tokio::test]
    async fn a_connection_that_came_before_the_driver_is_never_forwarded() {
        let (server, accepted) = doubling_server().await;
        let (hop, traffic) = open(server).await;
        // Both are queued on the listener before the relay's task runs (the test's
        // runtime has one thread, and these connects do not yield to it).
        let other = std::net::TcpStream::connect(hop.local_addr()).unwrap();
        let driver = std::net::TcpStream::connect(hop.local_addr()).unwrap();
        for s in [&other, &driver] {
            s.set_nonblocking(true).unwrap();
        }
        let mut other = TcpStream::from_std(other).unwrap();
        let mut driver = TcpStream::from_std(driver).unwrap();
        let _ = other.write_all(b"hello").await;

        assert_eq!(read_to_close(&mut other).await, b"");
        assert_eq!(read_to_close(&mut driver).await, b"");
        let e = hop.take_failure().expect("the driver is told why");
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(e.message.contains("another local program"), "{}", e.message);
        // The server was not even dialed.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(traffic.totals(), Totals::default());
    }

    /// A second connection while the driver's handshake is still going on: the relay
    /// cannot know which of the two is the driver's, so both end and the confirmation
    /// fails.
    #[tokio::test]
    async fn a_second_connection_before_the_confirmation_ends_both() {
        let (server, accepted) = doubling_server().await;
        let (hop, _) = open(server).await;
        let mut first = TcpStream::connect(hop.local_addr()).await.unwrap();
        exchange(&mut first, b'x').await;

        let mut second = TcpStream::connect(hop.local_addr()).await.unwrap();
        let _ = second.write_all(b"z").await;
        assert_eq!(read_to_close(&mut second).await, b"");
        assert_eq!(read_to_close(&mut first).await, b"");
        assert_eq!(
            accepted.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the second connection never reached the server"
        );
        let e = hop.confirm().await.expect_err("the connection is gone");
        assert!(e.message.contains("another local program"), "{}", e.message);
    }

    /// The first connection was not the driver's and is already gone (a port scan):
    /// the driver, coming after it, is not forwarded either, and is told why.
    #[tokio::test]
    async fn a_connection_after_the_first_one_left_is_dropped_too() {
        let (server, accepted) = doubling_server().await;
        let (hop, _) = open(server).await;
        let addr = hop.local_addr();
        drop(TcpStream::connect(addr).await.unwrap());
        // The relay reached the server for it, then saw it close.
        for _ in 0..200 {
            if accepted.load(std::sync::atomic::Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut driver = TcpStream::connect(addr).await.unwrap();
        let _ = driver.write_all(b"x").await;
        assert_eq!(read_to_close(&mut driver).await, b"");
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 1);
        let e = hop.confirm().await.expect_err("nothing is forwarded");
        assert!(e.message.contains("another local program"), "{}", e.message);
    }

    /// Until the driver has its answer nobody else can listen on the relay's port,
    /// even after the relay dropped its connection: the driver cannot be led to
    /// another program there.
    #[tokio::test]
    async fn the_port_stays_held_until_the_driver_is_done() {
        // A port nothing listens on: the relay drops the connection at once.
        let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let traffic = Arc::new(Traffic::default());
        let hop = OneShot::open(&route(port, &traffic)).await.unwrap();
        let addr = hop.local_addr();
        let reuse = || {
            let s = TcpSocket::new_v4().unwrap();
            s.set_reuseaddr(true).unwrap();
            s.bind(addr)
        };
        assert!(reuse().is_err(), "held while it waits for the driver");

        let mut c = TcpStream::connect(addr).await.unwrap();
        assert_eq!(read_to_close(&mut c).await, b"");
        assert!(hop.take_failure().is_some());
        assert!(reuse().is_err(), "still held: the driver may dial late");
        // A late connection is closed at once instead of being left to wait.
        let mut late = TcpStream::connect(addr).await.unwrap();
        assert_eq!(read_to_close(&mut late).await, b"");

        drop(hop);
        assert!(stops_listening(addr).await);
    }

    /// A relay nobody dialed in time forwards nothing any more, and still keeps its
    /// port from others until its driver is done.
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
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(hop.confirm().await.is_err());
        assert!(stops_listening(addr).await);
    }

    /// A `OneShot` dropped before anyone dials it (the driver's future was dropped)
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
        assert_eq!(accepted.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// A `OneShot` dropped without a confirmation (the driver failed, or it never was
    /// the driver's connection) drops what it forwarded.
    #[tokio::test]
    async fn dropping_an_unconfirmed_one_shot_drops_its_connection() {
        let (server, _) = doubling_server().await;
        let (hop, _) = open(server).await;
        let addr = hop.local_addr();
        let mut c = TcpStream::connect(addr).await.unwrap();
        exchange(&mut c, b'a').await;
        drop(hop);
        assert_eq!(read_to_close(&mut c).await, b"");
        assert!(stops_listening(addr).await);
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

    #[test]
    fn host_labels() {
        assert_eq!(host_label("db.example", 5432), "db.example:5432");
        assert_eq!(host_label("::1", 3306), "[::1]:3306");
    }
}
