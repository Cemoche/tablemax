//! PostgreSQL driver on `tokio-postgres`, TLS through `tokio-postgres-rustls`.
//!
//! TLS: `Disable` connects with `NoTls`; `Prefer` lets the server decline TLS; every other
//! mode requires it, the certificate checks living in the rustls config (see `tls`).
//! `host` is always the TLS/display name. The cancel token reuses the same TLS connector,
//! and a session that negotiated TLS sends its cancel requests over TLS only, whatever its
//! mode (#664, [`TlsOnly`]): a `Prefer` session's cancel never falls back to clear text.
//!
//! Routed connection (`ConnectParams::route`): through an SSH tunnel (#151), or direct
//! with its bytes counted (#112), the driver does not let tokio-postgres dial. It takes
//! the stream from the route (an SSH channel, or a TCP stream the app opened), which
//! counts its bytes, and hands it to `Config::connect_raw`; cancel requests take a stream
//! of their own the same way (`CancelToken::cancel_query_raw`), over TCP to the address
//! the session reached (not a new resolution, which could pick another server behind
//! round-robin DNS). No listener is involved: nothing on this machine can join in.
//!
//! Cancel requests (#45): the server reads one on a connection of its own, signals the
//! backend, then closes that connection. `cancel()` returns only once it has closed
//! ([`UntilClosed`], what libpq's `PQcancel` waits for too): a request still on its way when
//! `cancel()` returned would cancel whatever the session runs next (a grid commit). Every
//! route opens the cancel's stream in the driver ([`CancelTo`]): a routed one from its
//! route (through an SSH tunnel, a channel of its own; counted over TCP, a connection to
//! the address the session reached), an uncounted direct one to its host resolved again.
//! A Unix socket keeps tokio-postgres' own `cancel_query`, which returns once the request
//! is written.
//!
//! The `Client` is `&self`-usable: every call clones its handle out of a slot (a std mutex
//! held only for the clone), so `canceller()` works while `execute` is in flight. The
//! connection future runs on a tokio task; when it ends the session is flagged lost so
//! later calls fail fast with `ConnectionLost`. `close` empties the slot and cancels the
//! statement of a call still in flight: once the last call returns, tokio-postgres sends
//! Terminate and ends the connection (all within `CLOSE_GRACE`, then the socket is dropped).
//!
//! Result decoding: the statement is `prepare`d only to learn the column types (OIDs),
//! then run through `simple_query_raw` (text protocol, streamed so at most
//! `MAX_RESULT_ROWS` rows are kept; the rest is drained and the set marked
//! `truncated`). Every value therefore arrives in PostgreSQL's own canonical text form (exact `numeric`, jsonb with its canonical
//! spacing, uuid/inet/enum/array/interval as the server prints them) and is re-typed
//! from the column OID by `cell_from_text`. This avoids per-type binary decoders and
//! any precision loss. `simple_query` also reports the command's row count, which
//! gives `rows_affected` for statements without columns. If `prepare` fails for a
//! statement that cannot be prepared, we fall back to `simple_query` alone and all
//! values come back as Text/Null. The columns are the server's own description of the
//! rows whenever `prepare` gives none: the fallback (an empty result keeps its columns)
//! and a statement prepared without columns that still sends rows (a `DO ALSO SELECT` rule;
//! `execute` then reports the command's row count too). Only the first result set of a
//! statement is kept (rules can add more), its rows typed by `prepare` when it describes
//! the same columns.
//!
//! bytea: the session asks for hex output at connect, but the user can change
//! `bytea_output` (SET, or RESET ALL / DISCARD ALL back to a database or role default),
//! so the escape format is decoded too (`decode_bytea_escape`).
//!
//! Parameterized statements (`query`) need the extended protocol, whose rows tokio-postgres
//! always requests in binary. To keep the same canonical text (and the same decoder), the
//! statement is prepared to learn its columns, then wrapped so the server renders every
//! value with its type's output function: `WITH q(c1, ..) AS (<sql>) SELECT CASE WHEN
//! pg_catalog.num_nulls(q.c1) = 0 THEN pg_catalog.format('%s', q.c1) END, .. FROM q` (`format('%s')` calls the
//! output function; `num_nulls` keeps NULL apart from an all-NULL composite).
//! A statement without parameters takes the simple-query path above instead.
//!
//! Row changes (`apply`) run `BEGIN` (with `SET LOCAL lock_timeout`, see
//! `dml::apply_lock_timeout_secs`), each statement through `execute_raw` (its row count),
//! then `COMMIT` (or `ROLLBACK`). The `Client` pipelines concurrent calls on one
//! connection, so a page fetch issued meanwhile would run inside the transaction: every
//! call takes `gate` shared, `apply` takes it exclusive for the whole transaction. So does
//! `query_cancellable`, while its cancel is armed: the cancel request reaches the server
//! for the backend, not for a statement, and must only meet that query.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use tokio_postgres::config::SslMode as PgSslMode;
use tokio_postgres::error::SqlState;
use tokio_postgres::tls::{MakeTlsConnect, TlsConnect};
use tokio_postgres::types::{ToSql, Type};
use tokio_postgres::{CancelToken, Client, Config, NoTls, SimpleQueryMessage, Socket};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres_rustls::MakeRustlsConnect;

use super::catalog::{Catalog, CatalogColumn, DbRoutine, RoutineKind, group_rows};
use super::dml::{self, ApplyOutcome};
use super::meta::{
    ColumnInfo, ForeignKeyInfo, IndexInfo, IndexOwner, IndexOwnerKind, TableInfo, derive_row_key,
    index_order,
    non_null_default, object_not_found,
};
use super::cancel::StatementCancel;
use super::query::{SqlParam, Statement};
use super::sql::qualified;
use super::tls::{
    SslMode, TlsState, certificate_error, rustls_client_config_async, tls_unavailable,
};
use super::{
    Canceller, ColumnMeta, ConnectParams, DbObject, Dialect, ObjectKind, ObjectRef, ResultSet,
    RowCount, Session, SessionBase, StatementOutcome,
};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::relay::{self, Route, ServerStream};
use crate::value::{
    CellValue, MAX_RESULT_ROWS, bytes_value, decimal_cell, decode_hex, float_value, int_value,
    json_cell, text_cell,
};

struct PgSession {
    /// `None` once closed. Calls clone the handle (see the module docs).
    client: Mutex<Option<Arc<Client>>>,
    cancel: CancelToken,
    /// The connector the session was opened with (`None` = `NoTls`), reused to cancel.
    tls: Option<MakeRustlsConnect>,
    /// Where cancel requests go.
    cancel_to: CancelTo,
    /// Cancel requests sent for this session by any of its cancellers (`close` included),
    /// each counted before it is sent: a statement refused as cancelled while this did not
    /// move was not cancelled by this side (#686).
    cancels: Arc<AtomicU64>,
    lost: Arc<AtomicBool>,
    conn_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    version: String,
    /// Shared by every call, exclusive during `apply` and `apply_ddl` (see the module docs).
    gate: tokio::sync::RwLock<()>,
    /// `ddl_context` and `apply_ddl` run (else `ddl::not_available`): the PostgreSQL arm of
    /// `structure_editing_ready`, or a test session ([`connect_postgres_editing_structure`]).
    structure_editing: bool,
    /// What the handshake negotiated (#612), see [`Watched`].
    tls_state: TlsState,
    /// `Session::server_identity`, read once at connect ([`read_server_identity`], #790).
    server: Option<String>,
}

struct PgCanceller {
    token: CancelToken,
    tls: Option<MakeRustlsConnect>,
    to: CancelTo,
    /// The session negotiated TLS: its cancel requests go over TLS only (#664).
    tls_only: bool,
    /// The session's [`PgSession::cancels`].
    sent: Arc<AtomicU64>,
}

/// Whether a session in `state` must send its cancel requests over TLS only (#664). The
/// cancel request carries the backend's pid and secret key; tokio-postgres opens its
/// connection with the session's SSL mode, so under `Prefer` it would go on in clear text
/// when the server (or anyone on the path) answers "N". A session that negotiated TLS,
/// whatever its mode, never lets that happen; a session in clear text keeps a clear cancel.
/// The verification level is the session's own: the cancel uses its connector and TLS name.
fn cancel_needs_tls(state: TlsState) -> bool {
    match state {
        TlsState::Unverified | TlsState::VerifiedCa | TlsState::Verified => true,
        TlsState::Off | TlsState::Unknown | TlsState::NotApplicable => false,
    }
}

/// The text of a cancel refused because the server did not accept TLS on its connection.
const CANCEL_NEEDS_TLS: &str = "cancel request not sent: the server did not accept TLS on \
     the cancel connection and this session is encrypted; the statement is still running";

/// The SSL request (length 8, code 80877103), the only bytes a TLS-only cancel connection
/// may send before the server agreed to TLS.
const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f];

/// Where a TLS-only cancel connection stands ([`TlsOnly`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TlsPhase {
    /// This many bytes of the SSL request written.
    Request(usize),
    /// The SSL request is written: the server's one-byte answer comes next.
    Answer,
    /// The server answered "S": the TLS handshake and the request run over TLS.
    Tls,
}

/// A cancel connection's stream that refuses to carry anything in clear text but the SSL
/// request: tokio-postgres' `CancelToken` keeps the session's SSL mode (no way to change
/// it), so under `Prefer` an "N" answer would make it write the cancel request in clear.
/// Here that answer fails the read, so the request is never written. Every other byte goes
/// through the TLS session that rustls runs over this stream.
struct TlsOnly<S> {
    io: S,
    phase: TlsPhase,
}

fn tls_refused() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::ConnectionRefused, CANCEL_NEEDS_TLS)
}

impl<S> TlsOnly<S> {
    fn new(io: S) -> Self {
        TlsOnly {
            io,
            phase: TlsPhase::Request(0),
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for TlsOnly<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.phase {
            TlsPhase::Tls => Pin::new(&mut self.io).poll_read(cx, buf),
            TlsPhase::Request(_) => Poll::Ready(Err(tls_refused())),
            TlsPhase::Answer => {
                if buf.remaining() == 0 {
                    return Poll::Ready(Ok(()));
                }
                // One byte only: nothing past the answer is read in clear text.
                let mut byte = [0u8; 1];
                let mut one = ReadBuf::new(&mut byte);
                ready!(Pin::new(&mut self.io).poll_read(cx, &mut one))?;
                match one.filled() {
                    // The peer closed instead of agreeing to TLS: same meaning, same text,
                    // as an "N" answer.
                    [] => Poll::Ready(Err(tls_refused())),
                    [b'S'] => {
                        self.phase = TlsPhase::Tls;
                        buf.put_slice(&byte);
                        Poll::Ready(Ok(()))
                    }
                    _ => Poll::Ready(Err(tls_refused())),
                }
            }
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for TlsOnly<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.phase {
            TlsPhase::Tls => Pin::new(&mut self.io).poll_write(cx, buf),
            TlsPhase::Answer => Poll::Ready(Err(tls_refused())),
            TlsPhase::Request(done) => {
                let want = &SSL_REQUEST[done..];
                let len = buf.len().min(want.len());
                if buf[..len] != want[..len] {
                    return Poll::Ready(Err(tls_refused()));
                }
                let n = ready!(Pin::new(&mut self.io).poll_write(cx, &buf[..len]))?;
                let done = done + n;
                self.phase = if done == SSL_REQUEST.len() {
                    TlsPhase::Answer
                } else {
                    TlsPhase::Request(done)
                };
                Poll::Ready(Ok(n))
            }
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// A cancel connection's stream: as opened, or [`TlsOnly`].
enum CancelStream<S> {
    Any(S),
    TlsOnly(TlsOnly<S>),
}

impl<S: AsyncRead + Unpin> AsyncRead for CancelStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            CancelStream::Any(s) => Pin::new(s).poll_read(cx, buf),
            CancelStream::TlsOnly(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for CancelStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            CancelStream::Any(s) => Pin::new(s).poll_write(cx, buf),
            CancelStream::TlsOnly(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            CancelStream::Any(s) => Pin::new(s).poll_flush(cx),
            CancelStream::TlsOnly(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            CancelStream::Any(s) => Pin::new(s).poll_shutdown(cx),
            CancelStream::TlsOnly(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// Where a session's cancel requests go (see the module docs).
#[derive(Clone)]
enum CancelTo {
    /// The session took its stream from a route (an SSH channel, or a counted TCP
    /// connection): the cancel request takes a stream of its own from the same route.
    Routed(RoutedCancel),
    /// A direct connection that is not counted (a connection test): `host` resolved again.
    Resolve { host: String, port: u16 },
    /// A Unix socket (`host` is a directory): tokio-postgres' own cancel, which does not
    /// wait for the server.
    Socket,
}

/// How long a cancel request may take, connection and server reply included.
const CANCEL_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// `ROLLBACK`s a call sends at most to end its transaction before it drops the connection
/// (`PgSession::rollback`). A cancel signal that reaches the backend while it waits for the
/// next command is discarded; a `ROLLBACK` is refused (57014) only when the signal is
/// delivered while that `ROLLBACK` is running, and the transaction then stays open on a
/// link that works. Up to PostgreSQL 17 one cancel request sends two signals (the
/// backend's pid, then its process group), so one request can refuse two statements in a
/// row when the signals straddle a statement boundary (PostgreSQL 18 sends a single signal
/// to the process group). Callers re-send cancels until the call returns (the manager
/// every `CANCEL_RESEND_INTERVAL`), so two refusals in a row happen on a busy server
/// (#676). The bound only stops a server that refuses every one (a statement timeout
/// shorter than the `ROLLBACK` itself).
pub const ROLLBACK_ATTEMPTS: usize = 8;

/// A cancel request's stream. Shutting it down (the last step of `cancel_query_raw`, after
/// the request is written; with TLS, after the close_notify) also reads until the server
/// closes the connection, which it does once it has signalled the backend.
struct UntilClosed<S> {
    io: S,
    write_shut: bool,
}

impl<S: AsyncRead + Unpin> AsyncRead for UntilClosed<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for UntilClosed<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        if !self.write_shut {
            // The request is written and flushed by now: a failure here (the server closed
            // first) is read below as the close it is.
            let _ = ready!(Pin::new(&mut self.io).poll_shutdown(cx));
            self.write_shut = true;
        }
        let mut scratch = [0u8; 256];
        loop {
            let mut buf = ReadBuf::new(&mut scratch);
            match ready!(Pin::new(&mut self.io).poll_read(cx, &mut buf)) {
                Ok(()) if buf.filled().is_empty() => return Poll::Ready(Ok(())),
                // Whatever the server sent (TLS records): not ours to read.
                Ok(()) => {}
                // Reset: closed as well.
                Err(_) => return Poll::Ready(Ok(())),
            }
        }
    }
}

/// Where a routed session's cancel requests go: over TCP, the server address the session
/// itself reached (`None` through a tunnel), `route.host` staying the TLS name.
#[derive(Clone)]
struct RoutedCancel {
    route: Route,
    addr: Option<std::net::SocketAddr>,
}

#[async_trait]
impl Canceller for PgCanceller {
    async fn cancel(&self) -> AppResult<()> {
        // Before the request leaves: a statement it refuses fails after this is seen.
        self.sent.fetch_add(1, Ordering::SeqCst);
        let request = async {
            match &self.to {
                // Through an SSH tunnel this is a channel of its own: no local port.
                CancelTo::Routed(c) => {
                    let stream = c.route.connect_again(c.addr).await?;
                    self.send_on(stream, &c.route.host).await
                }
                CancelTo::Resolve { host, port } => {
                    self.send_on(relay::connect_server(host, *port).await?, host)
                        .await
                }
                // Unreachable today: the client crate cannot do TLS on a Unix socket, so a
                // session there is never encrypted. Kept (failing closed) as a guard against
                // a future change, not for a reachable case: tokio-postgres' own cancel
                // cannot be held to TLS.
                CancelTo::Socket if self.tls_only => {
                    Err(AppError::new(ErrorKind::Connection, CANCEL_NEEDS_TLS))
                }
                CancelTo::Socket => {
                    let sent = match &self.tls {
                        Some(tls) => self.token.cancel_query(tls.clone()).await,
                        None => self.token.cancel_query(NoTls).await,
                    };
                    sent.map_err(cancel_failed)
                }
            }
        };
        tokio::time::timeout(CANCEL_REQUEST_TIMEOUT, request)
            .await
            .map_err(|_| AppError::new(ErrorKind::Connection, "cancel request timed out"))?
    }
}

impl PgCanceller {
    /// Sends the cancel request on `stream` (TLS with the session's connector, `host` the
    /// server name; TLS only when the session negotiated it, [`TlsOnly`]) and returns once
    /// the server has closed it ([`UntilClosed`]).
    async fn send_on<S>(&self, stream: S, host: &str) -> AppResult<()>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let tls_only = self.tls_only;
        if tls_only && self.tls.is_none() {
            // Encrypted without a connector cannot be: refused rather than sent in clear.
            return Err(AppError::new(ErrorKind::Connection, CANCEL_NEEDS_TLS));
        }
        let stream = UntilClosed {
            io: if tls_only {
                CancelStream::TlsOnly(TlsOnly::new(stream))
            } else {
                CancelStream::Any(stream)
            },
            write_shut: false,
        };
        let sent = match &self.tls {
            Some(tls) => {
                let tls = MakeTlsConnect::<UntilClosed<CancelStream<S>>>::make_tls_connect(
                    &mut tls.clone(),
                    host,
                )
                .unwrap_or_else(|never| match never {});
                self.token.cancel_query_raw(stream, tls).await
            }
            None => self.token.cancel_query_raw(stream, NoTls).await,
        };
        sent.map_err(|e| {
            if tls_only && refused_by_guard(&e) {
                AppError::new(ErrorKind::Connection, CANCEL_NEEDS_TLS)
            } else {
                cancel_failed(e)
            }
        })
    }
}

/// The cancel failed because [`TlsOnly`] refused to go on without TLS.
fn refused_by_guard(e: &tokio_postgres::Error) -> bool {
    let mut cause = std::error::Error::source(e);
    while let Some(c) = cause {
        if c.downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::ConnectionRefused)
            && c.to_string() == CANCEL_NEEDS_TLS
        {
            return true;
        }
        cause = c.source();
    }
    false
}

fn cancel_failed(e: tokio_postgres::Error) -> AppError {
    AppError::new(ErrorKind::Connection, with_causes(&e))
}

/// Where a server error was met: a connection exception (class 08) is a failed attempt
/// while connecting, and a link gone on an open session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Connect,
    Live,
}

/// The kind of a server error, from its SQLSTATE alone: the message follows the server's
/// `lc_messages` and may be in any language (#441). The kinds are the ones the MySQL /
/// MariaDB driver gives the same situations:
/// - 28P01 invalid password: `Auth` (the login prompt);
/// - 28000 invalid authorization: while connecting `Connection`, on an open session
///   `Query`. The server's access rules refused the login (pg_hba.conf: no entry, a
///   `reject` line, a required client certificate; a role that may not log in), which no
///   password fixes (#717). The same code for a failed authentication method (LDAP, PAM…)
///   is told apart by its routine: [`server_kind`];
/// - 57014 query canceled (a cancel request or `statement_timeout`): `Cancelled`;
/// - 3D000 unknown database: `NotFound`;
/// - 57P01 admin shutdown, 57P02 crash shutdown, 57P05 idle session timeout, 25P03 idle in
///   transaction timeout, class 08 connection exception: while connecting, class 08 is
///   `Connection` and the others `ConnectionLost`; on an open session they are
///   `ConnectionLost` only when the error ends the session, that is its severity is FATAL
///   or PANIC (like MySQL's 1053 / 4031). The server also sends these codes as a plain
///   ERROR on a healthy session (`postgres_fdw` / `dblink` failing to reach a remote
///   server, a bind error 08P01): that stays `Query`, with the server's text. `severity`
///   is the non-localised `V` field (`DbError::parsed_severity`, PostgreSQL 9.6+); the `S`
///   field is translated by the server, so it is not read. With no `V` field (older
///   servers) the severity is unknown: 57P01 / 57P02, which were `ConnectionLost` before
///   #441, keep that, and the other codes are `Query`;
/// - 53300 too many connections, 57P03 cannot connect now (only met while connecting):
///   `Connection`;
/// - everything else, `Query`: 42501 insufficient privilege (as MySQL's 1142: `Auth` would
///   read as a refused login), class 23 integrity violations, 42P01 / 42703 / 3F000 /
///   42704 undefined objects in a user's statement (as MySQL's 1146 / 1054; the catalog
///   reads make them `NotFound`, [`map_catalog_err`]), 42601 syntax error, 40001 / 40P01
///   serialization failure and deadlock, 55P03 lock not available, 25006 read-only
///   transaction. The backend reads those from `AppError::sqlstate`.
fn kind_of(code: &SqlState, severity: Option<Severity>, phase: Phase) -> ErrorKind {
    let ends_session = matches!(severity, Some(Severity::Fatal | Severity::Panic));
    let one_of = |codes: &[SqlState]| codes.contains(code);
    if *code == SqlState::INVALID_PASSWORD {
        ErrorKind::Auth
    } else if *code == SqlState::INVALID_AUTHORIZATION_SPECIFICATION {
        match phase {
            Phase::Connect => ErrorKind::Connection,
            Phase::Live => ErrorKind::Query,
        }
    } else if *code == SqlState::QUERY_CANCELED {
        ErrorKind::Cancelled
    } else if *code == SqlState::INVALID_CATALOG_NAME {
        ErrorKind::NotFound
    } else if one_of(&[SqlState::ADMIN_SHUTDOWN, SqlState::CRASH_SHUTDOWN]) {
        // `ConnectionLost` before #441 whatever the severity: kept when it is unknown.
        if ends_session || severity.is_none() || phase == Phase::Connect {
            ErrorKind::ConnectionLost
        } else {
            ErrorKind::Query
        }
    } else if one_of(&[
        SqlState::IDLE_SESSION_TIMEOUT,
        SqlState::IDLE_IN_TRANSACTION_SESSION_TIMEOUT,
    ]) {
        if ends_session || phase == Phase::Connect {
            ErrorKind::ConnectionLost
        } else {
            ErrorKind::Query
        }
    } else if code.code().starts_with("08") {
        match phase {
            Phase::Connect => ErrorKind::Connection,
            Phase::Live if ends_session => ErrorKind::ConnectionLost,
            Phase::Live => ErrorKind::Query,
        }
    } else if one_of(&[SqlState::TOO_MANY_CONNECTIONS, SqlState::CANNOT_CONNECT_NOW]) {
        ErrorKind::Connection
    } else {
        ErrorKind::Query
    }
}

/// The server routine that reports a failed authentication method (`auth.c`). For a
/// password check (scram-sha-256, md5, password) it raises 28P01; for the others 28000:
/// LDAP, RADIUS, PAM and BSD check a password the user typed, so asking again may help;
/// peer, ident, cert and GSSAPI cannot be told apart from those by code or routine and are
/// asked again too, as before #717.
const AUTH_FAILED_ROUTINE: &str = "auth_failed";

/// The server routine that applies the access rules before any password exchange: no
/// pg_hba.conf entry, a `reject` line, a client certificate a rule requires (28000).
const ACCESS_RULES_ROUTINE: &str = "ClientAuthentication";

/// Added to the server's text of a refusal by [`ACCESS_RULES_ROUTINE`]. The server's text
/// already names the host it saw, the user, the database and the encryption (no secret).
const ACCESS_RULES_HINT: &str = "refused by the server's access rules (pg_hba.conf), not a \
     password: a rule there must allow this host, user, database and encryption (TLS)";

/// [`kind_of`], plus the one case its code cannot settle: a 28000 from
/// [`AUTH_FAILED_ROUTINE`] is a login a password may fix, `Auth`. Routines are source
/// names the server never translates (as [`is_multiple_commands`] reads them).
fn server_kind(
    code: &SqlState,
    severity: Option<Severity>,
    routine: Option<&str>,
    phase: Phase,
) -> ErrorKind {
    if *code == SqlState::INVALID_AUTHORIZATION_SPECIFICATION && routine == Some(AUTH_FAILED_ROUTINE)
    {
        ErrorKind::Auth
    } else {
        kind_of(code, severity, phase)
    }
}

/// The text of a server error: the server's message, plus what to check when the access
/// rules refused the login (in any language: the hint follows the routine).
fn login_text(code: &SqlState, routine: Option<&str>, message: &str) -> String {
    if *code == SqlState::INVALID_AUTHORIZATION_SPECIFICATION && routine == Some(ACCESS_RULES_ROUTINE)
    {
        format!("{message} ({ACCESS_RULES_HINT})")
    } else {
        message.to_string()
    }
}

/// Maps a server error; `None` when the error did not come from the server. The text is
/// the server's message as it sent it ([`login_text`]); the SQLSTATE stays in the backend.
fn map_db_error(e: &tokio_postgres::Error, phase: Phase) -> Option<AppError> {
    let db = e.as_db_error()?;
    let code = db.code();
    let kind = server_kind(code, db.parsed_severity(), db.routine(), phase);
    Some(AppError::new(kind, login_text(code, db.routine(), db.message())).with_sqlstate(code.code()))
}

/// The server routine that refuses several statements in one `Parse` message.
const PARSE_ROUTINE: &str = "exec_parse_message";

/// `prepare` refused several statements (nothing ran). The server gives that refusal the
/// SQLSTATE of any syntax error (42601) and no position: what tells it apart is the routine
/// that raised it, a source name the server never translates (its message is translated).
/// A server that does not send the routine gets the plain syntax error.
fn is_multiple_commands(code: &SqlState, routine: Option<&str>) -> bool {
    *code == SqlState::SYNTAX_ERROR && routine == Some(PARSE_ROUTINE)
}

/// [`is_multiple_commands`] of a driver error.
fn multiple_commands(e: &tokio_postgres::Error) -> bool {
    e.as_db_error()
        .is_some_and(|db| is_multiple_commands(db.code(), db.routine()))
}

/// `e` followed by its sources: tokio-postgres' own message omits the cause (e.g. which
/// certificate check failed during the TLS handshake).
fn with_causes(e: &tokio_postgres::Error) -> String {
    let mut msg = e.to_string();
    let mut cause = std::error::Error::source(e);
    while let Some(c) = cause {
        msg.push_str(": ");
        msg.push_str(&c.to_string());
        cause = c.source();
    }
    msg
}

/// tokio-postgres' text when the server answers "N" to the SSL request while the mode
/// requires TLS: it has no typed value for it (a private error kind holding this text), so
/// the text is matched, whole, on the error's direct cause (tested against a server that
/// answers "N", `tests/tls_errors.rs`).
const PG_NO_TLS: &str = "server does not support TLS";

/// The server answered "N" to the SSL request (see [`PG_NO_TLS`]).
fn refused_tls(e: &tokio_postgres::Error) -> bool {
    e.as_db_error().is_none()
        && std::error::Error::source(e).is_some_and(|cause| cause.to_string() == PG_NO_TLS)
}

fn map_connect_err(e: tokio_postgres::Error) -> AppError {
    map_db_error(&e, Phase::Connect)
        .or_else(|| certificate_error(&e))
        .or_else(|| refused_tls(&e).then(tls_unavailable))
        .unwrap_or_else(|| AppError::new(ErrorKind::Connection, with_causes(&e)))
}

/// Error during a call on a live session: a non-server error means the link is gone.
fn map_err(e: tokio_postgres::Error) -> AppError {
    map_db_error(&e, Phase::Live)
        .unwrap_or_else(|| AppError::new(ErrorKind::ConnectionLost, e.to_string()))
}

/// The SQLSTATEs of an object that does not exist (anymore) when a catalog read names it:
/// 42P01 undefined table, 3F000 invalid schema name, 42704 undefined object.
const MISSING_OBJECT: [SqlState; 3] = [
    SqlState::UNDEFINED_TABLE,
    SqlState::INVALID_SCHEMA_NAME,
    SqlState::UNDEFINED_OBJECT,
];

fn names_a_missing_object(code: Option<&SqlState>) -> bool {
    code.is_some_and(|c| MISSING_OBJECT.contains(c))
}

/// [`map_err`] for a catalog read (structure, DDL, sidebar lists): an object dropped
/// meanwhile is `NotFound`, the kind of every other missing object there, with the
/// server's message. A user's statement keeps `Query` for the same codes ([`kind_of`]).
fn map_catalog_err(e: tokio_postgres::Error) -> AppError {
    let code = e.code().cloned();
    catalog_kind(map_err(e), code.as_ref())
}

/// The `NotFound` rule of [`map_catalog_err`], on an already mapped error.
fn catalog_kind(err: AppError, code: Option<&SqlState>) -> AppError {
    if names_a_missing_object(code) {
        AppError { kind: ErrorKind::NotFound, ..err }
    } else {
        err
    }
}

/// [`map_catalog_err`] for a read about `obj`: a missing object is named like the
/// catalog lookups name it.
fn map_missing(e: tokio_postgres::Error, obj: &ObjectRef) -> AppError {
    if names_a_missing_object(e.code()) {
        object_not_found(obj.schema.as_deref().unwrap_or("public"), &obj.name)
    } else {
        map_err(e)
    }
}

/// Connects and drives the connection on a task that flags `lost` when it ends.
async fn open_client<T>(
    cfg: &Config,
    tls: T,
    lost: Arc<AtomicBool>,
) -> AppResult<(Client, tokio::task::JoinHandle<()>)>
where
    T: MakeTlsConnect<Socket>,
    T::Stream: Send + 'static,
{
    let (client, connection) = cfg.connect(tls).await.map_err(map_connect_err)?;
    let handle = tokio::spawn(async move {
        let _ = connection.await;
        lost.store(true, Ordering::SeqCst);
    });
    Ok((client, handle))
}

/// [`open_client`] on a stream of our own, taken from `route` (`connect_raw`): TLS (per
/// the config's SSL mode) runs over it with `route.host` as the server name. Also returns
/// where the session's cancel requests must go.
async fn open_routed_client<T>(
    cfg: &Config,
    route: &Route,
    mut tls: T,
    lost: Arc<AtomicBool>,
) -> AppResult<(Client, tokio::task::JoinHandle<()>, RoutedCancel)>
where
    T: MakeTlsConnect<ServerStream>,
    T::TlsConnect: Send,
    T::Stream: Send + 'static,
{
    let (stream, addr) = route.connect().await?;
    let tls = tls
        .make_tls_connect(&route.host)
        .map_err(|e| AppError::new(ErrorKind::Connection, e.into().to_string()))?;
    let (client, connection) = cfg
        .connect_raw(stream, tls)
        .await
        .map_err(map_connect_err)?;
    let handle = tokio::spawn(async move {
        let _ = connection.await;
        lost.store(true, Ordering::SeqCst);
    });
    let cancel = RoutedCancel {
        route: route.clone(),
        addr,
    };
    Ok((client, handle, cancel))
}

/// The TLS connector handed to tokio-postgres, which records whether the connection's TLS
/// handshake completed (#612). Under `Prefer`, a server that answers "N" to the SSL request
/// never reaches the connector (tokio-postgres goes on in clear text), so the flag stays
/// false. tokio-postgres makes one connector per connection attempt (each resolved
/// address in turn), which clears the flag: it tells about the attempt that opened.
#[derive(Clone)]
struct Watched<M> {
    inner: M,
    handshake: Arc<AtomicBool>,
}

impl<M> Watched<M> {
    fn new(inner: M) -> Self {
        Watched {
            inner,
            handshake: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl<S, M> MakeTlsConnect<S> for Watched<M>
where
    M: MakeTlsConnect<S>,
    WatchedConnect<M::TlsConnect>: TlsConnect<S, Stream = M::Stream>,
{
    type Stream = M::Stream;
    type TlsConnect = WatchedConnect<M::TlsConnect>;
    type Error = M::Error;

    fn make_tls_connect(&mut self, domain: &str) -> Result<Self::TlsConnect, Self::Error> {
        self.handshake.store(false, Ordering::SeqCst);
        Ok(WatchedConnect {
            inner: self.inner.make_tls_connect(domain)?,
            handshake: self.handshake.clone(),
        })
    }
}

/// One connection's connector of [`Watched`]: sets the flag once its handshake succeeded.
struct WatchedConnect<T> {
    inner: T,
    handshake: Arc<AtomicBool>,
}

impl<S, T> TlsConnect<S> for WatchedConnect<T>
where
    T: TlsConnect<S>,
    T::Future: Send + 'static,
    T::Stream: Send + 'static,
    T::Error: Send + 'static,
{
    type Stream = T::Stream;
    type Error = T::Error;
    type Future = Pin<Box<dyn Future<Output = Result<T::Stream, T::Error>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        let handshake = self.handshake;
        let connecting = self.inner.connect(stream);
        Box::pin(async move {
            let stream = connecting.await?;
            handshake.store(true, Ordering::SeqCst);
            Ok(stream)
        })
    }
}

fn pg_ssl_mode(mode: SslMode) -> PgSslMode {
    match mode {
        SslMode::Disable => PgSslMode::Disable,
        SslMode::Prefer => PgSslMode::Prefer,
        SslMode::Require | SslMode::VerifyCa | SslMode::VerifyFull => PgSslMode::Require,
    }
}

/// Bounds TCP connect, TLS, authentication and the session setup queries together: a
/// server (or tunnel) that accepts and never answers fails as Connection
/// "connection timed out" instead of hanging (tokio-postgres only bounds the TCP connect).
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long `close` takes at most: cancelling the calls in flight, then waiting for them
/// and the Terminate message, before it drops the socket.
const CLOSE_GRACE: Duration = Duration::from_secs(2);

struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            h.abort();
        }
    }
}

pub async fn connect_postgres(p: &ConnectParams) -> AppResult<Arc<dyn Session>> {
    let structure_editing = super::structure_editing_ready(super::DriverKind::Postgres);
    open_postgres(p, structure_editing, true).await
}

/// Tests only: [`connect_postgres`] with structure editing on, whatever
/// `structure_editing_ready` says, so the integration tests reach `ddl_context` and
/// `apply_ddl` before the PostgreSQL arm is turned on (by its own pull request, with the
/// interface). An explicit constructor, not a switch: nothing in the app calls it, every
/// session the manager opens goes through [`connect_postgres`].
#[doc(hidden)]
pub async fn connect_postgres_editing_structure(p: &ConnectParams) -> AppResult<Arc<dyn Session>> {
    open_postgres(p, true, true).await
}

/// Tests only: [`connect_postgres`] whose server identity is read as when the role may not
/// run `pg_control_system()` (the fallback of [`read_server_identity`], #790), without
/// revoking anything on the shared test server. Nothing in the app calls it.
#[doc(hidden)]
pub async fn connect_postgres_without_control_data(p: &ConnectParams) -> AppResult<Arc<dyn Session>> {
    let structure_editing = super::structure_editing_ready(super::DriverKind::Postgres);
    open_postgres(p, structure_editing, false).await
}

/// `control_data`: whether the server identity may come from `pg_control_system()` (false
/// only for [`connect_postgres_without_control_data`]).
async fn open_postgres(
    p: &ConnectParams,
    structure_editing: bool,
    control_data: bool,
) -> AppResult<Arc<dyn Session>> {
    let tls = rustls_client_config_async(&p.ssl)
        .await?
        .map(|c| MakeRustlsConnect::new(Arc::unwrap_or_clone(c)));
    let mut cfg = Config::new();
    cfg.host(&p.host)
        .user(&p.user)
        .port(p.port)
        // How the session shows in `pg_stat_activity` (the Process List reads it back).
        .application_name("TableMax")
        .ssl_mode(pg_ssl_mode(p.ssl.mode));
    if let Some(pw) = &p.password {
        cfg.password(pw);
    }
    if let Some(db) = &p.database {
        cfg.dbname(db);
    }
    // TCP connect only: the whole connect + startup is bounded by CONNECT_TIMEOUT below.
    cfg.connect_timeout(CONNECT_TIMEOUT);
    let lost = Arc::new(AtomicBool::new(false));
    let route = p.route();
    let watched = tls.clone().map(Watched::new);
    let opened = tokio::time::timeout(CONNECT_TIMEOUT, async {
        let (client, handle, cancel_to) = match (&route, &watched) {
            (Some(r), Some(tls)) => {
                let (c, h, to) = open_routed_client(&cfg, r, tls.clone(), lost.clone()).await?;
                (c, h, Some(to))
            }
            (Some(r), None) => {
                let (c, h, to) = open_routed_client(&cfg, r, NoTls, lost.clone()).await?;
                (c, h, Some(to))
            }
            (None, Some(tls)) => {
                let (c, h) = open_client(&cfg, tls.clone(), lost.clone()).await?;
                (c, h, None)
            }
            (None, None) => {
                let (c, h) = open_client(&cfg, NoTls, lost.clone()).await?;
                (c, h, None)
            }
        };
        // Stops the connection task if init fails or the deadline drops this future.
        let mut guard = AbortOnDrop(Some(handle));
        // The text decoders assume hex bytea output.
        client
            .batch_execute("SET bytea_output = 'hex'")
            .await
            .map_err(map_err)?;
        let row = client
            .query_one("SELECT pg_catalog.current_setting('server_version')", &[])
            .await
            .map_err(map_err)?;
        let server = read_server_identity(&client, control_data).await;
        let handle = guard.0.take().expect("connection task");
        Ok::<_, AppError>((client, handle, row.get::<_, String>(0), cancel_to, server))
    })
    .await;
    let (client, handle, version, routed_cancel, server) =
        opened.map_err(|_| AppError::new(ErrorKind::Connection, "connection timed out"))??;
    let cancel_to = match routed_cancel {
        Some(routed) => CancelTo::Routed(routed),
        None if p.host.starts_with('/') => CancelTo::Socket,
        None => CancelTo::Resolve {
            host: p.host.clone(),
            port: p.port,
        },
    };
    let cancel = client.cancel_token();
    let encrypted = watched.is_some_and(|w| w.handshake.load(Ordering::SeqCst));
    Ok(Arc::new(PgSession {
        client: Mutex::new(Some(Arc::new(client))),
        cancel,
        tls,
        cancel_to,
        cancels: Arc::new(AtomicU64::new(0)),
        lost,
        conn_task: Mutex::new(Some(handle)),
        version,
        gate: tokio::sync::RwLock::new(()),
        structure_editing,
        tls_state: TlsState::negotiated(p.ssl.mode, encrypted),
        server,
    }))
}

/// The server identity of a session (`Session::server_identity`, #790), read once at
/// connect, never failing it:
/// - `system_identifier` of `pg_control_system()` (PostgreSQL 9.6+): a 64-bit number drawn
///   by `initdb`, so another cluster (another host, a container replaced by a new
///   `initdb`) has another one. It is the same on every physical replica of a cluster
///   (streaming standbys, a promoted standby after a failover), and on a copy of the data
///   directory: those are not told apart. The function has no ACL in the catalog, so
///   every role may run it unless an administrator revoked it;
/// - else (revoked, older server, a PostgreSQL-compatible engine without it): the server's
///   start time (`pg_postmaster_start_time()`, as epoch seconds so the session time zone
///   does not change it) and the current database's oid, which every role may read. A
///   replaced server starts again, so it is seen; a restart of the same server is seen too
///   and refuses the commit (fail-closed), saying the server restarted or is another one
///   ([`dml::SERVER_RESTARTED`]);
/// - else `None`: tabs bound on such a session are only compared with sessions that read
///   none either (the saved connection's own target check, #768, still applies).
///
/// Failover: standbys share `system_identifier`, so a tab follows the primary to a promoted
/// standby (the same data lineage). A pooler that moves transactions between several
/// backend servers (pgbouncer in transaction mode over several hosts) is not seen: the
/// identity is read once, on whichever backend served the connect.
async fn read_server_identity(client: &Client, control_data: bool) -> Option<String> {
    let system = if control_data {
        client
            .query_one("SELECT system_identifier::pg_catalog.text FROM pg_catalog.pg_control_system()", &[])
            .await
            .ok()
            .and_then(|r| r.try_get::<_, Option<String>>(0).ok().flatten())
    } else {
        None
    };
    if let Some(id) = system {
        return Some(dml::server_identity_of(&format!("postgres:system:{id}")));
    }
    let row = client
        .query_one(
            "SELECT extract(epoch FROM pg_catalog.pg_postmaster_start_time())::pg_catalog.text, \
             (SELECT oid::pg_catalog.text FROM pg_catalog.pg_database \
             WHERE datname OPERATOR(pg_catalog.=) pg_catalog.current_database())",
            &[],
        )
        .await
        .ok()?;
    let started: Option<String> = row.try_get(0).ok().flatten();
    let database: Option<String> = row.try_get(1).ok().flatten();
    Some(dml::restart_bound_identity_of(&format!(
        "postgres:started:{}:{}",
        started?,
        database.unwrap_or_default()
    )))
}

/// What [`PgSession::run`] got back.
struct RunOutcome {
    result: Option<ResultSet>,
    /// The statement's row count (its CommandComplete).
    affected: u64,
    /// `prepare` described no result columns: a command, whose `affected` stands even
    /// next to rows a rule sent with it.
    command: bool,
}

impl PgSession {
    /// The client of a live session. A call keeps its clone until it returns, so the
    /// connection outlives a `close` issued meanwhile.
    fn client(&self) -> AppResult<Arc<Client>> {
        let client = self.client.lock().ok().and_then(|slot| slot.clone());
        match client {
            Some(c) if !self.lost.load(Ordering::SeqCst) && !c.is_closed() => Ok(c),
            _ => Err(AppError::new(ErrorKind::ConnectionLost, "connection lost")),
        }
    }

    /// `full` keeps text and JSON values whole. A client-side error is a lost link only
    /// when the client is closed ([`Self::map_live_err`]), as on the parameterized path.
    async fn run(&self, sql: &str, full: bool) -> AppResult<RunOutcome> {
        let client = self.client()?;
        let mut parse_err: Option<AppError> = None;
        let types: Option<Vec<(String, Type)>> = match client.prepare(sql).await {
            Ok(stmt) => Some(
                stmt.columns()
                    .iter()
                    .map(|c| (c.name().to_string(), c.type_().clone()))
                    .collect(),
            ),
            Err(e) => {
                if e.code() == Some(&SqlState::SYNTAX_ERROR) {
                    // 42601 never falls back: simple_query could only succeed here for
                    // multi-command input. Keyed on SQLSTATE and routine, so localized
                    // servers work; nothing has been executed.
                    return Err(if multiple_commands(&e) {
                        AppError::new(ErrorKind::Invalid, "execute accepts exactly one statement")
                    } else {
                        self.map_live_err(e)
                    });
                }
                let err = self.map_live_err(e);
                if matches!(err.kind, ErrorKind::Cancelled | ErrorKind::ConnectionLost) {
                    return Err(err);
                }
                parse_err = Some(err);
                None // fall back to the text protocol alone
            }
        };
        // Inside a transaction block the failed `prepare` aborted the transaction, so the
        // fallback can only answer 25P02 ("current transaction is aborted"): the error
        // `prepare` met (an unknown table, a typo) is the one to report.
        let map_err = |e: tokio_postgres::Error| match &parse_err {
            Some(first) if e.code() == Some(&SqlState::IN_FAILED_SQL_TRANSACTION) => {
                AppError::new(first.kind, first.message.clone())
            }
            _ => self.map_live_err(e),
        };
        // Streamed so memory stays bounded by MAX_RESULT_ROWS: rows past the cap are
        // read and discarded (the protocol must be drained to keep the session in sync);
        // a cancel still interrupts the server and surfaces as an error here.
        let stream = client.simple_query_raw(sql).await.map_err(&map_err)?;
        let mut stream = std::pin::pin!(stream);
        let mut rows: Vec<Vec<CellValue>> = Vec::new();
        // The first result set the server describes is kept. A rule can send more for the
        // same statement (each `DO ALSO SELECT`): drained, so every row kept has the
        // columns of its own set.
        let mut described: Option<Vec<String>> = None;
        let mut later_set = false;
        // `prepare`'s types describe the kept set (same columns), else values stay text.
        let mut typed: Option<&[(String, Type)]> = None;
        let mut affected = 0u64;
        let mut truncated = false;
        while let Some(m) = stream.next().await {
            match m.map_err(&map_err)? {
                SimpleQueryMessage::RowDescription(_) if described.is_some() => later_set = true,
                SimpleQueryMessage::RowDescription(cols) => {
                    let names: Vec<String> = cols.iter().map(|c| c.name().to_string()).collect();
                    typed = types.as_deref().filter(|t| {
                        t.len() == names.len() && t.iter().zip(&names).all(|((n, _), m)| n == m)
                    });
                    described = Some(names);
                }
                SimpleQueryMessage::Row(_) if later_set => {}
                SimpleQueryMessage::Row(_) if rows.len() == MAX_RESULT_ROWS => truncated = true,
                SimpleQueryMessage::Row(r) => {
                    let mut out = Vec::with_capacity(r.len());
                    for i in 0..r.len() {
                        let text = r.get(i);
                        let ty = typed.and_then(|t| t.get(i)).map(|(_, t)| t);
                        out.push(match text {
                            None => CellValue::Null,
                            Some(s) => cell_from_text(ty, s, full),
                        });
                    }
                    rows.push(out);
                }
                SimpleQueryMessage::CommandComplete(n) => affected = n,
                _ => {}
            }
        }
        // `prepare` described no columns: a command (INSERT…), whose row count stands
        // even when a rule sent rows with it.
        let command = types.as_ref().is_some_and(|t| t.is_empty());
        let columns = match (described, typed) {
            (Some(names), _) if names.is_empty() => None,
            (Some(_), Some(t)) => Some(column_metas(t)),
            // Not typed by `prepare` (it failed, or described other columns): the server's
            // own column names, untyped.
            (Some(names), None) => Some(
                names
                    .into_iter()
                    .map(|name| ColumnMeta {
                        name,
                        type_name: String::new(),
                    })
                    .collect(),
            ),
            (None, _) => types.as_deref().filter(|t| !t.is_empty()).map(column_metas),
        };
        Ok(RunOutcome {
            result: columns.map(|columns| ResultSet {
                columns,
                rows,
                truncated,
            }),
            affected,
            command,
        })
    }
}

impl PgSession {
    /// A call on a live session failed: a non-server error is a lost link only when the
    /// client is closed (a parameter the server would not accept fails client-side).
    fn map_live_err(&self, e: tokio_postgres::Error) -> AppError {
        match map_db_error(&e, Phase::Live) {
            Some(err) => err,
            None if self.client().is_err() => {
                AppError::new(ErrorKind::ConnectionLost, e.to_string())
            }
            None => AppError::new(ErrorKind::Query, with_causes(&e)),
        }
    }

    /// Runs a parameterized statement (see the module docs for the text wrapper); `full`
    /// keeps text and JSON values whole.
    async fn query_bound(&self, stmt: &Statement, full: bool) -> AppResult<ResultSet> {
        let client = self.client()?;
        let params = bound(stmt);
        let inner = client
            .prepare(&stmt.sql)
            .await
            .map_err(|e| self.map_live_err(e))?;
        let types: Vec<(String, Type)> = inner
            .columns()
            .iter()
            .map(|c| (c.name().to_string(), c.type_().clone()))
            .collect();
        if types.is_empty() {
            client
                .execute_raw(&inner, params)
                .await
                .map_err(|e| self.map_live_err(e))?;
            return Ok(ResultSet {
                columns: vec![],
                rows: vec![],
                truncated: false,
            });
        }
        let stream = client
            .query_raw(text_wrapper(&stmt.sql, types.len()).as_str(), params)
            .await
            .map_err(|e| self.map_live_err(e))?;
        let mut stream = std::pin::pin!(stream);
        let mut rows: Vec<Vec<CellValue>> = Vec::new();
        let mut truncated = false;
        while let Some(row) = stream.next().await {
            let row = row.map_err(|e| self.map_live_err(e))?;
            // Past the cap: drained so the session stays in sync (a cancel still lands).
            if rows.len() == MAX_RESULT_ROWS {
                truncated = true;
                continue;
            }
            let mut out = Vec::with_capacity(types.len());
            for (i, (_, ty)) in types.iter().enumerate() {
                let text: Option<&str> = row.try_get(i).map_err(|e| self.map_live_err(e))?;
                out.push(match text {
                    None => CellValue::Null,
                    Some(s) => cell_from_text(Some(ty), s, full),
                });
            }
            rows.push(out);
        }
        Ok(ResultSet {
            columns: column_metas(&types),
            rows,
            truncated,
        })
    }

    /// `query` / `query_full`: a statement without parameters takes the simple-query path
    /// (no text wrapper).
    async fn query_with(&self, stmt: &Statement, full: bool) -> AppResult<ResultSet> {
        let _gate = self.gate.read().await;
        self.query_held(stmt, full).await
    }

    /// [`Self::query_with`] under a gate the caller holds.
    async fn query_held(&self, stmt: &Statement, full: bool) -> AppResult<ResultSet> {
        if !stmt.params.is_empty() {
            return self.query_bound(stmt, full).await;
        }
        Ok(self
            .run(&stmt.sql, full)
            .await?
            .result
            .unwrap_or(ResultSet {
                columns: vec![],
                rows: vec![],
                truncated: false,
            }))
    }

    /// One statement of `apply`: the rows it touched.
    async fn apply_one(&self, client: &Client, stmt: &Statement) -> AppResult<u64> {
        client
            .execute_raw(stmt.sql.as_str(), bound(stmt))
            .await
            .map_err(|e| self.map_live_err(e))
    }

    /// `Session::apply_probed`, and with a `guard` `Session::apply_guarded`: the check
    /// ([`Self::check_table`]) is the transaction's first statement, before any change.
    async fn apply_checked(
        &self,
        stmts: &[Statement],
        expect_one: &[bool],
        probes: &[Option<Statement>],
        guard: Option<&dml::TableGuard>,
    ) -> AppResult<ApplyOutcome> {
        dml::check_apply_args(stmts, expect_one)?;
        let _gate = self.gate.write().await;

        let client = match self.client() {
            Ok(c) => c,
            // Found closed before anything was sent.
            Err(e) => return dml::lost_before_sending(e),
        };
        // The bound ends with the transaction (SET LOCAL).
        let begin = format!(
            "BEGIN; SET LOCAL lock_timeout = '{}s'",
            dml::apply_lock_timeout_secs()
        );
        if let Err(e) = client.batch_execute(&begin).await {
            let err = self.map_live_err(e);
            self.rollback(&client).await;
            // No change was sent yet.
            return dml::lost_before_sending(err);
        }
        if let Some(guard) = guard
            && let Err(e) = self.check_table(&client, guard).await
        {
            self.rollback(&client).await;
            // No change was sent yet.
            return dml::lost_before_sending(e);
        }
        let mut affected = Vec::with_capacity(stmts.len());
        for (i, stmt) in stmts.iter().enumerate() {
            let result = self.apply_one(&client, stmt).await;
            let probe = probes.get(i).and_then(Option::as_ref);
            let recorded = match probe.filter(|_| dml::untouched(expect_one[i], &result)) {
                Some(p) => {
                    let found = self.apply_one(&client, p).await.map(|n| n > 0);
                    dml::record_probed(i, expect_one[i], result, found, &mut affected)
                }
                None => dml::record(i, expect_one[i], result, &mut affected),
            };
            if let Err(halt) = recorded {
                self.rollback(&client).await;
                return halt.into_result();
            }
        }
        match client.batch_execute("COMMIT").await {
            Ok(()) => Ok(dml::applied(affected)),
            Err(e) => {
                let err = self.map_live_err(e);
                self.rollback(&client).await;
                dml::commit_failed(affected, err)
            }
        }
    }

    /// Inside the commit's transaction: `guard.object` is still the relation whose
    /// `pg_class.oid` and column list ([`table_identity_of`], #945) the tab read (#791),
    /// else `Invalid` ([`dml::TABLE_REPLACED`]). A
    /// statement naming the relation takes its `ACCESS SHARE` lock first, held until the
    /// transaction ends: a `DROP`, a rename or any other `ALTER` that needs `ACCESS
    /// EXCLUSIVE` waits for the commit from then on, and the oid read after it (catalog
    /// reads see what was committed before the lock was granted) is the one the changes will
    /// reach (a column renamed, retyped, added or dropped is refused). A relation gone by
    /// then is refused the same way. An oid is only reused after
    /// the server's 2^32 object ids wrap around; that is the one case it does not see.
    async fn check_table(&self, client: &Client, guard: &dml::TableGuard) -> AppResult<()> {
        let lock = format!(
            "SELECT FROM {} WHERE false",
            qualified(Dialect::Postgres, &guard.object)
        );
        if let Err(e) = client.batch_execute(&lock).await {
            if e.code() == Some(&SqlState::UNDEFINED_TABLE)
                || e.code() == Some(&SqlState::INVALID_SCHEMA_NAME)
            {
                return dml::check_identity(Dialect::Postgres, guard, self.server.as_deref(), None);
            }
            return Err(self.map_live_err(e));
        }
        let found: Option<u32> = client
            .query_opt(PG_IDENTITY, &[&guard.object.schema, &guard.object.name])
            .await
            .map_err(|e| self.map_live_err(e))?
            .map(|r| r.get(0));
        let found = match found {
            Some(oid) => Some(
                table_identity_of(client, oid)
                    .await
                    .map_err(|e| self.map_live_err(e))?,
            ),
            None => None,
        };
        dml::check_identity(Dialect::Postgres, guard, self.server.as_deref(), found.as_deref())
    }

    /// Ends the transaction a call opened. A `ROLLBACK` the server refused as cancelled
    /// (57014) left the transaction open on a link that works: it is sent again, up to
    /// [`ROLLBACK_ATTEMPTS`] in all; any other failure is retried once. An open transaction
    /// must never outlive the call: when no attempt got through, the connection is dropped
    /// (the server aborts the transaction) and the session reports `ConnectionLost` from
    /// then on.
    async fn rollback(&self, client: &Client) {
        let mut failed = 0;
        for _ in 0..ROLLBACK_ATTEMPTS {
            match client.batch_execute("ROLLBACK").await {
                Ok(()) => return,
                Err(_) if client.is_closed() => return,
                Err(e) if e.code() == Some(&SqlState::QUERY_CANCELED) => {}
                Err(_) => {
                    failed += 1;
                    if failed == 2 {
                        break;
                    }
                }
            }
        }
        self.drop_connection();
    }

    /// Ends the connection task (the server sees the socket close); later calls fail fast.
    fn drop_connection(&self) {
        self.lost.store(true, Ordering::SeqCst);
        drop(self.client.lock().ok().and_then(|mut slot| slot.take()));
        if let Some(h) = self.conn_task.lock().ok().and_then(|mut g| g.take()) {
            h.abort();
        }
    }
}

fn bound(stmt: &Statement) -> Vec<&(dyn ToSql + Sync)> {
    stmt.params
        .iter()
        .map(|p| match p {
            SqlParam::Text(s) => s as &(dyn ToSql + Sync),
            SqlParam::Bytes(b) => b as &(dyn ToSql + Sync),
        })
        .collect()
}

/// `sql`'s `n` columns, each rendered as text by its type's output function.
fn text_wrapper(sql: &str, n: usize) -> String {
    let aliases: Vec<String> = (1..=n).map(|i| format!("c{i}")).collect();
    let cells: Vec<String> = aliases
        .iter()
        .map(|c| format!("CASE WHEN pg_catalog.num_nulls(q.{c}) OPERATOR(pg_catalog.=) 0 THEN pg_catalog.format('%s', q.{c}) END"))
        .collect();
    // The outer query only projects: rows keep the inner ORDER BY (a plain subquery scan).
    // The SQL sits on its own lines so a trailing `--` comment cannot swallow the paren.
    format!(
        "WITH q({}) AS (\n{sql}\n) SELECT {} FROM q",
        aliases.join(", "),
        cells.join(", ")
    )
}

fn column_metas(types: &[(String, Type)]) -> Vec<ColumnMeta> {
    types
        .iter()
        .map(|(n, ty)| ColumnMeta {
            name: n.clone(),
            type_name: ty.name().to_string(),
        })
        .collect()
}

/// Re-types a PostgreSQL text-format value from its column type; `full` keeps text and
/// JSON whole.
fn cell_from_text(ty: Option<&Type>, s: &str, full: bool) -> CellValue {
    let text = || text_cell(s.to_string(), full);
    let Some(ty) = ty else {
        return text();
    };
    match *ty {
        Type::BOOL => match s {
            "t" => CellValue::Bool(true),
            "f" => CellValue::Bool(false),
            _ => text(),
        },
        Type::INT2 | Type::INT4 | Type::INT8 => {
            s.parse::<i64>().map(int_value).unwrap_or_else(|_| text())
        }
        Type::FLOAT4 | Type::FLOAT8 => s.parse::<f64>().map(float_value).unwrap_or_else(|_| text()),
        Type::NUMERIC => decimal_cell(s.to_string(), full),
        // Hex output (set at connect) is `\x` then the digits; escape output never starts
        // with `\x` (it doubles backslashes). Malformed: the raw text bytes.
        Type::BYTEA => match s.strip_prefix("\\x") {
            Some(hex) => decode_hex(hex),
            None => decode_bytea_escape(s),
        }
        .map_or_else(|| bytes_value(s.as_bytes()), |b| bytes_value(&b)),
        Type::JSON | Type::JSONB => json_cell(s.to_string(), full),
        Type::DATE
        | Type::TIME
        | Type::TIMETZ
        | Type::TIMESTAMP
        | Type::TIMESTAMPTZ
        | Type::INTERVAL => CellValue::Temporal(s.to_string()),
        _ => text(),
    }
}

/// Bytes from PostgreSQL's `escape` bytea output: `\\` is one backslash, `\` and three
/// octal digits one byte, any other byte itself. `None` when malformed.
fn decode_bytea_escape(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            out.push(b[i]);
            i += 1;
        } else if b.get(i + 1) == Some(&b'\\') {
            out.push(b'\\');
            i += 2;
        } else {
            let mut v: u16 = 0;
            for &d in b.get(i + 1..i + 4)? {
                if !(b'0'..=b'7').contains(&d) {
                    return None;
                }
                v = v * 8 + u16::from(d - b'0');
            }
            out.push(u8::try_from(v).ok()?);
            i += 4;
        }
    }
    Some(out)
}

/// A table or view found in the catalog.
struct PgRel {
    oid: u32,
    /// The schema holding the relation (the one the search path found for a name without one).
    schema: String,
    relkind: String,
    /// `schema.name`, each part quoted only when needed (server `quote_ident`).
    qualified: String,
}

/// One column with what both `table_info` and `table_ddl` need.
struct PgColumn {
    info: ColumnInfo,
    quoted: String,
    /// `a` (ALWAYS) / `d` (BY DEFAULT) identity, else empty.
    identity: String,
    /// `attgenerated`: `s` (STORED), `v` (VIRTUAL, PostgreSQL 18+), else empty.
    generated_kind: String,
    /// The generation expression of a generated column.
    generation: Option<String>,
    /// `quote_literal(comment)`.
    comment_literal: Option<String>,
}

/// `serial` / `bigserial` / `smallserial` for a column whose default is `nextval()` of a
/// sequence it owns (`owned` lists those columns' names); `None` otherwise.
fn serial_type(c: &PgColumn, owned: &[String]) -> Option<&'static str> {
    let nextval = c
        .info
        .default
        .as_deref()
        .is_some_and(|d| d.starts_with("nextval("));
    if !nextval || !owned.contains(&c.info.name) {
        return None;
    }
    match c.info.type_name.as_str() {
        "integer" => Some("serial"),
        "bigint" => Some("bigserial"),
        "smallint" => Some("smallserial"),
        _ => None,
    }
}

struct PgIndex {
    info: IndexInfo,
    partial: bool,
    /// `indisvalid AND indislive`: an invalid index (e.g. left by a failed
    /// `CREATE UNIQUE INDEX CONCURRENTLY`) does not enforce uniqueness.
    valid: bool,
    /// A key part is an expression (`indexprs`; INCLUDE columns cannot be one): its text
    /// in `columns` could match a column named like it, so it is never a row key.
    expression: bool,
    /// Backs a PRIMARY KEY / UNIQUE / EXCLUDE constraint (part of the constraint's DDL).
    constraint: bool,
}

/// What needs index `ix.indexrelid` (issue #639): one row of `kind` (`pg_constraint.contype`
/// `p`, `u`, `x` or `f`, or `I` for a parent index), `name`, and the `schema` and `rel` of
/// its table (both NULL for the index's own table). What blocks dropping the index or its
/// constraint first: the partitioned table's index it is attached to ("index … requires it",
/// also for a partition's copy of a primary key), then a foreign key of any table that
/// references it ("other objects depend on it", for `DROP INDEX` and `DROP CONSTRAINT`
/// alike; only the FK as declared, `conparentid = 0`, not its per-partition clones of a
/// partitioned referencing table), then its own constraint ("constraint … requires it").
/// Ties broken by name, schema and table: two reads give the same row (it is part of the
/// structure context `apply_ddl` compares).
/// The oid of a table, view or materialized view, found the way `relation` finds it: the
/// first part of the identity of `TableInfo` (#791, [`table_identity_of`]), read again by
/// [`PgSession::check_table`].
const PG_IDENTITY: &str = "SELECT c.oid FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) c.relnamespace \
     WHERE c.relname OPERATOR(pg_catalog.=) $2::pg_catalog.text \
     AND c.relkind OPERATOR(pg_catalog.=) ANY (ARRAY['r', 'p', 'v', 'm']::pg_catalog.\"char\"[]) \
     AND CASE WHEN $1::pg_catalog.text IS NULL THEN pg_catalog.pg_table_is_visible(c.oid) \
     ELSE n.nspname OPERATOR(pg_catalog.=) $1::pg_catalog.text END";

/// The live column list of the relation `$1` (an oid), in `attnum` order, dropped and
/// system columns left out: per column its name, type oid, typmod, not-null flag,
/// collation, identity and generation kinds, each `%L`-quoted or numeric so that no two
/// lists read the same. What a column rename, `ALTER COLUMN … TYPE`, `ADD` / `DROP COLUMN`,
/// `SET` / `DROP NOT NULL`, identity or generation change moves; not an index, a
/// constraint other than NOT NULL, a default, a rewrite (`relfilenode`) or statistics.
const PG_COLUMN_LIST: &str = "SELECT COALESCE(pg_catalog.string_agg(pg_catalog.format(\
     '%L %s %s %s %s %L %L', a.attname, a.atttypid, a.atttypmod, a.attnotnull, a.attcollation, \
     a.attidentity::pg_catalog.text, a.attgenerated::pg_catalog.text), ',' ORDER BY a.attnum), '') \
     FROM pg_catalog.pg_attribute a \
     WHERE a.attrelid OPERATOR(pg_catalog.=) $1::pg_catalog.oid \
     AND a.attnum OPERATOR(pg_catalog.>) 0 AND NOT a.attisdropped";

/// The table's own part of `TableInfo::identity` (#791, #945): `<oid>:<sha256>`, the
/// SHA-256 (hex) of its [`PG_COLUMN_LIST`]. An oid alone survives `ALTER TABLE`: two
/// columns swapped by renames would let a pending commit write the other column, or reach
/// the other row through its key. `table_info` reads it before the columns (a change
/// between them makes the metadata newer than the identity: the commit is refused, never
/// let through); [`PgSession::check_table`] reads it again after the table's lock.
async fn table_identity_of(client: &Client, oid: u32) -> Result<String, tokio_postgres::Error> {
    let list: String = client.query_one(PG_COLUMN_LIST, &[&oid]).await?.get(0);
    Ok(column_identity(oid, &list))
}

/// [`table_identity_of`] from the column list read.
fn column_identity(oid: u32, columns: &str) -> String {
    format!("{oid}:{}", dml::server_identity_of(columns))
}

const PG_INDEX_OWNER: &str = "SELECT o.kind, o.name, o.schema, o.rel FROM (\
     SELECT con.contype::pg_catalog.text AS kind, con.conname::pg_catalog.text AS name, \
       CASE WHEN con.conrelid OPERATOR(pg_catalog.<>) ix.indrelid \
         THEN cn.nspname::pg_catalog.text END AS schema, \
       CASE WHEN con.conrelid OPERATOR(pg_catalog.<>) ix.indrelid \
         THEN cr.relname::pg_catalog.text END AS rel, \
       CASE WHEN con.contype OPERATOR(pg_catalog.=) 'f' THEN 1 ELSE 2 END AS rank \
     FROM pg_catalog.pg_constraint con \
     JOIN pg_catalog.pg_class cr ON cr.oid OPERATOR(pg_catalog.=) con.conrelid \
     JOIN pg_catalog.pg_namespace cn ON cn.oid OPERATOR(pg_catalog.=) cr.relnamespace \
     WHERE con.conindid OPERATOR(pg_catalog.=) ix.indexrelid \
       AND (con.contype OPERATOR(pg_catalog.=) ANY (ARRAY['p', 'u', 'x']::pg_catalog.\"char\"[]) \
           AND con.conrelid OPERATOR(pg_catalog.=) ix.indrelid \
         OR con.contype OPERATOR(pg_catalog.=) 'f' AND con.conparentid OPERATOR(pg_catalog.=) 0) \
     UNION ALL \
     SELECT 'I', pi.relname::pg_catalog.text, pn.nspname::pg_catalog.text, \
       pr.relname::pg_catalog.text, 0 \
     FROM pg_catalog.pg_inherits inh \
     JOIN pg_catalog.pg_class pi ON pi.oid OPERATOR(pg_catalog.=) inh.inhparent \
     JOIN pg_catalog.pg_index pix ON pix.indexrelid OPERATOR(pg_catalog.=) pi.oid \
     JOIN pg_catalog.pg_class pr ON pr.oid OPERATOR(pg_catalog.=) pix.indrelid \
     JOIN pg_catalog.pg_namespace pn ON pn.oid OPERATOR(pg_catalog.=) pr.relnamespace \
     WHERE inh.inhrelid OPERATOR(pg_catalog.=) ix.indexrelid) o \
     ORDER BY o.rank, o.name, o.schema, o.rel LIMIT 1";

/// The [`IndexOwner`] of one row of [`PG_INDEX_OWNER`] (all `None`: nothing needs the index).
fn index_owner(
    kind: Option<String>,
    name: Option<String>,
    schema: Option<String>,
    rel: Option<String>,
) -> Option<IndexOwner> {
    let kind = match kind?.as_str() {
        "p" => IndexOwnerKind::PrimaryKey,
        "u" => IndexOwnerKind::Unique,
        "x" => IndexOwnerKind::Exclusion,
        "f" => IndexOwnerKind::ForeignKey,
        "I" => IndexOwnerKind::ParentIndex,
        _ => return None,
    };
    Some(IndexOwner {
        kind,
        name: name?,
        table: rel.map(|name| ObjectRef { schema, name }),
    })
}

/// Keeps a constraint unless it is a per-partition copy of one declared on this same
/// table (an FK to a partitioned table has one such row per referenced partition).
const PG_OWN_CONSTRAINT: &str = "NOT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint p \
     WHERE p.oid OPERATOR(pg_catalog.=) con.conparentid \
     AND p.conrelid OPERATOR(pg_catalog.=) con.conrelid)";

fn pg_action(code: &str) -> String {
    match code {
        "r" => "RESTRICT",
        "c" => "CASCADE",
        "n" => "SET NULL",
        "d" => "SET DEFAULT",
        _ => "NO ACTION",
    }
    .to_string()
}

/// The generation clause of a generated column's DDL: `VIRTUAL` for `attgenerated = 'v'`
/// (PostgreSQL 18+), `STORED` otherwise (`'s'`, the only kind before 18).
fn pg_generation_clause(kind: &str, expression: &str) -> String {
    let how = if kind == "v" { "VIRTUAL" } else { "STORED" };
    format!(" GENERATED ALWAYS AS ({expression}) {how}")
}

impl PgSession {
    /// The table or view `obj` names. Without a schema, the relation the server would use
    /// for the bare name: the first schema of the session's search path (`pg_temp` and
    /// `pg_catalog` included, as the server does) holding a relation of that name, which
    /// must then be a table or view (a sequence there hides a table further down).
    async fn relation(&self, obj: &ObjectRef) -> AppResult<PgRel> {
        let row = self
            .client()?
            .query_opt(
                "SELECT c.oid, c.relkind::pg_catalog.text, pg_catalog.format('%I.%I', n.nspname, c.relname), \
                 n.nspname::pg_catalog.text \
                 FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n \
                 ON n.oid OPERATOR(pg_catalog.=) c.relnamespace \
                 WHERE c.relname OPERATOR(pg_catalog.=) $2::pg_catalog.text \
                 AND c.relkind OPERATOR(pg_catalog.=) ANY (ARRAY['r', 'p', 'v', 'm']::pg_catalog.\"char\"[]) \
                 AND CASE WHEN $1::pg_catalog.text IS NULL THEN pg_catalog.pg_table_is_visible(c.oid) \
                 ELSE n.nspname OPERATOR(pg_catalog.=) $1::pg_catalog.text END",
                &[&obj.schema, &obj.name],
            )
            .await
            .map_err(map_catalog_err)?
            .ok_or_else(|| match &obj.schema {
                Some(schema) => object_not_found(schema, &obj.name),
                None => AppError::new(
                    ErrorKind::NotFound,
                    format!("{} not found in the search path", obj.name),
                ),
            })?;
        Ok(PgRel {
            oid: row.get(0),
            relkind: row.get(1),
            qualified: row.get(2),
            schema: row.get(3),
        })
    }

    async fn columns(&self, oid: u32) -> AppResult<Vec<PgColumn>> {
        let rows = self
            .client()?
            .query(
                "SELECT a.attname::pg_catalog.text, pg_catalog.quote_ident(a.attname), \
                 pg_catalog.format_type(a.atttypid, a.atttypmod), a.attnotnull, \
                 pg_catalog.pg_get_expr(d.adbin, d.adrelid), a.attidentity::pg_catalog.text, \
                 a.attgenerated::pg_catalog.text, \
                 pg_catalog.col_description(a.attrelid, a.attnum), \
                 pg_catalog.quote_literal(pg_catalog.col_description(a.attrelid, a.attnum)), \
                 COALESCE(e.base_type, b.base_type), b.is_bytea \
                 FROM pg_catalog.pg_attribute a \
                 LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid OPERATOR(pg_catalog.=) a.attrelid \
                   AND d.adnum OPERATOR(pg_catalog.=) a.attnum \
                 CROSS JOIN LATERAL (WITH RECURSIVE ty(oid, base) AS ( \
                    SELECT t.oid, t.typbasetype FROM pg_catalog.pg_type t WHERE t.oid OPERATOR(pg_catalog.=) a.atttypid \
                    UNION ALL \
                    SELECT t.oid, t.typbasetype FROM pg_catalog.pg_type t JOIN ty ON t.oid OPERATOR(pg_catalog.=) ty.base \
                  ) SELECT pg_catalog.format_type(pg_catalog.max(ty.oid) \
                    FILTER (WHERE ty.base OPERATOR(pg_catalog.=) 0), -1) AS base_type, \
                    pg_catalog.bool_or(ty.oid OPERATOR(pg_catalog.=) 'pg_catalog.bytea'::pg_catalog.regtype) \
                    AS is_bytea FROM ty) b \
                 CROSS JOIN LATERAL (WITH RECURSIVE el(oid, base) AS ( \
                    SELECT dom.oid, dom.typbasetype FROM pg_catalog.pg_type arr \
                    JOIN pg_catalog.pg_type dom ON dom.oid OPERATOR(pg_catalog.=) arr.typelem \
                      AND dom.typtype OPERATOR(pg_catalog.=) 'd' \
                    WHERE arr.oid OPERATOR(pg_catalog.=) a.atttypid AND arr.typlen OPERATOR(pg_catalog.=) -1 \
                    UNION ALL \
                    SELECT t.oid, t.typbasetype FROM pg_catalog.pg_type t JOIN el ON t.oid OPERATOR(pg_catalog.=) el.base \
                  ) SELECT (SELECT (pg_catalog.format_type(r.oid, -1) OPERATOR(pg_catalog.||) '[]') \
                    FROM pg_catalog.pg_type r \
                    WHERE r.typcategory OPERATOR(pg_catalog.<>) 'A' \
                    AND r.oid OPERATOR(pg_catalog.=) (SELECT pg_catalog.max(el.oid) \
                      FILTER (WHERE el.base OPERATOR(pg_catalog.=) 0) FROM el) \
                  ) AS base_type) e \
                 WHERE a.attrelid OPERATOR(pg_catalog.=) $1 AND a.attnum OPERATOR(pg_catalog.>) 0 \
                 AND NOT a.attisdropped \
                 ORDER BY a.attnum",
                &[&oid],
            )
            .await
            .map_err(map_catalog_err)?;
        Ok(rows
            .iter()
            .map(|r| {
                let expr: Option<String> = r.get(4);
                let identity: String = r.get(5);
                let generated_kind: String = r.get(6);
                let generated = !generated_kind.is_empty();
                let default = if generated {
                    None
                } else {
                    non_null_default(expr.clone())
                };
                let serial = default
                    .as_deref()
                    .is_some_and(|d| d.starts_with("nextval("));
                PgColumn {
                    info: ColumnInfo {
                        name: r.get(0),
                        type_name: r.get(2),
                        base_type: r.get(9),
                        nullable: !r.get::<_, bool>(3),
                        auto_increment: !identity.is_empty() || serial,
                        default,
                        generated,
                        binary: r.get::<_, Option<bool>>(10).unwrap_or(false),
                        comment: r.get(7),
                    },
                    quoted: r.get(1),
                    identity,
                    generated_kind,
                    generation: if generated { expr } else { None },
                    comment_literal: r.get(8),
                }
            })
            .collect())
    }

    async fn indexes(&self, oid: u32) -> AppResult<Vec<PgIndex>> {
        let rows = self
            .client()?
            .query(
                &format!("SELECT i.relname::pg_catalog.text, ix.indisunique, ix.indisprimary, \
                 pg_catalog.pg_get_indexdef(ix.indexrelid), ix.indpred IS NOT NULL, \
                 ARRAY(SELECT COALESCE(a.attname::pg_catalog.text, \
                     pg_catalog.pg_get_indexdef(ix.indexrelid, s.k, true)) \
                   FROM pg_catalog.generate_series(1, ix.indnkeyatts::int) AS s(k) \
                   LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid OPERATOR(pg_catalog.=) ix.indrelid \
                     AND a.attnum OPERATOR(pg_catalog.=) ix.indkey[s.k OPERATOR(pg_catalog.-) 1] \
                     AND a.attnum OPERATOR(pg_catalog.>) 0 \
                   ORDER BY s.k), \
                 EXISTS (SELECT 1 FROM pg_catalog.pg_constraint con \
                   WHERE con.conindid OPERATOR(pg_catalog.=) ix.indexrelid \
                   AND con.conrelid OPERATOR(pg_catalog.=) ix.indrelid \
                   AND con.contype OPERATOR(pg_catalog.=) ANY (ARRAY['p', 'u', 'x']::pg_catalog.\"char\"[])), \
                 ix.indisvalid AND ix.indislive, ix.indexprs IS NOT NULL, \
                 own.kind, own.name, own.schema, own.rel \
                 FROM pg_catalog.pg_index ix \
                 JOIN pg_catalog.pg_class i ON i.oid OPERATOR(pg_catalog.=) ix.indexrelid \
                 LEFT JOIN LATERAL ({PG_INDEX_OWNER}) own ON true \
                 WHERE ix.indrelid OPERATOR(pg_catalog.=) $1"),
                &[&oid],
            )
            .await
            .map_err(map_catalog_err)?;
        let mut out: Vec<PgIndex> = rows
            .iter()
            .map(|r| PgIndex {
                info: IndexInfo {
                    name: r.get(0),
                    unique: r.get(1),
                    primary: r.get(2),
                    definition: Some(r.get(3)),
                    columns: r.get(5),
                    owner: index_owner(
                        r.get(9),
                        r.get(10),
                        r.get(11),
                        r.get(12),
                    ),
                },
                partial: r.get(4),
                constraint: r.get(6),
                valid: r.get(7),
                expression: r.get(8),
            })
            .collect();
        out.sort_by(|a, b| index_order(&a.info, &b.info));
        Ok(out)
    }

    async fn foreign_keys(&self, oid: u32) -> AppResult<Vec<ForeignKeyInfo>> {
        let rows = self
            .client()?
            .query(
                &format!(
                    "SELECT con.conname::pg_catalog.text, \
                     ARRAY(SELECT a.attname::pg_catalog.text \
                       FROM pg_catalog.unnest(con.conkey) WITH ORDINALITY AS u(n, o) \
                       JOIN pg_catalog.pg_attribute a ON a.attrelid OPERATOR(pg_catalog.=) con.conrelid \
                         AND a.attnum OPERATOR(pg_catalog.=) u.n ORDER BY u.o), \
                     rn.nspname::pg_catalog.text, rc.relname::pg_catalog.text, \
                     ARRAY(SELECT a.attname::pg_catalog.text \
                       FROM pg_catalog.unnest(con.confkey) WITH ORDINALITY AS u(n, o) \
                       JOIN pg_catalog.pg_attribute a ON a.attrelid OPERATOR(pg_catalog.=) con.confrelid \
                         AND a.attnum OPERATOR(pg_catalog.=) u.n ORDER BY u.o), \
                     con.confupdtype::pg_catalog.text, con.confdeltype::pg_catalog.text \
                     FROM pg_catalog.pg_constraint con \
                     JOIN pg_catalog.pg_class rc ON rc.oid OPERATOR(pg_catalog.=) con.confrelid \
                     JOIN pg_catalog.pg_namespace rn ON rn.oid OPERATOR(pg_catalog.=) rc.relnamespace \
                     WHERE con.conrelid OPERATOR(pg_catalog.=) $1 \
                     AND con.contype OPERATOR(pg_catalog.=) 'f' AND {PG_OWN_CONSTRAINT} \
                     ORDER BY con.conname"
                ),
                &[&oid],
            )
            .await
            .map_err(map_catalog_err)?;
        Ok(rows
            .iter()
            .map(|r| ForeignKeyInfo {
                name: r.get(0),
                columns: r.get(1),
                ref_schema: Some(r.get(2)),
                ref_table: r.get(3),
                ref_columns: r.get(4),
                on_update: pg_action(r.get(5)),
                on_delete: pg_action(r.get(6)),
            })
            .collect())
    }

    async fn table_ddl_of(&self, rel: &PgRel) -> AppResult<String> {
        let oid = rel.oid;
        if rel.relkind == "v" || rel.relkind == "m" {
            let row = self
                .client()?
                .query_one("SELECT pg_catalog.pg_get_viewdef($1::pg_catalog.oid, true)", &[&oid])
                .await
                .map_err(map_catalog_err)?;
            let def: String = row.get(0);
            if rel.relkind == "v" {
                return Ok(format!("CREATE VIEW {} AS\n{def}", rel.qualified));
            }
            // A materialized view keeps indexes of its own, after its query (by name).
            let mut ddl = format!("CREATE MATERIALIZED VIEW {} AS\n{def}", rel.qualified);
            for i in self.indexes(oid).await? {
                if let Some(def) = &i.info.definition {
                    ddl.push_str(&format!("\n\n{def};"));
                }
            }
            return Ok(ddl);
        }
        let columns = self.columns(oid).await?;
        // Columns whose `nextval()` default is their own sequence (what `serial` creates):
        // written as `serial`, which makes the sequence again where the DDL is replayed.
        let owned: Vec<String> = self
            .client()?
            .query(
                "SELECT a.attname::pg_catalog.text FROM pg_catalog.pg_attribute a \
                 WHERE a.attrelid OPERATOR(pg_catalog.=) $1 AND a.attnum OPERATOR(pg_catalog.>) 0 \
                 AND NOT a.attisdropped AND a.attidentity OPERATOR(pg_catalog.=) '' \
                 AND pg_catalog.pg_get_serial_sequence( \
                   $1::pg_catalog.oid::pg_catalog.regclass::pg_catalog.text, \
                   a.attname::pg_catalog.text) IS NOT NULL",
                &[&oid],
            )
            .await
            .map_err(map_catalog_err)?
            .iter()
            .map(|r| r.get(0))
            .collect();
        let mut lines: Vec<String> = columns
            .iter()
            .map(|c| {
                let serial = serial_type(c, &owned);
                let mut l = format!("    {} {}", c.quoted, serial.unwrap_or(&c.info.type_name));
                if let (None, Some(d)) = (serial, &c.info.default) {
                    l.push_str(&format!(" DEFAULT {d}"));
                }
                if !c.info.nullable {
                    l.push_str(" NOT NULL");
                }
                match c.identity.as_str() {
                    "a" => l.push_str(" GENERATED ALWAYS AS IDENTITY"),
                    "d" => l.push_str(" GENERATED BY DEFAULT AS IDENTITY"),
                    _ => {}
                }
                if let Some(g) = &c.generation {
                    l.push_str(&pg_generation_clause(&c.generated_kind, g));
                }
                l
            })
            .collect();
        let constraints = self
            .client()?
            .query(
                &format!(
                    "SELECT pg_catalog.quote_ident(con.conname), pg_catalog.pg_get_constraintdef(con.oid, true) \
                     FROM pg_catalog.pg_constraint con \
                     WHERE con.conrelid OPERATOR(pg_catalog.=) $1 \
                     AND con.contype OPERATOR(pg_catalog.=) \
                       ANY (ARRAY['p', 'u', 'x', 'c', 'f']::pg_catalog.\"char\"[]) \
                     AND {PG_OWN_CONSTRAINT} \
                     ORDER BY CASE WHEN con.contype OPERATOR(pg_catalog.=) 'p' THEN 0 \
                     WHEN con.contype OPERATOR(pg_catalog.=) 'u' THEN 1 \
                     WHEN con.contype OPERATOR(pg_catalog.=) 'x' THEN 2 \
                     WHEN con.contype OPERATOR(pg_catalog.=) 'c' THEN 3 ELSE 4 END, con.conname"
                ),
                &[&oid],
            )
            .await
            .map_err(map_catalog_err)?;
        for r in &constraints {
            lines.push(format!(
                "    CONSTRAINT {} {}",
                r.get::<_, String>(0),
                r.get::<_, String>(1)
            ));
        }
        let mut ddl = format!("CREATE TABLE {} (\n{}\n)", rel.qualified, lines.join(",\n"));
        if rel.relkind == "p" {
            let row = self
                .client()?
                .query_one("SELECT pg_catalog.pg_get_partkeydef($1::pg_catalog.oid)", &[&oid])
                .await
                .map_err(map_catalog_err)?;
            if let Some(key) = row.get::<_, Option<String>>(0) {
                ddl.push_str(&format!(" PARTITION BY {key}"));
            }
        }
        ddl.push(';');
        for i in self.indexes(oid).await? {
            if let (false, Some(def)) = (i.constraint, &i.info.definition) {
                ddl.push_str(&format!("\n\n{def};"));
            }
        }
        let table_comment = self
            .client()?
            .query_one(
                "SELECT pg_catalog.quote_literal(pg_catalog.obj_description($1::pg_catalog.oid, 'pg_class'))",
                &[&oid],
            )
            .await
            .map_err(map_catalog_err)?;
        let mut comments = Vec::new();
        if let Some(lit) = table_comment.get::<_, Option<String>>(0) {
            comments.push(format!("COMMENT ON TABLE {} IS {lit};", rel.qualified));
        }
        for c in &columns {
            if let Some(lit) = &c.comment_literal {
                comments.push(format!(
                    "COMMENT ON COLUMN {}.{} IS {lit};",
                    rel.qualified, c.quoted
                ));
            }
        }
        if !comments.is_empty() {
            ddl.push_str("\n\n");
            ddl.push_str(&comments.join("\n"));
        }
        Ok(ddl)
    }
}

impl PgSession {
    /// `table_info` of a relation already looked up, under a gate the caller holds (shared
    /// with `ddl_context`, which must read the table with the very same code).
    async fn table_info_of(&self, rel: &PgRel, obj: &ObjectRef) -> AppResult<TableInfo> {
        // The identity first (`table_identity_of`).
        let identity = table_identity_of(&*self.client()?, rel.oid)
            .await
            .map_err(map_catalog_err)?;
        let columns: Vec<ColumnInfo> = self
            .columns(rel.oid)
            .await?
            .into_iter()
            .map(|c| c.info)
            .collect();
        let indexes = self.indexes(rel.oid).await?;
        let primary_key = indexes
            .iter()
            .find(|i| i.info.primary)
            .map(|i| i.info.columns.clone())
            .unwrap_or_default();
        let row_key = derive_row_key(
            &primary_key,
            indexes
                .iter()
                .filter(|i| i.valid && !i.partial && !i.expression)
                .map(|i| &i.info),
            &columns,
        );
        let is_view = rel.relkind == "v" || rel.relkind == "m";
        Ok(TableInfo {
            object: ObjectRef {
                schema: Some(rel.schema.clone()),
                name: obj.name.clone(),
            },
            kind: if is_view {
                ObjectKind::View
            } else {
                ObjectKind::Table
            },
            columns,
            primary_key,
            indexes: indexes.into_iter().map(|i| i.info).collect(),
            foreign_keys: self.foreign_keys(rel.oid).await?,
            row_key,
            has_rowid: false,
            order_key: Vec::new(),
            identity: Some(dml::bind_server(self.server.as_deref(), &identity)),
        })
    }
}

// ---- Structure editing: `Session::ddl_context`, `Session::apply_ddl` (plan
// 2026-12-08-tablemax-structure-editing-01, Task 8) ----
//
// The context is `table_info` (the same code) plus what `ddl::postgres::plan` needs beyond
// it: the constraint indexes, the CHECK constraints and the serial sequences (the queries
// added here qualify every catalog relation, function, type and operator with `pg_catalog`,
// so no schema of the session's `search_path` can stand in for them; `table_info`'s own
// queries qualify every catalog relation and function, issue #560 gate 6, and every
// operator (`OPERATOR(pg_catalog.=)`, `IN` written `= ANY`, `LIKE` as `~~`) and cast type
// (`::pg_catalog.text`), issue #928: neither can pin `search_path`, since the server
// deparses the user's types, defaults and expressions against it, as in the preview, and
// these reads share the session with whatever else runs on it). A system table (`pg_catalog`,
// `information_schema`, `pg_toast*`) or another session's temporary table is refused
// ([`DDL_SYSTEM_TABLE`]). It is read on
// this session, and read again by the commit inside its own transaction: the texts the
// server deparses into it (defaults, index definitions) depend on the session's settings
// (`search_path`, `standard_conforming_strings`, `DateStyle`…), so a context is only ever
// compared with one read the same way.
//
// A commit is one transaction of this session's own, `gate` held exclusive from the probe
// to the end, like `apply`: no other call is pipelined into the transaction, and a cancel
// request (which reaches the backend, not a statement) only meets the commit.
//
// 1. Checks before anything is sent (`Invalid`): a context of this dialect, a table outside
//    the system schemas, a plan that is all or nothing without rebuild, and statements of
//    the generator's shapes naming that table exactly (`ddl::postgres::statement_refusal`:
//    no other table, no other `ALTER TABLE` action, no `CASCADE`, no comment, no
//    `CONCURRENTLY`, nothing that ends or opens a transaction).
// 2. `DDL_TX_PROBE`: a transaction the user left open on the session is never joined (the
//    commit's `COMMIT` would be theirs): refused untouched. A temporary table must be this
//    session's (`DDL_OWN_TEMP_SQL`).
// 3. `BEGIN ISOLATION LEVEL READ COMMITTED` (the read of step 5 sees what committed before
//    the lock, whatever the session's default isolation), `SET LOCAL lock_timeout`
//    (`ddl::ddl_lock_timeout_secs`) and `SET LOCAL idle_in_transaction_session_timeout`
//    ([`DDL_IDLE_LIMIT_SECS`]: a client that vanishes mid-commit, asleep or cut off, does
//    not keep the table locked for longer), and `statement_timeout`
//    (`ddl::ddl_statement_timeout_ms`, unless the session's own is shorter: a rewrite or an
//    index build keeps the table locked, so it is bounded). All of it ends with the
//    transaction. A statement stopped by that bound is a refusal (`Query`, the bound said),
//    told from a cancel by the cancels asked or sent since the commit started.
// 4. `LOCK TABLE … IN <mode> MODE`, before any statement of the plan, `<mode>` the
//    strongest lock any of them needs (`ddl::postgres::lock_of`): `SHARE` for index builds
//    only (readers go on), `SHARE UPDATE EXCLUSIVE` for comments only, `SHARE ROW
//    EXCLUSIVE` for both, `ACCESS EXCLUSIVE` as soon as an `ALTER TABLE` or a `DROP INDEX`
//    is in the plan. They then all run under it instead of upgrading a weaker one taken
//    earlier (a comment or `CREATE INDEX` before `RENAME TO` would, and can deadlock with
//    a writer). A writer holding the table makes the commit end at `lock_timeout`, with
//    nothing done; writers waiting behind the lock queue resume when it ends.
// 5. The context read again under that lock: a table changed since `ddl_context` (another
//    session's `ALTER`, `CREATE INDEX`, comment…), or read with other settings, is refused
//    (`ddl::STRUCTURE_CHANGED`) and rolled back. `ddl::plan` is a pure function of the
//    context and the changes, so an equal context is an equal plan.
// 6. Each statement alone through the extended protocol (`Client::execute`: Parse, Bind,
//    Execute), where the server refuses a text holding two commands: a statement can never
//    carry a second one, and the typed fragments in it reach the server as written.
// 7. `COMMIT`.
//
// Outcomes (the trait's obligations): a server refusal at any step is `Ok`, not applied
// (`failed_index`: the plan's statement, `None` for a step of the frame), its text bounded
// ([`server_text`]); a cancel before `COMMIT` answered is rolled back, `Err(Cancelled)`,
// and so is the user's Cancel (`StatementCancel`) seen between two steps (a cancel request
// that reaches the backend while it waits for the next statement does nothing);
// a link lost before `COMMIT` was sent is `Ok`, not applied (the server rolls back an
// unfinished transaction); lost while `COMMIT` was on its way, `Err(ConnectionLost)`: the
// outcome is unknown. `COMMIT` answered OK is the applied outcome, whatever cancel came
// meanwhile. Every path leaves the session outside any transaction (`ROLLBACK`, else the
// connection is dropped, which the server rolls back), with none of the commit's settings.

use super::ddl::postgres::{PgCheck, PgContext, PgOwnedSequence};
use super::ddl::{self, DdlContext, DdlPlan, DialectContext, StructureOutcome};
use tokio_postgres::error::{DbError, Severity};

/// Sent alone, as one simple query: `t` only outside a transaction block. A transaction
/// takes the statement timestamp of the message that starts it, so the two are equal in
/// the implicit transaction of this message and differ in a block opened earlier.
const DDL_TX_PROBE: &str =
    "SELECT pg_catalog.now() OPERATOR(pg_catalog.=) pg_catalog.statement_timestamp()";

/// A structure commit on a session where a transaction is open.
const DDL_TX_OPEN: &str = "a transaction is open on this connection: commit or roll it back first";

/// A link lost before `COMMIT` was sent.
const DDL_LOST_BEFORE_COMMIT: &str =
    "the connection was lost before the structure commit was sent: nothing was applied";

/// How long the server lets a structure commit's transaction wait for its client between
/// two statements: the client sends them back to back, so only a vanished client reaches
/// it, and the table's lock is then released by the server.
const DDL_IDLE_LIMIT_SECS: u64 = 30;

/// The longest part (message, detail, hint) of a server error a structure commit reports,
/// in characters: a cast or CHECK error can quote a value of any size.
const MAX_SERVER_TEXT_CHARS: usize = 512;

/// How many partitions, at every level, a partitioned table has (`relkind` `p`; 0 for any
/// other table): a UNIQUE or EXCLUDE constraint of the table has a copy on each of them and
/// is dropped from them with it. One row, one count: never a list.
const DDL_PARTITIONS_SQL: &str = "WITH RECURSIVE d(oid) AS (\
       SELECT i.inhrelid FROM pg_catalog.pg_inherits i \
       JOIN pg_catalog.pg_class p ON p.oid OPERATOR(pg_catalog.=) i.inhparent \
       WHERE i.inhparent OPERATOR(pg_catalog.=) $1 \
       AND p.relkind OPERATOR(pg_catalog.=) 'p'::pg_catalog.\"char\" \
     UNION ALL \
       SELECT i.inhrelid FROM pg_catalog.pg_inherits i \
       JOIN d ON i.inhparent OPERATOR(pg_catalog.=) d.oid) \
     SELECT pg_catalog.count(*)::pg_catalog.int8 FROM d";

/// The tables that inherit from the table `$1`, at every level (inheritance children and
/// partitions: `pg_inherits` followed down, each table once), as schema and name, the first
/// `$2` by schema then name, each row with the number of them all (counted before the
/// `LIMIT`). No row: none.
const DDL_CHILDREN_SQL: &str = "WITH RECURSIVE d(oid) AS (\
       SELECT i.inhrelid FROM pg_catalog.pg_inherits i \
       WHERE i.inhparent OPERATOR(pg_catalog.=) $1 \
     UNION \
       SELECT i.inhrelid FROM pg_catalog.pg_inherits i \
       JOIN d ON i.inhparent OPERATOR(pg_catalog.=) d.oid) \
     SELECT n.nspname::pg_catalog.text, c.relname::pg_catalog.text, \
       pg_catalog.count(*) OVER ()::pg_catalog.int8 \
     FROM d JOIN pg_catalog.pg_class c ON c.oid OPERATOR(pg_catalog.=) d.oid \
     JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) c.relnamespace \
     ORDER BY 1, 2 LIMIT $2::pg_catalog.int8";

/// The indexes of a primary key, unique or exclusion constraint of the table.
const DDL_CONSTRAINT_INDEXES_SQL: &str = "SELECT i.relname::pg_catalog.text \
     FROM pg_catalog.pg_constraint c \
     JOIN pg_catalog.pg_class i ON i.oid OPERATOR(pg_catalog.=) c.conindid \
     WHERE c.conrelid OPERATOR(pg_catalog.=) $1 \
     AND c.contype OPERATOR(pg_catalog.=) ANY (ARRAY['p', 'u', 'x']::pg_catalog.\"char\"[]) \
     ORDER BY 1";

/// The table's CHECK constraints and the columns each one uses (`conkey` order).
const DDL_CHECKS_SQL: &str = "SELECT con.conname::pg_catalog.text, \
     ARRAY(SELECT a.attname::pg_catalog.text \
       FROM pg_catalog.unnest(con.conkey) WITH ORDINALITY AS u(n, o) \
       JOIN pg_catalog.pg_attribute a ON a.attrelid OPERATOR(pg_catalog.=) con.conrelid \
         AND a.attnum OPERATOR(pg_catalog.=) u.n \
       ORDER BY u.o) \
     FROM pg_catalog.pg_constraint con \
     WHERE con.conrelid OPERATOR(pg_catalog.=) $1 \
     AND con.contype OPERATOR(pg_catalog.=) 'c'::pg_catalog.\"char\" \
     ORDER BY con.conname";

/// The sequences columns of the table own through a serial default (`deptype = 'a'`;
/// an identity's is `'i'`), with their data type.
const DDL_OWNED_SEQUENCES_SQL: &str = "SELECT a.attname::pg_catalog.text, \
     s.relname::pg_catalog.text, pg_catalog.format_type(q.seqtypid, NULL) \
     FROM pg_catalog.pg_depend d \
     JOIN pg_catalog.pg_class s ON s.oid OPERATOR(pg_catalog.=) d.objid \
       AND s.relkind OPERATOR(pg_catalog.=) 'S'::pg_catalog.\"char\" \
     JOIN pg_catalog.pg_sequence q ON q.seqrelid OPERATOR(pg_catalog.=) s.oid \
     JOIN pg_catalog.pg_attribute a ON a.attrelid OPERATOR(pg_catalog.=) d.refobjid \
       AND a.attnum OPERATOR(pg_catalog.=) d.refobjsubid \
     WHERE d.classid OPERATOR(pg_catalog.=) 'pg_catalog.pg_class'::pg_catalog.regclass \
     AND d.refclassid OPERATOR(pg_catalog.=) 'pg_catalog.pg_class'::pg_catalog.regclass \
     AND d.refobjid OPERATOR(pg_catalog.=) $1 \
     AND d.deptype OPERATOR(pg_catalog.=) 'a'::pg_catalog.\"char\" \
     ORDER BY a.attnum, s.relname";

/// One row, `t` when the schema `$1` is this session's temporary schema.
const DDL_OWN_TEMP_SQL: &str = "SELECT (n.oid OPERATOR(pg_catalog.=) \
     pg_catalog.pg_my_temp_schema())::pg_catalog.text \
     FROM pg_catalog.pg_namespace n WHERE n.nspname OPERATOR(pg_catalog.=) $1::pg_catalog.name";

/// The refusal of a system table or of another session's temporary table.
const DDL_SYSTEM_TABLE: &str =
    "the structure of a system table, or of another session's temporary table, cannot be changed";

/// Where the table of `schema` lives: a system schema (refused), a temporary schema (this
/// session's only: to be checked with [`DDL_OWN_TEMP_SQL`]), or any other.
#[derive(Debug, PartialEq)]
enum SchemaKind {
    System,
    Temporary,
    User,
}

fn schema_kind(schema: &str) -> SchemaKind {
    if schema == "pg_catalog" || schema == "information_schema" || schema.starts_with("pg_toast") {
        SchemaKind::System
    } else if schema.starts_with("pg_temp_") {
        SchemaKind::Temporary
    } else {
        SchemaKind::User
    }
}

/// What opens a structure commit's transaction (step 3). `statement_timeout_ms` replaces the
/// session's own `statement_timeout` for the transaction only when that one is off (0) or
/// longer (`pg_settings.setting` is in milliseconds for it).
fn ddl_begin_sql(lock_timeout_secs: u64, statement_timeout_ms: u64) -> String {
    format!(
        "BEGIN ISOLATION LEVEL READ COMMITTED; \
         SET LOCAL lock_timeout = '{lock_timeout_secs}s'; \
         SET LOCAL idle_in_transaction_session_timeout = '{DDL_IDLE_LIMIT_SECS}s'; \
         SELECT pg_catalog.set_config('statement_timeout', \
           CASE WHEN s.setting::pg_catalog.int8 OPERATOR(pg_catalog.=) 0 \
             OR s.setting::pg_catalog.int8 OPERATOR(pg_catalog.>) {statement_timeout_ms} \
           THEN '{statement_timeout_ms}' ELSE s.setting END, true) \
         FROM pg_catalog.pg_settings s \
         WHERE s.name OPERATOR(pg_catalog.=) 'statement_timeout'"
    )
}

/// A statement of a structure commit stopped by the statement time bound (the commit's own,
/// [`ddl::ddl_statement_timeout_ms`], or the session's shorter one), not by a cancel of the
/// user's: a refusal, rolled back, with the bound said.
fn statement_timed_out(e: AppError) -> AppError {
    let secs = ddl::ddl_statement_timeout_ms().div_ceil(1000);
    AppError {
        kind: ErrorKind::Query,
        message: format!(
            "{}\nA statement of a structure commit may run for at most {secs} s (or the \
             session's own statement_timeout when it is shorter): nothing was applied.",
            e.message
        ),
        ..e
    }
}

/// The result of a structure commit stopped by the user's Cancel between two of its steps.
fn ddl_cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "commit cancelled")
}

/// The checks of step 1: nothing is sent when one fails.
fn check_ddl_commit(ctx: &DdlContext, plan: &DdlPlan) -> AppResult<()> {
    fn refuse(message: impl Into<String>) -> AppResult<()> {
        Err(AppError::new(ErrorKind::Invalid, message))
    }
    let DialectContext::Postgres(pg) = &ctx.dialect else {
        return Err(ddl::not_available());
    };
    if ctx.info.kind != ObjectKind::Table || ctx.info.object.schema.is_none() {
        return refuse("only the structure of a table can be changed");
    }
    if ctx.info.object.schema.as_deref().map(schema_kind) == Some(SchemaKind::System) {
        return refuse(DDL_SYSTEM_TABLE);
    }
    if !plan.transactional || plan.rebuild {
        return refuse("a PostgreSQL structure commit is one transaction, without rebuild");
    }
    if plan.statements.is_empty() {
        return refuse("nothing to change");
    }
    // A truncate or a drop of this very table: accepted only as the exact plan the
    // generator writes for it (its own allow-list, `CASCADE` only where it was chosen).
    if ddl::table_action::action_of_plan(ctx, plan).is_some() {
        return Ok(());
    }
    for (i, sql) in plan.statements.iter().enumerate() {
        if let Some(reason) = ddl::postgres::statement_refusal(&ctx.info, pg, sql) {
            return refuse(format!("statement {i}: {reason}"));
        }
    }
    Ok(())
}

/// At most [`MAX_SERVER_TEXT_CHARS`] characters of `text` (`…` after a longer one),
/// control and format characters written out (`\u{202e}`), line breaks and tabs kept.
fn bounded_text(text: &str) -> String {
    let mut out = String::new();
    for (k, c) in text.chars().enumerate() {
        if k == MAX_SERVER_TEXT_CHARS {
            out.push('…');
            break;
        }
        if c != '\n' && c != '\t' && ddl::fragment::is_control_or_format(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

/// A server error as a structure commit reports it, as psql prints it: the message, then
/// its detail and hint, each bounded ([`bounded_text`]).
fn server_text(message: &str, detail: Option<&str>, hint: Option<&str>) -> String {
    let mut out = bounded_text(message);
    if let Some(detail) = detail {
        out.push_str("\nDETAIL: ");
        out.push_str(&bounded_text(detail));
    }
    if let Some(hint) = hint {
        out.push_str("\nHINT: ");
        out.push_str(&bounded_text(hint));
    }
    out
}

/// [`server_text`] of a refusal, with what the server leaves unsaid for the two refusals
/// a structure commit is expected to meet.
fn refusal_text(db: &DbError) -> String {
    let text = server_text(db.message(), db.detail(), db.hint());
    let code = db.code();
    if *code == SqlState::LOCK_NOT_AVAILABLE {
        format!(
            "{text}\nAnother session is using the table: its lock was not granted within {} s.",
            ddl::ddl_lock_timeout_secs()
        )
    } else if *code == SqlState::INSUFFICIENT_PRIVILEGE {
        format!("{text}\nChanging the structure of a table takes the role that owns it.")
    } else {
        text
    }
}

/// How a step of a structure commit failed.
#[derive(Debug)]
enum DdlFailure {
    /// The server refused the step (its bounded error); the connection is still usable.
    Refused(AppError),
    /// A cancel request (or the session's own `statement_timeout`) stopped the step.
    Cancelled(AppError),
    /// The connection is gone, or its state can no longer be known.
    Lost,
}

impl DdlFailure {
    fn of(e: &tokio_postgres::Error) -> Self {
        let Some(db) = e.as_db_error() else {
            // Not from the server: the link failed, or this side could not read or send.
            return DdlFailure::Lost;
        };
        let code = db.code();
        let ends_session = matches!(
            db.parsed_severity(),
            Some(Severity::Fatal | Severity::Panic)
        ) || *code == SqlState::ADMIN_SHUTDOWN
            || *code == SqlState::CRASH_SHUTDOWN;
        if ends_session {
            DdlFailure::Lost
        } else if *code == SqlState::QUERY_CANCELED {
            let text = server_text(db.message(), db.detail(), db.hint());
            DdlFailure::Cancelled(
                AppError::new(ErrorKind::Cancelled, text).with_sqlstate(code.code()),
            )
        } else {
            let e = AppError::new(ErrorKind::Query, refusal_text(db));
            DdlFailure::Refused(e.with_sqlstate(code.code()))
        }
    }

    /// A step stopped as cancelled (57014) while nobody asked for a cancel (`cancel_asked`:
    /// the user's Cancel was requested, or a cancel request was sent for this session since
    /// the commit started) was stopped by the statement time bound: a refusal, not a cancel.
    /// The server's text cannot tell them apart (it is translated, and a bound that fires
    /// while a message is parsed reads as a user's request).
    fn timed_out_unless(self, cancel_asked: bool) -> Self {
        match self {
            DdlFailure::Cancelled(e) if !cancel_asked => {
                DdlFailure::Refused(statement_timed_out(e))
            }
            other => other,
        }
    }

    /// An error of the context read of step 5 (already mapped by `map_err`).
    fn of_read(e: AppError) -> Self {
        match e.kind {
            ErrorKind::Cancelled => DdlFailure::Cancelled(e),
            ErrorKind::ConnectionLost | ErrorKind::Connection | ErrorKind::Io => DdlFailure::Lost,
            _ => DdlFailure::Refused(AppError {
                message: bounded_text(&e.message),
                ..e
            }),
        }
    }
}

fn not_applied(failed_index: Option<usize>, error: AppError) -> StructureOutcome {
    StructureOutcome {
        applied: false,
        failed_index,
        error: Some(error),
        committed: 0,
    }
}

/// The result of a commit whose step `failed_index` (`None`: a step of the frame) failed
/// before `COMMIT` was sent, the transaction rolled back or the connection dropped.
fn failed_before_commit(
    failed_index: Option<usize>,
    failure: DdlFailure,
) -> AppResult<StructureOutcome> {
    match failure {
        DdlFailure::Refused(e) => Ok(not_applied(failed_index, e)),
        DdlFailure::Cancelled(e) => Err(e),
        DdlFailure::Lost => Ok(not_applied(
            failed_index,
            AppError::new(ErrorKind::ConnectionLost, DDL_LOST_BEFORE_COMMIT),
        )),
    }
}

/// The result of a `COMMIT` that did not answer OK.
fn failed_at_commit(failure: DdlFailure) -> AppResult<StructureOutcome> {
    match failure {
        // The server answered with an error: the transaction did not commit.
        DdlFailure::Refused(e) => Ok(not_applied(None, e)),
        DdlFailure::Cancelled(e) => Err(e),
        // No answer, or the session ended while answering: it may have committed.
        DdlFailure::Lost => Err(AppError::new(
            ErrorKind::ConnectionLost,
            "the connection was lost during COMMIT",
        )),
    }
}

fn structure_changed() -> AppError {
    AppError::new(ErrorKind::Invalid, ddl::STRUCTURE_CHANGED)
}

/// A structure commit's transaction: if the call is dropped while it is open (its task
/// aborted), the connection is dropped with it, so the server rolls back and releases the
/// table instead of a later call running inside the transaction.
struct DdlTx<'a> {
    session: &'a PgSession,
    open: bool,
}

impl Drop for DdlTx<'_> {
    fn drop(&mut self) {
        if self.open {
            self.session.drop_connection();
        }
    }
}

/// What tells a structure commit's steps that the user cancelled it.
struct DdlStop<'a> {
    /// The user's Cancel (`Session::apply_ddl_cancellable`).
    cancel: &'a StatementCancel,
    /// [`PgSession::cancels`] when the commit started.
    sent: u64,
    session: &'a PgSession,
}

impl DdlStop<'_> {
    /// The user asked to cancel the commit: nothing more is sent but its `ROLLBACK`.
    fn requested(&self) -> bool {
        self.cancel.is_requested()
    }

    /// A cancel was asked for, or a cancel request sent for this session, since the commit
    /// started: a step stopped as cancelled was stopped by it, not by the time bound.
    fn asked(&self) -> bool {
        self.requested() || self.session.cancels.load(Ordering::SeqCst) != self.sent
    }

    /// How the step that returned `e` failed (a statement timeout told from a cancel).
    fn failure(&self, e: &tokio_postgres::Error) -> DdlFailure {
        DdlFailure::of(e).timed_out_unless(self.asked())
    }
}

impl PgSession {
    /// The structure editing context of `obj`, under a gate the caller holds.
    async fn ddl_context_held(&self, obj: &ObjectRef) -> AppResult<DdlContext> {
        // A system schema is refused before anything is read: even a relation the lookup
        // does not list (a TOAST table) gets the system refusal, never "not found".
        if obj.schema.as_deref().map(schema_kind) == Some(SchemaKind::System) {
            return Err(AppError::new(ErrorKind::Invalid, DDL_SYSTEM_TABLE));
        }
        let rel = self.relation(obj).await?;
        let client = self.client()?;
        self.refuse_system_table(&client, &rel.schema).await?;
        let info = self.table_info_of(&rel, obj).await?;
        let constraint_indexes = client
            .query(DDL_CONSTRAINT_INDEXES_SQL, &[&rel.oid])
            .await
            .map_err(map_catalog_err)?
            .iter()
            .map(|r| r.get(0))
            .collect();
        let partitions: i64 = client
            .query_one(DDL_PARTITIONS_SQL, &[&rel.oid])
            .await
            .map_err(map_err)?
            .get(0);
        let checks = client
            .query(DDL_CHECKS_SQL, &[&rel.oid])
            .await
            .map_err(map_catalog_err)?
            .iter()
            .map(|r| PgCheck {
                name: r.get(0),
                columns: r.get(1),
            })
            .collect();
        let owned_sequences = client
            .query(DDL_OWNED_SEQUENCES_SQL, &[&rel.oid])
            .await
            .map_err(map_catalog_err)?
            .iter()
            .map(|r| PgOwnedSequence {
                column: r.get(0),
                sequence: r.get(1),
                type_name: r.get(2),
            })
            .collect();
        let named = i64::try_from(ddl::postgres::CHILDREN_NAMED).unwrap_or(i64::MAX);
        let child_rows = client
            .query(DDL_CHILDREN_SQL, &[&rel.oid, &named])
            .await
            .map_err(map_catalog_err)?;
        let children_count = child_rows.first().map_or(0, |r| r.get::<_, i64>(2));
        let children = child_rows
            .iter()
            .map(|r| format!("{}.{}", r.get::<_, String>(0), r.get::<_, String>(1)))
            .collect();
        Ok(DdlContext {
            info,
            dialect: DialectContext::Postgres(PgContext {
                constraint_indexes,
                partitions: u32::try_from(partitions).unwrap_or(u32::MAX),
                checks,
                owned_sequences,
                children,
                children_count: u32::try_from(children_count).unwrap_or(u32::MAX),
            }),
        })
    }

    /// `Invalid` ([`DDL_SYSTEM_TABLE`]) for a table of a system schema or of another
    /// session's temporary schema (a read for the latter).
    async fn refuse_system_table(&self, client: &Client, schema: &str) -> AppResult<()> {
        let own = match schema_kind(schema) {
            SchemaKind::User => return Ok(()),
            SchemaKind::System => false,
            SchemaKind::Temporary => {
                let row = client
                    .query_opt(DDL_OWN_TEMP_SQL, &[&schema])
                    .await
                    .map_err(map_catalog_err)?;
                row.and_then(|r| r.get::<_, Option<String>>(0)).as_deref() == Some("true")
            }
        };
        if own {
            Ok(())
        } else {
            Err(AppError::new(ErrorKind::Invalid, DDL_SYSTEM_TABLE))
        }
    }

    /// `Session::apply_ddl_cancellable` (see the notes above).
    async fn run_ddl(
        &self,
        ctx: &DdlContext,
        plan: &DdlPlan,
        cancel: &StatementCancel,
    ) -> AppResult<StructureOutcome> {
        check_ddl_commit(ctx, plan)?;
        let _gate = self.gate.write().await;
        // Cancel requests sent for this session from now on (the manager's, `close`).
        let sent = self.cancels.load(Ordering::SeqCst);
        if cancel.is_requested() {
            return Err(ddl_cancelled());
        }
        let Ok(client) = self.client() else {
            return failed_before_commit(None, DdlFailure::Lost);
        };
        match client.simple_query(DDL_TX_PROBE).await {
            Ok(answer) => {
                let idle = answer.iter().any(|m| match m {
                    SimpleQueryMessage::Row(r) => r.try_get(0).ok().flatten() == Some("t"),
                    _ => false,
                });
                if !idle {
                    return Err(AppError::new(ErrorKind::Invalid, DDL_TX_OPEN));
                }
            }
            // A transaction of the user's that already failed.
            Err(e) if e.code() == Some(&SqlState::IN_FAILED_SQL_TRANSACTION) => {
                return Err(AppError::new(ErrorKind::Invalid, DDL_TX_OPEN));
            }
            Err(e) => {
                // Nothing of ours to roll back (and never the user's).
                let failure = DdlFailure::of(&e);
                if matches!(failure, DdlFailure::Lost) {
                    self.drop_connection();
                }
                return failed_before_commit(None, failure);
            }
        }
        // A temporary table must be this session's (a system schema was refused in step 1).
        let schema = ctx.info.object.schema.as_deref().unwrap_or_default();
        if let Err(e) = self.refuse_system_table(&client, schema).await {
            if e.kind == ErrorKind::Invalid {
                return Err(e);
            }
            let failure = DdlFailure::of_read(e);
            if matches!(failure, DdlFailure::Lost) {
                self.drop_connection();
            }
            return failed_before_commit(None, failure);
        }
        let mut tx = DdlTx {
            session: self,
            open: true,
        };
        let stop = DdlStop {
            cancel,
            sent,
            session: self,
        };
        let result = self.ddl_in_tx(&client, ctx, plan, &stop).await;
        tx.open = false;
        result
    }

    /// Steps 3 to 7, on the session's client, inside the commit's transaction from step 3.
    /// Between two steps, a Cancel the user asked for (which a backend waiting for its
    /// client's next message ignores) rolls back and ends the commit, `Cancelled`, before
    /// the next one is sent.
    async fn ddl_in_tx(
        &self,
        client: &Client,
        ctx: &DdlContext,
        plan: &DdlPlan,
        stop: &DdlStop<'_>,
    ) -> AppResult<StructureOutcome> {
        let begin = ddl_begin_sql(
            ddl::ddl_lock_timeout_secs(),
            ddl::ddl_statement_timeout_ms(),
        );
        if let Err(e) = client.batch_execute(&begin).await {
            return self.abandon_ddl(client, None, stop.failure(&e)).await;
        }
        if stop.requested() {
            return self.cancel_ddl(client).await;
        }
        let table = qualified(Dialect::Postgres, &ctx.info.object);
        let mode = ddl::postgres::lock_of(&plan.statements).mode();
        let lock = format!("LOCK TABLE {table} IN {mode} MODE");
        if let Err(e) = client.batch_execute(&lock).await {
            let gone = [SqlState::UNDEFINED_TABLE, SqlState::INVALID_SCHEMA_NAME];
            if e.code().is_some_and(|code| gone.contains(code)) {
                // The table (or its schema) dropped or renamed since the context was read.
                self.rollback(client).await;
                return Err(structure_changed());
            }
            return self.abandon_ddl(client, None, stop.failure(&e)).await;
        }
        if stop.requested() {
            return self.cancel_ddl(client).await;
        }
        match self.ddl_context_held(&ctx.info.object).await {
            Ok(now) if now == *ctx => {}
            Ok(_) => {
                self.rollback(client).await;
                return Err(structure_changed());
            }
            Err(e) if e.kind == ErrorKind::NotFound => {
                self.rollback(client).await;
                return Err(structure_changed());
            }
            Err(e) => {
                let failure = DdlFailure::of_read(e).timed_out_unless(stop.asked());
                return self.abandon_ddl(client, None, failure).await;
            }
        }
        for (i, sql) in plan.statements.iter().enumerate() {
            if stop.requested() {
                return self.cancel_ddl(client).await;
            }
            if let Err(e) = client.execute(sql.as_str(), &[]).await {
                return self.abandon_ddl(client, Some(i), stop.failure(&e)).await;
            }
        }
        if stop.requested() {
            return self.cancel_ddl(client).await;
        }
        match client.batch_execute("COMMIT").await {
            Ok(()) => Ok(StructureOutcome {
                applied: true,
                failed_index: None,
                error: None,
                committed: 0,
            }),
            Err(e) => {
                let failure = stop.failure(&e);
                self.end_failed_ddl(client, &failure).await;
                failed_at_commit(failure)
            }
        }
    }

    /// Ends the transaction of a commit the user cancelled between two steps: rolled back,
    /// `Cancelled`.
    async fn cancel_ddl(&self, client: &Client) -> AppResult<StructureOutcome> {
        self.rollback(client).await;
        Err(ddl_cancelled())
    }

    /// Ends the transaction of a commit whose step failed before `COMMIT`: its result.
    async fn abandon_ddl(
        &self,
        client: &Client,
        failed_index: Option<usize>,
        failure: DdlFailure,
    ) -> AppResult<StructureOutcome> {
        self.end_failed_ddl(client, &failure).await;
        failed_before_commit(failed_index, failure)
    }

    /// `ROLLBACK` (sent again when refused, then the connection is dropped: `rollback`), or the
    /// connection dropped at once when it is lost.
    async fn end_failed_ddl(&self, client: &Client, failure: &DdlFailure) {
        match failure {
            DdlFailure::Lost => self.drop_connection(),
            DdlFailure::Refused(_) | DdlFailure::Cancelled(_) => self.rollback(client).await,
        }
    }
}

#[cfg(test)]
mod ddl_tests {
    use super::*;
    use crate::driver::ddl::{AlterOp, ColumnDefault, ColumnPatch, NewColumn, NewIndex};

    fn info() -> TableInfo {
        let column = |name: &str, type_name: &str| ColumnInfo {
            name: name.into(),
            type_name: type_name.into(),
            base_type: type_name.into(),
            nullable: true,
            default: None,
            auto_increment: false,
            generated: false,
            binary: false,
            comment: None,
        };
        TableInfo {
            object: ObjectRef {
                schema: Some("we\"ird".into()),
                name: "t".into(),
            },
            kind: ObjectKind::Table,
            columns: vec![
                column("id", "integer"),
                column("a", "text"),
                column("b", "text"),
            ],
            primary_key: vec!["id".into()],
            indexes: vec![
                IndexInfo {
                    name: "t_pkey".into(),
                    columns: vec!["id".into()],
                    unique: true,
                    primary: true,
                    definition: None,
                    owner: None,
                },
                IndexInfo {
                    name: "t_b_idx".into(),
                    columns: vec!["b".into()],
                    unique: false,
                    primary: false,
                    definition: None,
                    owner: None,
                },
                IndexInfo {
                    name: "t_a_key".into(),
                    columns: vec!["a".into()],
                    unique: true,
                    primary: false,
                    definition: None,
                    owner: Some(IndexOwner {
                        kind: IndexOwnerKind::Unique,
                        name: "t_a_key".into(),
                        table: None,
                    }),
                },
            ],
            foreign_keys: vec![],
            row_key: Some(vec!["id".into()]),
            has_rowid: false,
            identity: None,
            order_key: Vec::new(),
        }
    }

    fn ctx() -> DdlContext {
        DdlContext {
            info: info(),
            dialect: DialectContext::Postgres(PgContext {
                constraint_indexes: vec!["t_a_key".into(), "t_pkey".into()],
                ..PgContext::default()
            }),
        }
    }

    fn plan_of(statements: &[&str]) -> DdlPlan {
        DdlPlan {
            statements: statements.iter().map(|s| s.to_string()).collect(),
            transactional: true,
            notes: vec![],
            rebuild: false,
        }
    }

    /// Every kind of change the generator writes passes the guard of step 1.
    #[test]
    fn generated_statements_pass_the_guard() {
        let ops = [
            AlterOp::DropIndex {
                name: "t_b_idx".into(),
            },
            AlterOp::DropIndex {
                name: "t_a_key".into(),
            },
            AlterOp::DropColumn { name: "b".into() },
            AlterOp::AlterColumn {
                name: "a".into(),
                patch: ColumnPatch {
                    name: Some("a2".into()),
                    type_name: Some("varchar(20)".into()),
                    nullable: Some(false),
                    default: Some(ColumnDefault::Expression("'x;y'".into())),
                    comment: Some("it's".into()),
                },
            },
            AlterOp::AddColumn {
                column: NewColumn {
                    name: "c".into(),
                    type_name: "integer".into(),
                    nullable: true,
                    default: ColumnDefault::Null,
                    comment: Some("c\\d".into()),
                },
            },
            AlterOp::AddIndex {
                index: NewIndex {
                    name: "t_c_idx".into(),
                    columns: vec!["c".into()],
                    unique: false,
                },
            },
            AlterOp::AddIndex {
                index: NewIndex {
                    name: "t_c_key".into(),
                    columns: vec!["c".into(), "a2".into()],
                    unique: true,
                },
            },
            AlterOp::RenameTable { name: "t2".into() },
        ];
        let plan = ddl::plan(&ctx(), &ops).expect("plan");
        assert!(plan.statements.len() >= 8, "{:?}", plan.statements);
        check_ddl_commit(&ctx(), &plan).expect("accepted");
    }

    /// A truncate or drop passes only as the exact plan of this table: no other table, no
    /// `CASCADE` the plan did not carry, nothing appended.
    #[test]
    fn table_actions_pass_only_as_their_own_plan() {
        use crate::driver::ddl::TableAction;
        use crate::driver::ddl::table_action::plan_table_action;
        let actions = [
            TableAction::Truncate {
                cascade: false,
                restart_identity: false,
            },
            TableAction::Truncate {
                cascade: true,
                restart_identity: true,
            },
            TableAction::Drop { cascade: false },
            TableAction::Drop { cascade: true },
        ];
        for action in &actions {
            let plan = plan_table_action(&ctx(), action).expect("plan");
            check_ddl_commit(&ctx(), &plan).expect("accepted");
        }
        let drop = plan_table_action(&ctx(), &TableAction::Drop { cascade: false }).unwrap();
        let refused = |plan: &DdlPlan| {
            let e = check_ddl_commit(&ctx(), plan).expect_err("refused");
            assert_eq!(e.kind, ErrorKind::Invalid, "{plan:?}");
        };
        // CASCADE without its note (the preview never showed it), another table, a view.
        let mut cascade = drop.clone();
        cascade.statements[0].push_str(" CASCADE");
        refused(&cascade);
        refused(&plan_of(&["DROP TABLE \"we\"\"ird\".\"victim\""]));
        refused(&plan_of(&["TRUNCATE TABLE \"we\"\"ird\".\"t\", \"public\".\"victim\""]));
        let mut view = ctx();
        view.info.kind = ObjectKind::View;
        assert!(check_ddl_commit(&view, &drop).is_err());
    }

    /// The table of the context, quoted: `"we""ird"."t"`.
    const T: &str = "\"we\"\"ird\".\"t\"";

    /// What the generator does not write for the context's table is refused before anything
    /// is sent, at its index in the plan (`ddl::postgres::statement_refusal` has the whole
    /// list).
    #[test]
    fn foreign_statements_are_refused_before_anything_runs() {
        let comment = format!("COMMENT ON COLUMN {T}.\"a\" IS NULL");
        for sql in [
            format!("CREATE INDEX CONCURRENTLY \"i\" ON {T} (\"a\")"),
            "CREATE INDEX \"i\" ON \"we\"\"ird\".\"victim\" (\"a\")".to_string(),
            "ALTER TABLE \"s\".\"t\" DROP COLUMN \"a\"".to_string(),
            format!("ALTER TABLE {T} OWNER TO CURRENT_USER"),
            format!("ALTER TABLE {T} DROP COLUMN \"a\" CASCADE"),
            "ALTER TYPE \"s\".\"e\" ADD VALUE 'x'".to_string(),
            "COMMIT".to_string(),
            "BEGIN".to_string(),
            format!("ALTER TABLE {T} ADD COLUMN \"x\" int\0"),
            String::new(),
        ] {
            let e =
                check_ddl_commit(&ctx(), &plan_of(&[comment.as_str(), sql.as_str()])).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert!(e.message.starts_with("statement 1: "), "{}", e.message);
        }
    }

    #[test]
    fn system_tables_are_refused_before_anything_runs() {
        for schema in [
            "pg_catalog",
            "information_schema",
            "pg_toast",
            "pg_toast_temp_3",
        ] {
            assert_eq!(schema_kind(schema), SchemaKind::System, "{schema}");
            let mut ctx = ctx();
            ctx.info.object.schema = Some(schema.into());
            let sql = format!("COMMENT ON COLUMN \"{schema}\".\"t\".\"a\" IS NULL");
            let e = check_ddl_commit(&ctx, &plan_of(&[sql.as_str()])).unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, DDL_SYSTEM_TABLE)
            );
        }
        assert_eq!(schema_kind("pg_temp_3"), SchemaKind::Temporary);
        for schema in ["public", "pg_temporary", "my_pg_catalog", "Pg_catalog"] {
            assert_eq!(schema_kind(schema), SchemaKind::User, "{schema}");
        }
    }

    /// Every catalog name of the context's queries is qualified: a schema of the session's
    /// `search_path` cannot stand in for a relation, function, type or operator.
    #[test]
    fn context_queries_name_the_catalog() {
        for sql in [
            DDL_CONSTRAINT_INDEXES_SQL,
            DDL_PARTITIONS_SQL,
            DDL_CHECKS_SQL,
            DDL_OWNED_SEQUENCES_SQL,
            DDL_OWN_TEMP_SQL,
            DDL_CHILDREN_SQL,
        ] {
            for name in [
                " pg_constraint",
                " pg_class",
                " pg_attribute",
                " pg_depend",
                " pg_sequence",
                " pg_namespace",
                " pg_inherits",
                " count(",
                " unnest(",
                " format_type(",
                " pg_my_temp_schema(",
                "::text",
                "::regclass",
                "::name",
                " = ",
                " IN (",
            ] {
                assert!(!sql.contains(name), "{name} in {sql}");
            }
        }
    }

    /// Issue #928: the shared table queries name their operators and cast types in
    /// `pg_catalog` too (`tests/structure_pg.rs` shadows every one on a real server).
    #[test]
    fn table_queries_name_catalog_operators_and_types() {
        for sql in [PG_IDENTITY, PG_INDEX_OWNER, PG_OWN_CONSTRAINT] {
            for bare in [
                " = ", " <> ", " > ", " < ", " || ", " IN (", "LIKE", "::text", "::oid",
                "::regclass", "::name", "::\"char\"",
            ] {
                assert!(!sql.contains(bare), "{bare} in {sql}");
            }
            assert!(sql.contains("OPERATOR(pg_catalog.=)"), "{sql}");
        }
    }

    #[test]
    fn only_a_transactional_plan_of_a_postgres_table_runs() {
        let drop = format!("ALTER TABLE {T} DROP COLUMN \"b\"");
        let ok = plan_of(&[drop.as_str()]);
        check_ddl_commit(&ctx(), &ok).expect("accepted");
        let refused = |ctx: &DdlContext, plan: &DdlPlan| check_ddl_commit(ctx, plan).unwrap_err();
        let not_tx = DdlPlan {
            transactional: false,
            ..ok.clone()
        };
        assert_eq!(refused(&ctx(), &not_tx).kind, ErrorKind::Invalid);
        let rebuild = DdlPlan {
            rebuild: true,
            ..ok.clone()
        };
        assert_eq!(refused(&ctx(), &rebuild).kind, ErrorKind::Invalid);
        assert_eq!(refused(&ctx(), &plan_of(&[])).message, "nothing to change");
        let mut view = ctx();
        view.info.kind = ObjectKind::View;
        assert_eq!(refused(&view, &ok).kind, ErrorKind::Invalid);
        let sqlite = DdlContext {
            info: info(),
            dialect: DialectContext::Sqlite(Default::default()),
        };
        assert_eq!(refused(&sqlite, &ok).message, ddl::not_available().message);
    }

    #[test]
    fn the_frame_is_local_to_the_transaction() {
        let sql = ddl_begin_sql(5, 600_000);
        assert!(
            sql.starts_with(
                "BEGIN ISOLATION LEVEL READ COMMITTED; SET LOCAL lock_timeout = '5s'; \
                 SET LOCAL idle_in_transaction_session_timeout = '30s'; "
            ),
            "{sql}"
        );
        // The statement bound is set local (`set_config(…, true)`), and only lowers the
        // session's own.
        assert!(sql.contains("set_config('statement_timeout',"), "{sql}");
        assert!(sql.contains("THEN '600000' ELSE s.setting END, true)"), "{sql}");
        assert!(sql.contains("OPERATOR(pg_catalog.>) 600000"), "{sql}");
        assert!(!sql.contains("SET statement_timeout"), "{sql}");
    }

    /// A step stopped as cancelled is the time bound's refusal unless a cancel was asked.
    #[test]
    fn a_cancel_nobody_asked_for_is_the_statement_bound() {
        let cancelled = || {
            DdlFailure::Cancelled(
                AppError::new(ErrorKind::Cancelled, "canceling statement").with_sqlstate("57014"),
            )
        };
        let DdlFailure::Refused(e) = cancelled().timed_out_unless(false) else {
            panic!("not a refusal");
        };
        assert_eq!(e.kind, ErrorKind::Query);
        assert!(e.message.starts_with("canceling statement\n"), "{}", e.message);
        assert!(e.message.contains("at most 600 s"), "{}", e.message);
        assert_eq!(e.sqlstate.as_deref(), Some("57014"));
        assert!(matches!(
            cancelled().timed_out_unless(true),
            DdlFailure::Cancelled(_)
        ));
        assert!(matches!(
            DdlFailure::Lost.timed_out_unless(false),
            DdlFailure::Lost
        ));
    }

    #[test]
    fn server_text_is_bounded_and_inert() {
        let huge = "x".repeat(1 << 20);
        let text = server_text(
            &format!("invalid input syntax: \"{huge}\""),
            Some(&huge),
            Some(&huge),
        );
        assert!(
            text.chars().count() < 3 * (MAX_SERVER_TEXT_CHARS + 16),
            "{}",
            text.len()
        );
        assert_eq!(text.matches('…').count(), 3);
        assert_eq!(
            server_text("a\u{202e}b\rc", Some("line 1\nline 2\t."), None),
            "a\\u{202e}b\\u{d}c\nDETAIL: line 1\nline 2\t."
        );
        assert_eq!(
            server_text("m", None, Some("Use USING.")),
            "m\nHINT: Use USING."
        );
    }

    /// The outcomes of the trait's obligations: a refusal is an outcome, a cancel an error,
    /// a link lost before `COMMIT` an outcome that says nothing was applied, and lost at
    /// `COMMIT` an error (unknown outcome).
    #[test]
    fn outcomes_before_and_at_commit() {
        let refused = || DdlFailure::Refused(AppError::new(ErrorKind::Query, "boom"));
        let cancelled = || DdlFailure::Cancelled(AppError::new(ErrorKind::Cancelled, "stop"));

        let o = failed_before_commit(Some(2), refused()).unwrap();
        assert!(!o.applied);
        assert_eq!((o.failed_index, o.committed), (Some(2), 0));
        assert_eq!(o.error.unwrap().message, "boom");
        assert_eq!(
            failed_before_commit(None, cancelled()).unwrap_err().kind,
            ErrorKind::Cancelled
        );
        let o = failed_before_commit(Some(0), DdlFailure::Lost).unwrap();
        assert!(!o.applied);
        assert_eq!(o.failed_index, Some(0));
        let e = o.error.unwrap();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::ConnectionLost, DDL_LOST_BEFORE_COMMIT)
        );

        let o = failed_at_commit(refused()).unwrap();
        assert!(!o.applied);
        assert_eq!(o.failed_index, None);
        assert_eq!(
            failed_at_commit(cancelled()).unwrap_err().kind,
            ErrorKind::Cancelled
        );
        assert_eq!(
            failed_at_commit(DdlFailure::Lost).unwrap_err().kind,
            ErrorKind::ConnectionLost
        );
    }

    #[test]
    fn read_errors_keep_their_meaning() {
        let of = |kind| DdlFailure::of_read(AppError::new(kind, "m"));
        assert!(matches!(of(ErrorKind::Cancelled), DdlFailure::Cancelled(_)));
        for kind in [
            ErrorKind::ConnectionLost,
            ErrorKind::Connection,
            ErrorKind::Io,
        ] {
            assert!(matches!(of(kind), DdlFailure::Lost), "{kind:?}");
        }
        assert!(matches!(of(ErrorKind::Query), DdlFailure::Refused(_)));
        let long = DdlFailure::of_read(AppError::new(ErrorKind::Query, "y".repeat(10_000)));
        let DdlFailure::Refused(e) = long else {
            panic!()
        };
        assert_eq!(e.message.chars().count(), MAX_SERVER_TEXT_CHARS + 1);
    }

    /// The probe compares the transaction's timestamp with the statement's, with every
    /// name qualified (a schema of the session's `search_path` cannot shadow them).
    #[test]
    fn probe_names_the_catalog() {
        assert_eq!(DDL_TX_PROBE.matches("pg_catalog.").count(), 3);
    }
}

#[async_trait]
impl SessionBase for PgSession {
    fn server_version(&self) -> String {
        self.version.clone()
    }

    fn tls_state(&self) -> TlsState {
        self.tls_state
    }

    async fn list_schemas(&self) -> AppResult<Vec<String>> {
        let _gate = self.gate.read().await;
        let rows = self
            .client()?
            .query(
                "SELECT nspname::pg_catalog.text FROM pg_catalog.pg_namespace \
                 WHERE nspname OPERATOR(pg_catalog.<>) \
                   ALL (ARRAY['pg_catalog', 'information_schema']::pg_catalog.name[]) \
                 AND nspname OPERATOR(pg_catalog.!~~) 'pg\\_toast%' \
                 AND nspname OPERATOR(pg_catalog.!~~) 'pg\\_temp\\_%' \
                 ORDER BY nspname",
                &[],
            )
            .await
            .map_err(map_err)?;
        Ok(rows.iter().map(|r| r.get::<_, String>(0)).collect())
    }

    async fn list_objects(&self, schema: Option<&str>) -> AppResult<Vec<DbObject>> {
        let _gate = self.gate.read().await;
        let schema = schema.unwrap_or("public").to_string();
        let rows = self
            .client()?
            .query(
                "SELECT c.relname::pg_catalog.text, c.relkind::pg_catalog.text FROM pg_catalog.pg_class c \
                 JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) c.relnamespace \
                 WHERE n.nspname OPERATOR(pg_catalog.=) $1::pg_catalog.text \
                 AND c.relkind OPERATOR(pg_catalog.=) ANY (ARRAY['r', 'p', 'v', 'm']::pg_catalog.\"char\"[])",
                &[&schema],
            )
            .await
            .map_err(map_catalog_err)?;
        let mut out: Vec<DbObject> = rows
            .iter()
            .map(|r| {
                let kind: String = r.get(1);
                DbObject {
                    schema: Some(schema.clone()),
                    name: r.get(0),
                    kind: if kind == "v" || kind == "m" {
                        ObjectKind::View
                    } else {
                        ObjectKind::Table
                    },
                }
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    async fn count_rows(&self, obj: &ObjectRef, exact_threshold: u64) -> AppResult<RowCount> {
        let _gate = self.gate.read().await;
        let q = qualified(Dialect::Postgres, obj);
        let row = self
            .client()?
            .query_opt(
                "SELECT c.reltuples::pg_catalog.float8 FROM pg_catalog.pg_class c \
                 WHERE c.oid OPERATOR(pg_catalog.=) $1::pg_catalog.text::pg_catalog.regclass",
                &[&q],
            )
            .await
            .map_err(|e| map_missing(e, obj))?;
        if let Some(row) = row {
            let est: f64 = row.get(0);
            // reltuples is -1 when the table was never analyzed: unknown, count exactly.
            if est > exact_threshold as f64 {
                return Ok(RowCount::Estimate(est as u64));
            }
        }
        let row = self
            .client()?
            .query_one(&format!("SELECT pg_catalog.count(*) FROM {q}"), &[])
            .await
            .map_err(|e| map_missing(e, obj))?;
        let n: i64 = row.get(0);
        Ok(RowCount::Exact(n.max(0) as u64))
    }

    fn is_lost(&self) -> bool {
        self.client().is_err()
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        Arc::new(PgCanceller {
            token: self.cancel.clone(),
            tls: self.tls.clone(),
            to: self.cancel_to.clone(),
            tls_only: cancel_needs_tls(self.tls_state),
            sent: self.cancels.clone(),
        })
    }

    async fn close(&self) -> AppResult<()> {
        let deadline = tokio::time::Instant::now() + CLOSE_GRACE;
        self.lost.store(true, Ordering::SeqCst);
        let client = self.client.lock().ok().and_then(|mut slot| slot.take());
        // A call in flight holds a clone: its statement is cancelled first, or the close
        // would wait for it (not every caller cancels before closing).
        if client.as_ref().is_some_and(|c| Arc::strong_count(c) > 1) {
            let _ = tokio::time::timeout_at(deadline, self.canceller().cancel()).await;
        }
        // Without our handle the connection sends Terminate once the calls in flight end.
        drop(client);
        let task = self.conn_task.lock().ok().and_then(|mut g| g.take());
        if let Some(mut task) = task
            && tokio::time::timeout_at(deadline, &mut task).await.is_err()
        {
            task.abort();
        }
        Ok(())
    }

    async fn catalog(&self, schema: Option<&str>) -> AppResult<Catalog> {
        let _gate = self.gate.read().await;
        let schema = schema.unwrap_or("public").to_string();
        // One query; LEFT JOIN keeps column-less tables. Ordered by attnum = definition order.
        let rows = self
            .client()?
            .query(
                "SELECT c.relname::pg_catalog.text, c.relkind::pg_catalog.text, a.attname::pg_catalog.text, \
                 pg_catalog.format_type(a.atttypid, a.atttypmod) \
                 FROM pg_catalog.pg_class c \
                 JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) c.relnamespace \
                 LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid OPERATOR(pg_catalog.=) c.oid \
                 AND a.attnum OPERATOR(pg_catalog.>) 0 AND NOT a.attisdropped \
                 WHERE n.nspname OPERATOR(pg_catalog.=) $1::pg_catalog.text \
                 AND c.relkind OPERATOR(pg_catalog.=) ANY (ARRAY['r', 'p', 'v', 'm']::pg_catalog.\"char\"[]) \
                 ORDER BY c.relname, c.oid, a.attnum",
                &[&schema],
            )
            .await
            .map_err(map_catalog_err)?;
        Ok(group_rows(
            Some(schema),
            rows.iter().map(|r| {
                let kind: String = r.get(1);
                let kind = if kind == "v" || kind == "m" {
                    ObjectKind::View
                } else {
                    ObjectKind::Table
                };
                let col = r.get::<_, Option<String>>(2).map(|name| CatalogColumn {
                    name,
                    type_name: r.get::<_, Option<String>>(3).unwrap_or_default(),
                });
                (r.get::<_, String>(0), kind, col)
            }),
        ))
    }

    async fn list_databases(&self) -> AppResult<Vec<String>> {
        let _gate = self.gate.read().await;
        let rows = self
            .client()?
            .query(
                "SELECT datname::pg_catalog.text FROM pg_catalog.pg_database \
                 WHERE NOT datistemplate AND datallowconn ORDER BY datname",
                &[],
            )
            .await
            .map_err(map_err)?;
        Ok(rows.iter().map(|r| r.get::<_, String>(0)).collect())
    }
}

#[async_trait]
impl Session for PgSession {
    fn dialect(&self) -> Dialect {
        Dialect::Postgres
    }

    async fn query(&self, stmt: &Statement) -> AppResult<ResultSet> {
        self.query_with(stmt, false).await
    }

    async fn query_full(&self, stmt: &Statement) -> AppResult<ResultSet> {
        self.query_with(stmt, true).await
    }

    /// Takes the gate exclusive, like `apply`: a commit in progress ends first, and no
    /// other call is pipelined on the connection while the cancel is armed.
    async fn query_cancellable(
        &self,
        stmt: &Statement,
        cancel: &StatementCancel,
    ) -> AppResult<ResultSet> {
        let _gate = self.gate.write().await;
        cancel.arm(self.canceller())?;
        let out = self.query_held(stmt, false).await;
        cancel.disarm().await;
        out
    }

    async fn apply(&self, stmts: &[Statement], expect_one: &[bool]) -> AppResult<ApplyOutcome> {
        self.apply_probed(stmts, expect_one, &[]).await
    }

    async fn apply_probed(
        &self,
        stmts: &[Statement],
        expect_one: &[bool],
        probes: &[Option<Statement>],
    ) -> AppResult<ApplyOutcome> {
        self.apply_checked(stmts, expect_one, probes, None).await
    }

    async fn apply_guarded(
        &self,
        stmts: &[Statement],
        expect_one: &[bool],
        probes: &[Option<Statement>],
        guard: &dml::TableGuard,
    ) -> AppResult<ApplyOutcome> {
        self.apply_checked(stmts, expect_one, probes, Some(guard))
            .await
    }

    async fn table_info(&self, obj: &ObjectRef) -> AppResult<TableInfo> {
        let _gate = self.gate.read().await;
        let rel = self.relation(obj).await?;
        self.table_info_of(&rel, obj).await
    }

    async fn table_identity(&self, obj: &ObjectRef) -> AppResult<Option<String>> {
        let _gate = self.gate.read().await;
        let oid = self.relation(obj).await?.oid;
        let identity = table_identity_of(&*self.client()?, oid)
            .await
            .map_err(map_catalog_err)?;
        Ok(Some(dml::bind_server(self.server.as_deref(), &identity)))
    }

    fn server_identity(&self) -> Option<&str> {
        self.server.as_deref()
    }

    async fn ddl_context(&self, obj: &ObjectRef) -> AppResult<DdlContext> {
        if !self.structure_editing {
            return Err(ddl::not_available());
        }
        let _gate = self.gate.read().await;
        self.ddl_context_held(obj).await
    }

    async fn apply_ddl_cancellable(
        &self,
        ctx: &DdlContext,
        plan: &DdlPlan,
        cancel: &StatementCancel,
    ) -> AppResult<StructureOutcome> {
        if !self.structure_editing {
            return Err(ddl::not_available());
        }
        self.run_ddl(ctx, plan, cancel).await
    }

    async fn table_ddl(&self, obj: &ObjectRef) -> AppResult<String> {
        let _gate = self.gate.read().await;
        let rel = self.relation(obj).await?;
        self.table_ddl_of(&rel).await
    }

    async fn execute(&self, sql: &str) -> AppResult<StatementOutcome> {
        let _gate = self.gate.read().await;
        let start = Instant::now();
        let out = self.run(sql, false).await?;
        Ok(StatementOutcome {
            // A command keeps its row count next to rows a rule sent (psql: "INSERT 0 3").
            rows_affected: (out.result.is_none() || out.command).then_some(out.affected),
            result: out.result,
            elapsed_ms: start.elapsed().as_millis() as u64,
            ..Default::default()
        })
    }

    async fn list_routines(&self, schema: Option<&str>) -> AppResult<Vec<DbRoutine>> {
        let _gate = self.gate.read().await;
        let schema = schema.map(String::from);
        let rows = self
            .client()?
            .query(
                "SELECT DISTINCT n.nspname::pg_catalog.text, p.proname::pg_catalog.text, \
                 p.prokind::pg_catalog.text \
                 FROM pg_catalog.pg_proc p \
                 JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) p.pronamespace \
                 WHERE p.prokind OPERATOR(pg_catalog.=) ANY (ARRAY['f', 'p']::pg_catalog.\"char\"[]) \
                 AND n.nspname OPERATOR(pg_catalog.<>) \
                   ALL (ARRAY['pg_catalog', 'information_schema']::pg_catalog.name[]) \
                 AND n.nspname OPERATOR(pg_catalog.!~~) 'pg\\_toast%' \
                 AND n.nspname OPERATOR(pg_catalog.!~~) 'pg\\_temp\\_%' \
                 AND ($1::pg_catalog.text IS NULL OR n.nspname OPERATOR(pg_catalog.=) $1::pg_catalog.text) \
                 ORDER BY 1, 2, 3",
                &[&schema],
            )
            .await
            .map_err(map_catalog_err)?;
        Ok(rows
            .iter()
            .map(|r| DbRoutine {
                schema: Some(r.get(0)),
                name: r.get(1),
                kind: if r.get::<_, String>(2) == "p" {
                    RoutineKind::Procedure
                } else {
                    RoutineKind::Function
                },
            })
            .collect())
    }

    async fn stream_rows(&self, stmt: &Statement, out: super::RowSender) -> AppResult<u64> {
        self.stream_with(stmt, &out).await
    }

    async fn schema_graph(&self, schema: Option<&str>) -> AppResult<SchemaGraph> {
        let mut read = GraphRead::new(GraphLimits::DEFAULT);
        self.read_schema_graph(schema, &mut read).await
    }

    #[cfg(any(test, feature = "test-hooks"))]
    async fn schema_graph_limited(
        &self,
        schema: Option<&str>,
        limits: GraphLimits,
    ) -> (AppResult<SchemaGraph>, usize) {
        let mut read = GraphRead::new(limits);
        let graph = self.read_schema_graph(schema, &mut read).await;
        (graph, read.name_bytes())
    }

    async fn insert_batches(
        &self,
        prelude: &[String],
        target: &super::bulk::BulkTarget,
        rx: super::bulk::BulkReceiver,
        cancelled: &(dyn Fn() -> bool + Send + Sync),
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> AppResult<super::bulk::BulkOutcome> {
        self.bulk_with(prelude, target, rx, cancelled, progress)
            .await
    }
}

/// `Session::stream_rows`. Before anything runs: the statement must be a plain read for the
/// safe-mode classifier, and `prepare` must report its columns (no column, a syntax error or
/// several statements: refused, nothing executed). Then the reads of `run` (no parameter:
/// `simple_query_raw`) and of `query_bound` (parameters: the text wrapper through
/// `query_raw`), without the row cap, every value whole, each batch sent as soon as it is
/// full. `gate` is held exclusive, like `apply`: nothing is pipelined behind the stream on
/// the connection, so a cancel request (which targets the backend, not a statement) only
/// meets it. tokio-postgres reads the socket only as fast as rows are taken, so a reader
/// that stops makes the server wait instead of filling memory. A reader that goes away
/// mid-stream: the query is cancelled on the server and what it already sent is read and
/// dropped, so the next call finds the connection idle, outside any transaction.
mod stream {
    use std::pin::Pin;

    use futures_util::{Stream, StreamExt};
    use tokio_postgres::types::Type;
    use tokio_postgres::{Client, SimpleQueryMessage};

    use super::{
        PgSession, bound, cell_from_text, column_metas, decode_bytea_escape, map_err,
        multiple_commands, text_wrapper,
    };
    use crate::driver::query::Statement;
    use crate::driver::{
        Dialect, RowBatch, RowBuffer, RowSender, SessionBase, not_a_read, refuse_unless_read,
        stream_cancelled,
    };
    use crate::error::{AppError, AppResult, ErrorKind};
    use crate::value::{CellValue, bytes_whole, decode_hex};

    /// A value for a file: as [`cell_from_text`] with text and JSON whole, and every byte
    /// of a `bytea`, in either output format (hex, or `escape` when the session's
    /// `bytea_output` was changed). A `bytea` that does not decode is refused: a file never
    /// gets its text in place of the bytes.
    fn whole_cell(ty: &Type, s: &str) -> AppResult<CellValue> {
        if *ty != Type::BYTEA {
            return Ok(cell_from_text(Some(ty), s, true));
        }
        match s.strip_prefix("\\x") {
            Some(hex) => decode_hex(hex),
            None => decode_bytea_escape(s),
        }
        .map(|b| bytes_whole(&b))
        .ok_or_else(|| AppError::new(ErrorKind::Query, "a bytea value could not be decoded"))
    }

    /// One row for a file, column `i`'s text from `get(i)` (`None` = NULL).
    fn whole_row<'a>(
        types: &[Type],
        get: impl Fn(usize) -> AppResult<Option<&'a str>>,
    ) -> AppResult<Vec<CellValue>> {
        let mut row = Vec::with_capacity(types.len());
        for (i, ty) in types.iter().enumerate() {
            row.push(match get(i)? {
                None => CellValue::Null,
                Some(s) => whole_cell(ty, s)?,
            });
        }
        Ok(row)
    }

    impl PgSession {
        pub(super) async fn stream_with(
            &self,
            stmt: &Statement,
            out: &RowSender,
        ) -> AppResult<u64> {
            refuse_unless_read(Dialect::Postgres, &stmt.sql)?;
            let _gate = self.gate.write().await;
            // Held until the stream ends: a `close` meanwhile cancels the query first.
            let client = self.client()?;
            let prepared = match client.prepare(&stmt.sql).await {
                Ok(p) => p,
                Err(e) if multiple_commands(&e) => {
                    return Err(AppError::new(
                        ErrorKind::Invalid,
                        "execute accepts exactly one statement",
                    ));
                }
                Err(e) => return Err(self.map_live_err(e)),
            };
            let types: Vec<Type> = prepared
                .columns()
                .iter()
                .map(|c| c.type_().clone())
                .collect();
            if types.is_empty() {
                return Err(not_a_read());
            }
            let named: Vec<(String, Type)> = prepared
                .columns()
                .iter()
                .zip(&types)
                .map(|(c, t)| (c.name().to_string(), t.clone()))
                .collect();
            out.send(RowBatch::Columns(column_metas(&named)))
                .await
                .map_err(|_| stream_cancelled())?;
            if stmt.params.is_empty() {
                self.stream_simple(&client, &stmt.sql, &types, out).await
            } else {
                self.stream_bound(&client, stmt, &types, out).await
            }
        }

        async fn stream_simple(
            &self,
            client: &Client,
            sql: &str,
            types: &[Type],
            out: &RowSender,
        ) -> AppResult<u64> {
            let stream = client
                .simple_query_raw(sql)
                .await
                .map_err(|e| self.map_live_err(e))?;
            let mut stream = std::pin::pin!(stream);
            let mut buf = RowBuffer::default();
            while let Some(m) = stream.next().await {
                let SimpleQueryMessage::Row(r) = m.map_err(|e| self.map_live_err(e))? else {
                    continue;
                };
                let row = match whole_row(types, |i| Ok(r.get(i))) {
                    Ok(row) => row,
                    Err(e) => return Err(self.stop_on(stream.as_mut(), e).await),
                };
                if let Some(batch) = buf.push(row)
                    && out.send(batch).await.is_err()
                {
                    return Err(self.abandon(stream.as_mut()).await);
                }
            }
            buf.finish(out).await
        }

        async fn stream_bound(
            &self,
            client: &Client,
            stmt: &Statement,
            types: &[Type],
            out: &RowSender,
        ) -> AppResult<u64> {
            let stream = client
                .query_raw(text_wrapper(&stmt.sql, types.len()).as_str(), bound(stmt))
                .await
                .map_err(|e| self.map_live_err(e))?;
            let mut stream = std::pin::pin!(stream);
            let mut buf = RowBuffer::default();
            while let Some(row) = stream.next().await {
                let row = row.map_err(|e| self.map_live_err(e))?;
                let cells =
                    match whole_row(types, |i| row.try_get(i).map_err(|e| self.map_live_err(e))) {
                        Ok(cells) => cells,
                        Err(e) => return Err(self.stop_on(stream.as_mut(), e).await),
                    };
                if let Some(batch) = buf.push(cells)
                    && out.send(batch).await.is_err()
                {
                    return Err(self.abandon(stream.as_mut()).await);
                }
            }
            buf.finish(out).await
        }

        /// The reader went away mid-stream: [`Self::stop_on`] with `Cancelled`.
        async fn abandon<S, T>(&self, stream: Pin<&mut S>) -> AppError
        where
            S: Stream<Item = Result<T, tokio_postgres::Error>>,
        {
            self.stop_on(stream, stream_cancelled()).await
        }

        /// Ends a stream early with `err`: cancels the query on the server, then reads and
        /// drops what is left until the server is ready again (a lost link is returned
        /// instead). If the cancel cannot be sent, the stream is dropped and the
        /// connection task discards the rest.
        async fn stop_on<S, T>(&self, mut stream: Pin<&mut S>, err: AppError) -> AppError
        where
            S: Stream<Item = Result<T, tokio_postgres::Error>>,
        {
            if self.canceller().cancel().await.is_ok() {
                while let Some(m) = stream.next().await {
                    if let Err(e) = m {
                        let lost = map_err(e);
                        if lost.kind == ErrorKind::ConnectionLost {
                            return lost;
                        }
                    }
                }
            }
            err
        }
    }
}

/// `Session::insert_batches` (see `driver::bulk`). `gate` is held exclusive for the whole
/// transaction, like `apply`: nothing else is pipelined on the connection, so a cancel
/// request only ever meets a statement of the import. The prelude statements and the
/// `INSERT`s go through the extended protocol, which takes exactly one command; the
/// values are parameters (text sent as `text` and cast by the server, bytes as `bytea`).
/// The script (`BEGIN`, `SET LOCAL lock_timeout`, `COMMIT`, `ROLLBACK`) is the driver's own.
/// An `INSERT` is prepared once per shape (a full statement, the last one, a single row of
/// the diagnosis). Names longer than the server's `max_identifier_length` are refused:
/// PostgreSQL would cut them and write to whatever column the first bytes name.
///
/// A transaction that cannot be rolled back, or a call dropped while its transaction is
/// open, drops the connection: the server ends the transaction and the session is lost.
mod bulk {
    use std::sync::Arc;

    use async_trait::async_trait;
    use tokio_postgres::Client;
    use tokio_postgres::types::ToSql;

    use super::{PgSession, bound};
    use crate::driver::Dialect;
    use crate::driver::bulk::{
        BulkLimits, BulkOutcome, BulkReceiver, BulkTarget, MAX_BATCH_PARAMS, TxExec, run_bulk,
    };
    use crate::driver::query::Statement;
    use crate::error::{AppError, AppResult, ErrorKind};

    /// Parameters one statement can bind: the protocol counts them on 16 bits.
    const MAX_PARAMS: usize = 65_535;
    /// Prepared `INSERT` shapes kept at once.
    const SHAPES: usize = 4;

    struct PgExec<'a> {
        session: &'a PgSession,
        /// Held until the insert ends: a `close` meanwhile cancels the statement first.
        client: Arc<Client>,
        /// The last `INSERT` shapes, most recent first.
        prepared: Vec<(String, tokio_postgres::Statement)>,
        /// A transaction may be open on the connection.
        open: bool,
    }

    /// Dropped mid-transaction (the caller's task was aborted): the connection goes.
    impl Drop for PgExec<'_> {
        fn drop(&mut self) {
            if self.open {
                self.session.drop_connection();
            }
        }
    }

    impl PgExec<'_> {
        async fn shape(&mut self, sql: &str) -> AppResult<tokio_postgres::Statement> {
            if let Some(i) = self.prepared.iter().position(|(known, _)| known == sql) {
                let hit = self.prepared.remove(i);
                let statement = hit.1.clone();
                self.prepared.insert(0, hit);
                return Ok(statement);
            }
            let statement = self
                .client
                .prepare(sql)
                .await
                .map_err(|e| self.session.map_live_err(e))?;
            self.prepared.truncate(SHAPES - 1);
            self.prepared.insert(0, (sql.to_string(), statement.clone()));
            Ok(statement)
        }
    }

    #[async_trait]
    impl TxExec for PgExec<'_> {
        /// The script's own statements (one command each by construction): the simple
        /// protocol, which also ends a transaction a failed statement aborted.
        async fn batch(&mut self, sql: &str) -> AppResult<()> {
            self.client
                .batch_execute(sql)
                .await
                .map_err(|e| self.session.map_live_err(e))
        }

        /// The caller's statement: the extended protocol refuses more than one command.
        async fn prelude(&mut self, sql: &str) -> AppResult<()> {
            let none: Vec<&(dyn ToSql + Sync)> = Vec::new();
            self.client
                .execute_raw(sql, none)
                .await
                .map(|_| ())
                .map_err(|e| self.session.map_live_err(e))
        }

        async fn run(&mut self, stmt: &Statement) -> AppResult<u64> {
            let prepared = self.shape(&stmt.sql).await?;
            self.client
                .execute_raw(&prepared, bound(stmt))
                .await
                .map_err(|e| self.session.map_live_err(e))
        }

        async fn limits(&mut self, target: &BulkTarget) -> AppResult<BulkLimits> {
            let row = self
                .client
                .query_one("SELECT pg_catalog.current_setting('max_identifier_length')::int4", &[])
                .await
                .map_err(|e| self.session.map_live_err(e))?;
            let max: i32 = row.try_get(0).map_err(|e| self.session.map_live_err(e))?;
            let max = usize::try_from(max).unwrap_or(0);
            let names = target
                .object
                .schema
                .iter()
                .chain(std::iter::once(&target.object.name))
                .chain(target.columns.iter().map(|c| &c.name));
            for name in names {
                if name.len() > max {
                    return Err(AppError::new(
                        ErrorKind::Invalid,
                        format!(
                            "a table or column name is longer than this server allows \
                             ({max} bytes)"
                        ),
                    ));
                }
            }
            Ok(BulkLimits {
                max_params: MAX_BATCH_PARAMS.min(MAX_PARAMS),
                ..BulkLimits::default()
            })
        }

        async fn abandon(&mut self) {
            self.session.drop_connection();
            self.open = false;
        }
    }

    impl PgSession {
        pub(super) async fn bulk_with(
            &self,
            prelude: &[String],
            target: &BulkTarget,
            mut rx: BulkReceiver,
            cancelled: &(dyn Fn() -> bool + Send + Sync),
            progress: &(dyn Fn(u64) + Send + Sync),
        ) -> AppResult<BulkOutcome> {
            let _gate = self.gate.write().await;
            let client = self.client()?;
            let mut exec = PgExec {
                session: self,
                client,
                prepared: Vec::new(),
                open: true,
            };
            let out = run_bulk(
                &mut exec,
                Dialect::Postgres,
                prelude,
                target,
                &mut rx,
                &|| cancelled(),
                &|rows| progress(rows),
            )
            .await;
            // `run_bulk` returns with the transaction ended, or the connection abandoned.
            exec.open = false;
            out
        }
    }
}

// ---- Schema graph for ER diagrams (`Session::schema_graph`) ----
//
// One read = one transaction of this session's own: `BEGIN ISOLATION LEVEL REPEATABLE READ
// READ ONLY` (the four catalog statements see the same tables), `SET LOCAL search_path =
// pg_catalog, pg_temp` (no schema of the database can shadow a catalog table, function or
// operator the statements name), then, local to the transaction too, a `statement_timeout`
// (each statement bounded by the server, even when a cancel request cannot reach it) and
// an `idle_in_transaction_session_timeout` (the server ends a transaction this side
// stopped driving). The two limits never relax what the role or the database already
// sets: the smaller wins. All of it ends with the transaction; nothing is set at session
// level. Like `apply` and `query_cancellable`, the read takes `gate` exclusive: the
// client pipelines calls, another call must not run inside this transaction, and a cancel
// request (which targets the backend, not a statement) must only meet this read.
//
// Every statement of the read is one request that this side reads up to the server's
// ReadyForQuery: the simple protocol for the control statements, and for the catalog
// statements the extended protocol with an unnamed statement (`query_typed_raw`: Parse,
// Bind, Describe, Execute, Sync at once). No named statement is prepared: `prepare`
// returns before its Sync is answered and a dropped statement sends a Close nobody reads,
// so an error the server raises there (a statement timeout that fires as a statement
// ends) would be lost and the next statement would only meet an aborted transaction.
//
// The session may be a SQL tab's: a transaction the user left open there is never joined
// (its `COMMIT` would be ours): `GRAPH_TX_PROBE` sees it and the read is refused untouched.
//
// Scope (spec §5.1, D5): ordinary and partitioned tables, no partition, no view; unique
// keys from valid, non-partial indexes without expression; a table's own foreign keys.
// The catalog is readable by every role, so the graph is the one the sidebar lists,
// whatever the role may select: nothing here needs a privilege, and no table is opened or
// locked.

use super::graph::{
    self, GraphBuilder, GraphCap, GraphColumn, GraphLimits, GraphLink, GraphRead, SchemaGraph,
};

/// Sent alone, as one simple query, before the read's transaction. First column: `t` only
/// outside a transaction block. A transaction takes the statement timestamp of the
/// message that starts it, so the two are equal in the implicit transaction of this
/// message and differ in a block opened earlier. Second column: the session's current
/// schema, i.e. the first schema of its `search_path` that exists and that the role may
/// use (NULL when there is none), where the server would create an unqualified table. It
/// is the read's default schema: a bare name goes through the search path here as it does
/// in `relation`, instead of meaning `public`. Third column: the session's own
/// `statement_timeout` ([`statement_timeout_of`]), which bounds the message that opens the
/// read's transaction (#717). Names qualified: the session's `search_path` still applies
/// here.
const GRAPH_TX_PROBE: &str =
    "SELECT pg_catalog.now() OPERATOR(pg_catalog.=) pg_catalog.statement_timestamp(), \
     pg_catalog.current_schema(), pg_catalog.current_setting('statement_timeout')";

/// The session's `statement_timeout`, read after [`GRAPH_TX_PROBE`] was stopped as
/// cancelled: was it the session's limit (#717)?
const GRAPH_TIMEOUT_PROBE: &str = "SELECT pg_catalog.current_setting('statement_timeout')";

/// A `statement_timeout` as `current_setting` / `SHOW` give it: an integer in the largest
/// unit that divides it (`2ms`, `30s`, `5min`, `1h`, `1d`; no unit: milliseconds), `0`
/// (`Duration::ZERO`) when there is none. `None` when it does not read so.
fn statement_timeout_of(text: &str) -> Option<Duration> {
    let text = text.trim();
    let digits = text.find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len());
    let (n, unit) = text.split_at(digits);
    let n: u64 = n.parse().ok()?;
    let ms: u64 = match unit {
        "" | "ms" => 1,
        "s" => 1_000,
        "min" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => return None,
    };
    Some(Duration::from_millis(n.checked_mul(ms)?))
}

/// The limit a statement run under the session's `statement_timeout` is judged against:
/// none (`Duration::MAX`, never a timeout) when the setting is 0.
fn graph_limit_of(session: Duration) -> Duration {
    if session.is_zero() {
        Duration::MAX
    } else {
        session
    }
}

/// One row when the schema exists: its number of tables, counted up to `$2` (the table
/// cap + 1) and no further.
const GRAPH_COUNT_SQL: &str = "SELECT (SELECT count(*) FROM (SELECT 1 FROM pg_catalog.pg_class c \
       WHERE c.relnamespace = n.oid AND c.relkind IN ('r', 'p') AND NOT c.relispartition \
       LIMIT $2::int8) t) \
     FROM pg_catalog.pg_namespace n WHERE n.nspname = $1::text";

/// One row per column in definition order (a table without column: one row without
/// column, so at most columns + tables rows). The type is `format_type` under the read's `search_path`: built-in types
/// bare, the others schema-qualified, minus the prefix of the schema read for its own
/// types.
const GRAPH_COLUMNS_SQL: &str = "SELECT c.relname::text, a.attname::text, \
     CASE WHEN t.typnamespace = n.oid \
       AND left(format_type(a.atttypid, a.atttypmod), length(quote_ident(n.nspname)) + 1) \
         = quote_ident(n.nspname) || '.' \
       THEN substr(format_type(a.atttypid, a.atttypmod), length(quote_ident(n.nspname)) + 2) \
       ELSE format_type(a.atttypid, a.atttypmod) END, \
     a.attnotnull \
     FROM pg_catalog.pg_namespace n \
     JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid \
     LEFT JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 \
       AND NOT a.attisdropped \
     LEFT JOIN pg_catalog.pg_type t ON t.oid = a.atttypid \
     WHERE n.nspname = $1::text AND c.relkind IN ('r', 'p') AND NOT c.relispartition \
     ORDER BY c.relname, a.attnum \
     LIMIT $2::int8";

/// One row per unique key: valid, not partial, no expression part; its key columns in
/// index order (`INCLUDE` columns left out), with their number as a check.
const GRAPH_KEYS_SQL: &str = "SELECT c.relname::text, ix.indisprimary, \
     ARRAY(SELECT a.attname::text FROM generate_series(1, ix.indnkeyatts::int4) AS s(k) \
       JOIN pg_catalog.pg_attribute a ON a.attrelid = ix.indrelid \
         AND a.attnum = ix.indkey[s.k - 1] \
       ORDER BY s.k), \
     ix.indnkeyatts::int4 \
     FROM pg_catalog.pg_namespace n \
     JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid \
     JOIN pg_catalog.pg_index ix ON ix.indrelid = c.oid \
     WHERE n.nspname = $1::text AND c.relkind IN ('r', 'p') AND NOT c.relispartition \
       AND ix.indisunique AND ix.indisvalid AND ix.indislive \
       AND ix.indpred IS NULL AND ix.indexprs IS NULL \
     ORDER BY c.relname, ix.indexrelid \
     LIMIT $2::int8";

/// One row per foreign key of the schema's tables, columns in `conkey` / `confkey` order.
/// Own constraints only (the predicate of `PG_OWN_CONSTRAINT`: a key to a partitioned
/// table has one more row per referenced partition). A key that names a partition as its
/// target is given the partitioned table above it (`root`), since partitions are not in
/// the graph. The referenced table's schema is always named.
const GRAPH_LINKS_SQL: &str = "SELECT con.conname::text, c.relname::text, \
     ARRAY(SELECT a.attname::text FROM unnest(con.conkey) WITH ORDINALITY AS u(n, o) \
       JOIN pg_catalog.pg_attribute a ON a.attrelid = con.conrelid AND a.attnum = u.n \
       ORDER BY u.o), \
     rn.nspname::text, rc.relname::text, \
     ARRAY(SELECT a.attname::text FROM unnest(con.confkey) WITH ORDINALITY AS u(n, o) \
       JOIN pg_catalog.pg_attribute a ON a.attrelid = con.confrelid AND a.attnum = u.n \
       ORDER BY u.o), \
     con.confupdtype::text, con.confdeltype::text \
     FROM pg_catalog.pg_namespace n \
     JOIN pg_catalog.pg_class c ON c.relnamespace = n.oid \
     JOIN pg_catalog.pg_constraint con ON con.conrelid = c.oid \
     CROSS JOIN LATERAL (WITH RECURSIVE up(rel, depth) AS ( \
         SELECT con.confrelid, 0 \
         UNION ALL \
         SELECT i.inhparent, up.depth + 1 FROM up \
         JOIN pg_catalog.pg_class pc ON pc.oid = up.rel AND pc.relispartition \
         JOIN pg_catalog.pg_inherits i ON i.inhrelid = up.rel \
         WHERE up.depth < 64 \
       ) SELECT up.rel FROM up ORDER BY up.depth DESC LIMIT 1) root \
     JOIN pg_catalog.pg_class rc ON rc.oid = root.rel \
     JOIN pg_catalog.pg_namespace rn ON rn.oid = rc.relnamespace \
     WHERE n.nspname = $1::text AND c.relkind IN ('r', 'p') AND NOT c.relispartition \
       AND con.contype = 'f' \
       AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_constraint p \
         WHERE p.oid = con.conparentid AND p.conrelid = con.conrelid) \
     ORDER BY c.relname, con.conname \
     LIMIT $2::int8";

/// The four catalog statements of a read, each bound to the schema name (`$1`) and a
/// row limit (`$2`).
#[cfg(test)]
const GRAPH_SQL: [&str; 4] = [
    GRAPH_COUNT_SQL,
    GRAPH_COLUMNS_SQL,
    GRAPH_KEYS_SQL,
    GRAPH_LINKS_SQL,
];

/// What opens the read's transaction (see the notes above), one simple query. Its last
/// statement sets the two limits and returns them in milliseconds, one row each: the
/// read's own (`time`), or the session's current one when that is set and smaller. Being
/// last, the new statement timeout bounds the statements that follow, not the rest of this
/// message. After `SET LOCAL search_path`, every name here is the catalog's.
fn graph_begin_sql(time: Duration) -> String {
    // 0 would lift a bound.
    let ms = |d: Duration| d.as_millis().clamp(1, i32::MAX as u128);
    // Never shorter than a slow link needs between two statements of the read.
    let idle = ms(time.max(super::readonly::IDLE_LIMIT_FLOOR));
    let statement = ms(time);
    format!(
        "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; \
         SET LOCAL search_path = pg_catalog, pg_temp; \
         SELECT w.name, e.ms::text, set_config(w.name, e.ms::text, true) \
         FROM (VALUES ('idle_in_transaction_session_timeout', {idle}::int8), \
           ('{GRAPH_TIMEOUT_SETTING}', {statement}::int8)) AS w(name, ms) \
         JOIN pg_settings s ON s.name = w.name \
         CROSS JOIN LATERAL (SELECT CASE WHEN s.setting::int8 > 0 \
           THEN least(s.setting::int8, w.ms) ELSE w.ms END AS ms) e"
    )
}

const GRAPH_TIMEOUT_SETTING: &str = "statement_timeout";

/// How a statement of the read failed, from the server's SQLSTATE and message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GraphFailure {
    /// Stopped at the statement timeout: 57014 met once the limit it ran under has passed
    /// (in any language), or with the server's English wording.
    TimedOut,
    /// 25P02 inside the read's own transaction: the server stopped an earlier statement
    /// and that error did not reach this side.
    Interrupted,
    /// Anything else, a cancel request included: mapped like every other call.
    Other,
}

/// The only reading of a server message's text left in this driver (#441). A cancel
/// request and `statement_timeout` raise the same SQLSTATE (57014) from the same server
/// routine; only the wording differs ("canceling statement due to statement timeout" /
/// "… due to user request"), and it follows `lc_messages`. So it is a hint, never the
/// only test: [`graph_failure`] also takes a 57014 met once the limit has passed as the
/// timeout, which holds in any language. That limit is the one the statement ran under:
/// the session's own for the probe and the message that opens the transaction (#717), the
/// one the server confirmed for the others.
fn says_statement_timeout(message: &str) -> bool {
    message.contains("statement timeout")
}

fn graph_failure(
    code: Option<&SqlState>,
    message: &str,
    elapsed: Duration,
    limit: Duration,
) -> GraphFailure {
    match code {
        Some(c)
            if *c == SqlState::QUERY_CANCELED
                && (says_statement_timeout(message) || elapsed >= limit) =>
        {
            GraphFailure::TimedOut
        }
        Some(c) if *c == SqlState::IN_FAILED_SQL_TRANSACTION => GraphFailure::Interrupted,
        _ => GraphFailure::Other,
    }
}

/// Column `i` of a catalog row. The error never quotes the row: names are data.
fn graph_get<'a, T: tokio_postgres::types::FromSql<'a>>(
    r: &'a tokio_postgres::Row,
    i: usize,
) -> AppResult<T> {
    r.try_get(i)
        .map_err(|_| AppError::new(ErrorKind::Query, "unexpected value type in a catalog row"))
}

/// The read's transaction: if the call is dropped while it is open, the connection is
/// dropped with it (the server rolls back), as `rollback` does when it cannot roll back.
struct GraphTx<'a> {
    session: &'a PgSession,
    open: bool,
}

impl Drop for GraphTx<'_> {
    fn drop(&mut self) {
        if self.open {
            self.session.drop_connection();
        }
    }
}

/// The refusal of a statement that sent more than `rows` rows: one too many of `cap`.
struct RowCap {
    rows: usize,
    cap: GraphCap,
}

impl PgSession {
    /// The error of a statement of the read that started at `started` under the statement
    /// timeout `limit`. `in_tx`: inside the read's own transaction, where an aborted
    /// transaction can only be the read's.
    fn graph_err(
        &self,
        schema: &str,
        e: tokio_postgres::Error,
        (started, limit): (Instant, Duration),
        in_tx: bool,
    ) -> AppError {
        let message = e.as_db_error().map(|db| db.message()).unwrap_or_default();
        let failure = graph_failure(e.code(), message, started.elapsed(), limit);
        match failure {
            GraphFailure::TimedOut => graph::timed_out(schema),
            GraphFailure::Interrupted if in_tx => graph::interrupted(schema),
            _ => self.map_live_err(e),
        }
    }

    /// `schema`: `None` reads the session's current schema (see [`GRAPH_TX_PROBE`]).
    ///
    /// A read refused as cancelled (57014 "due to user request") while this side sent no
    /// cancel request runs once more (#686). PostgreSQL itself reports a statement timeout
    /// so when it fires while the statement is parsed: the timeout is armed for the
    /// message, fires, and is armed again for the statement, which clears its "timed
    /// out" mark, so the pending interrupt reads as a user's cancel. The probe and the
    /// message that opens the transaction run under the session's own limit, unknown
    /// here, so nothing tells that refusal from a cancel; a cancel request of an earlier
    /// call that lands late (#676) looks the same. A cancel sent for this session since
    /// the read started (the manager's, `close`) is never run again, and neither is a
    /// read whose session was lost.
    async fn read_schema_graph(
        &self,
        schema: Option<&str>,
        read: &mut GraphRead,
    ) -> AppResult<SchemaGraph> {
        let cancels = self.cancels.load(Ordering::SeqCst);
        match self.read_schema_graph_once(schema, read).await {
            Err(e)
                if e.kind == ErrorKind::Cancelled
                    && self.cancels.load(Ordering::SeqCst) == cancels
                    && self.client().is_ok() =>
            {
                read.restart();
                self.read_schema_graph_once(schema, read).await
            }
            done => done,
        }
    }

    /// One attempt of [`Self::read_schema_graph`].
    async fn read_schema_graph_once(
        &self,
        schema: Option<&str>,
        read: &mut GraphRead,
    ) -> AppResult<SchemaGraph> {
        let time = read.limits().time;
        let _gate = self.gate.write().await;
        let client = self.client()?;
        // The session's own statement timeout, if any, bounds the probe: unknown until it
        // answers, so read after a cancel, to tell its timeout from a cancel request.
        let started = Instant::now();
        let probe = match client.simple_query(GRAPH_TX_PROBE).await {
            Ok(probe) => probe,
            Err(e) => {
                let limit = if e.code() == Some(&SqlState::QUERY_CANCELED) {
                    self.session_graph_limit(&client).await
                } else {
                    None
                };
                let timing = (started, limit.unwrap_or(time));
                return Err(self.graph_err(schema.unwrap_or("(default)"), e, timing, false));
            }
        };
        let row = probe.iter().find_map(|m| match m {
            SimpleQueryMessage::Row(r) => Some(r),
            _ => None,
        });
        let idle = row.is_some_and(|r| r.try_get(0).ok().flatten() == Some("t"));
        if !idle {
            return Err(AppError::new(
                ErrorKind::Invalid,
                "a transaction is open on this session: commit or roll it back first",
            ));
        }
        let current = row.and_then(|r| r.try_get(1).ok().flatten());
        // The limit of the message that opens the transaction; the read's own when the
        // server did not say (as before #717).
        let session_limit = row
            .and_then(|r| r.try_get(2).ok().flatten())
            .and_then(statement_timeout_of)
            .map_or(time, graph_limit_of);
        let schema = schema.or(current).ok_or_else(graph::no_default_schema)?;
        read.set_schema(schema);
        let mut tx = GraphTx {
            session: self,
            open: true,
        };
        let result = self.graph_tx(&client, read, session_limit).await;
        if result.is_err() {
            self.rollback(&client).await;
        }
        tx.open = false;
        result
    }

    /// The session's `statement_timeout` as a limit ([`graph_limit_of`]); `None` when it
    /// cannot be read.
    async fn session_graph_limit(&self, client: &Client) -> Option<Duration> {
        let rows = client.simple_query(GRAPH_TIMEOUT_PROBE).await.ok()?;
        rows.iter()
            .find_map(|m| match m {
                SimpleQueryMessage::Row(r) => r.try_get(0).ok().flatten(),
                _ => None,
            })
            .and_then(statement_timeout_of)
            .map(graph_limit_of)
    }

    /// `BEGIN` with the read's settings, the four statements, `COMMIT`. On an error the
    /// caller rolls back. `session_limit`: the session's own statement timeout, under which
    /// the opening message runs.
    async fn graph_tx(
        &self,
        client: &Client,
        read: &mut GraphRead,
        session_limit: Duration,
    ) -> AppResult<SchemaGraph> {
        let schema = read.schema().to_string();
        let time = read.limits().time;
        let started = Instant::now();
        let begun = client
            .simple_query(&graph_begin_sql(time))
            .await
            .map_err(|e| self.graph_err(&schema, e, (started, session_limit), true))?;
        // The limit the server took: the read's, or a smaller one of the role or database.
        let timeout = begun
            .iter()
            .find_map(|m| {
                let SimpleQueryMessage::Row(r) = m else {
                    return None;
                };
                if r.try_get(0).ok().flatten() != Some(GRAPH_TIMEOUT_SETTING) {
                    return None;
                }
                r.try_get(1).ok().flatten()?.parse::<u64>().ok()
            })
            .map(Duration::from_millis)
            // Never read without a bound the server confirmed.
            .ok_or_else(|| {
                AppError::new(
                    ErrorKind::Query,
                    "the server did not take the time limit of the schema read",
                )
            })?;
        let graph = self.graph_statements(client, read, timeout).await?;
        let started = Instant::now();
        client
            .batch_execute("COMMIT")
            .await
            .map_err(|e| self.graph_err(&schema, e, (started, timeout), true))?;
        Ok(graph)
    }

    /// The four catalog statements, inside the read's transaction, each under the
    /// server's statement `timeout` and started only before the read's deadline.
    async fn graph_statements(
        &self,
        client: &Client,
        read: &mut GraphRead,
        timeout: Duration,
    ) -> AppResult<SchemaGraph> {
        let schema = read.schema().to_string();
        let limits = *read.limits();
        let rows_past = |n: usize| i64::try_from(GraphLimits::rows_past(n)).unwrap_or(i64::MAX);

        read.check_time()?;
        let mut count: Option<i64> = None;
        self.graph_rows(
            client,
            (&schema, timeout),
            (GRAPH_COUNT_SQL, rows_past(limits.tables)),
            RowCap {
                rows: 1,
                cap: GraphCap::Tables,
            },
            limits.tables,
            |r| {
                count = Some(graph_get(r, 0)?);
                Ok(())
            },
        )
        .await?;
        let count = count.ok_or_else(|| graph::schema_not_found(&schema))?;
        read.count_tables(count.max(0) as u64)?;

        let mut b = GraphBuilder::new(read, false);
        // A table without columns sends one row of its own.
        let column_rows = limits.columns.saturating_add(limits.tables);
        b.read().check_time()?;
        self.graph_rows(
            client,
            (&schema, timeout),
            (GRAPH_COLUMNS_SQL, rows_past(column_rows)),
            RowCap {
                rows: column_rows,
                cap: GraphCap::Columns,
            },
            limits.columns,
            |r| {
                let table: &str = graph_get(r, 0)?;
                b.table(table)?;
                if let Some(name) = graph_get::<Option<&str>>(r, 1)? {
                    let type_name = graph_get::<Option<&str>>(r, 2)?.unwrap_or_default();
                    b.read().count(GraphCap::Columns, 1)?;
                    let name = b.read().keep(name)?;
                    let type_name = b.read().keep(type_name)?;
                    b.column(
                        table,
                        GraphColumn {
                            name,
                            type_name,
                            nullable: !graph_get::<Option<bool>>(r, 3)?.unwrap_or(false),
                        },
                    )?;
                }
                Ok(())
            },
        )
        .await?;
        b.read().check_time()?;
        self.graph_rows(
            client,
            (&schema, timeout),
            (GRAPH_KEYS_SQL, rows_past(limits.key_columns)),
            RowCap {
                rows: limits.key_columns,
                cap: GraphCap::KeyColumns,
            },
            limits.key_columns,
            |r| {
                let table: &str = graph_get(r, 0)?;
                let primary: bool = graph_get(r, 1)?;
                let parts: i32 = graph_get(r, 3)?;
                b.read()
                    .count(GraphCap::KeyColumns, usize::try_from(parts).unwrap_or(0))?;
                let columns: Vec<&str> = graph_get(r, 2)?;
                // A part without a column name would leave a narrower, wrong key.
                if columns.len() as i64 == i64::from(parts) {
                    let columns = keep_all(b.read(), &columns)?;
                    b.key(table, primary, columns)?;
                }
                Ok(())
            },
        )
        .await?;
        b.read().check_time()?;
        self.graph_rows(
            client,
            (&schema, timeout),
            (GRAPH_LINKS_SQL, rows_past(limits.links)),
            RowCap {
                rows: limits.links,
                cap: GraphCap::Links,
            },
            limits.links,
            |r| {
                let columns: Vec<&str> = graph_get(r, 2)?;
                let read = b.read();
                read.count(GraphCap::Links, 1)?;
                read.count(GraphCap::LinkColumns, columns.len())?;
                let link = GraphLink {
                    name: read.keep(graph_get(r, 0)?)?,
                    table: read.keep(graph_get(r, 1)?)?,
                    columns: keep_all(read, &columns)?,
                    ref_schema: Some(read.keep(graph_get(r, 3)?)?),
                    ref_table: read.keep(graph_get(r, 4)?)?,
                    ref_columns: keep_all(read, &graph_get::<Vec<&str>>(r, 5)?)?,
                    on_update: read.keep(&pg_action(graph_get(r, 6)?))?,
                    on_delete: read.keep(&pg_action(graph_get(r, 7)?))?,
                };
                b.link(link)
            },
        )
        .await?;
        b.finish()
    }

    /// Runs one catalog statement of the read (`sql` bound to the schema name and a row
    /// `limit`: an unnamed statement of the extended protocol, both values bound with their
    /// types) and hands its rows to `each` as they arrive. More rows than `over.rows`
    /// refuse the schema as having more than `bound` of `over.cap` (`each` counts the
    /// same, and usually refuses first).
    async fn graph_rows(
        &self,
        client: &Client,
        (schema, timeout): (&str, Duration),
        (sql, limit): (&str, i64),
        over: RowCap,
        bound: usize,
        mut each: impl FnMut(&tokio_postgres::Row) -> AppResult<()> + Send,
    ) -> AppResult<()> {
        let timing = (Instant::now(), timeout);
        let fail = |e: tokio_postgres::Error| self.graph_err(schema, e, timing, true);
        let params: [(&(dyn ToSql + Sync), Type); 2] =
            [(&schema, Type::TEXT), (&limit, Type::INT8)];
        let stream = client.query_typed_raw(sql, params).await.map_err(&fail)?;
        let mut stream = std::pin::pin!(stream);
        let mut seen = 0usize;
        while let Some(row) = stream.next().await {
            let row = row.map_err(&fail)?;
            seen += 1;
            if seen > over.rows {
                return Err(graph::too_large(schema, over.cap, bound));
            }
            each(&row)?;
        }
        Ok(())
    }
}

/// Owned copies of `names`, each charged to `read` first.
fn keep_all(read: &mut GraphRead, names: &[&str]) -> AppResult<Vec<String>> {
    let bytes: usize = names.iter().map(|n| n.len()).sum();
    read.charge(bytes)?;
    Ok(names.iter().map(|n| n.to_string()).collect())
}

#[cfg(test)]
mod graph_tests {
    use super::*;
    use crate::safety::{self, StatementClass};

    /// Every catalog statement of a read is one constant, a pure read that names its
    /// columns, bound to the schema name and to a row limit; nothing is spliced.
    #[test]
    fn graph_statements_are_bound_reads() {
        for sql in GRAPH_SQL {
            assert_eq!(
                safety::classify(Dialect::Postgres, sql),
                StatementClass::Read,
                "{sql}"
            );
            assert!(!safety::star_outside_count(Dialect::Postgres, sql), "{sql}");
            assert_eq!(sql.matches("n.nspname = $1::text").count(), 1, "{sql}");
            assert_eq!(sql.matches("LIMIT $2::int8").count(), 1, "{sql}");
            assert!(!sql.contains("$3") && !sql.contains('{'), "{sql}");
            // Tables only, partitions folded: the same filter in the four statements.
            assert!(
                sql.contains("c.relkind IN ('r', 'p') AND NOT c.relispartition"),
                "{sql}"
            );
            // Every relation is named in pg_catalog (and the read pins the search_path).
            for (i, _) in sql.match_indices(" pg_") {
                assert!(sql[i + 1..].starts_with("pg_catalog."), "{sql}");
            }
        }
        for probe in [GRAPH_TX_PROBE, GRAPH_TIMEOUT_PROBE] {
            assert_eq!(safety::classify(Dialect::Postgres, probe), StatementClass::Read);
            // The session's own limit, which bounds the probe and the read's BEGIN (#717).
            assert!(
                probe.contains("pg_catalog.current_setting('statement_timeout')"),
                "{probe}"
            );
        }
    }

    #[test]
    fn graph_transaction_is_read_only_bounded_and_pinned() {
        let begin = graph_begin_sql(GraphLimits::DEFAULT.time);
        assert!(
            begin.starts_with(
                "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; \
                 SET LOCAL search_path = pg_catalog, pg_temp; SELECT "
            ),
            "{begin}"
        );
        // Both limits local to the transaction (`true`), 30 s each by default.
        assert!(begin.contains("set_config(w.name, e.ms::text, true)"), "{begin}");
        assert!(
            begin.contains(
                "('idle_in_transaction_session_timeout', 30000::int8), \
                 ('statement_timeout', 30000::int8)"
            ),
            "{begin}"
        );
        // A limit the role or the database already sets is never relaxed.
        assert!(
            begin.contains(
                "CASE WHEN s.setting::int8 > 0 THEN least(s.setting::int8, w.ms) ELSE w.ms END"
            ),
            "{begin}"
        );
        // Nothing is spliced but the two integers.
        assert_eq!(begin.matches("30000").count(), 2, "{begin}");
        // Never 0, which would lift the bound; the idle limit keeps its floor.
        let zero = graph_begin_sql(Duration::ZERO);
        assert!(zero.contains("('statement_timeout', 1::int8)"), "{zero}");
        assert!(
            zero.contains("('idle_in_transaction_session_timeout', 5000::int8)"),
            "{zero}"
        );
    }

    /// The server's timeout is a failure of the read, a cancel request is not, and an
    /// aborted transaction is never shown as such: whatever the moment it was aborted.
    #[test]
    fn graph_failures_are_told_apart() {
        let (soon, late) = (Duration::from_millis(5), Duration::from_secs(31));
        let limit = Duration::from_secs(30);
        let canceled = SqlState::QUERY_CANCELED;
        let cancelled = Some(&canceled);
        assert_eq!(
            graph_failure(cancelled, "canceling statement due to statement timeout", soon, limit),
            GraphFailure::TimedOut
        );
        // A cancel request, at any moment before the limit.
        assert_eq!(
            graph_failure(cancelled, "canceling statement due to user request", soon, limit),
            GraphFailure::Other
        );
        // A server that words its messages in another language: past the limit.
        let fr = "annulation de la requête à cause du délai écoulé pour l'exécution";
        assert_eq!(graph_failure(cancelled, fr, late, limit), GraphFailure::TimedOut);
        assert_eq!(graph_failure(cancelled, fr, soon, limit), GraphFailure::Other);
        // The statement after one the server stopped without this side seeing the error.
        assert_eq!(
            graph_failure(
                Some(&SqlState::IN_FAILED_SQL_TRANSACTION),
                "current transaction is aborted, commands ignored until end of transaction block",
                soon,
                limit
            ),
            GraphFailure::Interrupted
        );
        assert_eq!(
            graph_failure(Some(&SqlState::UNDEFINED_TABLE), "relation does not exist", late, limit),
            GraphFailure::Other
        );
        assert_eq!(graph_failure(None, "", late, limit), GraphFailure::Other);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::DriverKind;
    use crate::driver::tls::SslConfig;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// #664: the cancel is held to TLS exactly when the session negotiated it, for every
    /// mode and handshake outcome, and never for a state that is not TLS.
    #[test]
    fn cancel_needs_tls_follows_the_negotiated_state() {
        use SslMode::*;
        for mode in [Disable, Prefer, Require, VerifyCa, VerifyFull] {
            for encrypted in [false, true] {
                let state = TlsState::negotiated(mode, encrypted);
                assert_eq!(cancel_needs_tls(state), encrypted, "{mode:?} encrypted={encrypted}");
            }
        }
        for state in [TlsState::Off, TlsState::Unknown, TlsState::NotApplicable] {
            assert!(!cancel_needs_tls(state), "{state:?}");
        }
        for state in [TlsState::Unverified, TlsState::VerifiedCa, TlsState::Verified] {
            assert!(cancel_needs_tls(state), "{state:?}");
        }
    }

    /// The server declines TLS: only the SSL request went out, the answer fails the read
    /// and nothing more can be written.
    #[tokio::test]
    async fn tls_only_stream_sends_nothing_after_a_refusal() {
        let (ours, mut server) = tokio::io::duplex(64);
        let mut s = TlsOnly::new(ours);
        s.write_all(&SSL_REQUEST).await.unwrap();
        s.flush().await.unwrap();
        server.write_all(b"N").await.unwrap();
        let mut answer = [0u8; 1];
        let refused = s.read_exact(&mut answer).await.unwrap_err();
        assert_eq!(refused.to_string(), CANCEL_NEEDS_TLS);
        assert!(s.write_all(&[0, 0, 0, 16, 4, 210, 22, 46]).await.is_err());
        drop(s);
        let mut seen = Vec::new();
        server.read_to_end(&mut seen).await.unwrap();
        assert_eq!(seen, SSL_REQUEST);
    }

    /// Nothing but the SSL request goes out before the server's answer: a cancel request
    /// written first (a `Disable` mode) is refused, unsent.
    #[tokio::test]
    async fn tls_only_stream_refuses_anything_but_the_ssl_request_first() {
        let (ours, mut server) = tokio::io::duplex(64);
        let mut s = TlsOnly::new(ours);
        assert!(s.write_all(&[0, 0, 0, 16, 4, 210, 22, 46]).await.is_err());
        drop(s);
        let mut seen = Vec::new();
        server.read_to_end(&mut seen).await.unwrap();
        assert!(seen.is_empty(), "{seen:?}");
    }

    /// An old server answers the SSL request with an ErrorResponse ('E'): refused, with the
    /// fixed text, and nothing more goes out.
    #[tokio::test]
    async fn tls_only_stream_refuses_an_error_response_answer() {
        let (ours, mut server) = tokio::io::duplex(64);
        let mut s = TlsOnly::new(ours);
        s.write_all(&SSL_REQUEST).await.unwrap();
        server.write_all(b"Eoops").await.unwrap();
        let mut answer = [0u8; 1];
        let refused = s.read_exact(&mut answer).await.unwrap_err();
        assert_eq!(refused.to_string(), CANCEL_NEEDS_TLS);
        assert!(s.write_all(&[0, 0, 0, 16, 4, 210, 22, 46]).await.is_err());
        drop(s);
        let mut seen = Vec::new();
        server.read_to_end(&mut seen).await.unwrap();
        assert_eq!(seen, SSL_REQUEST);
    }

    /// The peer closes instead of answering: refused with the same fixed text as "N".
    #[tokio::test]
    async fn tls_only_stream_refuses_eof_in_the_answer_phase() {
        let (ours, mut server) = tokio::io::duplex(64);
        let mut s = TlsOnly::new(ours);
        s.write_all(&SSL_REQUEST).await.unwrap();
        let mut sent = [0u8; 8];
        server.read_exact(&mut sent).await.unwrap();
        drop(server);
        let mut answer = [0u8; 1];
        let refused = s.read_exact(&mut answer).await.unwrap_err();
        assert_eq!(refused.to_string(), CANCEL_NEEDS_TLS);
        assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused);
    }

    /// "N" is refused with the fixed text.
    #[tokio::test]
    async fn tls_only_stream_refuses_an_n_answer() {
        let (ours, mut server) = tokio::io::duplex(64);
        let mut s = TlsOnly::new(ours);
        s.write_all(&SSL_REQUEST).await.unwrap();
        server.write_all(b"N").await.unwrap();
        let mut answer = [0u8; 1];
        let refused = s.read_exact(&mut answer).await.unwrap_err();
        assert_eq!(refused.to_string(), CANCEL_NEEDS_TLS);
    }

    /// "S" followed in the SAME read by extra bytes: the guard reads exactly one byte, so
    /// the rest stays unread for the TLS layer (here it is the next thing a read returns).
    /// That is the safe outcome: no byte injected in clear text before the handshake is
    /// taken as protocol data, the class of CVE-2021-23222 (the guard never hands rustls
    /// anything beyond the "S" before the handshake runs).
    #[tokio::test]
    async fn tls_only_stream_reads_one_byte_of_the_answer() {
        let (ours, mut server) = tokio::io::duplex(64);
        let mut s = TlsOnly::new(ours);
        s.write_all(&SSL_REQUEST).await.unwrap();
        server.write_all(b"Sextra").await.unwrap();
        let mut first = [0u8; 16];
        let n = s.read(&mut first).await.unwrap();
        assert_eq!(&first[..n], b"S", "exactly the answer byte");
        let mut rest = [0u8; 5];
        s.read_exact(&mut rest).await.unwrap();
        assert_eq!(&rest, b"extra");
    }

    /// A write while the server's answer is awaited is refused, and nothing reaches it.
    #[tokio::test]
    async fn tls_only_stream_refuses_a_write_in_the_answer_phase() {
        let (ours, mut server) = tokio::io::duplex(64);
        let mut s = TlsOnly::new(ours);
        s.write_all(&SSL_REQUEST).await.unwrap();
        assert!(s.write_all(b"more").await.is_err());
        drop(s);
        let mut seen = Vec::new();
        server.read_to_end(&mut seen).await.unwrap();
        assert_eq!(seen, SSL_REQUEST);
    }

    /// A first write that is not a prefix of the SSL request is refused before any byte
    /// goes out, also when it starts like it and then differs.
    #[tokio::test]
    async fn tls_only_stream_refuses_a_non_prefix_write_before_sending() {
        for bad in [&[0u8, 0, 0, 8, 4, 210, 22, 46][..], &[0u8, 0, 0, 9][..], b"x"] {
            let (ours, mut server) = tokio::io::duplex(64);
            let mut s = TlsOnly::new(ours);
            assert!(s.write_all(bad).await.is_err(), "{bad:?}");
            drop(s);
            let mut seen = Vec::new();
            server.read_to_end(&mut seen).await.unwrap();
            assert!(seen.is_empty(), "{bad:?} reached the inner stream: {seen:?}");
        }
    }

    /// The server accepts TLS: from its "S" on, bytes pass both ways untouched.
    #[tokio::test]
    async fn tls_only_stream_passes_through_once_the_server_accepts() {
        let (ours, mut server) = tokio::io::duplex(64);
        let mut s = TlsOnly::new(ours);
        s.write_all(&SSL_REQUEST).await.unwrap();
        server.write_all(b"Shello").await.unwrap();
        let mut answer = [0u8; 1];
        s.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"S");
        let mut rest = [0u8; 5];
        s.read_exact(&mut rest).await.unwrap();
        assert_eq!(&rest, b"hello");
        s.write_all(b"tls records").await.unwrap();
        drop(s);
        let mut seen = Vec::new();
        server.read_to_end(&mut seen).await.unwrap();
        assert_eq!(&seen[8..], b"tls records");
    }

    /// Every SQLSTATE the driver maps, in both phases (#441): read from the code alone.
    #[test]
    fn server_errors_are_classified_by_sqlstate() {
        use ErrorKind::*;
        let cases: &[(&str, ErrorKind, ErrorKind)] = &[
            // (SQLSTATE, while connecting, on an open session) for a plain ERROR
            ("28P01", Auth, Auth),
            // Refused by the server's access rules: no password helps (#717). An
            // authentication method that failed is told apart by its routine
            // (`login_refusals_are_told_apart_by_routine`).
            ("28000", Connection, Query),
            ("57014", Cancelled, Cancelled),
            ("3D000", NotFound, NotFound),
            ("57P01", ConnectionLost, Query),
            ("57P02", ConnectionLost, Query),
            ("57P05", ConnectionLost, Query),
            ("25P03", ConnectionLost, Query),
            ("08000", Connection, Query),
            ("08003", Connection, Query),
            ("08006", Connection, Query),
            ("08001", Connection, Query),
            ("08004", Connection, Query),
            ("08P01", Connection, Query),
            ("53300", Connection, Connection),
            ("57P03", Connection, Connection),
            // Query, as on MySQL / MariaDB; the backend reads the SQLSTATE where it matters.
            ("42501", Query, Query),
            ("23505", Query, Query),
            ("23503", Query, Query),
            ("23502", Query, Query),
            ("23514", Query, Query),
            ("42P01", Query, Query),
            ("42703", Query, Query),
            ("3F000", Query, Query),
            ("42704", Query, Query),
            ("42601", Query, Query),
            ("40001", Query, Query),
            ("40P01", Query, Query),
            ("55P03", Query, Query),
            ("25006", Query, Query),
            ("25P02", Query, Query),
            ("XX000", Query, Query),
        ];
        for (state, connect, live) in cases {
            let code = SqlState::from_code(state);
            assert_eq!(
                kind_of(&code, Some(Severity::Error), Phase::Connect),
                *connect,
                "{state} connecting"
            );
            assert_eq!(
                kind_of(&code, Some(Severity::Error), Phase::Live),
                *live,
                "{state} live, ERROR"
            );
        }
    }

    /// The codes that can end a session end it only when the server says FATAL / PANIC
    /// (the non-localised severity): the same codes come as a plain ERROR from a foreign
    /// server (`postgres_fdw`, `dblink`) while the session is healthy.
    #[test]
    fn session_ending_codes_need_a_fatal_severity() {
        use ErrorKind::*;
        let codes = [
            "57P01", "57P02", "57P05", "25P03", "08000", "08003", "08006", "08001", "08004",
            "08P01",
        ];
        for state in codes {
            let code = SqlState::from_code(state);
            for fatal in [Severity::Fatal, Severity::Panic] {
                assert_eq!(
                    kind_of(&code, Some(fatal), Phase::Live),
                    ConnectionLost,
                    "{state} {fatal:?}"
                );
            }
            for plain in [Severity::Error, Severity::Warning] {
                assert_eq!(kind_of(&code, Some(plain), Phase::Live), Query, "{state} {plain:?}");
            }
            // Connecting: unchanged by the severity.
            let connecting = kind_of(&code, None, Phase::Connect);
            for sev in [Some(Severity::Fatal), Some(Severity::Error)] {
                assert_eq!(kind_of(&code, sev, Phase::Connect), connecting, "{state} connecting");
            }
        }
    }

    /// No non-localised severity (a server older than 9.6): the codes that ended the
    /// session before #441 still do, the ones added by #441 are plain `Query`.
    #[test]
    fn unknown_severity_keeps_the_previous_mapping() {
        use ErrorKind::*;
        for (state, live) in [
            ("57P01", ConnectionLost),
            ("57P02", ConnectionLost),
            ("57P05", Query),
            ("25P03", Query),
            ("08006", Query),
            ("08P01", Query),
        ] {
            let code = SqlState::from_code(state);
            assert_eq!(kind_of(&code, None, Phase::Live), live, "{state} without severity");
        }
    }

    /// A catalog read names a vanished object `NotFound`, keeps the server's text, and
    /// leaves other errors as they were mapped.
    #[test]
    fn catalog_reads_make_missing_objects_not_found() {
        for state in ["42P01", "3F000", "42704"] {
            let code = SqlState::from_code(state);
            let err = catalog_kind(AppError::new(ErrorKind::Query, "gone"), Some(&code));
            assert_eq!(err.kind, ErrorKind::NotFound, "{state}");
            assert_eq!(err.message, "gone");
        }
        for state in ["42703", "42501", "57014"] {
            let code = SqlState::from_code(state);
            let err = catalog_kind(AppError::new(ErrorKind::Query, "x"), Some(&code));
            assert_eq!(err.kind, ErrorKind::Query, "{state}");
        }
        assert_eq!(
            catalog_kind(AppError::new(ErrorKind::ConnectionLost, "x"), None).kind,
            ErrorKind::ConnectionLost
        );
    }

    #[test]
    fn login_refusals_are_auth_in_any_phase() {
        use ErrorKind::*;
        // A login refusal stays `Auth` (it drives the password prompt) in both phases, and
        // a privilege refusal never becomes one.
        for phase in [Phase::Connect, Phase::Live] {
            assert_eq!(kind_of(&SqlState::INVALID_PASSWORD, None, phase), Auth);
            assert_ne!(kind_of(&SqlState::INSUFFICIENT_PRIVILEGE, None, phase), Auth);
        }
    }

    /// 28000 is one code for a refusal of the access rules (pg_hba.conf: no entry, a
    /// `reject` line, a required client certificate; a role that may not log in) and for an
    /// authentication method that failed (LDAP, PAM, RADIUS, BSD: a password the user typed;
    /// also peer, ident, cert, GSSAPI). Only the second can be fixed by typing the password
    /// again: the server raises it from `auth_failed`, the first from `ClientAuthentication`
    /// or `InitializeSessionUserId`. Routines are source names, never translated (#717).
    #[test]
    fn login_refusals_are_told_apart_by_routine() {
        use ErrorKind::*;
        let rules = SqlState::INVALID_AUTHORIZATION_SPECIFICATION;
        let fatal = Some(Severity::Fatal);
        for phase in [Phase::Connect, Phase::Live] {
            assert_eq!(server_kind(&rules, fatal, Some("auth_failed"), phase), Auth);
            // A wrong password (scram-sha-256, md5, password) is 28P01 from any routine.
            for routine in [Some("auth_failed"), Some("ClientAuthentication"), None] {
                let code = SqlState::INVALID_PASSWORD;
                assert_eq!(server_kind(&code, fatal, routine, phase), Auth, "{routine:?}");
            }
        }
        for routine in [
            Some("ClientAuthentication"),
            Some("InitializeSessionUserId"),
            Some("anything_else"),
            None,
        ] {
            assert_eq!(
                server_kind(&rules, fatal, routine, Phase::Connect),
                Connection,
                "{routine:?}"
            );
        }
        // Other codes keep their mapping whatever the routine.
        let canceled = SqlState::QUERY_CANCELED;
        assert_eq!(server_kind(&canceled, None, Some("auth_failed"), Phase::Live), Cancelled);
    }

    /// A refusal of the access rules keeps the server's text, which names the host, user,
    /// database and encryption it saw (no secret), and says what to check; other errors
    /// keep the server's text alone.
    #[test]
    fn access_rule_refusal_says_what_to_check() {
        let rules = SqlState::INVALID_AUTHORIZATION_SPECIFICATION;
        let said = "no pg_hba.conf entry for host \"10.0.0.7\", user \"app\", database \"shop\", \
                    no encryption";
        let text = login_text(&rules, Some("ClientAuthentication"), said);
        assert!(text.starts_with(said), "{text}");
        assert!(text.contains("pg_hba.conf"), "{text}");
        assert!(text.contains("not a password"), "{text}");
        // In any language: the hint follows the routine, not the words.
        let fr = "aucune entrée dans pg_hba.conf pour l'hôte « 10.0.0.7 »";
        assert!(login_text(&rules, Some("ClientAuthentication"), fr).starts_with(fr));
        assert_ne!(login_text(&rules, Some("ClientAuthentication"), fr), fr);
        for (code, routine) in [
            (rules.clone(), Some("auth_failed")),
            (rules.clone(), Some("InitializeSessionUserId")),
            (rules.clone(), None),
            (SqlState::INVALID_PASSWORD, Some("ClientAuthentication")),
        ] {
            assert_eq!(login_text(&code, routine, "x"), "x", "{code:?} {routine:?}");
        }
    }

    /// `current_setting('statement_timeout')` / `SHOW` give the value in the largest unit
    /// that divides it (`2ms`, `30s`, `5min`, `1h`, `1d`), `0` when there is none.
    #[test]
    fn session_statement_timeout_is_read_with_its_unit() {
        for (text, ms) in [
            ("0", Some(0)),
            ("2ms", Some(2)),
            ("1500ms", Some(1500)),
            ("30s", Some(30_000)),
            ("5min", Some(300_000)),
            ("1h", Some(3_600_000)),
            ("1d", Some(86_400_000)),
            ("250", Some(250)),
            (" 7s ", Some(7000)),
            ("", None),
            ("ms", None),
            ("5 parsecs", None),
            ("-1s", None),
        ] {
            assert_eq!(
                statement_timeout_of(text),
                ms.map(Duration::from_millis),
                "{text:?}"
            );
        }
        // 0 lifts the limit: never a timeout, however long the statement took.
        assert_eq!(graph_limit_of(Duration::ZERO), Duration::MAX);
        assert_eq!(graph_limit_of(Duration::from_millis(2)), Duration::from_millis(2));
    }

    /// The several-statements refusal is told apart from other syntax errors by the
    /// server routine, whatever language the message is in.
    #[test]
    fn multiple_commands_is_read_from_code_and_routine() {
        let syntax = SqlState::SYNTAX_ERROR;
        assert!(is_multiple_commands(&syntax, Some("exec_parse_message")));
        // A parser error: same SQLSTATE, another routine.
        assert!(!is_multiple_commands(&syntax, Some("scanner_yyerror")));
        assert!(!is_multiple_commands(&syntax, Some("base_yyerror")));
        // No routine sent (a server that omits it): the plain syntax error.
        assert!(!is_multiple_commands(&syntax, None));
        // The routine with another code is not this refusal.
        let other = SqlState::INDETERMINATE_DATATYPE;
        assert!(!is_multiple_commands(&other, Some("exec_parse_message")));
    }

    #[test]
    fn catalog_reads_name_missing_objects() {
        for state in ["42P01", "3F000", "42704"] {
            assert!(names_a_missing_object(Some(&SqlState::from_code(state))), "{state}");
        }
        for state in ["42703", "42501", "42601", "57014"] {
            assert!(!names_a_missing_object(Some(&SqlState::from_code(state))), "{state}");
        }
        assert!(!names_a_missing_object(None));
    }

    /// #945: the table identity is the oid then a SHA-256 of the column list, so a column
    /// list that changes under the same oid gives another identity.
    #[test]
    fn table_identity_is_the_oid_and_the_column_list() {
        let a = column_identity(16384, "'id' 23 -1 true 0 '' '','v' 23 -1 false 0 '' ''");
        let (oid, hash) = a.split_once(':').expect("oid:hash");
        assert_eq!(oid, "16384");
        assert_eq!(hash.len(), 64);
        assert!(!a.contains('/'), "the server part's separator");
        assert_ne!(a, column_identity(16384, "'v' 23 -1 true 0 '' '','id' 23 -1 false 0 '' ''"));
        assert_ne!(a, column_identity(16385, "'id' 23 -1 true 0 '' '','v' 23 -1 false 0 '' ''"));
        assert_eq!(a, column_identity(16384, "'id' 23 -1 true 0 '' '','v' 23 -1 false 0 '' ''"));
    }

    /// PostgreSQL 18 virtual generated columns (`attgenerated = 'v'`) read VIRTUAL in the
    /// DDL; the test matrix has no PostgreSQL 18 (`tests/table_info.rs` skips there).
    #[test]
    fn generation_clause_follows_attgenerated() {
        assert_eq!(
            pg_generation_clause("v", "(a * 2)"),
            " GENERATED ALWAYS AS ((a * 2)) VIRTUAL"
        );
        assert_eq!(
            pg_generation_clause("s", "(a * 2)"),
            " GENERATED ALWAYS AS ((a * 2)) STORED"
        );
    }

    #[tokio::test]
    async fn silent_server_times_out() {
        // Accepts connections and holds them open without ever answering.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let hold = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((sock, _)) = listener.accept().await {
                held.push(sock);
            }
        });
        let p = ConnectParams {
            kind: DriverKind::Postgres,
            host: "127.0.0.1".into(),
            port,
            user: "u".into(),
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
        let start = Instant::now();
        let res = tokio::time::timeout(
            CONNECT_TIMEOUT + Duration::from_secs(5),
            connect_postgres(&p),
        )
        .await
        .expect("connect to a silent server must end on its own");
        let e = res.err().expect("a silent server must not connect");
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Connection, "connection timed out")
        );
        assert!(start.elapsed() >= CONNECT_TIMEOUT, "{:?}", start.elapsed());
        hold.abort();
    }

    #[test]
    fn text_wrapper_renders_every_column() {
        assert_eq!(
            text_wrapper("SELECT a, b FROM t", 2),
            "WITH q(c1, c2) AS (\nSELECT a, b FROM t\n) SELECT \
             CASE WHEN pg_catalog.num_nulls(q.c1) OPERATOR(pg_catalog.=) 0 \
             THEN pg_catalog.format('%s', q.c1) END, \
             CASE WHEN pg_catalog.num_nulls(q.c2) OPERATOR(pg_catalog.=) 0 \
             THEN pg_catalog.format('%s', q.c2) END FROM q"
        );
    }

    #[test]
    fn hex_bytea_decodes() {
        let bytea = |s| cell_from_text(Some(&Type::BYTEA), s, false);
        assert_eq!(bytea("\\x00ff"), bytes_value(&[0, 255]));
        assert_eq!(bytea("\\x"), bytes_value(&[]));
        // Not hex output: the raw text bytes.
        assert_eq!(bytea("00ff"), bytes_value(b"00ff"));
        assert_eq!(bytea("\\x0"), bytes_value(b"\\x0"));
    }

    #[test]
    fn escape_bytea_decodes() {
        // `bytea_output = 'escape'` (a user's SET, or RESET ALL / DISCARD ALL back to a
        // database or role default): octal escapes, doubled backslashes, other bytes as is.
        let bytea = |s| cell_from_text(Some(&Type::BYTEA), s, false);
        assert_eq!(
            bytea("\\000\\377a\\\\"),
            bytes_value(&[0, 255, b'a', b'\\'])
        );
        // A value starting with `\x` prints as `\\x`, never as hex output.
        assert_eq!(bytea("\\\\x00"), bytes_value(b"\\x00"));
        // Malformed: the raw text bytes.
        assert_eq!(bytea("\\400"), bytes_value(b"\\400"));
        assert_eq!(bytea("\\08"), bytes_value(b"\\08"));
        assert_eq!(bytea("a\\"), bytes_value(b"a\\"));
    }

    #[test]
    fn huge_numeric_is_capped_like_text() {
        // numeric holds up to 131072 digits before the point: capped like text unless
        // loaded whole for editing.
        let big = "9".repeat(crate::value::TEXT_PREVIEW_CHARS + 1);
        let n = big.len() as u64;
        assert!(matches!(
            cell_from_text(Some(&Type::NUMERIC), &big, false),
            CellValue::LongText { ref preview, len }
                if preview.len() == crate::value::TEXT_PREVIEW_CHARS && len == n
        ));
        assert_eq!(
            cell_from_text(Some(&Type::NUMERIC), &big, true),
            CellValue::Decimal(big)
        );
    }

    #[test]
    fn text_is_retyped_by_column_type() {
        assert_eq!(
            cell_from_text(Some(&Type::BOOL), "f", false),
            CellValue::Bool(false)
        );
        assert_eq!(
            cell_from_text(Some(&Type::INT8), "-5", false),
            CellValue::Int(-5)
        );
        assert_eq!(
            cell_from_text(Some(&Type::INT8), "-9223372036854775808", false),
            CellValue::BigInt("-9223372036854775808".into())
        );
        assert_eq!(
            cell_from_text(Some(&Type::NUMERIC), "1.2300", false),
            CellValue::Decimal("1.2300".into())
        );
        assert_eq!(
            cell_from_text(Some(&Type::FLOAT8), "NaN", false),
            CellValue::Text("NaN".into())
        );
        assert_eq!(
            cell_from_text(Some(&Type::FLOAT8), "-Infinity", false),
            CellValue::Text("-Infinity".into())
        );
        assert_eq!(
            cell_from_text(None, "x", false),
            CellValue::Text("x".into())
        );
        assert_eq!(
            cell_from_text(Some(&Type::UUID), "u", false),
            CellValue::Text("u".into())
        );
        let long = "x".repeat(crate::value::TEXT_PREVIEW_CHARS + 1);
        assert!(matches!(
            cell_from_text(Some(&Type::TEXT), &long, false),
            CellValue::LongText { .. }
        ));
        assert_eq!(
            cell_from_text(Some(&Type::TEXT), &long, true),
            CellValue::Text(long.clone())
        );
        assert_eq!(
            cell_from_text(Some(&Type::JSONB), &long, true),
            CellValue::Json(long)
        );
    }
}
