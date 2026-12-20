//! The byte stream a Redis session talks over (spec R1, R13, R18). TableMax opens it
//! itself and hands it to redis-rs, which has no TLS and dials nothing:
//!
//! - **Where**: through the workspace's SSH tunnel on a channel of its own, or over TCP
//!   counted into the workspace's traffic (`ConnectParams::route`, #112, #151): no
//!   listening socket anywhere. Without a counter (tests), plain TCP.
//! - **TLS** (`Require`, `VerifyCa`, `VerifyFull`): rustls with ring, the same
//!   configuration as PostgreSQL (`tls::rustls_client_config`), the name checked being
//!   `ConnectParams::host` (through SSH, the host as the SSH server sees it). Redis has no
//!   TLS negotiation, so there is no `Prefer`: the handshake is done here, before redis-rs
//!   sends anything, so the password never goes out on a plain stream when the
//!   connection asks for TLS. Bounded by [`TLS_TIMEOUT`].
//! - **What the server may send back** ([`RespGuard`]): every byte read is checked
//!   against RESP2 framing and bounded ([`RESP_LIMITS`]) before redis-rs parses it, so a
//!   wrong or hostile server (another protocol on the port, a 2^31-element array, a 4 GiB
//!   string, a reply nested 10,000 deep) ends the connection with a fixed message instead
//!   of a hang, a memory spike or a parser error that quotes the server's bytes.

use std::io;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_rustls::TlsConnector;

use crate::driver::tls::{TlsState, rustls_client_config_async, ssl_modes_for};
use crate::driver::{ConnectParams, DriverKind};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::relay;

/// What a Redis connection runs over: TCP, an SSH channel, or TLS on either.
pub trait RedisIo: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> RedisIo for T {}

/// Bound on the TLS handshake (the stream itself is bounded by `relay::CONNECT_TIMEOUT`).
pub const TLS_TIMEOUT: Duration = Duration::from_secs(10);

/// A TLS client on a port that does not speak TLS (spec R13).
pub const NO_TLS_ANSWER: &str = "the server did not answer TLS: is TLS enabled on it?";
/// A plain client on a port that speaks TLS (spec R13).
pub const CLOSED_ON_PLAIN: &str = "the server closed the connection: does it require TLS?";

/// An open stream and what its handshake negotiated (#612, #709): `Off` for a plain stream,
/// else the state of the TLS handshake done on it under the mode's verifier.
pub struct Opened {
    pub io: Box<dyn RedisIo>,
    pub tls: TlsState,
}

/// Opens the stream to `p`'s server (see the module docs). TLS mode `Prefer` and Unix
/// sockets are refused (`Invalid`) before anything is dialed; so are unreadable CA,
/// certificate or key files.
pub async fn open(p: &ConnectParams) -> AppResult<Opened> {
    if !ssl_modes_for(DriverKind::Redis).contains(&p.ssl.mode) {
        return Err(AppError::new(
            ErrorKind::Invalid,
            "Redis connections support the TLS modes disable, require, verify-ca and verify-full only",
        ));
    }
    if p.tunnel.is_none() && p.host.starts_with('/') {
        return Err(AppError::new(
            ErrorKind::Invalid,
            "connecting to Redis through a Unix socket is not supported yet: give the server's host and port",
        ));
    }
    // The files are read first: a bad CA path fails before any connection is made.
    let tls = rustls_client_config_async(&p.ssl).await?;
    let stream: Box<dyn RedisIo> = match p.route() {
        Some(route) => Box::new(route.connect().await?.0),
        None => Box::new(relay::connect_server(&p.host, p.port).await?),
    };
    // The state comes from the stream returned: a handshake that did not complete fails
    // the connect, so only a stream that went through it is reported encrypted.
    Ok(match tls {
        None => Opened {
            io: stream,
            tls: TlsState::Off,
        },
        Some(config) => Opened {
            io: over_tls(stream, config, &p.host).await?,
            tls: TlsState::negotiated(p.ssl.mode, true),
        },
    })
}

/// The TLS handshake with `host` on `stream`, within [`TLS_TIMEOUT`].
pub async fn over_tls(
    stream: Box<dyn RedisIo>,
    config: Arc<ClientConfig>,
    host: &str,
) -> AppResult<Box<dyn RedisIo>> {
    let name = host.trim_start_matches('[').trim_end_matches(']');
    let name = ServerName::try_from(name.to_string()).map_err(|_| {
        AppError::new(
            ErrorKind::Invalid,
            format!("{host} is not a host name or address TLS can check"),
        )
    })?;
    let handshake = TlsConnector::from(config).connect(name, stream);
    match tokio::time::timeout(TLS_TIMEOUT, handshake).await {
        Ok(Ok(tls)) => Ok(Box::new(tls)),
        Ok(Err(e)) => Err(tls_failure(&e)),
        // A plain Redis server waits for the end of a line that never comes.
        Err(_) => Err(AppError::new(ErrorKind::Connection, NO_TLS_ANSWER)),
    }
}

/// A failed TLS handshake: what is not TLS at all (a plain server's error reply, or the
/// connection closed) is [`NO_TLS_ANSWER`]; a real TLS refusal (certificate, alert) says
/// what rustls says.
fn tls_failure(e: &io::Error) -> AppError {
    use rustls::Error as E;
    let not_tls = || AppError::new(ErrorKind::Connection, NO_TLS_ANSWER);
    match e.get_ref().and_then(|inner| inner.downcast_ref::<E>()) {
        Some(
            E::InvalidMessage(_)
            | E::InappropriateMessage { .. }
            | E::InappropriateHandshakeMessage { .. }
            | E::PeerSentOversizedRecord,
        ) => not_tls(),
        Some(other) => AppError::new(
            ErrorKind::Connection,
            format!("TLS handshake failed: {other}"),
        ),
        None if matches!(
            e.kind(),
            io::ErrorKind::UnexpectedEof
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::BrokenPipe
        ) =>
        {
            not_tls()
        }
        None => AppError::new(ErrorKind::Connection, format!("TLS handshake failed: {e}")),
    }
}

/// How far one reply of the server may go before [`RespGuard`] cuts the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RespLimits {
    /// Bytes of one bulk string.
    pub max_bulk: u64,
    /// Elements announced in one reply, those of nested arrays included.
    pub max_elements: u64,
    /// Arrays inside arrays.
    pub max_depth: usize,
    /// Bytes of one status or error line.
    pub max_line: u64,
    /// Bytes of one whole reply (everything from its first byte to its last, nested
    /// values included), counted afresh for each top-level reply.
    pub max_reply_bytes: u64,
}

/// Digits of an integer, a bulk length or an array length: an `i64` has at most 19
/// (`-9223372036854775808`), so 20 leaves room for one leading zero and refuses a line
/// of digits that never ends.
pub const MAX_DIGITS: u8 = 20;

/// The limits of the browser's connection. A bulk string is at most 512 MiB on a Redis
/// server (`proto-max-bulk-len`), but a reply of the browser is never more than 64 MiB
/// (its strings are read 1 MiB at a time, 16 MiB at most, and its lists a page at a
/// time); no command of TableMax nests more than a few levels; 4 Mi elements is four
/// times the largest console reply the plan tests. The console (Task 7) picks its own.
pub const RESP_LIMITS: RespLimits = RespLimits {
    max_bulk: 512 * 1024 * 1024,
    max_elements: 4 * 1024 * 1024,
    max_depth: 32,
    max_line: 1024 * 1024,
    max_reply_bytes: 64 * 1024 * 1024,
};

/// Why [`RespGuard`] cut the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Violation {
    /// The first bytes of a plain connection are a TLS record: the port speaks TLS.
    TlsRecord,
    /// The server's first reply is not RESP (another protocol's banner or answer).
    NotRedis,
    /// A reply breaks RESP2 framing after valid ones (or uses a RESP3 type).
    Malformed,
    BulkTooLarge,
    TooManyElements,
    TooDeep,
    LineTooLong,
    ReplyTooLarge,
}

impl Violation {
    /// The fixed message of the error the connection ends with, under the limits `l`.
    pub fn message(self, l: &RespLimits) -> String {
        match self {
            Violation::TlsRecord => CLOSED_ON_PLAIN.into(),
            Violation::NotRedis => {
                "the server did not answer in the Redis protocol: is this the port of a Redis \
                 server?"
                    .into()
            }
            Violation::Malformed => {
                "the server sent a reply that breaks the Redis protocol; the connection was closed"
                    .into()
            }
            Violation::BulkTooLarge => format!(
                "the server announced a value of more than {} MiB; the connection was closed",
                l.max_bulk / (1024 * 1024)
            ),
            Violation::TooManyElements => format!(
                "the server announced a reply of more than {} elements; the connection was closed",
                l.max_elements
            ),
            Violation::TooDeep => format!(
                "the server sent a reply nested more than {} levels deep; the connection was closed",
                l.max_depth
            ),
            Violation::LineTooLong => format!(
                "the server sent a status or error line of more than {} MiB; the connection was closed",
                l.max_line / (1024 * 1024)
            ),
            Violation::ReplyTooLarge => format!(
                "the server sent a reply of more than {} MiB; the connection was closed",
                l.max_reply_bytes / (1024 * 1024)
            ),
        }
    }
}

/// Where the reader stands in the server's byte stream.
#[derive(Debug, Clone, Copy, PartialEq)]
enum At {
    /// The type byte of a value.
    Type,
    /// A status (`+`) or error (`-`) line: `len` bytes so far, the last one `\r` if `cr`.
    Line {
        len: u64,
        cr: bool,
    },
    /// The decimal of an integer (`:`), a bulk length (`$`) or an array length (`*`).
    Number {
        kind: u8,
        neg: bool,
        digits: u8,
        value: u64,
        cr: bool,
    },
    /// `left` bytes of a bulk string, then its `\r\n`.
    Payload {
        left: u64,
    },
    PayloadCr,
    PayloadLf,
}

/// An incremental RESP2 framing check, byte for byte as redis-rs reads it (a line ends
/// at the first `\r\n`; a bulk string is its length in bytes then `\r\n`), with bounds.
/// It keeps no data: a few integers and one counter per open array.
#[derive(Debug)]
struct Scanner {
    limits: RespLimits,
    /// A TLS record as first bytes means "TLS port" (false above TLS).
    plain: bool,
    /// No byte read yet.
    fresh: bool,
    /// A whole reply was read: what breaks the protocol now is `Malformed`, not
    /// `NotRedis`.
    answered: bool,
    at: At,
    /// Elements left in each open array, innermost last.
    open: Vec<u64>,
    /// Elements announced so far in the reply being read.
    elements: u64,
    /// Bytes read so far of the reply being read.
    reply_bytes: u64,
}

impl Scanner {
    fn new(limits: RespLimits, plain: bool) -> Self {
        Self {
            limits,
            plain,
            fresh: true,
            answered: false,
            at: At::Type,
            open: Vec::new(),
            elements: 0,
            reply_bytes: 0,
        }
    }

    /// `n` more bytes of the reply being read.
    fn count(&mut self, n: u64) -> Result<(), Violation> {
        self.reply_bytes = self.reply_bytes.saturating_add(n);
        if self.reply_bytes > self.limits.max_reply_bytes {
            return Err(Violation::ReplyTooLarge);
        }
        Ok(())
    }

    fn feed(&mut self, mut bytes: &[u8]) -> Result<(), Violation> {
        while let Some(&b) = bytes.first() {
            if let At::Payload { left } = self.at {
                let n = left.min(bytes.len() as u64);
                self.count(n)?;
                bytes = &bytes[n as usize..];
                self.at = if n == left {
                    At::PayloadCr
                } else {
                    At::Payload { left: left - n }
                };
                continue;
            }
            self.count(1)?;
            self.byte(b)?;
            bytes = &bytes[1..];
        }
        Ok(())
    }

    fn broken(&self) -> Violation {
        if self.answered {
            Violation::Malformed
        } else {
            Violation::NotRedis
        }
    }

    fn byte(&mut self, b: u8) -> Result<(), Violation> {
        let fresh = std::mem::replace(&mut self.fresh, false);
        match self.at {
            At::Type => {
                self.at = match b {
                    b'+' | b'-' => At::Line { len: 0, cr: false },
                    b':' | b'$' | b'*' => At::Number {
                        kind: b,
                        neg: false,
                        digits: 0,
                        value: 0,
                        cr: false,
                    },
                    // Alert or handshake record: a TLS server answering plain bytes.
                    0x15 | 0x16 if fresh && self.plain => return Err(Violation::TlsRecord),
                    _ => return Err(self.broken()),
                };
            }
            At::Line { len, cr } => {
                if cr && b == b'\n' {
                    self.at = At::Type;
                    self.value_done();
                } else {
                    let len = len + 1;
                    if len > self.limits.max_line {
                        return Err(Violation::LineTooLong);
                    }
                    self.at = At::Line {
                        len,
                        cr: b == b'\r',
                    };
                }
            }
            At::Number {
                kind,
                neg,
                digits,
                value,
                cr,
            } => {
                if cr {
                    if b != b'\n' || digits == 0 {
                        return Err(self.broken());
                    }
                    self.at = At::Type;
                    return self.number_done(kind, neg, value);
                }
                self.at = match b {
                    b'\r' => At::Number {
                        kind,
                        neg,
                        digits,
                        value,
                        cr: true,
                    },
                    b'-' if digits == 0 && !neg => At::Number {
                        kind,
                        neg: true,
                        digits,
                        value,
                        cr,
                    },
                    b'0'..=b'9' if digits >= MAX_DIGITS => return Err(self.broken()),
                    b'0'..=b'9' => {
                        let value = value
                            .checked_mul(10)
                            .and_then(|v| v.checked_add(u64::from(b - b'0')))
                            .filter(|v| *v <= 1 << 63)
                            .ok_or_else(|| self.broken())?;
                        At::Number {
                            kind,
                            neg,
                            digits: digits.saturating_add(1),
                            value,
                            cr,
                        }
                    }
                    _ => return Err(self.broken()),
                };
            }
            At::Payload { .. } => unreachable!("payload bytes are skipped by feed"),
            At::PayloadCr => {
                if b != b'\r' {
                    return Err(self.broken());
                }
                self.at = At::PayloadLf;
            }
            At::PayloadLf => {
                if b != b'\n' {
                    return Err(self.broken());
                }
                self.at = At::Type;
                self.value_done();
            }
        }
        Ok(())
    }

    fn number_done(&mut self, kind: u8, neg: bool, value: u64) -> Result<(), Violation> {
        match kind {
            // An i64, as redis-rs reads it.
            b':' if !neg && value > i64::MAX as u64 => Err(self.broken()),
            b':' => {
                self.value_done();
                Ok(())
            }
            // `-1` is nil; no other negative length exists.
            _ if neg && value == 1 => {
                self.value_done();
                Ok(())
            }
            _ if neg => Err(self.broken()),
            b'$' if value > self.limits.max_bulk => Err(Violation::BulkTooLarge),
            // The string and its `\r\n` cannot fit in the reply: no need to wait for them.
            b'$' if self.reply_bytes.saturating_add(value).saturating_add(2)
                > self.limits.max_reply_bytes =>
            {
                Err(Violation::ReplyTooLarge)
            }
            b'$' => {
                self.at = At::Payload { left: value };
                Ok(())
            }
            _ if value == 0 => {
                self.value_done();
                Ok(())
            }
            _ => {
                if self.open.len() >= self.limits.max_depth {
                    return Err(Violation::TooDeep);
                }
                self.elements = self.elements.saturating_add(value);
                if self.elements > self.limits.max_elements {
                    return Err(Violation::TooManyElements);
                }
                self.open.push(value);
                Ok(())
            }
        }
    }

    /// A value ended: it counts in the array that holds it, which may end in turn.
    fn value_done(&mut self) {
        while let Some(left) = self.open.last_mut() {
            *left -= 1;
            if *left > 0 {
                return;
            }
            self.open.pop();
        }
        self.elements = 0;
        self.reply_bytes = 0;
        self.answered = true;
    }
}

/// What a [`RespGuard`] saw, readable after the connection failed.
#[derive(Clone, Debug)]
pub struct GuardReport {
    seen: Arc<OnceLock<Violation>>,
    limits: RespLimits,
}

impl GuardReport {
    /// Why the guard cut the connection, if it did.
    pub fn violation(&self) -> Option<Violation> {
        self.seen.get().copied()
    }

    /// The message of that violation, under the guard's limits.
    pub fn message(&self) -> Option<String> {
        self.violation().map(|v| v.message(&self.limits))
    }
}

/// A stream whose reads are checked by a RESP2 [`Scanner`] before anyone sees them (see
/// the module docs). The first violation fails the read with `ConnectionAborted` (which
/// redis-rs takes as the end of the connection), is kept in the [`GuardReport`], and
/// every later read fails the same way. Writes pass through.
pub struct RespGuard<S> {
    inner: S,
    scan: Scanner,
    report: GuardReport,
}

impl<S> RespGuard<S> {
    /// `plain`: the stream has no TLS (a TLS record from the server then means "TLS port").
    pub fn new(inner: S, plain: bool, limits: RespLimits) -> (Self, GuardReport) {
        let report = GuardReport {
            seen: Arc::default(),
            limits,
        };
        let guard = Self {
            inner,
            scan: Scanner::new(limits, plain),
            report: report.clone(),
        };
        (guard, report)
    }
}

fn cut(report: &GuardReport) -> io::Error {
    let message = report.message().unwrap_or_default();
    io::Error::new(io::ErrorKind::ConnectionAborted, message)
}

impl<S: AsyncRead + Unpin> AsyncRead for RespGuard<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.report.violation().is_some() {
            return Poll::Ready(Err(cut(&this.report)));
        }
        let before = buf.filled().len();
        ready!(Pin::new(&mut this.inner).poll_read(cx, buf))?;
        if let Err(v) = this.scan.feed(&buf.filled()[before..]) {
            // Nothing of what broke the rules reaches the parser.
            buf.set_filled(before);
            let _ = this.report.seen.set(v);
            return Poll::Ready(Err(cut(&this.report)));
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for RespGuard<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::tls::{SslConfig, SslMode, TlsState, rustls_client_config};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn scan(bytes: &[u8]) -> Result<Scanner, Violation> {
        let mut s = Scanner::new(RESP_LIMITS, true);
        s.feed(bytes)?;
        Ok(s)
    }

    /// The same bytes fed whole, then one at a time: same verdict.
    fn verdict(bytes: &[u8]) -> Result<(), Violation> {
        let whole = scan(bytes).map(|_| ());
        let mut s = Scanner::new(RESP_LIMITS, true);
        let split = bytes.iter().try_for_each(|b| s.feed(&[*b]));
        assert_eq!(whole, split, "{:?}", String::from_utf8_lossy(bytes));
        whole
    }

    #[test]
    fn real_replies_pass_whole_or_byte_by_byte() {
        let replies: &[&[u8]] = &[
            b"+OK\r\n",
            b"+\r\n",
            b"-ERR unknown command 'HELLO'\r\n",
            // A `\r` inside a line is content (redis-rs ends the line at `\r\n`).
            b"-ERR a\rb\r\n",
            b":0\r\n",
            b":-9223372036854775808\r\n",
            b":9223372036854775807\r\n",
            b"$0\r\n\r\n",
            b"$-1\r\n",
            b"*-1\r\n",
            b"*0\r\n",
            b"$6\r\na\r\nb\x00\xff\r\n",
            b"*2\r\n$9\r\ndatabases\r\n$2\r\n16\r\n",
            b"*3\r\n*2\r\n:1\r\n*1\r\n$1\r\nx\r\n$-1\r\n+tail\r\n",
            b"*14\r\n$6\r\nserver\r\n$5\r\nredis\r\n$7\r\nversion\r\n$5\r\n7.4.1\r\n\
              $5\r\nproto\r\n:2\r\n$2\r\nid\r\n:9\r\n$4\r\nmode\r\n$10\r\nstandalone\r\n\
              $4\r\nrole\r\n$6\r\nmaster\r\n$7\r\nmodules\r\n*0\r\n",
        ];
        let all: Vec<u8> = replies.concat();
        for r in replies.iter().copied().chain([all.as_slice()]) {
            assert_eq!(verdict(r), Ok(()));
            let s = scan(r).unwrap();
            assert_eq!(s.at, At::Type);
            assert!(s.open.is_empty() && s.elements == 0 && s.answered);
        }
        // Half a reply is no verdict yet.
        let s = scan(b"*2\r\n$3\r\nab").unwrap();
        assert!(!s.answered);
        assert_eq!(s.open, vec![2]);
    }

    #[test]
    fn other_protocols_are_not_redis() {
        let banners: &[&[u8]] = &[
            b"SSH-2.0-OpenSSH_9.6\r\n",
            b"HTTP/1.1 400 Bad Request\r\n\r\n",
            // MySQL's greeting: a 3-byte length, a sequence number, protocol 10.
            b"\x4a\x00\x00\x00\x0a8.4.0\x00",
            b"\x00\x00\x00",
            // RESP3 types are not RESP2.
            b"_\r\n",
            b"%1\r\n+a\r\n+b\r\n",
        ];
        for b in banners {
            assert_eq!(verdict(b), Err(Violation::NotRedis), "{b:?}");
        }
        // A TLS alert or handshake as first bytes of a plain connection.
        assert_eq!(
            verdict(b"\x15\x03\x03\x00\x02\x02\x46"),
            Err(Violation::TlsRecord)
        );
        assert_eq!(
            verdict(b"\x16\x03\x03\x00\x7a\x02"),
            Err(Violation::TlsRecord)
        );
        // Above TLS it is just not Redis.
        let mut s = Scanner::new(RESP_LIMITS, false);
        assert_eq!(s.feed(b"\x15\x03\x03"), Err(Violation::NotRedis));
        // After a valid reply, garbage is a broken reply.
        assert_eq!(verdict(b"+OK\r\nSSH-2.0"), Err(Violation::Malformed));
        assert_eq!(verdict(b"+OK\r\n\x16\x03"), Err(Violation::Malformed));
    }

    #[test]
    fn broken_framing_is_refused() {
        let cases: &[&[u8]] = &[
            b"+OK\r\n$-2\r\n",
            b"+OK\r\n*-5\r\n",
            b"+OK\r\n$-0\r\n",
            b"+OK\r\n$\r\n",
            b"+OK\r\n$3\nabc\r\n",
            b"+OK\r\n$ 3\r\n",
            b"+OK\r\n$3\r\nabcX\r\n",
            b"+OK\r\n$3\r\nabc\rX",
            b"+OK\r\n:12a\r\n",
            b"+OK\r\n:--1\r\n",
            b"+OK\r\n:1-\r\n",
            b"+OK\r\n:9223372036854775808\r\n",
            b"+OK\r\n:99999999999999999999999\r\n",
            b"+OK\r\n*1\r\n_\r\n",
        ];
        for c in cases {
            assert_eq!(
                verdict(c),
                Err(Violation::Malformed),
                "{:?}",
                String::from_utf8_lossy(c)
            );
        }
        // The same at the very start: not Redis at all.
        assert_eq!(verdict(b"$-2\r\n"), Err(Violation::NotRedis));
    }

    #[test]
    fn announced_sizes_are_bounded_before_any_byte_of_them() {
        // 64 MiB (less the `\r\n` and the header) is the largest string of a reply:
        // accepted, and nothing is kept for it.
        let s = scan(b"$67108851\r\nabc").unwrap();
        assert_eq!(s.at, At::Payload { left: 67_108_848 });
        // One byte more cannot fit in the reply: refused at once, before its bytes.
        assert_eq!(verdict(b"$67108852\r\n"), Err(Violation::ReplyTooLarge));
        assert_eq!(verdict(b"$536870912\r\n"), Err(Violation::ReplyTooLarge));
        // Beyond what Redis itself sends, or an absurd length: refused at once.
        assert_eq!(verdict(b"$536870913\r\n"), Err(Violation::BulkTooLarge));
        assert_eq!(
            verdict(b"$9223372036854775807\r\n"),
            Err(Violation::BulkTooLarge)
        );
        // An array of 2^31 elements, of 2^63 - 1, or several nested that add up.
        assert_eq!(verdict(b"*2147483648\r\n"), Err(Violation::TooManyElements));
        assert_eq!(
            verdict(b"*9223372036854775807\r\n"),
            Err(Violation::TooManyElements)
        );
        // 2 + 4 194 303 announced in one reply: one too many; 2 + 4 194 302: the limit.
        assert_eq!(
            verdict(b"*2\r\n*4194303\r\n:1\r\n"),
            Err(Violation::TooManyElements)
        );
        assert!(scan(b"*2\r\n*4194302\r\n:1\r\n").is_ok());
        assert!(scan(b"*4194304\r\n").is_ok());
        // Nesting 10,000 deep is cut at the 33rd level.
        let deep = b"*1\r\n".repeat(10_000);
        assert_eq!(verdict(&deep), Err(Violation::TooDeep));
        let mut ok = b"*1\r\n".repeat(32);
        ok.extend_from_slice(b":1\r\n");
        assert_eq!(verdict(&ok), Ok(()));
        // A status line that never ends.
        let mut long = b"+".to_vec();
        long.extend(std::iter::repeat_n(b'a', 1024 * 1024 + 1));
        assert_eq!(scan(&long).err(), Some(Violation::LineTooLong));
        let mut fits = b"-".to_vec();
        fits.extend(std::iter::repeat_n(b'a', 1024 * 1024 - 1));
        fits.extend_from_slice(b"\r\n");
        assert!(scan(&fits).is_ok());
        // A number that never ends: 20 digits at most (a leading zero allowed).
        assert!(scan(b":09223372036854775807\r\n").is_ok());
        let mut zeros = b":".to_vec();
        zeros.extend(std::iter::repeat_n(b'0', 1024 * 1024));
        let mut s = Scanner::new(RESP_LIMITS, true);
        assert_eq!(s.feed(&zeros), Err(Violation::NotRedis));
        assert_eq!(
            verdict(b"+OK\r\n$000000000000000000001\r\n"),
            Err(Violation::Malformed)
        );
        assert_eq!(
            verdict(b"+OK\r\n*-000000000000000000001\r\n"),
            Err(Violation::Malformed)
        );
    }

    #[test]
    fn byte_budget_is_per_reply() {
        let limits = RespLimits {
            max_reply_bytes: 24,
            ..RESP_LIMITS
        };
        let mut s = Scanner::new(limits, true);
        // 23 bytes each: two replies, each within its budget.
        s.feed(b"*2\r\n$4\r\nabcd\r\n$3\r\nxyz\r\n").unwrap();
        s.feed(b"*2\r\n$4\r\nabcd\r\n$3\r\nxyz\r\n").unwrap();
        // A status line that goes past it, byte by byte.
        let mut t = Scanner::new(limits, true);
        let long = b"+0123456789012345678901234\r\n";
        assert_eq!(
            long.iter().try_for_each(|b| t.feed(&[*b])),
            Err(Violation::ReplyTooLarge)
        );
        // A bulk string announced past it, before its bytes.
        let mut u = Scanner::new(limits, true);
        assert_eq!(u.feed(b"*2\r\n$14\r\n"), Err(Violation::ReplyTooLarge));
        let mut v = Scanner::new(limits, true);
        assert!(v.feed(b"*2\r\n$13\r\n").is_ok());
    }

    #[test]
    fn element_budget_is_per_reply() {
        let limits = RespLimits {
            max_elements: 4,
            ..RESP_LIMITS
        };
        let mut s = Scanner::new(limits, true);
        // Two replies of four elements each: each within its budget.
        s.feed(b"*2\r\n*2\r\n:1\r\n:2\r\n:3\r\n").unwrap();
        s.feed(b"*4\r\n:1\r\n:2\r\n:3\r\n:4\r\n").unwrap();
        assert_eq!(s.feed(b"*3\r\n*2\r\n"), Err(Violation::TooManyElements));
    }

    #[tokio::test]
    async fn guard_passes_replies_through_and_cuts_on_a_violation() {
        let (client, mut server) = tokio::io::duplex(1024);
        let (mut guard, report) = RespGuard::new(client, true, RESP_LIMITS);
        server.write_all(b"*1\r\n$3\r\nabc\r\n").await.unwrap();
        let mut got = [0u8; 13];
        guard.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"*1\r\n$3\r\nabc\r\n");
        // Writes go through untouched.
        guard.write_all(b"PING\r\n").await.unwrap();
        let mut sent = [0u8; 6];
        server.read_exact(&mut sent).await.unwrap();
        assert_eq!(&sent, b"PING\r\n");

        server.write_all(b"+OK\r\n*2147483648\r\n").await.unwrap();
        let mut buf = Vec::new();
        let e = guard.read_to_end(&mut buf).await.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::ConnectionAborted);
        assert_eq!(
            e.to_string(),
            Violation::TooManyElements.message(&RESP_LIMITS)
        );
        assert_eq!(report.message(), Some(e.to_string()));
        assert_eq!(report.violation(), Some(Violation::TooManyElements));
        // Nothing of the read that broke the rules got through, and the stream stays cut.
        assert!(buf.is_empty(), "{buf:?}");
        server.write_all(b"+OK\r\n").await.unwrap();
        assert!(guard.read(&mut [0u8; 8]).await.is_err());
    }

    fn require() -> Arc<ClientConfig> {
        rustls_client_config(&SslConfig {
            mode: SslMode::Require,
            ..Default::default()
        })
        .unwrap()
        .unwrap()
    }

    /// A TLS client against a server that is not TLS: a plain Redis reply, a closed
    /// connection, or silence (a plain Redis waits for the end of a line).
    #[tokio::test(start_paused = true)]
    async fn tls_to_a_plain_server_is_explained() {
        let replies: [Option<&'static [u8]>; 3] = [
            Some(b"-ERR Protocol error: unbalanced quotes\r\n"),
            Some(b""),
            None,
        ];
        for answer in replies {
            let (client, mut server) = tokio::io::duplex(64 * 1024);
            let (first, first_byte) = tokio::sync::oneshot::channel();
            let serve = tokio::spawn(async move {
                let mut hello = [0u8; 5];
                server.read_exact(&mut hello).await.unwrap();
                let _ = first.send(hello[0]);
                match answer {
                    Some([]) => drop(server),
                    Some(b) => {
                        server.write_all(b).await.unwrap();
                        std::future::pending::<()>().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            });
            let start = tokio::time::Instant::now();
            let e = over_tls(Box::new(client), require(), "redis.example")
                .await
                .err()
                .unwrap();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Connection, NO_TLS_ANSWER),
                "{answer:?}"
            );
            assert!(start.elapsed() <= TLS_TIMEOUT);
            assert_eq!(
                first_byte.await.unwrap(),
                0x16,
                "a TLS ClientHello, nothing else"
            );
            serve.abort();
        }
    }

    #[tokio::test]
    async fn a_name_tls_cannot_check_is_invalid() {
        let (client, _server) = tokio::io::duplex(1024);
        let e = over_tls(Box::new(client), require(), "bad name!")
            .await
            .err()
            .unwrap();
        assert_eq!(e.kind, ErrorKind::Invalid);
    }

    #[tokio::test]
    async fn prefer_and_unix_sockets_are_refused_before_dialing() {
        let mut p = ConnectParams {
            kind: DriverKind::Redis,
            host: "127.0.0.1".into(),
            port: 1,
            user: String::new(),
            password: None,
            database: None,
            sqlite_path: None,
            ssl: SslConfig {
                mode: SslMode::Prefer,
                ..Default::default()
            },
            tunnel: None,
            mongo: None,
            traffic: None,
        };
        let e = open(&p).await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        p.ssl.mode = SslMode::Disable;
        p.host = "/run/redis/redis.sock".into();
        let e = open(&p).await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        assert!(e.message.contains("Unix socket"), "{}", e.message);
    }

    /// #709: the stream says what it negotiated. `Disable` is clear text, from the plain
    /// stream actually opened (a listener that never speaks: no handshake to wait for).
    #[tokio::test]
    async fn a_plain_stream_reports_clear_text() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p = ConnectParams {
            kind: DriverKind::Redis,
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            user: String::new(),
            password: None,
            database: None,
            sqlite_path: None,
            ssl: SslConfig {
                mode: SslMode::Disable,
                ..Default::default()
            },
            tunnel: None,
            mongo: None,
            traffic: None,
        };
        let opened = open(&p).await.unwrap();
        assert_eq!(opened.tls, TlsState::Off);
    }
}
