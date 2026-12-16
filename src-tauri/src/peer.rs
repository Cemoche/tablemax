//! Whose socket is at the other end of a loopback connection (#151).
//!
//! A port on `127.0.0.1` can be dialed by any local process, and by other local users.
//! The listeners the app needs for a driver that only dials TCP (`relay::OneShot`,
//! `ssh::socks`) must serve that driver and nobody else, and a driver gives the app
//! neither its socket nor its local address. So the app asks the operating system:
//! [`is_this_process`] says whether the peer of an accepted connection is a socket that
//! this very process holds.
//!
//! - Linux and macOS: this process's open descriptors are listed (`/proc/self/fd`,
//!   `/dev/fd`) and searched for a socket whose local address is the accepted
//!   connection's peer and whose peer is its local address. A TCP connection is its two
//!   address pairs: holding that socket is holding the other end.
//! - Windows: the system's table of TCP connections with their owning process
//!   (`GetExtendedTcpTable`) is searched for the same pair of addresses, and the owner
//!   compared with this process.
//! - Elsewhere: an error, and the callers fail closed.
//!
//! Run on the three systems by the unit tests here and in `relay` (another process is
//! the test binary started again); with real drivers and an SSH server, on Linux only.
//!
//! What it does not tell: which part of this process holds the socket (nothing else in
//! it dials these ports), and whether another process shares the socket, having passed
//! it to this one or inherited it. On Linux the app is on the session bus, and a D-Bus
//! message can carry descriptors: that is a way, for a process of the same user only,
//! to have a socket of its own held by this process (not demonstrated).
use std::io;
use std::net::SocketAddr;

use tokio::net::TcpStream;

/// Whether the other end of `accepted` is a socket of this process. `peer` is the address
/// `accept()` gave for it and `local` the listener's own: they are not read from the
/// connection, which may already be reset (its addresses can then no longer be read, and
/// that is this connection's end, not a reason to refuse the next one).
///
/// `Ok(false)`: not this process's, or gone. An error means this process's sockets could
/// not be listed at all: nothing can be told apart, and the caller fails closed.
pub async fn is_this_process(
    accepted: &TcpStream,
    peer: SocketAddr,
    local: SocketAddr,
) -> io::Result<bool> {
    #[cfg(test)]
    if tests::LISTING_FAILS_FOR.load(std::sync::atomic::Ordering::SeqCst) == local.port() {
        return Err(io::Error::other("the listing was made to fail (test)"));
    }
    let ends = Ends { peer, local };
    // A directory listing or a system call: short, but not for the async runtime.
    #[cfg(unix)]
    let check = {
        let known = std::os::fd::AsRawFd::as_raw_fd(accepted);
        move || imp::holds_peer(ends, known)
    };
    #[cfg(not(unix))]
    let check = {
        let _ = accepted;
        move || imp::holds_peer(ends)
    };
    tokio::task::spawn_blocking(check)
        .await
        .map_err(io::Error::other)?
}

/// The two addresses of an accepted connection, as its accepting side sees them.
#[derive(Clone, Copy)]
struct Ends {
    peer: SocketAddr,
    local: SocketAddr,
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
mod imp {
    use std::io;
    use std::os::fd::{BorrowedFd, RawFd};

    use socket2::SockRef;

    use super::Ends;

    /// Lists this process's open descriptors, one entry per number.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const DESCRIPTORS: &str = "/proc/self/fd";
    #[cfg(target_vendor = "apple")]
    const DESCRIPTORS: &str = "/dev/fd";

    /// `known` is a descriptor this process certainly holds (the accepted connection): a
    /// listing without it is not this process's whole table, and proves nothing.
    pub fn holds_peer(ends: Ends, known: RawFd) -> io::Result<bool> {
        let mut saw_known = false;
        let mut holds = false;
        for entry in std::fs::read_dir(DESCRIPTORS)? {
            let Ok(fd) = entry?.file_name().to_string_lossy().parse::<RawFd>() else {
                continue;
            };
            saw_known |= fd == known;
            // SAFETY: `fd` is only asked for its two addresses, while borrowed here; it
            // is never read, written or closed through this borrow. It was open when the
            // directory was read. If another thread closes it meanwhile, the two calls
            // fail (not a descriptor) or answer for the file that took its number: a
            // wrong "no", or a "yes" for a socket this process holds as well.
            let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
            let socket = SockRef::from(&borrowed);
            let is = |address: io::Result<socket2::SockAddr>, wanted| {
                address.ok().and_then(|a| a.as_socket()) == Some(wanted)
            };
            holds |= is(socket.local_addr(), ends.peer) && is(socket.peer_addr(), ends.local);
        }
        if !saw_known {
            return Err(io::Error::other(format!(
                "{DESCRIPTORS} does not list this process's descriptors"
            )));
        }
        Ok(holds)
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::io;

    use super::{Ends, owner_in_table};

    const AF_INET: u32 = 2;
    /// `TCP_TABLE_OWNER_PID_CONNECTIONS`: connected endpoints, with the owning process.
    const OWNER_PID_CONNECTIONS: u32 = 4;
    const NO_ERROR: u32 = 0;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetExtendedTcpTable(
            table: *mut c_void,
            size: *mut u32,
            order: i32,
            address_family: u32,
            table_class: u32,
            reserved: u32,
        ) -> u32;
    }

    pub fn holds_peer(ends: Ends) -> io::Result<bool> {
        // The table is made of 32-bit fields; it grows between the call that says its
        // size and the one that fills it, so the call is repeated a few times.
        let mut table: Vec<u32> = Vec::new();
        let mut size = 0u32;
        for _ in 0..8 {
            let buffer = if table.is_empty() {
                std::ptr::null_mut()
            } else {
                table.as_mut_ptr().cast::<c_void>()
            };
            // SAFETY: `buffer` is null with a size of 0, or points to `table`, whose
            // length in bytes is at least `size`; the function writes at most `size`
            // bytes there and the needed size into `size`.
            let code = unsafe {
                GetExtendedTcpTable(buffer, &mut size, 0, AF_INET, OWNER_PID_CONNECTIONS, 0)
            };
            match code {
                NO_ERROR => {
                    return Ok(owner_in_table(&table, ends) == Some(std::process::id()));
                }
                ERROR_INSUFFICIENT_BUFFER => {
                    table = vec![0; (size as usize).div_ceil(4)];
                    size = (table.len() * 4) as u32;
                }
                other => return Err(io::Error::from_raw_os_error(other as i32)),
            }
        }
        Err(io::Error::other("the TCP connection table kept growing"))
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    windows
)))]
mod imp {
    use std::io;

    use super::Ends;

    #[cfg(unix)]
    pub fn holds_peer(_: Ends, _: std::os::fd::RawFd) -> io::Result<bool> {
        Err(unsupported())
    }

    #[cfg(not(unix))]
    pub fn holds_peer(_: Ends) -> io::Result<bool> {
        Err(unsupported())
    }

    fn unsupported() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "this system cannot tell which process a loopback connection comes from",
        )
    }
}

/// The process that owns the connection whose local address is `ends.peer` and whose
/// remote address is `ends.local`, in a `MIB_TCPTABLE_OWNER_PID` (Windows): a count,
/// then rows of six 32-bit fields (state, local address, local port, remote address,
/// remote port, owning process), addresses and ports in network byte order, a port in
/// the first two bytes of its field.
#[cfg(any(windows, test))]
fn owner_in_table(table: &[u32], ends: Ends) -> Option<u32> {
    const ROW: usize = 6;
    let address = |ip: u32, port: u32| {
        let port = port.to_ne_bytes();
        SocketAddr::from((ip.to_ne_bytes(), u16::from_be_bytes([port[0], port[1]])))
    };
    let (count, rows) = table.split_first()?;
    rows.chunks_exact(ROW)
        .take(*count as usize)
        .find(|row| address(row[1], row[2]) == ends.peer && address(row[3], row[4]) == ends.local)
        .map(|row| row[5])
}

/// Runs a connection from ANOTHER process, for the tests of this module and of the
/// listeners that use it: the test binary is started again on [`tests::foreign_child`].
#[cfg(test)]
pub(crate) mod foreign {
    use std::io::{self, Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;

    /// Where the child connects (`ip:port`), and what it sends first (may be empty).
    pub const ADDR: &str = "TABLEMAX_TEST_FOREIGN_ADDR";
    pub const SEND: &str = "TABLEMAX_TEST_FOREIGN_SEND";
    /// Set: the child resets its connection at once (`SO_LINGER` 0, close) and reports.
    pub const RESET: &str = "TABLEMAX_TEST_FOREIGN_RESET";
    /// What the child prints before its result.
    pub const REPORT: &str = "foreign-child-report=";

    /// Another process connects to `addr`, sends `send` and reads until the connection
    /// closes (or 10 s): `None` when it could not connect, else the bytes it received.
    /// Blocks: call it through `spawn_blocking` when the listener runs on this runtime.
    pub fn connect(addr: SocketAddr, send: &[u8]) -> Option<Vec<u8>> {
        run(addr, send, false)
    }

    /// Another process connects to `addr` and resets the connection at once: `None` when
    /// it could not connect. Returns once that process has ended. Blocks like `connect`.
    pub fn connect_and_reset(addr: SocketAddr) -> Option<()> {
        run(addr, b"", true).map(|_| ())
    }

    /// A connection of this process to `addr`, reset at once.
    pub fn reset_from_here(addr: SocketAddr) {
        let stream = std::net::TcpStream::connect(addr).unwrap();
        reset(stream);
    }

    /// Closes `stream` with a reset instead of an orderly end. A connection the other side
    /// already reset has nothing left to reset (macOS then refuses the option, see
    /// [`exchange`]); a live one that refuses it is a failure.
    pub fn reset(mut stream: TcpStream) {
        if let Err(e) = socket2::SockRef::from(&stream).set_linger(Some(Duration::ZERO)) {
            assert!(
                left_if_gone(&mut stream).is_ok(),
                "cannot reset a live connection: {e}"
            );
        }
        drop(stream);
    }

    /// The foreign process's side of a connection it made: sends `send`, then reads until
    /// the connection ends (or 10 s). What it received.
    ///
    /// The other side may have closed the connection already: a relay drops what is not
    /// this process's, and its listener, once closed, resets what still waited in its
    /// queue. macOS (XNU `sosetoptlock`) then refuses every socket option with `EINVAL`
    /// ("the socket has been shut down", setsockopt(2)) once the connection is gone both
    /// ways, where Linux sets it and lets the read find the end. That is an outcome to
    /// report, the same as Linux's: what was left to read. A live connection that refuses
    /// the timeout is a failure.
    pub fn exchange(mut stream: TcpStream, send: &[u8]) -> Vec<u8> {
        if let Err(e) = stream.set_read_timeout(Some(Duration::from_secs(10))) {
            return left_if_gone(&mut stream)
                .unwrap_or_else(|_| panic!("cannot set a read timeout on a live connection: {e}"));
        }
        let _ = stream.write_all(send);
        let mut received = Vec::new();
        let _ = stream.read_to_end(&mut received);
        received
    }

    /// Reads what `stream` has, without waiting: `Ok` with it when the connection has
    /// ended (end of stream, or an error such as a reset), `Err` with it when it is still
    /// open (a read would wait). The stream is blocking again afterwards.
    pub fn left_if_gone(stream: &mut TcpStream) -> Result<Vec<u8>, Vec<u8>> {
        // Not a socket option: macOS accepts it on a connection that is gone.
        stream.set_nonblocking(true).expect("set_nonblocking");
        let mut left = Vec::new();
        let mut buf = [0u8; 4096];
        let gone = loop {
            match stream.read(&mut buf) {
                Ok(0) => break true,
                Ok(n) => left.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break false,
                Err(_) => break true,
            }
        };
        stream.set_nonblocking(false).expect("set_nonblocking");
        if gone { Ok(left) } else { Err(left) }
    }

    /// The end of `bytes`, at most `max` of them, as text: a panic message is at the end.
    pub fn tail(bytes: &[u8], max: usize) -> String {
        let cut = bytes.len().saturating_sub(max);
        let text = String::from_utf8_lossy(&bytes[cut..]);
        if cut == 0 {
            text.into_owned()
        } else {
            format!("[{cut} bytes cut]…{text}")
        }
    }

    /// How much of each of the child's outputs a failure shows.
    const SHOWN: usize = 4096;

    fn run(addr: SocketAddr, send: &[u8], reset: bool) -> Option<Vec<u8>> {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "peer::tests::foreign_child",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env(ADDR, addr.to_string())
            .env(SEND, String::from_utf8_lossy(send).as_ref());
        if reset {
            child.env(RESET, "1");
        }
        let out = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        // The child runs with `--nocapture`: its panic message is on its stderr.
        assert!(
            out.status.success(),
            "foreign child failed ({}):\n--- stdout ---\n{}\n--- stderr ---\n{}",
            out.status,
            tail(&out.stdout, SHOWN),
            tail(&out.stderr, SHOWN),
        );
        // The test harness may print on the same line, before the report.
        let at = stdout
            .find(REPORT)
            .unwrap_or_else(|| panic!("no report from the foreign child:\n{stdout}"));
        match stdout[at + REPORT.len()..].lines().next().unwrap_or("") {
            "refused" => None,
            hex => Some(
                (0..hex.len() / 2)
                    .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
                    .collect(),
            ),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::{Read, Write};
    use std::time::Duration;

    use tokio::net::TcpListener;

    use super::*;

    /// The port of a listener for which [`is_this_process`] reports that this process's
    /// sockets cannot be listed (0: none): how a caller's fail-closed path is reached.
    pub(crate) static LISTING_FAILS_FOR: std::sync::atomic::AtomicU16 =
        std::sync::atomic::AtomicU16::new(0);

    /// `is_this_process` for a connection `listener` accepted.
    async fn ours(listener: &TcpListener, accepted: &TcpStream, peer: SocketAddr) -> bool {
        is_this_process(accepted, peer, listener.local_addr().unwrap())
            .await
            .unwrap()
    }

    /// Not a test: the other process of [`foreign::connect`].
    #[test]
    #[ignore = "run by peer::foreign::connect in a child process"]
    fn foreign_child() {
        let addr = std::env::var(foreign::ADDR).expect("run by peer::foreign::connect");
        let send = std::env::var(foreign::SEND).unwrap_or_default();
        let Ok(stream) = std::net::TcpStream::connect(addr) else {
            println!("{}refused", foreign::REPORT);
            return;
        };
        if std::env::var(foreign::RESET).is_ok() {
            foreign::reset(stream);
            println!("{}", foreign::REPORT);
            return;
        }
        let received = foreign::exchange(stream, send.as_bytes());
        let hex: String = received.iter().map(|b| format!("{b:02x}")).collect();
        println!("{}{hex}", foreign::REPORT);
    }

    /// A loopback connection: (this end, the other end accepted).
    fn pair() -> (std::net::TcpStream, std::net::TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ours = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (ours, listener.accept().unwrap().0)
    }

    /// Waits (at most 5 s) until `stream` sees its connection gone; what it read meanwhile.
    fn once_gone(stream: &mut std::net::TcpStream) -> Vec<u8> {
        let mut read = Vec::new();
        for _ in 0..500 {
            match foreign::left_if_gone(stream) {
                Ok(left) => return [read, left].concat(),
                Err(some) => read.extend(some),
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the connection never ended");
    }

    /// #705: the relay closed the foreign process's connection before that process set
    /// it up (macOS then refuses socket options). It reports "nothing received", as on
    /// Linux, instead of crashing. Both ways the relay closes one: a reset after accept,
    /// and its listener closed with the connection still queued.
    #[test]
    fn a_connection_closed_before_the_child_looks_is_reported_as_received_nothing() {
        let (mut ours, theirs) = pair();
        foreign::reset(theirs);
        assert_eq!(once_gone(&mut ours), b"");
        assert_eq!(foreign::exchange(ours, b"hello"), b"");

        // Linux and macOS reset a connection still queued when the listener closes (what
        // Windows does there is not relied on).
        #[cfg(unix)]
        {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let mut queued =
                std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            drop(listener);
            assert_eq!(once_gone(&mut queued), b"");
            assert_eq!(foreign::exchange(queued, b"hello"), b"");
        }
        // Resetting a connection that is already gone is not a failure either.
        let (mut ours, theirs) = pair();
        foreign::reset(theirs);
        once_gone(&mut ours);
        foreign::reset(ours);
    }

    /// The "gone" test that excuses a refused option tells a live connection apart: it
    /// is never taken for gone, so a real failure still fails.
    #[test]
    fn only_a_connection_that_ended_counts_as_gone() {
        let (mut ours, mut theirs) = pair();
        assert_eq!(
            foreign::left_if_gone(&mut ours),
            Err(Vec::new()),
            "open, nothing sent"
        );
        theirs.write_all(b"abc").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(
            foreign::left_if_gone(&mut ours),
            Err(b"abc".to_vec()),
            "open, bytes sent"
        );
        // Bytes sent before an orderly end are what was left to read.
        theirs.write_all(b"def").unwrap();
        drop(theirs);
        assert_eq!(once_gone(&mut ours), b"def");
        // Blocking again: a read waits for the end instead of failing at once.
        let (mut ours, theirs) = pair();
        assert!(foreign::left_if_gone(&mut ours).is_err());
        ours.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let e = ours.read(&mut [0u8; 1]).unwrap_err();
        assert!(
            matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut),
            "{e}"
        );
        drop(theirs);
    }

    /// A failed child shows the end of its outputs (where a panic message is), bounded.
    #[test]
    fn a_child_s_output_is_shown_bounded_from_its_end() {
        assert_eq!(foreign::tail(b"short", 10), "short");
        let long = [b"x".repeat(10_000), b"panicked at here".to_vec()].concat();
        let shown = foreign::tail(&long, 100);
        assert!(shown.ends_with("panicked at here"), "{shown}");
        assert!(shown.starts_with("[9916 bytes cut]"), "{shown}");
        assert!(shown.len() < 140);
    }

    #[tokio::test]
    async fn a_socket_of_this_process_is_recognised() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // As a driver does: a non-blocking connect on the runtime.
        let client = tokio::spawn(TcpStream::connect(addr));
        let (accepted, peer) = listener.accept().await.unwrap();
        assert!(ours(&listener, &accepted, peer).await);
        // Still true while this process holds the socket, whoever else does.
        let client = client.await.unwrap().unwrap();
        assert!(ours(&listener, &accepted, peer).await);
        drop(client);
    }

    #[tokio::test]
    async fn a_socket_of_another_process_is_not() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let child = tokio::task::spawn_blocking(move || foreign::connect(addr, b""));
        let (accepted, peer) = listener.accept().await.unwrap();
        assert!(!ours(&listener, &accepted, peer).await);
        // Nor a second look, with sockets of this process around.
        let _own = TcpStream::connect(addr).await.unwrap();
        assert!(!ours(&listener, &accepted, peer).await);
        drop(accepted);
        assert_eq!(child.await.unwrap(), Some(Vec::new()));
    }

    /// A connection reset before anyone looked at it (its addresses can no longer be
    /// read from it) is "not this process's", from wherever it came: not an error.
    #[tokio::test]
    async fn a_connection_that_is_already_reset_is_nobody_s() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        foreign::reset_from_here(addr);
        let reset = tokio::task::spawn_blocking(move || foreign::connect_and_reset(addr));
        assert_eq!(reset.await.unwrap(), Some(()));
        for _ in 0..2 {
            // Some systems do not hand out a connection that was reset in the queue.
            let accepted = tokio::time::timeout(Duration::from_millis(500), listener.accept());
            let Ok(Ok((accepted, peer))) = accepted.await else {
                continue;
            };
            assert!(!ours(&listener, &accepted, peer).await);
        }
    }

    /// A listing that does not hold the accepted connection itself is not this
    /// process's table: an error, not a "no".
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    #[test]
    fn a_listing_without_the_accepted_socket_is_an_error() {
        let ends = Ends {
            peer: "127.0.0.1:50123".parse().unwrap(),
            local: "127.0.0.1:40001".parse().unwrap(),
        };
        // No process has this many descriptors.
        let e = imp::holds_peer(ends, i32::MAX - 7).unwrap_err();
        assert!(e.to_string().contains("does not list"), "{e}");
    }

    #[test]
    fn windows_table_gives_the_owner_of_the_peer_socket() {
        let ends = Ends {
            peer: "127.0.0.1:50123".parse().unwrap(),
            local: "127.0.0.1:40001".parse().unwrap(),
        };
        let ip = u32::from_ne_bytes([127, 0, 0, 1]);
        // A port in network byte order in the first two bytes; the rest is not defined.
        let port = |p: u16, junk: u16| {
            let (p, junk) = (p.to_be_bytes(), junk.to_ne_bytes());
            u32::from_ne_bytes([p[0], p[1], junk[0], junk[1]])
        };
        let row = |local: u16, remote: u16, pid: u32| {
            [5, ip, port(local, 0xBEEF), ip, port(remote, 0), pid]
        };
        let mut table = vec![3u32];
        // The accepting side's own row (addresses the other way round), another
        // connection to the same listener, then the peer's.
        table.extend(row(40001, 50123, 111));
        table.extend(row(50999, 40001, 222));
        table.extend(row(50123, 40001, 333));
        assert_eq!(owner_in_table(&table, ends), Some(333));
        // Rows beyond the count are not read; an empty or cut table has no answer.
        table[0] = 2;
        assert_eq!(owner_in_table(&table, ends), None);
        assert_eq!(owner_in_table(&[], ends), None);
        assert_eq!(owner_in_table(&[1, 5, ip], ends), None);
    }
}
