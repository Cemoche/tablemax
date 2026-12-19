//! The stream under the TDS client, watched while the server is not trusted yet.
//!
//! Until the login is done ([`Watch::logged_in`]) the server is whatever answered on
//! `host:port`: maybe an SSH or HTTP server, a PostgreSQL server, or something hostile.
//! tiberius reads what it is sent without a bound of its own (a pre-login message is
//! collected packet after packet until its last one), so [`Guarded`] stands between the
//! socket and tiberius during the login and:
//!
//! - refuses a first byte that is not a TDS response packet (type 4): an SSH banner, an
//!   HTTP status line, a PostgreSQL message never reach tiberius ([`Refusal::NotTds`]);
//! - reads the server's pre-login answer for its encryption flag: a server that does not
//!   offer encryption is refused before anything else is sent, so the login (and the
//!   password in it) never travels unencrypted ([`Refusal::NoEncryption`]);
//! - bounds what the server may send before the login completes to
//!   [`LOGIN_READ_LIMIT`] bytes ([`Refusal::TooMuch`]).
//!
//! Once logged in the stream is passed through unchanged. A refusal is an I/O error for
//! tiberius; the connect code reads the [`Watch`] to say why (`errors::connect_error`).
//!
//! For the whole session the [`Watch`] also says whether a write is in progress (bytes
//! written and not flushed yet, [`Watch::sending`]): a cancel waits for the request to be
//! on the wire before it abandons the call (`conn.rs`, spec decision 11).

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// What the TDS client runs on: the route's stream (TCP or an SSH channel), or a test's.
pub(crate) trait Io: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Io for T {}

/// Bytes the server may send before the login is done: the pre-login answer, the TLS
/// handshake (certificate chain included) and the login answer take a few kilobytes.
pub(crate) const LOGIN_READ_LIMIT: u64 = 1024 * 1024;

/// Bytes of the server's first packet kept to read its encryption flag (a pre-login
/// answer is about 40 bytes; a longer first packet is left to tiberius, still bounded by
/// [`LOGIN_READ_LIMIT`]).
const FIRST_PACKET_KEPT: usize = 4096;

/// TDS packet type of every server response (MS-TDS 2.2.3.1.1).
const TABULAR_RESULT: u8 = 0x04;
/// Length of a TDS packet header.
const HEADER: usize = 8;
/// Pre-login option token of the encryption flag, and the option list's terminator.
const PRELOGIN_ENCRYPTION: u8 = 0x01;
const PRELOGIN_END: u8 = 0xFF;
/// Encryption flags of a pre-login answer (MS-TDS 2.2.6.5).
pub(crate) const ENCRYPT_OFF: u8 = 0;
pub(crate) const ENCRYPT_NOT_SUP: u8 = 2;
/// [`Watch::server_encryption`] before the pre-login answer was read.
const UNKNOWN: u8 = 0xFF;

/// Why the guard stopped the login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The server's first bytes are not a TDS response.
    NotTds,
    /// The server answered the pre-login without encryption (`ENCRYPT_NOT_SUP`).
    NoEncryption,
    /// The server sent more than [`LOGIN_READ_LIMIT`] bytes before the login was done.
    TooMuch,
}

impl Refusal {
    fn code(self) -> u8 {
        match self {
            Refusal::NotTds => 1,
            Refusal::NoEncryption => 2,
            Refusal::TooMuch => 3,
        }
    }

    fn from_code(code: u8) -> Option<Refusal> {
        match code {
            1 => Some(Refusal::NotTds),
            2 => Some(Refusal::NoEncryption),
            3 => Some(Refusal::TooMuch),
            _ => None,
        }
    }
}

/// What the guard saw, shared with the connect code.
#[derive(Debug)]
pub(crate) struct Watch {
    logged_in: AtomicBool,
    received: AtomicU64,
    refusal: AtomicU8,
    server_encryption: AtomicU8,
    /// Bytes were written and not flushed yet.
    writing: AtomicBool,
}

impl Default for Watch {
    fn default() -> Self {
        Watch {
            logged_in: AtomicBool::new(false),
            received: AtomicU64::new(0),
            refusal: AtomicU8::new(0),
            server_encryption: AtomicU8::new(UNKNOWN),
            writing: AtomicBool::new(false),
        }
    }
}

impl Watch {
    /// The login is done: from now on the stream is passed through.
    pub(crate) fn logged_in(&self) {
        self.logged_in.store(true, Ordering::SeqCst);
    }

    /// A write is in progress: bytes were handed to the stream and not flushed yet. tiberius
    /// flushes after each packet it sends, so a call waiting for its answer is not sending.
    pub(crate) fn sending(&self) -> bool {
        self.writing.load(Ordering::SeqCst)
    }

    /// Why the guard stopped the login, if it did.
    pub(crate) fn refusal(&self) -> Option<Refusal> {
        Refusal::from_code(self.refusal.load(Ordering::SeqCst))
    }

    /// Bytes received from the server before the login was done.
    pub(crate) fn received(&self) -> u64 {
        self.received.load(Ordering::SeqCst)
    }

    /// The encryption flag of the server's pre-login answer, once read.
    pub(crate) fn server_encryption(&self) -> Option<u8> {
        match self.server_encryption.load(Ordering::SeqCst) {
            UNKNOWN => None,
            flag => Some(flag),
        }
    }

    /// Records `flag` as the server's encryption flag (tests of the error texts).
    #[cfg(test)]
    pub(crate) fn saw_encryption(&self, flag: u8) {
        self.server_encryption.store(flag, Ordering::SeqCst);
    }

    fn refuse(&self, why: Refusal) -> io::Error {
        let _ = self
            .refusal
            .compare_exchange(0, why.code(), Ordering::SeqCst, Ordering::SeqCst);
        io::Error::new(
            io::ErrorKind::InvalidData,
            "the SQL Server login was stopped by the driver",
        )
    }
}

/// The client's stream with its [`Watch`].
pub(crate) struct Guarded {
    inner: Box<dyn Io>,
    watch: Arc<Watch>,
    /// The start of the server's first packet, until its encryption flag was read.
    first: Vec<u8>,
    inspected: bool,
}

impl std::fmt::Debug for Guarded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Guarded")
            .field("watch", &self.watch)
            .finish_non_exhaustive()
    }
}

impl Guarded {
    pub(crate) fn new(inner: Box<dyn Io>, watch: Arc<Watch>) -> Self {
        Guarded {
            inner,
            watch,
            first: Vec::new(),
            inspected: false,
        }
    }

    /// Looks at the start of the server's first packet as it arrives.
    fn inspect(&mut self, new: &[u8]) -> Option<Refusal> {
        let room = FIRST_PACKET_KEPT.saturating_sub(self.first.len());
        self.first.extend_from_slice(&new[..new.len().min(room)]);
        if self.first.first().is_some_and(|&t| t != TABULAR_RESULT) {
            return Some(Refusal::NotTds);
        }
        if self.first.len() < HEADER {
            return None;
        }
        let length = usize::from(u16::from_be_bytes([self.first[2], self.first[3]]));
        if length < HEADER {
            return Some(Refusal::NotTds);
        }
        if length > FIRST_PACKET_KEPT {
            self.done_inspecting();
            return None;
        }
        if self.first.len() < length {
            return None;
        }
        let flag = encryption_flag(&self.first[HEADER..length]);
        self.done_inspecting();
        let flag = flag?;
        self.watch.server_encryption.store(flag, Ordering::SeqCst);
        (flag == ENCRYPT_NOT_SUP).then_some(Refusal::NoEncryption)
    }

    fn done_inspecting(&mut self) {
        self.inspected = true;
        self.first = Vec::new();
    }
}

/// The encryption flag of a pre-login message (`None` when it has none or is malformed:
/// tiberius then refuses it on its own).
pub(crate) fn encryption_flag(payload: &[u8]) -> Option<u8> {
    let mut at = 0;
    while let Some(&token) = payload.get(at) {
        if token == PRELOGIN_END {
            return None;
        }
        let option = payload.get(at + 1..at + 5)?;
        if token == PRELOGIN_ENCRYPTION {
            let offset = usize::from(u16::from_be_bytes([option[0], option[1]]));
            let length = u16::from_be_bytes([option[2], option[3]]);
            return if length >= 1 {
                payload.get(offset).copied()
            } else {
                None
            };
        }
        at += 5;
    }
    None
}

impl AsyncRead for Guarded {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.watch.logged_in.load(Ordering::SeqCst) {
            return Pin::new(&mut this.inner).poll_read(cx, buf);
        }
        if let Some(why) = this.watch.refusal() {
            return Poll::Ready(Err(this.watch.refuse(why)));
        }
        let before = buf.filled().len();
        ready!(Pin::new(&mut this.inner).poll_read(cx, buf))?;
        let new = &buf.filled()[before..];
        let total = this
            .watch
            .received
            .fetch_add(new.len() as u64, Ordering::SeqCst)
            + new.len() as u64;
        let refusal = if total > LOGIN_READ_LIMIT {
            Some(Refusal::TooMuch)
        } else if !this.inspected && !new.is_empty() {
            let new = new.to_vec();
            this.inspect(&new)
        } else {
            None
        };
        if let Some(why) = refusal {
            buf.set_filled(before);
            return Poll::Ready(Err(this.watch.refuse(why)));
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Guarded {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if !buf.is_empty() {
            this.watch.writing.store(true, Ordering::SeqCst);
        }
        Pin::new(&mut this.inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if bufs.iter().any(|b| !b.is_empty()) {
            this.watch.writing.store(true, Ordering::SeqCst);
        }
        Pin::new(&mut this.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let flushed = ready!(Pin::new(&mut this.inner).poll_flush(cx));
        if flushed.is_ok() {
            this.watch.writing.store(false, Ordering::SeqCst);
        }
        Poll::Ready(flushed)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A pre-login answer (packet type 4, one packet) with `encryption` as its flag.
    pub(crate) fn prelogin_answer(encryption: u8) -> Vec<u8> {
        // VERSION (offset 11, 6 bytes), ENCRYPTION (offset 17, 1 byte), terminator.
        let mut payload = vec![0x00, 0, 11, 0, 6, PRELOGIN_ENCRYPTION, 0, 17, 0, 1, 0xFF];
        payload.extend_from_slice(&[16, 0, 0x10, 0x00, 0, 0]);
        payload.push(encryption);
        packet(TABULAR_RESULT, &payload)
    }

    /// One TDS packet (end of message) of `kind` around `payload`.
    pub(crate) fn packet(kind: u8, payload: &[u8]) -> Vec<u8> {
        let length = (payload.len() + HEADER) as u16;
        let mut out = vec![kind, 0x01];
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(&[0, 0, 1, 0]);
        out.extend_from_slice(payload);
        out
    }

    /// Reads through a guard whose server end writes `server` in `chunk`-byte pieces.
    async fn read_all(server: Vec<u8>, chunk: usize) -> (io::Result<Vec<u8>>, Arc<Watch>) {
        let (client, mut far) = tokio::io::duplex(64 * 1024);
        let watch = Arc::new(Watch::default());
        let mut guarded = Guarded::new(Box::new(client), watch.clone());
        let writer = tokio::spawn(async move {
            for piece in server.chunks(chunk.max(1)) {
                if far.write_all(piece).await.is_err() {
                    return;
                }
            }
            let _ = far.shutdown().await;
        });
        let mut out = Vec::new();
        let read = guarded.read_to_end(&mut out).await.map(|_| out);
        writer.abort();
        (read, watch)
    }

    #[tokio::test]
    async fn other_protocols_are_not_tds() {
        for banner in [
            &b"SSH-2.0-OpenSSH_9.6\r\n"[..],
            b"HTTP/1.1 400 Bad Request\r\n\r\n",
            b"E\0\0\0\x08SFATAL",
            b"N",
        ] {
            for chunk in [1, 64] {
                let (read, watch) = read_all(banner.to_vec(), chunk).await;
                assert!(read.is_err(), "{banner:?}");
                assert_eq!(watch.refusal(), Some(Refusal::NotTds), "{banner:?}");
            }
        }
        // A TDS header announcing less than a header.
        let (read, watch) = read_all(vec![4, 1, 0, 4, 0, 0, 1, 0], 3).await;
        assert!(read.is_err());
        assert_eq!(watch.refusal(), Some(Refusal::NotTds));
    }

    #[tokio::test]
    async fn the_encryption_flag_is_read_byte_by_byte_too() {
        for flag in [0u8, 1, 3] {
            for chunk in [1, 5, 1024] {
                let answer = prelogin_answer(flag);
                let (read, watch) = read_all(answer.clone(), chunk).await;
                assert_eq!(read.unwrap(), answer, "passed through untouched");
                assert_eq!(watch.refusal(), None);
                assert_eq!(watch.server_encryption(), Some(flag));
                assert_eq!(watch.received(), answer.len() as u64);
            }
        }
    }

    #[tokio::test]
    async fn a_server_without_encryption_is_refused() {
        for chunk in [1, 1024] {
            let (read, watch) = read_all(prelogin_answer(ENCRYPT_NOT_SUP), chunk).await;
            assert!(read.is_err());
            assert_eq!(watch.refusal(), Some(Refusal::NoEncryption));
            assert_eq!(watch.server_encryption(), Some(ENCRYPT_NOT_SUP));
        }
    }

    #[tokio::test]
    async fn the_login_reads_at_most_the_limit() {
        // Valid-looking TDS packets that never end the message.
        let mut endless = Vec::new();
        let body = vec![0u8; 65_527];
        while endless.len() as u64 <= LOGIN_READ_LIMIT + 70_000 {
            let mut p = packet(TABULAR_RESULT, &body);
            p[1] = 0x00;
            endless.extend_from_slice(&p);
        }
        let (read, watch) = read_all(endless, 16 * 1024).await;
        assert!(read.is_err());
        assert_eq!(watch.refusal(), Some(Refusal::TooMuch));
        assert!(watch.received() <= LOGIN_READ_LIMIT + 64 * 1024);
    }

    #[tokio::test]
    async fn logged_in_streams_pass_through() {
        let (client, mut far) = tokio::io::duplex(64 * 1024);
        let watch = Arc::new(Watch::default());
        let mut guarded = Guarded::new(Box::new(client), watch.clone());
        watch.logged_in();
        let big = vec![7u8; (LOGIN_READ_LIMIT + 10) as usize];
        let expected = big.len();
        let writer = tokio::spawn(async move {
            far.write_all(b"SSH-").await.unwrap();
            far.write_all(&big).await.unwrap();
        });
        let mut out = vec![0u8; expected + 4];
        guarded.read_exact(&mut out).await.unwrap();
        writer.await.unwrap();
        assert_eq!(watch.refusal(), None);
        assert_eq!(watch.received(), 0);
    }

    #[tokio::test]
    async fn sending_lasts_from_a_write_to_its_flush() {
        let (client, mut far) = tokio::io::duplex(64);
        let watch = Arc::new(Watch::default());
        let mut guarded = Guarded::new(Box::new(client), watch.clone());
        assert!(!watch.sending());
        guarded.write_all(&[]).await.unwrap();
        assert!(!watch.sending(), "an empty write sends nothing");
        guarded.write_all(&[1, 2, 3]).await.unwrap();
        assert!(watch.sending());
        guarded.flush().await.unwrap();
        assert!(!watch.sending());
        // A write the other end does not read yet is still in progress.
        let big = vec![9u8; 200];
        let write = async {
            guarded.write_all(&big).await.unwrap();
            guarded.flush().await.unwrap();
        };
        tokio::pin!(write);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut write)
                .await
                .is_err()
        );
        assert!(watch.sending());
        let mut sink = vec![0u8; 203];
        let (_, read) = tokio::join!(&mut write, far.read_exact(&mut sink));
        read.unwrap();
        assert!(!watch.sending());
    }

    #[test]
    fn encryption_flag_of_malformed_options() {
        assert_eq!(encryption_flag(&[]), None);
        assert_eq!(encryption_flag(&[0xFF]), None);
        assert_eq!(encryption_flag(&[0x01, 0, 9]), None, "truncated option");
        assert_eq!(encryption_flag(&[0x01, 0xFF, 0xFF, 0, 1, 0xFF]), None, "past the end");
        assert_eq!(encryption_flag(&[0x01, 0, 6, 0, 0, 0xFF, 1]), None, "empty value");
        assert_eq!(encryption_flag(&[0x01, 0, 6, 0, 1, 0xFF, 3]), Some(3));
    }
}
