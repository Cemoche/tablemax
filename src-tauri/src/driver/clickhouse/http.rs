//! HTTP/1.1 transport of the ClickHouse driver (Task 6 of the ClickHouse plan; spec §6.1,
//! §6.2, §6.8, §6.9): hyper's low-level client (`client::conn::http1`) on a stream the app
//! opens itself ([`Route::connect`]: counted TCP, or a channel of the workspace's SSH
//! tunnel; never a listener), wrapped in TLS by tokio-rustls with the configuration of
//! `tls::rustls_client_config` and the server's own host name, even through SSH.
//!
//! # What a request is
//!
//! `POST /` with the SQL as the body. In the URL, only what the backend builds: the
//! `query_id`, the `database`, the server session, settings from [`ALLOWED_SETTINGS`] (a
//! closed list of names and values) and the parameters `param_pN`, every value percent
//! encoded byte by byte (the parameters first in ClickHouse's "escaped" format,
//! [`encode_param`]). The user and password go in `X-ClickHouse-User` / `X-ClickHouse-Key`
//! (the key marked sensitive), never in the URL, which servers write to their logs.
//! `User-Agent: TableMax/<version>`. No `Accept-Encoding`: an answer that is compressed
//! anyway is refused. HTTP/1.1 only (no ALPN is offered), no proxy (nothing is read from
//! the environment), no redirect followed (a 30x is an error that names its status: a
//! redirect would carry the credentials to another host).
//!
//! # What an answer is
//!
//! - Not 200: the body (at most [`MAX_ERROR_BODY`] bytes) becomes [`server_error`]: the
//!   server's `Code: <n>. DB::Exception: …` without its stack trace and version, cut at
//!   [`MAX_ERROR_CHARS`] characters, its kind from the code (§6.9); a page that is not
//!   ClickHouse's (a proxy's 502, a 404) says its HTTP status and is cut the same way.
//! - 200: [`ChResponse`], read chunk by chunk ([`ChResponse::next_chunk`]). A body that does
//!   not end as its framing says (a `Content-Length` not reached, a chunked body without its
//!   last chunk, a bad chunk, a connection or TLS session cut) is [`Chunk::Broken`], never
//!   [`Chunk::End`]: spec §6.2, a cut result is never a complete one. On 25.8 a query that
//!   fails after rows were sent is exactly that: the server appends `__exception__\r\n`
//!   and its exception text, then closes without the last chunk. An answer that does not
//!   say where it ends (neither `Content-Length` nor chunked) is refused for that reason.
//!
//! # Deadlines and memory
//!
//! Opening ([`Timeouts::connect`], then [`Timeouts::tls`] for the handshake), a write the
//! server does not take ([`Timeouts::send`]), the head of the answer once its first byte
//! came ([`Timeouts::head`]: a head that drips, or an endless series of `1xx` heads), the
//! silence between two body chunks ([`Timeouts::idle`]). The wait for the first byte is
//! not bounded by default ([`Timeouts::first_byte`]): ClickHouse sends nothing until the
//! first block of a result is ready, which can legitimately take as long as the query
//! (spec §6.1); the caller's [`AbortHandle`] ends it. Memory: hyper's read buffer is
//! [`READ_BUFFER`] bytes, a head at most [`MAX_HEAD_BYTES`] bytes and
//! [`MAX_RESPONSE_HEADERS`] lines (trailers too), an error body [`MAX_ERROR_BODY`] bytes;
//! body chunks are handed out one at a time, never gathered.
//!
//! # Connections
//!
//! At most [`MAX_IDLE`] idle connections, reused for [`IDLE_REUSE`] at most (under the
//! server's keep-alive timeout: 10 s on 25.8, 3 s before 23.11). A connection goes back to
//! the pool only after its answer ended cleanly ([`Chunk::End`]); an abandoned, failed or
//! cancelled one is closed at once (its hyper task is aborted, which drops the socket), so
//! no later request ever reads the rest of an earlier answer. A request that fails on a
//! reused connection before any byte of an answer is sent again once on a new connection,
//! only when [`ChRequest::retry_safe`] says it is a read (a write may have run); one whose
//! reused connection was closed before anything was written on it, always.
//!
//! # Abandon (spec §6.8)
//!
//! [`AbortHandle::abort`] makes [`HttpClient::send`] / [`ChResponse::next_chunk`] return
//! `Cancelled` at once and closes the connection. What the server does then (25.8,
//! measured): with `readonly` > 0 for the query (`readonly=2` sent, or a `readonly = 1`
//! user) AND `cancel_http_readonly_queries_on_client_close=1`, it stops the query within
//! about 0.3 s, whether rows were flowing or not. Otherwise a query that is sending rows
//! stops at its next write (about 1 s), and a query that has sent nothing yet runs to its
//! end: a `readonly = 1` user cannot send that setting, and a write is never read only.
//! Those need `KILL QUERY … ASYNC` on a new connection ([`HttpClient::send_on`]), which is
//! the session's canceller (Task 7).
use std::fmt;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::client::conn::http1::{self, SendRequest};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Request, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_encode};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Notify, watch};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::driver::ddl::fragment::is_control_or_format;
use crate::driver::query::SqlParam;
use crate::driver::tls;
use crate::error::{AppError, AppResult, ErrorKind};
use crate::relay::{CONNECT_TIMEOUT, Route, ServerStream};

/// Idle connections kept per client.
pub const MAX_IDLE: usize = 2;
/// How long an idle connection may wait to be reused (under the server's keep-alive).
pub const IDLE_REUSE: Duration = Duration::from_secs(2);
/// Bytes of a non-200 answer read for its message; the rest is not read.
pub const MAX_ERROR_BODY: usize = 64 * 1024;
/// Characters of a server's message kept in an error (the bound of the TSV decoder's
/// messages too, `tsv::MAX_ERROR_CHARS`, #522).
pub const MAX_ERROR_CHARS: usize = 2_000;
/// Bytes of an answer's head (status line and headers), and of its trailers.
pub const MAX_HEAD_BYTES: usize = 64 * 1024;
/// Header lines of an answer, and of its trailers.
pub const MAX_RESPONSE_HEADERS: usize = 100;
/// hyper's read buffer: the most of an answer held at once before it is handed out.
pub const READ_BUFFER: usize = 256 * 1024;
/// Longest request URL (the `http` crate refuses more). Parameters travel in the URL, so
/// this bounds their total size; a longer request is refused before anything is sent.
pub const MAX_URL_BYTES: usize = u16::MAX as usize - 1;
/// Longest `query_id` / `session_id`.
pub const MAX_ID_CHARS: usize = 128;
/// A whole [`HttpClient::send_on`] (`KILL QUERY`): opening, answer, body.
pub const SEND_ON_TIMEOUT: Duration = Duration::from_secs(10);
/// Reading the body of a non-200 answer for its message.
pub const ERROR_BODY_TIMEOUT: Duration = Duration::from_secs(10);
/// Characters of the SQL that `Debug` of a [`ChRequest`] shows.
const DEBUG_SQL_CHARS: usize = 200;

/// The only settings a request may carry, each with the only values it may take (spec
/// §6.4; the plan's `settings_for`, Task 7, picks among them). A name or value outside
/// this list is refused before anything is sent: nothing a caller builds at run time can
/// add to the URL. A new setting is one line here and a test.
pub const ALLOWED_SETTINGS: &[(&str, &[&str])] = &[
    // The read guard (spec §6.4, K5): only ever raised to 2, never lowered. It refuses
    // writes, DDL and `SET readonly`; it is NOT a sandbox: table functions that reach out
    // (`url`, `remote`, `file`, `s3`…) still run under it (verified on 25.8, #532's
    // review). Keeping those out is the classifier's and the session's job.
    ("readonly", &["2"]),
    ("cancel_http_readonly_queries_on_client_close", &["1"]),
    ("stream_like_engine_allow_direct_select", &["0"]),
    ("default_format", &["TabSeparatedWithNamesAndTypes"]),
];

/// Everything but RFC 3986's unreserved characters is percent encoded, every byte that is
/// not ASCII included.
const URL_VALUE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// How long each phase of a request may take (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// Reaching the server: TCP connect (resolution included) or opening the SSH channel.
    pub connect: Duration,
    /// The TLS handshake.
    pub tls: Duration,
    /// A write of the request that the server does not take (it stopped reading).
    pub send: Duration,
    /// From the first byte of an answer to the end of its head (`1xx` heads included).
    pub head: Duration,
    /// From the request to the first byte of the answer: `None` by default (a query may
    /// compute for as long as it needs before its first row; abort ends the wait).
    pub first_byte: Option<Duration>,
    /// Between two chunks of a 200 body.
    pub idle: Option<Duration>,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts {
            connect: CONNECT_TIMEOUT,
            tls: CONNECT_TIMEOUT,
            send: Duration::from_secs(30),
            head: Duration::from_secs(10),
            first_byte: None,
            idle: Some(Duration::from_secs(600)),
        }
    }
}

/// Where a client sends its requests, and as whom.
pub struct HttpTarget {
    /// How the server is reached (TCP from here, or the SSH tunnel's channels).
    pub route: Route,
    /// TLS on every connection when set (never a fallback to plain HTTP); `None` for HTTP.
    pub tls: Option<Arc<rustls::ClientConfig>>,
    /// The server's host name: the `Host` header and the name TLS checks (through SSH too).
    pub host: String,
    pub port: u16,
    /// Empty: `default`, as `clickhouse-client` does.
    pub user: String,
    pub password: Option<String>,
}

impl fmt::Debug for HttpTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpTarget")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("through_ssh", &self.route.tunnel.is_some())
            .field("tls", &self.tls.is_some())
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// A server session (SQL tabs, spec §6.7): `session_id`, `session_timeout`, `session_check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSession {
    pub id: String,
    pub timeout_secs: Option<u32>,
    pub check: bool,
}

/// One request.
pub struct ChRequest {
    /// The statement, sent as the body.
    pub sql: String,
    /// `param_p1`, `param_p2`… in this order (the SQL names them `{pN:Type}`).
    pub params: Vec<SqlParam>,
    /// From [`ALLOWED_SETTINGS`] only.
    pub settings: Vec<(&'static str, String)>,
    /// `[A-Za-z0-9._-]`, 1 to [`MAX_ID_CHARS`] characters (TableMax's are
    /// `tablemax-<uuid>`).
    pub query_id: String,
    pub database: Option<String>,
    pub session: Option<ServerSession>,
    /// The statement is a read: it may be sent again on a new connection when a reused one
    /// failed before any byte of an answer.
    pub retry_safe: bool,
}

/// The SQL cut to [`DEBUG_SQL_CHARS`] characters and the parameter count: parameter values
/// are user data.
impl fmt::Debug for ChRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChRequest")
            .field("sql", &cut(&self.sql, DEBUG_SQL_CHARS))
            .field("sql_bytes", &self.sql.len())
            .field("params", &format_args!("<{}>", self.params.len()))
            .field("settings", &self.settings)
            .field("query_id", &self.query_id)
            .field("database", &self.database)
            .field("session", &self.session)
            .field("retry_safe", &self.retry_safe)
            .finish()
    }
}

/// `X-ClickHouse-Summary` (numbers sent as strings).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub read_rows: u64,
    pub written_rows: u64,
    pub result_rows: u64,
}

impl Summary {
    /// Parses the header's JSON; `None` when it is not an object. A missing or unreadable
    /// count is 0. The server sends the header with the head of the answer: for a result
    /// that streams, the counts are those of that moment; for a write without output, they
    /// are final.
    pub fn parse(json: &str) -> Option<Summary> {
        let value: serde_json::Value = serde_json::from_str(json).ok()?;
        let object = value.as_object()?;
        let count = |key: &str| {
            object
                .get(key)
                .and_then(|v| match v {
                    serde_json::Value::String(s) => s.parse().ok(),
                    other => other.as_u64(),
                })
                .unwrap_or(0)
        };
        Some(Summary {
            read_rows: count("read_rows"),
            written_rows: count("written_rows"),
            result_rows: count("result_rows"),
        })
    }
}

/// A piece of a 200 body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chunk {
    Data(Bytes),
    /// The body ended as its framing said: the connection may serve another request.
    End,
    /// The body was cut (connection or TLS closed early, framing broken): never a complete
    /// result. The decoder (`tsv::BodyEnd::Broken`) looks for the server's exception in
    /// what came before.
    Broken,
}

struct AbortShared {
    aborted: watch::Sender<bool>,
    peer: Mutex<Option<SocketAddr>>,
}

/// Ends a request: [`HttpClient::send`] and [`ChResponse::next_chunk`] then return
/// `Cancelled` and the connection is closed. Idempotent; clones abort the same request.
/// Also tells where the request went ([`AbortHandle::peer`]), for the `KILL QUERY` that
/// follows an abort.
#[derive(Clone)]
pub struct AbortHandle(Arc<AbortShared>);

/// What a request watches for [`AbortHandle::abort`].
#[derive(Clone)]
pub struct AbortSignal(Arc<AbortShared>);

/// A new handle and the signal it trips.
pub fn abort_pair() -> (AbortHandle, AbortSignal) {
    let shared = Arc::new(AbortShared {
        aborted: watch::Sender::new(false),
        peer: Mutex::new(None),
    });
    (AbortHandle(shared.clone()), AbortSignal(shared))
}

impl AbortHandle {
    pub fn abort(&self) {
        self.0.aborted.send_replace(true);
    }

    /// The server's address that the request's connection reached over TCP, once
    /// [`HttpClient::send`] has picked a connection for it (before the request is
    /// written): where [`HttpClient::send_on`] sends the `KILL QUERY`, even for a query
    /// that has not answered yet. `None` through SSH (the SSH server resolves the name)
    /// and before.
    pub fn peer(&self) -> Option<SocketAddr> {
        *lock(&self.0.peer)
    }
}

impl AbortSignal {
    pub fn is_aborted(&self) -> bool {
        *self.0.aborted.borrow()
    }

    /// Resolves once aborted.
    pub async fn aborted(&self) {
        let mut rx = self.0.aborted.subscribe();
        // Never `Err`: the sender lives as long as this signal.
        let _ = rx.wait_for(|aborted| *aborted).await;
    }

    fn set_peer(&self, peer: Option<SocketAddr>) {
        *lock(&self.0.peer) = peer;
    }
}

fn cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "the query was cancelled")
}

/// `host:port` as messages show it (`[v6]:port` for an IPv6 address).
fn host_label(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// `d` as a message shows it.
fn span(d: Duration) -> String {
    if d.as_millis().is_multiple_of(1000) {
        format!("{} s", d.as_secs())
    } else {
        format!("{} ms", d.as_millis())
    }
}

/// `text` cut to `max` characters (at a character boundary), `…` added when cut.
fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

/// ClickHouse's "escaped" format of a parameter value (backslash, tab, newline, carriage
/// return and NUL escaped by a backslash: the server reads the rest as is), then every byte
/// that is not unreserved percent encoded for the URL. `\N` sent as text stays the text
/// `\N` (`\\N`), never `NULL`.
///
/// Only for a scalar placeholder (`{pN:String}`, `{pN:UInt64}`…). The server reads the value
/// of a COMPOSITE one (`Array`, `Tuple`, `Map`, `Nested`, `JSON`, `Variant`…) as a literal,
/// without unescaping it, so this encoding would change it: [`HttpClient::send`] refuses a
/// request whose SQL gives one of its parameters such a type.
pub fn encode_param(p: &SqlParam) -> String {
    let raw: &[u8] = match p {
        SqlParam::Text(s) => s.as_bytes(),
        SqlParam::Bytes(b) => b,
    };
    let mut escaped = Vec::with_capacity(raw.len() + raw.len() / 8);
    for &b in raw {
        match b {
            b'\\' => escaped.extend_from_slice(b"\\\\"),
            b'\t' => escaped.extend_from_slice(b"\\t"),
            b'\n' => escaped.extend_from_slice(b"\\n"),
            b'\r' => escaped.extend_from_slice(b"\\r"),
            0 => escaped.extend_from_slice(b"\\0"),
            other => escaped.push(other),
        }
    }
    percent_encode(&escaped, URL_VALUE).to_string()
}

fn url_value(text: &str) -> String {
    percent_encode(text.as_bytes(), URL_VALUE).to_string()
}

/// A `query_id` / `session_id`: TableMax's own, plain characters only.
fn check_id(id: &str, what: &str) -> AppResult<()> {
    let ok = !id.is_empty()
        && id.chars().count() <= MAX_ID_CHARS
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if ok {
        Ok(())
    } else {
        Err(AppError::new(
            ErrorKind::Invalid,
            format!(
                "the {what} must be 1 to {MAX_ID_CHARS} letters, digits, '.', '_' or '-'"
            ),
        ))
    }
}

/// The request's path and query: `/?query_id=…&database=…&session_id=…&<settings>&param_pN=…`.
/// Never the user or the password.
fn request_target(req: &ChRequest) -> AppResult<String> {
    check_id(&req.query_id, "query id")?;
    let mut url = format!("/?query_id={}", url_value(&req.query_id));
    if let Some(db) = &req.database {
        url.push_str("&database=");
        url.push_str(&url_value(db));
    }
    if let Some(session) = &req.session {
        check_id(&session.id, "session id")?;
        url.push_str("&session_id=");
        url.push_str(&url_value(&session.id));
        if let Some(secs) = session.timeout_secs {
            url.push_str(&format!("&session_timeout={secs}"));
        }
        if session.check {
            url.push_str("&session_check=1");
        }
    }
    let mut seen: Vec<&str> = Vec::new();
    for (name, value) in &req.settings {
        let allowed = ALLOWED_SETTINGS
            .iter()
            .find(|(n, _)| n == name)
            .is_some_and(|(_, values)| values.contains(&value.as_str()));
        if !allowed {
            return Err(AppError::new(
                ErrorKind::Invalid,
                format!("the setting {name} is not one TableMax sends with that value"),
            ));
        }
        if seen.contains(name) {
            return Err(AppError::new(
                ErrorKind::Invalid,
                format!("the setting {name} is given twice"),
            ));
        }
        seen.push(name);
        url.push('&');
        url.push_str(name);
        url.push('=');
        url.push_str(&url_value(value));
    }
    if let Some(n) = composite_placeholder(&req.sql, req.params.len()) {
        return Err(AppError::new(
            ErrorKind::Invalid,
            format!(
                "the parameter p{n} has a composite type (Array, Tuple, Map, Nested, JSON, \
                 Variant…), whose value the server would not read as sent; compare \
                 toString(column) with a String parameter instead"
            ),
        ));
    }
    for (i, p) in req.params.iter().enumerate() {
        url.push_str(&format!("&param_p{}=", i + 1));
        url.push_str(&encode_param(p));
    }
    if url.len() > MAX_URL_BYTES {
        return Err(AppError::new(
            ErrorKind::Invalid,
            format!(
                "the query's values are too long to send ({} bytes in the URL, at most {})",
                url.len(),
                MAX_URL_BYTES
            ),
        ));
    }
    Ok(url)
}

/// The first parameter (`p1` to `p<count>`) that a `{pN:Type}` placeholder of `sql` gives a
/// composite type. Fail-safe: a placeholder-shaped text inside a string literal counts too.
fn composite_placeholder(sql: &str, count: usize) -> Option<usize> {
    let mut rest = sql;
    while let Some(open) = rest.find('{') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('}') else { break };
        if let Some((name, ty)) = rest[..close].split_once(':')
            && let Some(n) = name.trim().strip_prefix('p').and_then(|d| d.parse::<usize>().ok())
            && (1..=count).contains(&n)
            && is_composite(ty)
        {
            return Some(n);
        }
    }
    None
}

/// A ClickHouse type whose parameter value is read as a literal (no unescaping): containers,
/// semi-structured types and the geo types (aliases of arrays and tuples).
fn is_composite(ty: &str) -> bool {
    let mut t: String = ty.chars().filter(|c| !c.is_whitespace()).collect();
    t.make_ascii_lowercase();
    let mut t = t.as_str();
    while let Some(inner) = t
        .strip_prefix("nullable(")
        .or_else(|| t.strip_prefix("lowcardinality("))
    {
        t = inner;
    }
    [
        "array(", "tuple(", "map(", "nested(", "json", "object(", "variant(", "dynamic",
        "point", "ring", "linestring", "multilinestring", "polygon", "multipolygon",
    ]
    .iter()
    .any(|prefix| t.starts_with(prefix))
}

/// A server error: the kind of ClickHouse's exception code (`X-ClickHouse-Exception-Code`,
/// or the `Code: <n>.` the body starts with), else of the HTTP status (spec §6.9: 401 /
/// 403 → `Auth`; a page that is not ClickHouse's — a proxy's, a redirect — → `Connection`).
/// The message: the server's text without its stack trace and `(version …)`, controls but
/// newlines replaced by spaces, cut at [`MAX_ERROR_CHARS`] characters. ClickHouse's code is
/// also kept in [`AppError::code`] (backend only: 372, 373… for the session's retries).
pub fn server_error(status: u16, code: Option<&str>, body: &[u8]) -> AppError {
    let code = code
        .and_then(|c| c.trim().parse::<u32>().ok())
        .or_else(|| code_in_body(body));
    match code {
        Some(code) => {
            let mut e = AppError::new(kind_of_code(code), clickhouse_message(code, status, body));
            e.code = u16::try_from(code).ok();
            e
        }
        None => AppError::new(kind_of_status(status), http_message(status, body)),
    }
}

/// The §6.9 table (the same as `tsv::exception_kind`, #522).
fn kind_of_code(code: u32) -> ErrorKind {
    match code {
        // REQUIRED_PASSWORD, WRONG_PASSWORD, UNKNOWN_USER, AUTHENTICATION_FAILED
        192 | 193 | 194 | 516 => ErrorKind::Auth,
        // QUERY_WAS_CANCELLED
        394 => ErrorKind::Cancelled,
        // SESSION_NOT_FOUND
        372 => ErrorKind::ConnectionLost,
        _ => ErrorKind::Query,
    }
}

fn kind_of_status(status: u16) -> ErrorKind {
    match status {
        401 | 403 => ErrorKind::Auth,
        _ => ErrorKind::Connection,
    }
}

/// `Code: <n>.` at the start of a body (servers that send no code header).
fn code_in_body(body: &[u8]) -> Option<u32> {
    let text = std::str::from_utf8(&body[..body.len().min(64)]).ok()?;
    let rest = text.trim_start().strip_prefix("Code: ")?;
    let digits: &str = &rest[..rest.find(|c: char| !c.is_ascii_digit())?];
    if rest[digits.len()..].starts_with('.') {
        digits.parse().ok()
    } else {
        None
    }
}

/// Control and format characters (U+202E and the other bidirectional controls, zero-width
/// characters, line separators…) as spaces, newlines aside: server text never reorders or
/// hides what the UI shows.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c != '\n' && is_control_or_format(c) { ' ' } else { c })
        .collect()
}

fn clickhouse_message(code: u32, status: u16, body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    // "…, Stack trace (when copying this message, always include the lines below):" and
    // a "Stack trace:" line: everything from there is the server's internals.
    let mut text: &str = &text;
    for marker in [", Stack trace", "\nStack trace", "Stack trace:"] {
        if let Some(at) = text.find(marker) {
            text = &text[..at];
        }
    }
    let mut text = text.trim_end();
    // "… (UNKNOWN_SETTING) (version 25.8.33.6 (official build))"
    if let Some(at) = text.rfind(" (version ")
        && text.ends_with(')')
    {
        text = text[..at].trim_end();
    }
    if text.is_empty() {
        return format!("Code: {code}. The server gave no message (HTTP {status})");
    }
    let text = printable(text);
    let text = if text.starts_with("Code: ") {
        text
    } else {
        format!("Code: {code}. {text}")
    };
    cut(&text, MAX_ERROR_CHARS)
}

fn http_message(status: u16, body: &[u8]) -> String {
    let reason = StatusCode::from_u16(status)
        .ok()
        .and_then(|s| s.canonical_reason())
        .unwrap_or("");
    let status_text = format!("HTTP {status} {reason}").trim_end().to_string();
    if (300..400).contains(&status) {
        return format!(
            "the server answered {status_text}, a redirect, which TableMax does not follow"
        );
    }
    let head = match status {
        401 | 403 => format!("the server refused the credentials ({status_text})"),
        _ => format!("the server answered {status_text}, not as ClickHouse does"),
    };
    // A proxy's page: its words, on one line.
    let text = String::from_utf8_lossy(body);
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let text = printable(&text);
    if text.is_empty() {
        head
    } else {
        format!("{head}: {}", cut(&text, MAX_ERROR_CHARS))
    }
}

/// The stream under hyper: plain, or TLS (both boxed: the two differ in size).
enum Stream {
    Plain(Box<ServerStream>),
    Tls(Box<TlsStream<Heard>>),
}

/// The stream under TLS, noting whether the server ever sent a byte: a handshake that ends
/// on its time limit without one is a plain port that never answered the ClientHello (#894:
/// ClickHouse's HTTP port reads some hellos as the start of a request line and waits for its
/// end, until its `http_receive_timeout`, 30 s on 25.8).
struct Heard {
    io: ServerStream,
    any: bool,
}

impl AsyncRead for Heard {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        ready!(Pin::new(&mut this.io).poll_read(cx, buf))?;
        this.any |= buf.filled().len() > before;
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Heard {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().io).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().io).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

macro_rules! on_stream {
    ($self:expr, $s:ident => $call:expr) => {
        match $self.get_mut() {
            Stream::Plain($s) => $call,
            Stream::Tls($s) => $call,
        }
    };
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        on_stream!(self, s => Pin::new(s).poll_read(cx, buf))
    }
}

impl AsyncWrite for Stream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        on_stream!(self, s => Pin::new(s).poll_write(cx, buf))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        on_stream!(self, s => Pin::new(s).poll_flush(cx))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        on_stream!(self, s => Pin::new(s).poll_shutdown(cx))
    }
}

/// No first byte yet.
const NO_BYTE: u16 = 0x100;

/// What the connection's reads say to the request in flight.
struct IoState {
    /// Bytes read so far on the connection (after TLS).
    read: AtomicU64,
    /// The first byte ever read (to recognise a TLS record on a plain connection).
    first: AtomicU16,
    /// Woken at every read.
    notify: Notify,
}

impl IoState {
    fn new() -> Self {
        IoState {
            read: AtomicU64::new(0),
            first: AtomicU16::new(NO_BYTE),
            notify: Notify::new(),
        }
    }

    fn read(&self) -> u64 {
        self.read.load(Ordering::SeqCst)
    }

    /// The first byte read looks like a TLS record (handshake or alert).
    fn first_looks_like_tls(&self) -> bool {
        matches!(self.first.load(Ordering::SeqCst), 0x15 | 0x16)
    }

    /// Resolves once more than `start` bytes were read.
    async fn read_past(&self, start: u64) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.read() > start {
                return;
            }
            notified.await;
        }
    }
}

/// A write the server did not take within [`Timeouts::send`].
#[derive(Debug)]
struct WriteStalled(Duration);

impl fmt::Display for WriteStalled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the server did not read the request for {}", span(self.0))
    }
}

impl std::error::Error for WriteStalled {}

/// The stream as hyper sees it: reads are counted (and their first byte kept) for the
/// request's deadlines, and a write that the server does not take for `send` fails.
struct Watched {
    io: Stream,
    state: Arc<IoState>,
    send: Duration,
    stall: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl Watched {
    /// `Pending` from a write: fails once it has lasted `send`.
    fn stalled<T>(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<T>> {
        let send = self.send;
        let timer = self
            .stall
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(send)));
        match timer.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                WriteStalled(send),
            ))),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl AsyncRead for Watched {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        ready!(Pin::new(&mut this.io).poll_read(cx, buf))?;
        let filled = buf.filled();
        if filled.len() > before {
            let _ = this.state.first.compare_exchange(
                NO_BYTE,
                u16::from(filled[before]),
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
            this.state
                .read
                .fetch_add((filled.len() - before) as u64, Ordering::SeqCst);
            this.state.notify.notify_waiters();
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for Watched {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match Pin::new(&mut this.io).poll_write(cx, buf) {
            Poll::Pending => this.stalled(cx),
            done => {
                this.stall = None;
                done
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        match Pin::new(&mut this.io).poll_flush(cx) {
            Poll::Pending => this.stalled(cx),
            done => {
                this.stall = None;
                done
            }
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }
}

/// One HTTP/1.1 connection. Dropping it closes it: its hyper task is aborted, which drops
/// the stream (TCP socket or SSH channel).
struct Conn {
    sender: SendRequest<Full<Bytes>>,
    task: tokio::task::JoinHandle<()>,
    state: Arc<IoState>,
    /// The server's address over TCP (`None` through SSH): where a `KILL QUERY` goes.
    peer: Option<SocketAddr>,
    /// Taken from the pool.
    reused: bool,
    /// May go back to the pool (not a `send_on` connection).
    poolable: bool,
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Idle {
    conn: Conn,
    since: Instant,
}

struct Inner {
    route: Route,
    tls: Option<(TlsConnector, ServerName<'static>)>,
    /// `host:port`, for messages.
    label: String,
    host_header: HeaderValue,
    user: HeaderValue,
    key: Option<HeaderValue>,
    /// To take it out of any text the server sends back.
    password: Option<String>,
    timeouts: Timeouts,
    idle: Mutex<Vec<Idle>>,
    opened: AtomicU64,
    /// The user's `readonly` level ([`HttpClient::set_server_readonly`]).
    server_readonly: AtomicU8,
}

/// A ClickHouse HTTP client for one target (clones share the connections).
#[derive(Clone)]
pub struct HttpClient {
    inner: Arc<Inner>,
}

impl fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpClient")
            .field("server", &self.inner.label)
            .field("tls", &self.inner.tls.is_some())
            .field("user", &self.inner.user)
            .field("password", &self.inner.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// A request ready to go.
struct Built {
    uri: Uri,
    body: Bytes,
}

/// How a request failed: on a reused connection that was no longer ready, so nothing was
/// written (sent again on a new connection, whatever the request); before any byte of an
/// answer (sent again only when it is a read); or after.
enum Failure {
    NotSent(AppError),
    Early(AppError),
    Late(AppError),
}

impl Failure {
    fn into_error(self) -> AppError {
        match self {
            Failure::NotSent(e) | Failure::Early(e) | Failure::Late(e) => e,
        }
    }
}

impl HttpClient {
    /// A client with the default [`Timeouts`]. Nothing is dialed yet.
    pub fn new(t: HttpTarget) -> AppResult<HttpClient> {
        HttpClient::with_timeouts(t, Timeouts::default())
    }

    /// A client with these deadlines. The user and password must be free of control
    /// characters (refused with a message that does not show them); an empty user is
    /// `default`.
    pub fn with_timeouts(t: HttpTarget, timeouts: Timeouts) -> AppResult<HttpClient> {
        let user = if t.user.is_empty() { "default" } else { &t.user };
        if user.chars().any(char::is_control) {
            return Err(AppError::new(
                ErrorKind::Invalid,
                "the user name contains a control character",
            ));
        }
        if t.password.as_deref().is_some_and(|p| p.chars().any(char::is_control)) {
            return Err(AppError::new(
                ErrorKind::Invalid,
                "the password contains a control character",
            ));
        }
        let header_value = |text: &str, what: &str| {
            HeaderValue::from_bytes(text.as_bytes())
                .map_err(|_| AppError::new(ErrorKind::Invalid, format!("the {what} cannot be sent")))
        };
        let label = host_label(&t.host, t.port);
        let host_header = header_value(&label, "host name")?;
        let user = header_value(user, "user name")?;
        let key = match &t.password {
            Some(p) => {
                let mut key = header_value(p, "password")?;
                key.set_sensitive(true);
                Some(key)
            }
            None => None,
        };
        let tls = match t.tls {
            Some(config) => {
                let name = ServerName::try_from(t.host.trim_matches(['[', ']']).to_string())
                    .map_err(|_| {
                        AppError::new(
                            ErrorKind::Invalid,
                            format!("{} is not a host name TLS can check", t.host),
                        )
                    })?;
                Some((TlsConnector::from(config), name))
            }
            None => None,
        };
        Ok(HttpClient {
            inner: Arc::new(Inner {
                route: t.route,
                tls,
                label,
                host_header,
                user,
                key,
                password: t.password,
                timeouts,
                idle: Mutex::new(Vec::new()),
                opened: AtomicU64::new(0),
                server_readonly: AtomicU8::new(0),
            }),
        })
    }

    /// Connections opened so far (TCP or SSH channel, then TLS), reused ones not counted
    /// again.
    pub fn connections_opened(&self) -> u64 {
        self.inner.opened.load(Ordering::SeqCst)
    }

    /// The user's `readonly` level, as the session's first request read it
    /// (`getSetting('readonly')`, sent without any setting: Task 7's probe). At level 1
    /// the server refuses every setting that changes a value (code 164, verified on 25.8,
    /// `extremes=1` and `max_execution_time=5` included), so from then on a request that
    /// carries a setting is refused here, before anything is sent (spec §6.4: none is
    /// sent at level 1). Levels 0 and 2 take the [`ALLOWED_SETTINGS`] (verified: a
    /// `readonly = 2` user may send `readonly=2` and
    /// `cancel_http_readonly_queries_on_client_close=1`). Until it is set: 0.
    pub fn set_server_readonly(&self, level: u8) {
        self.inner.server_readonly.store(level, Ordering::SeqCst);
    }

    pub fn server_readonly(&self) -> u8 {
        self.inner.server_readonly.load(Ordering::SeqCst)
    }

    /// Closes the idle connections (the session is closing).
    pub fn close_idle(&self) {
        let idle = std::mem::take(&mut *lock(&self.inner.idle));
        drop(idle);
    }

    /// Sends `req` and returns once the head of the answer is in: a 200 as a
    /// [`ChResponse`], anything else as [`server_error`]. `Cancelled` as soon as `signal`
    /// is aborted (before anything is sent when it already is).
    pub async fn send(&self, req: &ChRequest, signal: &AbortSignal) -> AppResult<ChResponse> {
        if signal.is_aborted() {
            return Err(cancelled());
        }
        let built = self.build(req)?;
        tokio::select! {
            biased;
            _ = signal.aborted() => Err(cancelled()),
            sent = self.send_built(&built, req.retry_safe, signal) => sent,
        }
    }

    /// `req` on a new connection to `addr` (what a [`ChResponse::peer`] said; `None`
    /// through SSH): for `KILL QUERY … ASYNC` (spec §6.8). The answer's body is read and
    /// dropped (at most [`MAX_ERROR_BODY`] bytes); the whole exchange within
    /// [`SEND_ON_TIMEOUT`]. The connection is never pooled.
    pub async fn send_on(&self, addr: Option<SocketAddr>, req: &ChRequest) -> AppResult<()> {
        let built = self.build(req)?;
        let work = async {
            let conn = self.open(Some(addr)).await?;
            let mut resp = self
                .exchange(conn, &built)
                .await
                .map_err(Failure::into_error)?;
            let (_handle, signal) = abort_pair();
            let mut read = 0usize;
            loop {
                match resp.next_chunk(&signal).await? {
                    Chunk::Data(b) => {
                        read += b.len();
                        if read > MAX_ERROR_BODY {
                            return Ok(());
                        }
                    }
                    Chunk::End => return Ok(()),
                    Chunk::Broken => return Err(self.lost_in_answer()),
                }
            }
        };
        match tokio::time::timeout(SEND_ON_TIMEOUT, work).await {
            Ok(done) => done,
            Err(_) => Err(AppError::new(
                ErrorKind::ConnectionLost,
                format!(
                    "the server at {} did not answer within {}",
                    self.inner.label,
                    span(SEND_ON_TIMEOUT)
                ),
            )),
        }
    }

    fn build(&self, req: &ChRequest) -> AppResult<Built> {
        if self.server_readonly() == 1 && !req.settings.is_empty() {
            return Err(AppError::new(
                ErrorKind::Invalid,
                "this user is read only (readonly = 1): the server refuses every setting, so \
                 none may be sent",
            ));
        }
        let target = request_target(req)?;
        let uri = Uri::try_from(target)
            .map_err(|_| AppError::new(ErrorKind::Invalid, "the request URL cannot be built"))?;
        Ok(Built {
            uri,
            body: Bytes::from(req.sql.clone()),
        })
    }

    fn request(&self, b: &Built) -> Request<Full<Bytes>> {
        let mut req = Request::new(Full::new(b.body.clone()));
        *req.method_mut() = Method::POST;
        *req.uri_mut() = b.uri.clone();
        let h = req.headers_mut();
        h.insert(header::HOST, self.inner.host_header.clone());
        h.insert("x-clickhouse-user", self.inner.user.clone());
        if let Some(key) = &self.inner.key {
            h.insert("x-clickhouse-key", key.clone());
        }
        h.insert(
            header::USER_AGENT,
            HeaderValue::from_static(concat!("TableMax/", env!("CARGO_PKG_VERSION"))),
        );
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=UTF-8"),
        );
        req
    }

    async fn send_built(
        &self,
        built: &Built,
        retry_safe: bool,
        signal: &AbortSignal,
    ) -> AppResult<ChResponse> {
        if let Some(conn) = self.take_idle() {
            signal.set_peer(conn.peer);
            match self.exchange(conn, built).await {
                Ok(resp) => return Ok(resp),
                Err(Failure::NotSent(_)) => {}
                Err(Failure::Early(_)) if retry_safe => {}
                Err(f) => return Err(f.into_error()),
            }
        }
        let conn = self.open(None).await?;
        signal.set_peer(conn.peer);
        self.exchange(conn, built).await.map_err(Failure::into_error)
    }

    fn take_idle(&self) -> Option<Conn> {
        let mut idle = lock(&self.inner.idle);
        while let Some(entry) = idle.pop() {
            if entry.since.elapsed() <= IDLE_REUSE && !entry.conn.sender.is_closed() {
                let mut conn = entry.conn;
                conn.reused = true;
                return Some(conn);
            }
        }
        None
    }

    /// A new connection: from the route (`again`: to that address, for `send_on`), TLS
    /// when the target has it, hyper on top.
    async fn open(&self, again: Option<Option<SocketAddr>>) -> AppResult<Conn> {
        let inner = &self.inner;
        let t = inner.timeouts;
        let timed_out = || {
            AppError::new(
                ErrorKind::Connection,
                format!("cannot connect to {}: connection timed out", inner.label),
            )
        };
        let (stream, peer) = match again {
            None => tokio::time::timeout(t.connect, inner.route.connect())
                .await
                .map_err(|_| timed_out())??,
            Some(addr) => {
                let stream = tokio::time::timeout(t.connect, inner.route.connect_again(addr))
                    .await
                    .map_err(|_| timed_out())??;
                (stream, addr)
            }
        };
        let stream = match &inner.tls {
            None => Stream::Plain(Box::new(stream)),
            Some((connector, name)) => {
                let mut handshake = connector.connect(name.clone(), Heard { io: stream, any: false });
                match tokio::time::timeout(t.tls, &mut handshake).await {
                    Ok(Ok(tls)) => Stream::Tls(Box::new(tls)),
                    Ok(Err(e)) => return Err(tls_failed(&e, &inner.label)),
                    // Not one byte back for the ClientHello: no TLS server is there (a TLS
                    // server answers at once, a plain one only when it chooses to, #894).
                    Err(_) if handshake.get_ref().is_some_and(|s| !s.any) => {
                        return Err(tls::tls_unavailable());
                    }
                    Err(_) => {
                        return Err(AppError::new(
                            ErrorKind::Connection,
                            format!(
                                "the TLS handshake with {} did not finish within {}",
                                inner.label,
                                span(t.tls)
                            ),
                        ));
                    }
                }
            }
        };
        let state = Arc::new(IoState::new());
        let io = TokioIo::new(Watched {
            io: stream,
            state: state.clone(),
            send: t.send,
            stall: None,
        });
        let (sender, connection) = http1::Builder::new()
            .max_buf_size(READ_BUFFER)
            .max_headers(MAX_RESPONSE_HEADERS)
            .max_header_size(MAX_HEAD_BYTES)
            .handshake(io)
            .await
            .map_err(|_| {
                AppError::new(
                    ErrorKind::Connection,
                    format!("cannot start HTTP with {}", inner.label),
                )
            })?;
        let task = tokio::spawn(async move {
            let _ = connection.await;
        });
        inner.opened.fetch_add(1, Ordering::SeqCst);
        Ok(Conn {
            sender,
            task,
            state,
            peer,
            reused: false,
            poolable: again.is_none(),
        })
    }

    /// The request on `conn`, up to the end of the answer's head.
    async fn exchange(&self, mut conn: Conn, built: &Built) -> Result<ChResponse, Failure> {
        let label = &self.inner.label;
        let t = self.inner.timeouts;
        let start = conn.state.read();
        if conn.reused {
            // An idle connection is ready at once; one that is not, or that the server
            // closed meanwhile, is dropped before anything is written on it.
            match tokio::time::timeout(Duration::from_secs(1), conn.sender.ready()).await {
                Ok(Ok(())) => {}
                _ => return Err(Failure::NotSent(self.lost_before_answer())),
            }
        }
        let response = conn.sender.send_request(self.request(built));
        let deadline = head_deadline(conn.state.clone(), start, t, label.clone());
        let response = tokio::select! {
            r = response => r,
            e = deadline => return Err(Failure::Late(e)),
        };
        let response = match response {
            Ok(r) => r,
            Err(e) => return Err(self.request_failed(&e, &conn, start)),
        };
        let (parts, mut body) = response.into_parts();
        if let Some(e) = refused_encoding(&parts.headers, label) {
            return Err(Failure::Late(e));
        }
        if parts.status != StatusCode::OK {
            let code = header_text(&parts.headers, "x-clickhouse-exception-code");
            // The password out of the RAW body, before anything cuts or squeezes it: read a
            // little more than kept, so that an occurrence across the bound goes whole.
            let password = self.inner.password.as_deref().unwrap_or_default();
            let mut text =
                read_error_body(&mut body, t.idle, MAX_ERROR_BODY + password.len()).await;
            redact_bytes(&mut text, password);
            text.truncate(MAX_ERROR_BODY);
            let e = server_error(parts.status.as_u16(), code.as_deref(), &text);
            return Err(Failure::Late(self.redact_password(e)));
        }
        let framed = parts.headers.contains_key(header::CONTENT_LENGTH)
            || is_chunked(&parts.headers);
        if !framed {
            return Err(Failure::Late(AppError::new(
                ErrorKind::Connection,
                format!(
                    "the server at {label} answered without saying where its answer ends \
                     (no Content-Length, no chunked encoding): a cut answer could not be \
                     told from a whole one"
                ),
            )));
        }
        Ok(ChResponse {
            format: header_text(&parts.headers, "x-clickhouse-format"),
            summary: header_text(&parts.headers, "x-clickhouse-summary")
                .and_then(|s| Summary::parse(&s)),
            exception_tag: header_text(&parts.headers, "x-clickhouse-exception-tag"),
            peer: conn.peer,
            body,
            conn: Some(conn),
            client: Arc::downgrade(&self.inner),
            idle: t.idle,
            label: label.clone(),
            done: None,
        })
    }

    fn lost_before_answer(&self) -> AppError {
        AppError::new(
            ErrorKind::ConnectionLost,
            format!(
                "the connection to the server at {} closed before it answered",
                self.inner.label
            ),
        )
    }

    fn lost_in_answer(&self) -> AppError {
        AppError::new(
            ErrorKind::ConnectionLost,
            format!(
                "the connection to the server at {} was lost in the middle of its answer",
                self.inner.label
            ),
        )
    }

    /// What a failed `send_request` means.
    fn request_failed(&self, e: &hyper::Error, conn: &Conn, start: u64) -> Failure {
        let label = &self.inner.label;
        if let Some(stalled) = source_of::<WriteStalled>(e) {
            return Failure::Late(AppError::new(
                ErrorKind::ConnectionLost,
                format!("the server at {label} did not read the request for {}", span(stalled.0)),
            ));
        }
        // `is_parse_too_large` exists only with hyper's `server` feature: its text is the
        // same test (`Parse::TooLarge`, for too large a head and for too many headers).
        if e.is_parse() && e.to_string().contains("message head is too large") {
            return Failure::Late(AppError::new(
                ErrorKind::Connection,
                format!(
                    "the server at {label} answered with a head larger than {} KiB or with more \
                     than {MAX_RESPONSE_HEADERS} header lines",
                    MAX_HEAD_BYTES / 1024
                ),
            ));
        }
        if e.is_parse() || e.is_parse_status() || e.is_parse_version_h2() {
            return Failure::Late(if conn.state.first_looks_like_tls() {
                answered_with_tls(label)
            } else {
                AppError::new(
                    ErrorKind::Connection,
                    format!("the server at {label} did not answer as an HTTP server"),
                )
            });
        }
        if conn.state.read() == start {
            return Failure::Early(if conn.reused {
                self.lost_before_answer()
            } else {
                AppError::new(
                    ErrorKind::Connection,
                    format!(
                        "the server at {label} closed the connection without answering; if it \
                         is an HTTPS port, choose a TLS mode for it"
                    ),
                )
            });
        }
        Failure::Late(self.lost_in_answer())
    }

    /// The password out of an error built from what the server sent back. The transport
    /// does it for non-200 answers (on the raw body first); the decoder of a 200 body
    /// (Task 7) passes the exception it finds there through this too.
    pub fn redact_password(&self, mut e: AppError) -> AppError {
        if let Some(p) = self.inner.password.as_deref().filter(|p| !p.is_empty())
            && e.message.contains(p)
        {
            e.message = e.message.replace(p, "<redacted>");
        }
        e
    }
}

impl Inner {
    /// Back to the pool after a clean end; the oldest goes when the pool is full. An idle
    /// connection is closed [`IDLE_REUSE`] later if nobody took it.
    fn put_idle(self: &Arc<Self>, conn: Conn) {
        if !conn.poolable || conn.sender.is_closed() {
            return;
        }
        let dropped = {
            let mut idle = lock(&self.idle);
            let mut dropped: Vec<Idle> = Vec::new();
            let mut i = 0;
            while i < idle.len() {
                if idle[i].since.elapsed() > IDLE_REUSE {
                    dropped.push(idle.remove(i));
                } else {
                    i += 1;
                }
            }
            if idle.len() >= MAX_IDLE {
                dropped.push(idle.remove(0));
            }
            idle.push(Idle {
                conn,
                since: Instant::now(),
            });
            dropped
        };
        drop(dropped);
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(IDLE_REUSE + Duration::from_millis(50)).await;
            if let Some(inner) = weak.upgrade() {
                let stale: Vec<Idle> = {
                    let mut idle = lock(&inner.idle);
                    let (stale, fresh) = std::mem::take(&mut *idle)
                        .into_iter()
                        .partition(|e| e.since.elapsed() > IDLE_REUSE);
                    *idle = fresh;
                    stale
                };
                drop(stale);
            }
        });
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// The error `e` caused by a `T` somewhere in its sources.
fn source_of<'a, T: std::error::Error + 'static>(
    e: &'a (dyn std::error::Error + 'static),
) -> Option<&'a T> {
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(err) = cur {
        if let Some(found) = err.downcast_ref::<T>() {
            return Some(found);
        }
        if let Some(io) = err.downcast_ref::<io::Error>()
            && let Some(found) = io.get_ref().and_then(|i| i.downcast_ref::<T>())
        {
            return Some(found);
        }
        cur = err.source();
    }
    None
}

fn answered_with_tls(label: &str) -> AppError {
    AppError::new(
        ErrorKind::Connection,
        format!(
            "the server at {label} answered with TLS: it is an HTTPS port; choose a TLS mode \
             for it, or use its HTTP port (8123 by default)"
        ),
    )
}

/// A failed TLS handshake, through the drivers' shared mapping and with fixed texts only
/// (never the TLS library's own words): a certificate refusal is `tls::certificate_error`
/// (`CertificateUntrusted`, one text per cause; `Connection` with `TLS_SIGNATURE_INVALID` for
/// a signature that does not verify), an answer that is not TLS (a TLS mode pointed at a plain
/// HTTP port: ClickHouse answers `HTTP/1.1 400`) is `tls::tls_unavailable()`, the rest a
/// `Connection` error. A plain port that answers nothing within [`Timeouts::tls`] is
/// `tls::tls_unavailable()` too, in `HttpClient::open` ([`Heard`]).
fn tls_failed(e: &io::Error, label: &str) -> AppError {
    if let Some(refusal) = tls::certificate_error(e) {
        return refusal;
    }
    let rustls = e.get_ref().and_then(|i| i.downcast_ref::<rustls::Error>());
    let message = match rustls {
        Some(rustls::Error::InvalidMessage(_)) => return tls::tls_unavailable(),
        Some(rustls::Error::AlertReceived(_)) => {
            format!("the server at {label} refused the TLS handshake")
        }
        None if e.kind() == io::ErrorKind::UnexpectedEof => {
            format!("the server at {label} closed the connection during the TLS handshake")
        }
        _ => format!("the TLS handshake with {label} failed"),
    };
    AppError::new(ErrorKind::Connection, message)
}

/// A header as text (visible ASCII only), cut to 256 characters.
fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    let value = headers.get(name)?.to_str().ok()?;
    Some(cut(value, 256))
}

/// The last transfer coding is `chunked`, and it is the only one.
fn is_chunked(headers: &HeaderMap) -> bool {
    let mut codings = headers
        .get_all(header::TRANSFER_ENCODING)
        .iter()
        .flat_map(|v| v.to_str().unwrap_or("?").split(','))
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| !c.is_empty());
    matches!((codings.next().as_deref(), codings.next()), (Some("chunked"), None))
}

/// An answer encoded in a way TableMax did not ask for: compressed (`Content-Encoding`
/// other than `identity`) or with a transfer coding other than `chunked`.
fn refused_encoding(headers: &HeaderMap, label: &str) -> Option<AppError> {
    let content: Vec<String> = headers
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .flat_map(|v| v.to_str().unwrap_or("?").split(','))
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| !c.is_empty() && c != "identity")
        .collect();
    if !content.is_empty() {
        return Some(AppError::new(
            ErrorKind::Connection,
            format!(
                "the server at {label} compressed its answer ({}) although TableMax did not \
                 ask for it",
                cut(&content.join(", "), 64)
            ),
        ));
    }
    let transfer = headers.get_all(header::TRANSFER_ENCODING).iter().count() > 0;
    if transfer && !is_chunked(headers) {
        return Some(AppError::new(
            ErrorKind::Connection,
            format!("the server at {label} sent its answer with a transfer coding TableMax does not read"),
        ));
    }
    None
}

/// Every occurrence of `secret` in `bytes` as `<redacted>` (nothing for an empty secret).
fn redact_bytes(bytes: &mut Vec<u8>, secret: &str) {
    let secret = secret.as_bytes();
    if secret.is_empty() || bytes.len() < secret.len() {
        return;
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(secret) {
            out.extend_from_slice(b"<redacted>");
            i += secret.len();
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    *bytes = out;
}

/// At most `limit` bytes of a non-200 body, within [`ERROR_BODY_TIMEOUT`] and the idle
/// deadline; what came is enough when the body fails or stalls.
async fn read_error_body(body: &mut Incoming, idle: Option<Duration>, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let deadline = tokio::time::Instant::now() + ERROR_BODY_TIMEOUT;
    loop {
        let next = tokio::time::timeout_at(deadline, async {
            match idle {
                Some(idle) => tokio::time::timeout(idle, body.frame()).await.ok().flatten(),
                None => body.frame().await,
            }
        });
        match next.await {
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    let room = limit - out.len();
                    out.extend_from_slice(&data[..data.len().min(room)]);
                    if out.len() >= limit {
                        return out;
                    }
                }
            }
            _ => return out,
        }
    }
}

/// Fails once the head of the answer is late: `first_byte` after the request (when set),
/// then `head` after its first byte.
async fn head_deadline(state: Arc<IoState>, start: u64, t: Timeouts, label: String) -> AppError {
    match t.first_byte {
        Some(limit) => {
            if tokio::time::timeout(limit, state.read_past(start)).await.is_err() {
                return AppError::new(
                    ErrorKind::ConnectionLost,
                    format!(
                        "the server at {label} did not start answering within {}",
                        span(limit)
                    ),
                );
            }
        }
        None => state.read_past(start).await,
    }
    tokio::time::sleep(t.head).await;
    AppError::new(
        ErrorKind::ConnectionLost,
        format!(
            "the server at {label} did not finish the head of its answer within {}",
            span(t.head)
        ),
    )
}

/// A 200 answer: its headers, then its body chunk by chunk.
pub struct ChResponse {
    /// `X-ClickHouse-Format`.
    pub format: Option<String>,
    /// `X-ClickHouse-Summary`.
    pub summary: Option<Summary>,
    /// `X-ClickHouse-Exception-Tag` (25.11+; absent on 25.8): hand it to the decoder.
    pub exception_tag: Option<String>,
    /// The server's address over TCP (`None` through SSH), for [`HttpClient::send_on`].
    pub peer: Option<SocketAddr>,
    body: Incoming,
    /// The connection until the body ends; dropped (closed) if it never does.
    conn: Option<Conn>,
    client: Weak<Inner>,
    idle: Option<Duration>,
    label: String,
    done: Option<Chunk>,
}

impl fmt::Debug for ChResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChResponse")
            .field("format", &self.format)
            .field("summary", &self.summary)
            .field("exception_tag", &self.exception_tag)
            .field("peer", &self.peer)
            .finish_non_exhaustive()
    }
}

impl ChResponse {
    /// The next piece of the body. [`Chunk::End`] gives the connection back to the pool;
    /// [`Chunk::Broken`] and every error close it. After `End` or `Broken`, the same again.
    /// `Cancelled` as soon as `signal` is aborted; `ConnectionLost` when nothing came for
    /// [`Timeouts::idle`].
    pub async fn next_chunk(&mut self, signal: &AbortSignal) -> AppResult<Chunk> {
        if let Some(done) = &self.done {
            return Ok(done.clone());
        }
        loop {
            let idle = self.idle;
            let frame = tokio::select! {
                biased;
                _ = signal.aborted() => {
                    self.abandon();
                    return Err(cancelled());
                }
                f = async {
                    match idle {
                        Some(limit) => tokio::time::timeout(limit, self.body.frame()).await.ok(),
                        None => Some(self.body.frame().await),
                    }
                } => f,
            };
            match frame {
                None => {
                    self.abandon();
                    self.done = Some(Chunk::Broken);
                    return Err(AppError::new(
                        ErrorKind::ConnectionLost,
                        format!(
                            "the server at {} sent nothing for {}; the answer was abandoned",
                            self.label,
                            span(idle.unwrap_or_default())
                        ),
                    ));
                }
                Some(None) => {
                    self.done = Some(Chunk::End);
                    if let (Some(conn), Some(client)) = (self.conn.take(), self.client.upgrade()) {
                        client.put_idle(conn);
                    }
                    return Ok(Chunk::End);
                }
                Some(Some(Ok(frame))) => {
                    // Trailers are read (bounded by hyper) and ignored.
                    if let Ok(data) = frame.into_data()
                        && !data.is_empty()
                    {
                        return Ok(Chunk::Data(data));
                    }
                }
                Some(Some(Err(_))) => {
                    self.abandon();
                    self.done = Some(Chunk::Broken);
                    return Ok(Chunk::Broken);
                }
            }
        }
    }

    /// Closes the connection now.
    fn abandon(&mut self) {
        self.conn = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traffic::Traffic;

    fn route() -> Route {
        Route {
            host: "db.example".into(),
            port: 8123,
            traffic: Arc::new(Traffic::default()),
            tunnel: None,
        }
    }

    fn target(user: &str, password: Option<&str>) -> HttpTarget {
        HttpTarget {
            route: route(),
            tls: None,
            host: "db.example".into(),
            port: 8123,
            user: user.into(),
            password: password.map(String::from),
        }
    }

    fn request(sql: &str) -> ChRequest {
        ChRequest {
            sql: sql.into(),
            params: Vec::new(),
            settings: Vec::new(),
            query_id: "tablemax-1".into(),
            database: None,
            session: None,
            retry_safe: true,
        }
    }

    /// Reads a value the way the server's escaped format does, after URL decoding.
    fn decode(encoded: &str) -> Vec<u8> {
        let raw: Vec<u8> = percent_encoding::percent_decode_str(encoded).collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i < raw.len() {
            if raw[i] == b'\\' {
                out.push(match raw[i + 1] {
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b'0' => 0,
                    other => other,
                });
                i += 2;
            } else {
                out.push(raw[i]);
                i += 1;
            }
        }
        out
    }

    #[test]
    fn encode_param_escapes_then_percent_encodes() {
        let text = |s: &str| encode_param(&SqlParam::Text(s.into()));
        assert_eq!(text("a\tb"), "a%5Ctb");
        assert_eq!(text("a\nb\rc"), "a%5Cnb%5Crc");
        assert_eq!(text("a\\b"), "a%5C%5Cb");
        // The text `\N` stays text: `\\N`, never the NULL marker.
        assert_eq!(text("\\N"), "%5C%5CN");
        assert_eq!(text("x\0y"), "x%5C0y");
        assert_eq!(text("a&b=c#d+e f%"), "a%26b%3Dc%23d%2Be%20f%25");
        assert_eq!(text("😀"), "%F0%9F%98%80");
        assert_eq!(text("A-z_0.9~"), "A-z_0.9~");
        // Every byte value survives the round trip, and the URL is plain ASCII with no
        // separator of the query string in it.
        let every: Vec<u8> = (0..=255).collect();
        let encoded = encode_param(&SqlParam::Bytes(every.clone()));
        assert!(encoded.bytes().all(|b| b.is_ascii_alphanumeric() || b"%-._~".contains(&b)));
        assert_eq!(decode(&encoded), every);
        for s in ["a&b=c#d\ne\0f😀", "\\\\N", "\t\t", ""] {
            assert_eq!(decode(&text(s)), s.as_bytes());
        }
    }

    #[test]
    fn uri_carries_settings_session_and_params_never_secrets() {
        let mut req = request("SELECT {p1:String}, {p2:UInt64}");
        req.params = vec![SqlParam::Text("x&y".into()), SqlParam::Text("42".into())];
        req.settings = vec![
            ("readonly", "2".into()),
            ("cancel_http_readonly_queries_on_client_close", "1".into()),
        ];
        req.database = Some("my db&x".into());
        req.session = Some(ServerSession {
            id: "tablemax-s1".into(),
            timeout_secs: Some(3600),
            check: true,
        });
        assert_eq!(
            request_target(&req).unwrap(),
            "/?query_id=tablemax-1&database=my%20db%26x&session_id=tablemax-s1\
             &session_timeout=3600&session_check=1&readonly=2\
             &cancel_http_readonly_queries_on_client_close=1&param_p1=x%26y&param_p2=42"
        );
        // The client's request: credentials in headers only.
        let client = HttpClient::new(target("bob", Some("s3cret pass"))).unwrap();
        let built = client.build(&req).unwrap();
        let http = client.request(&built);
        let uri = http.uri().to_string();
        assert!(!uri.contains("s3cret") && !uri.contains("bob"), "{uri}");
        assert!(!uri.contains("SELECT"), "the SQL is the body: {uri}");
        assert_eq!(http.method(), Method::POST);
        assert_eq!(http.headers()["x-clickhouse-user"], "bob");
        assert_eq!(http.headers()["x-clickhouse-key"], "s3cret pass");
        assert!(http.headers()["x-clickhouse-key"].is_sensitive());
        assert_eq!(http.headers()[header::HOST], "db.example:8123");
        assert!(
            http.headers()[header::USER_AGENT]
                .to_str()
                .unwrap()
                .starts_with("TableMax/")
        );
        assert!(!http.headers().contains_key(header::ACCEPT_ENCODING));
        assert!(!http.headers().contains_key(header::AUTHORIZATION));
        // Empty user: `default`; no password: no key header.
        let client = HttpClient::new(target("", None)).unwrap();
        let http = client.request(&client.build(&request("SELECT 1")).unwrap());
        assert_eq!(http.headers()["x-clickhouse-user"], "default");
        assert!(!http.headers().contains_key("x-clickhouse-key"));
    }

    #[test]
    fn settings_outside_the_allowlist_are_refused() {
        let refused = |settings: Vec<(&'static str, String)>| {
            let mut req = request("SELECT 1");
            req.settings = settings;
            request_target(&req).unwrap_err()
        };
        for settings in [
            vec![("max_threads", "1".to_string())],
            vec![("readonly", "0".to_string())],
            vec![("readonly", "1".to_string())],
            vec![("readonly", "2&readonly=0".to_string())],
            vec![("default_format", "JSON".to_string())],
            vec![("readonly", "2".to_string()), ("readonly", "2".to_string())],
        ] {
            let e = refused(settings);
            assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        }
        for (name, values) in ALLOWED_SETTINGS {
            for value in *values {
                let mut req = request("SELECT 1");
                req.settings = vec![(name, value.to_string())];
                assert!(request_target(&req).is_ok(), "{name}={value}");
            }
        }
    }

    #[test]
    fn composite_placeholders_are_refused() {
        let refused = |sql: &str, params: usize| {
            let mut req = request(sql);
            req.params = vec![SqlParam::Text("x".into()); params];
            request_target(&req).err()
        };
        for sql in [
            "SELECT {p1:Array(String)}",
            "SELECT {p1: Tuple(UInt8, String)}",
            "SELECT {p2:Map(String, UInt8)}",
            "SELECT {p1:Nullable(Array(UInt8))}",
            "SELECT {p1:LowCardinality(Nullable(JSON))}",
            "SELECT {p1:json}",
            "SELECT {p1:Variant(UInt8, String)}",
            "SELECT {p1:Dynamic}",
            "SELECT {p1:Nested(a UInt8)}",
            "SELECT {p1:Point}",
            "SELECT {p1:MultiPolygon}",
            "SELECT '{p1:Array(UInt8)}'",
        ] {
            let e = refused(sql, 2).unwrap_or_else(|| panic!("{sql} must be refused"));
            assert_eq!(e.kind, ErrorKind::Invalid, "{sql}");
            assert!(e.message.contains("composite type"), "{}", e.message);
        }
        for sql in [
            "SELECT {p1:String}, {p2:UInt64}",
            "SELECT {p1:Nullable(String)} = toString(`arr`)",
            "SELECT {p1:DateTime64(3, 'UTC')}, {p2:Enum8('a' = 1)}",
            "SELECT {p1:LowCardinality(String)}, {p2:FixedString(4)}",
            "SELECT {p1:Decimal(18, 4)}, {p2:IPv6}",
            // Not a parameter that is sent.
            "SELECT {p3:Array(String)}",
            "SELECT {name:Array(String)}",
            "SELECT '{'",
        ] {
            assert!(refused(sql, 2).is_none(), "{sql}");
        }
    }

    #[test]
    fn ids_and_url_length_are_checked() {
        for id in ["", "a&b", "a b", "é", &"x".repeat(MAX_ID_CHARS + 1)] {
            let mut req = request("SELECT 1");
            req.query_id = id.into();
            assert_eq!(request_target(&req).unwrap_err().kind, ErrorKind::Invalid);
            let mut req = request("SELECT 1");
            req.session = Some(ServerSession {
                id: id.into(),
                timeout_secs: None,
                check: false,
            });
            assert_eq!(request_target(&req).unwrap_err().kind, ErrorKind::Invalid);
        }
        let mut req = request("SELECT {p1:String}");
        req.params = vec![SqlParam::Text("é".repeat(MAX_URL_BYTES / 6 + 1))];
        let e = request_target(&req).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(!e.message.contains('é'), "{}", e.message);
    }

    #[test]
    fn debug_redacts_password() {
        let t = target("bob", Some("hunter2-secret"));
        let shown = format!("{t:?}");
        assert!(shown.contains("<redacted>") && !shown.contains("hunter2"), "{shown}");
        let client = HttpClient::new(t).unwrap();
        let shown = format!("{client:?}");
        assert!(shown.contains("<redacted>") && !shown.contains("hunter2"), "{shown}");
        let mut req = request(&format!("SELECT {{p1:String}} -- {}", "x".repeat(5000)));
        req.params = vec![SqlParam::Text("param-value-secret".into())];
        let shown = format!("{req:?}");
        assert!(!shown.contains("param-value-secret"), "{shown}");
        assert!(shown.contains("<1>"), "{shown}");
        assert!(shown.len() < 1000, "the SQL is cut: {} bytes", shown.len());
    }

    #[test]
    fn control_characters_in_credentials_refused() {
        for (user, password) in [
            ("bo\nb", None),
            ("bob", Some("pa\r\nX-Evil: 1")),
            ("bob", Some("pa\0ss")),
            ("bob", Some("tab\there")),
            ("bob", Some("del\u{7f}")),
        ] {
            let e = HttpClient::new(target(user, password)).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert!(!e.message.contains("pa") || e.message.contains("password"));
            assert!(!e.message.contains("X-Evil") && !e.message.contains("bo\nb"));
        }
        // Non-ASCII is fine.
        assert!(HttpClient::new(target("josé", Some("mot de passe é"))).is_ok());
    }

    #[test]
    fn server_error_kinds() {
        let kind = |status: u16, code: Option<&str>, body: &str| {
            server_error(status, code, body.as_bytes()).kind
        };
        for code in ["192", "193", "194", "516"] {
            assert_eq!(kind(403, Some(code), "Code: 1. x"), ErrorKind::Auth);
        }
        assert_eq!(kind(401, None, ""), ErrorKind::Auth);
        assert_eq!(kind(403, None, "<html>Forbidden</html>"), ErrorKind::Auth);
        assert_eq!(kind(500, Some("497"), "Code: 497. DB::Exception: no"), ErrorKind::Query);
        assert_eq!(kind(500, Some("394"), "Code: 394. x"), ErrorKind::Cancelled);
        assert_eq!(kind(500, Some("372"), "Code: 372. x"), ErrorKind::ConnectionLost);
        assert_eq!(kind(400, Some("62"), "Code: 62. x"), ErrorKind::Query);
        // The code from the body when the header is missing.
        assert_eq!(kind(500, None, "Code: 516. DB::Exception: x"), ErrorKind::Auth);
        assert_eq!(kind(500, None, "Code: 999. DB::Exception: x"), ErrorKind::Query);
        // The code is kept for the backend.
        assert_eq!(server_error(500, Some("373"), b"Code: 373. x").code, Some(373));
        assert_eq!(server_error(500, None, b"Code: 164. x").code, Some(164));
        assert_eq!(server_error(502, None, b"<html>").code, None);
        // Not ClickHouse: a proxy's page, a redirect.
        for status in [404, 500, 502, 503, 301, 302, 307, 308] {
            assert_eq!(kind(status, None, "<h1>Bad Gateway</h1>"), ErrorKind::Connection);
        }
        let redirect = server_error(302, None, b"<a href=\"https://evil\">moved</a>");
        assert!(redirect.message.contains("302") && redirect.message.contains("redirect"));
        assert!(!redirect.message.contains("evil"), "{}", redirect.message);
    }

    #[test]
    fn server_error_message_trimmed() {
        let body = "Code: 395. DB::Exception: boom: while executing 'FUNCTION throwIf()'. \
                    (FUNCTION_THROW_IF_VALUE_IS_NON_ZERO) (version 25.8.33.6 (official build))\n";
        assert_eq!(
            server_error(500, Some("395"), body.as_bytes()).message,
            "Code: 395. DB::Exception: boom: while executing 'FUNCTION throwIf()'. \
             (FUNCTION_THROW_IF_VALUE_IS_NON_ZERO)"
        );
        let body = "Code: 62. DB::Exception: Syntax error. (SYNTAX_ERROR), Stack trace (when \
                    copying this message, always include the lines below):\n\n0. DB::Exception…\n";
        assert_eq!(
            server_error(400, None, body.as_bytes()).message,
            "Code: 62. DB::Exception: Syntax error. (SYNTAX_ERROR)"
        );
        // Cut at a character boundary, whatever the bytes.
        let long = format!("Code: 1. DB::Exception: {}", "😀".repeat(5000));
        let m = server_error(500, None, long.as_bytes()).message;
        assert_eq!(m.chars().count(), MAX_ERROR_CHARS + 1);
        assert!(m.ends_with('…'));
        let page = format!("<html>\n<body>{}\0\x1b[31m</body>", "é".repeat(1_000_000));
        let m = server_error(502, None, page.as_bytes()).message;
        assert!(m.starts_with("the server answered HTTP 502 Bad Gateway, not as ClickHouse does: <html> <body>"), "{m}");
        assert!(m.chars().count() < MAX_ERROR_CHARS + 100);
        assert!(!m.chars().any(|c| c.is_control()), "{m:?}");
        // Bytes that are not UTF-8 do not break the message.
        let m = server_error(500, Some("1"), b"Code: 1. DB::Exception: \xff\xfe x").message;
        assert!(m.starts_with("Code: 1. DB::Exception: "), "{m}");
        assert_eq!(
            server_error(500, Some("1"), b"").message,
            "Code: 1. The server gave no message (HTTP 500)"
        );
    }

    #[test]
    fn format_characters_never_reach_the_message() {
        for body in [
            "Code: 1. DB::Exception: evil\u{202E}txt.exe",
            "Code: 1. DB::Exception: a\u{200B}b\u{2066}c\u{2028}d\u{FEFF}",
        ] {
            let m = server_error(500, None, body.as_bytes()).message;
            assert!(!m.chars().any(|c| c != '\n' && is_control_or_format(c)), "{m:?}");
        }
        let m = server_error(502, None, "<p>x\u{202E}y</p>".as_bytes()).message;
        assert!(!m.contains('\u{202E}'), "{m:?}");
        // Newlines of a ClickHouse message stay.
        let m = server_error(400, Some("62"), b"Code: 62. DB::Exception: a\nb").message;
        assert!(m.contains("a\nb"), "{m:?}");
    }

    #[test]
    fn redact_bytes_replaces_every_occurrence() {
        let mut b = b"xx hunter2 yy hunter2hunter2".to_vec();
        redact_bytes(&mut b, "hunter2");
        assert_eq!(b, b"xx <redacted> yy <redacted><redacted>");
        let mut b = b"no secret".to_vec();
        redact_bytes(&mut b, "");
        assert_eq!(b, b"no secret");
    }

    #[test]
    fn summary_parses() {
        let s = Summary::parse(
            r#"{"read_rows":"10","read_bytes":"80","written_rows":"3","written_bytes":"24","total_rows_to_read":"10","result_rows":"3","result_bytes":"24","elapsed_ns":"4768735"}"#,
        )
        .unwrap();
        assert_eq!(
            s,
            Summary {
                read_rows: 10,
                written_rows: 3,
                result_rows: 3
            }
        );
        assert_eq!(
            Summary::parse(r#"{"read_rows":18446744073709551615}"#).unwrap().read_rows,
            u64::MAX
        );
        assert_eq!(Summary::parse(r#"{"written_rows":"x"}"#).unwrap().written_rows, 0);
        assert_eq!(Summary::parse("not json"), None);
        assert_eq!(Summary::parse("[1]"), None);
    }

    #[tokio::test]
    async fn abort_handle_is_idempotent_and_shared() {
        let (handle, signal) = abort_pair();
        assert!(!signal.is_aborted());
        let other = handle.clone();
        let waiting = tokio::spawn({
            let signal = signal.clone();
            async move { signal.aborted().await }
        });
        other.abort();
        handle.abort();
        waiting.await.unwrap();
        assert!(signal.is_aborted());
        // Dropped without aborting: never aborted.
        let (handle, signal) = abort_pair();
        assert_eq!(handle.peer(), None);
        drop(handle);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), signal.aborted())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn an_aborted_signal_sends_nothing() {
        let client = HttpClient::new(target("bob", None)).unwrap();
        let (handle, signal) = abort_pair();
        handle.abort();
        let e = client.send(&request("SELECT 1"), &signal).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        assert_eq!(client.connections_opened(), 0);
    }

    #[test]
    fn no_setting_for_a_readonly_one_user() {
        let client = HttpClient::new(target("reader", None)).unwrap();
        let mut req = request("SELECT 1");
        req.settings = vec![("cancel_http_readonly_queries_on_client_close", "1".into())];
        assert_eq!(client.server_readonly(), 0);
        assert!(client.build(&req).is_ok());
        client.set_server_readonly(2);
        assert!(client.build(&req).is_ok());
        client.set_server_readonly(1);
        let e = client.build(&req).err().expect("refused");
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.contains("readonly = 1"), "{}", e.message);
        // Parameters are not settings: they still go.
        let mut req = request("SELECT {p1:String}");
        req.params = vec![SqlParam::Text("x".into())];
        assert!(client.build(&req).is_ok());
    }

    #[test]
    fn the_password_is_taken_out_of_server_texts() {
        let client = HttpClient::new(target("bob", Some("hunter2"))).unwrap();
        let e = client.redact_password(server_error(500, Some("1"), b"Code: 1. echo hunter2 back"));
        assert!(!e.message.contains("hunter2"), "{}", e.message);
        assert!(e.message.contains("<redacted>"));
    }

    #[test]
    fn framing_and_encodings() {
        let headers = |pairs: &[(&'static str, &'static str)]| {
            let mut h = HeaderMap::new();
            for (k, v) in pairs {
                h.append(*k, HeaderValue::from_static(v));
            }
            h
        };
        assert!(is_chunked(&headers(&[("transfer-encoding", "chunked")])));
        assert!(is_chunked(&headers(&[("transfer-encoding", "Chunked")])));
        assert!(!is_chunked(&headers(&[("transfer-encoding", "gzip, chunked")])));
        assert!(!is_chunked(&headers(&[])));
        let refused = |pairs: &[(&'static str, &'static str)]| {
            refused_encoding(&headers(pairs), "h:1").is_some()
        };
        assert!(refused(&[("content-encoding", "gzip")]));
        assert!(refused(&[("content-encoding", "br")]));
        assert!(refused(&[("content-encoding", "identity, zstd")]));
        assert!(refused(&[("transfer-encoding", "gzip, chunked")]));
        assert!(refused(&[("transfer-encoding", "gzip")]));
        assert!(!refused(&[("content-encoding", "identity")]));
        assert!(!refused(&[("transfer-encoding", "chunked")]));
        assert!(!refused(&[]));
    }
}
