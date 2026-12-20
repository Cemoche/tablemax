//! MySQL / MariaDB driver on `mysql_async`, TLS through its rustls backend.
//!
//! TLS: `SslOpts` are derived from the connection's `SslConfig` (see `ssl_opts`). `Prefer`
//! retries in cleartext only when the server does not offer TLS at all; `VerifyCa` is
//! refused before any I/O (mysql_async 0.37.1 cannot skip only the name check). The
//! canceller keeps the options the session actually connected with (same server, same TLS).
//!
//! The `Conn` lives behind an async mutex, so `canceller()` (which never touches it) works
//! while `execute` is in flight. Cancellation opens a NEW connection with the same
//! parameters (no database: the session's may have been dropped) and runs
//! `KILL QUERY <connection id>`; the password is kept in memory only, inside the
//! canceller, and never logged. That KILL hits whatever runs on the connection, so a
//! statement must not end while one is on its way: each KILL attempt counts itself in
//! flight BEFORE checking that its statement is still running (otherwise it sends
//! nothing), and every statement (`execute`, `query`, `apply`), once it stopped running,
//! waits until no attempt is in flight (bounded by `KILL_SETTLE_TIMEOUT`) before the
//! session runs anything else. Re-sent cancels are covered too: each attempt counts.
//! MariaDB's `KILL QUERY ID` is not used: it needs the running query's id, read through
//! the same race.
//!
//! Result decoding: statements run through `query_iter` (text protocol), so every value
//! arrives as the server's canonical text bytes (exact DECIMAL, JSON, dates...). Values are
//! re-typed from the column type, UNSIGNED flag and character set (63 = binary).
//! Non-UTF-8 text falls back to `bytes_value`; TINYINT(1) stays Int; BIT is bytes; YEAR is
//! Temporal. MariaDB has no JSON column type (LONGTEXT + CHECK json_valid) and mysql_async
//! cannot negotiate extended metadata, so JSON columns are recovered from
//! information_schema.CHECK_CONSTRAINTS, cached per table: cleared before any statement
//! that is not a plain read (DDL can hide behind a comment, `EXECUTE`, `CALL`…), and
//! refreshed for a table whenever its structure is read (`table_info`), which picks up
//! changes made by other connections.
//!
//! Cancellation quirk: an interrupted `SELECT SLEEP()` returns a normal result, not error
//! 1317; a cancel that lands during a row-returning statement is reported as Cancelled.
//!
//! Single statement only: `mysql_async` always advertises CLIENT_MULTI_STATEMENTS and it
//! cannot be turned off, so `execute` first runs a small SQL lexer (`has_multiple_statements`)
//! that sees through string literals, quoted identifiers and comments, and rejects any
//! input with more than one statement as `Invalid` BEFORE anything reaches the server.
//! Executable comments (`/*! ... */`, `/*M! ... */`) are scanned as code since the server
//! runs their content, and also as plain comments (a server below their version skips
//! them): either reading finding a second statement rejects the input. A server runs
//! some and skips others, and one it skips may hold a nested comment: an executable
//! comment that would not end at the same place however it is read (a quote left open in
//! it, a `/*` inside…) rejects the input too (see `lex`), and so does a comment that
//! never ends. A NUL byte is refused as well: the servers end a line comment there. The
//! guard is checked against real servers by `tests/mysql_guard_fuzz.rs` (differential
//! fuzzing). The lexer follows the session's `sql_mode` (NO_BACKSLASH_ESCAPES,
//! ANSI_QUOTES): it is read at connect and re-read after EVERY statement (success or
//! error), since a prepared or comment-wrapped statement can change it without any
//! visible keyword. The re-read never assumes defaults (no row or NULL is an error; its
//! `LIMIT 1` defeats `sql_select_limit`); if it fails while the link is up, the session
//! state is unknown: the next statement first retries it, and a second failure reports
//! the session lost so it gets rebuilt. A link lost during the re-read ends the session,
//! but the statement's own outcome (an applied write, its rows) is still returned. The
//! lexer reads the
//! text as UTF-8 (what the driver sends): when the session's client character set is one
//! whose multi-byte characters can end with an ASCII byte such as `\` (big5, cp932,
//! gb18030, gbk, sjis), the server would tokenize differently, so every statement is
//! refused until the user switches back (an ASCII-only `SET …` is still accepted for
//! that). Under any other client character set than UTF-8 (latin1, hp8…) the server reads
//! the bytes above 0x7F by that set's table (a space, a control character that makes `--`
//! a comment…): only ASCII statements pass. Under MariaDB's MSSQL mode `[…]` quotes an
//! identifier: a statement holding a `[` is refused.
//! The client charset is read and re-read with sql_mode, in the same query.
//! Dollar-quoted bodies (`AS $$ … $$`, MySQL 9 JavaScript routines) are refused too: the
//! lexer does not see through them.
//! Compound statements (`CREATE PROCEDURE/FUNCTION/TRIGGER/EVENT … BEGIN … END`, MariaDB
//! `BEGIN NOT ATOMIC … END`) are one statement: the `;` inside their body do not count.
//! The body tracker is conservative (see `Compound`): when in doubt it refuses, and an
//! executable comment disables it. The client-side `DELIMITER` command never reaches the
//! driver: the frontend splitter (`splitStatements`) handles it.
//!
//! Several result sets for one statement (#36): a `CALL` sends one set per SELECT its
//! procedure runs, then an OK packet (mysql_async advertises CLIENT_MULTI_RESULTS, which
//! `CALL` needs). `run_on` reads every result to the end and keeps the sets (`Sent`;
//! `StatementOutcome::more` past the first), rows capped for the whole statement and sets
//! at `MAX_RESULT_SETS`. CLIENT_MULTI_STATEMENTS stays advertised as well (see above): the
//! server would run a second statement of the same text, so the guard, which runs before
//! anything is sent, is what keeps a call to one statement; reading the sets only reads
//! what that one statement sent. A server error after complete sets (a SIGNAL after a
//! SELECT) is returned with them (`Session::execute_with_received`), never next to a
//! cancel or a lost link.
//!
//! Parameters (`query`): a server-side prepared statement (`exec`) would return rows in the
//! binary protocol, decoded differently (dates, floats, YEAR). Instead the values are bound
//! into session variables (`SET @__tablemax_p1 = ?, ..` through `exec`, so they never enter
//! the SQL text), then the statement runs with SQL-level `PREPARE` / `EXECUTE .. USING`,
//! whose rows come back in the text protocol like `execute`. Variables and statement are
//! cleared afterwards in one round trip, once a cancel of the statement has settled (a late
//! `KILL QUERY` would otherwise interrupt the cleanup and leave the values set).
//!
//! Routed connection (`ConnectParams::route`): through an SSH tunnel (#151), or direct with
//! its bytes counted (#112). mysql_async cannot be given a stream, so each connection
//! (session, `KILL QUERY`, `Prefer` retry) dials a one-shot relay opened for it alone,
//! which leads to the server over an SSH channel or over TCP; `host` stays the TLS name.
//! See `try_conn`, and `relay` for what keeps other local programs out of that relay.
//!
//! Sessions connect with CLIENT_FOUND_ROWS: an UPDATE reports the rows it matched, even
//! those already holding the new value (same meaning as PostgreSQL and SQLite), which the
//! exactly-one-row check of `apply` relies on. `apply` holds the connection lock from
//! `START TRANSACTION` to `COMMIT` / `ROLLBACK`, so nothing else runs inside it, and bounds
//! its lock waits (`innodb_lock_wait_timeout`, see `dml::apply_lock_timeout_secs`; the
//! session's own value is restored afterwards).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::{FromRow, Queryable};
use mysql_async::{
    ClientIdentity, Column, Conn, DriverError, Error as MyError, Opts, OptsBuilder, Row, SslOpts,
    Value,
};

use super::cancel::StatementCancel;
use super::catalog::{Catalog, CatalogColumn, DbRoutine, RoutineKind, group_rows};
use super::dml::{self, ApplyOutcome};
use super::meta::{
    ColumnInfo, FkNeed, ForeignKeyInfo, IndexInfo, TableInfo, derive_row_key, index_order,
    mark_fk_owners, object_not_found,
};
use super::query::{SqlParam, Statement, is_binary};
use super::readonly::MYSQL_ROLLBACK;
use super::retry;
use super::sql::{qualified, quote_ident};
use super::tls::{
    SslConfig, SslMode, TlsState, certificate_error, load_files, native_roots, off_runtime,
    tls_unavailable,
};
use super::{
    Canceller, ColumnMeta, ConnectParams, DbObject, Dialect, ExecFailure, ObjectKind, ObjectRef,
    ResultSet, RowCount, Session, SessionBase, StatementOutcome,
};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::relay::{OneShot, Route};
use crate::value::{
    CellValue, MAX_RESULT_ROWS, MAX_RESULT_SETS, bytes_value, float_value, int_value, json_cell,
    text_cell,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a statement that returned while a `KILL QUERY` was in flight waits for it
/// (see [`MyCanceller::delivered`]).
const KILL_SETTLE_TIMEOUT: Duration = Duration::from_secs(5);
/// A grid commit's (and a bulk import's) `COMMIT`: a plain one follows the session's `completion_type`, which can
/// open a new transaction at once (`CHAIN`) or close the session (`RELEASE`) (#820).
pub(super) const COMMIT_NO_CHAIN: &str = "COMMIT AND NO CHAIN NO RELEASE";
const BINARY_CHARSET: u16 = 63;
const HIDDEN_SCHEMAS: [&str; 4] = ["mysql", "information_schema", "performance_schema", "sys"];
/// Session variable holding the SQL of a parameterized statement, and the statement name.
const SQL_VAR: &str = "@__tablemax_sql";
const STMT_NAME: &str = "__tablemax_q";
/// The session variables holding the `n` bound values of a parameterized statement.
fn param_vars(n: usize) -> Vec<String> {
    (1..=n).map(|i| format!("@__tablemax_p{i}")).collect()
}

/// Session variable keeping the session's `innodb_lock_wait_timeout` during `apply`.
const LOCK_WAIT_VAR: &str = "@__tablemax_lock_wait";

/// SQL-mode flags that change how the server tokenizes string literals.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Modes {
    /// Backslash escapes inside '...' and "..." (off under NO_BACKSLASH_ESCAPES).
    backslash_escapes: bool,
    /// "..." is an identifier (never has backslash escapes).
    ansi_quotes: bool,
    /// `[...]` is an identifier (MariaDB under MSSQL): the lexer does not read it, so a
    /// statement holding a `[` is refused in that mode.
    bracket_quotes: bool,
}

impl Modes {
    pub(crate) fn from_sql_mode(mode: &str) -> Self {
        let has = |f: &str| mode.split(',').any(|m| m.trim().eq_ignore_ascii_case(f));
        Modes {
            backslash_escapes: !has("NO_BACKSLASH_ESCAPES"),
            ansi_quotes: has("ANSI_QUOTES"),
            bracket_quotes: has("MSSQL"),
        }
    }
}

/// Client character sets the lexer reads the way the server does: UTF-8, where a byte
/// above 0x7F always belongs to an identifier character. In any other one the server
/// goes by that set's own table (such a byte can be a control character, and `--` before
/// it starts a comment; or a space, and the word after it is a keyword), so only ASCII
/// statements pass, which every one of them reads alike.
const UTF8_CLIENT_CHARSETS: [&str; 3] = ["utf8mb4", "utf8mb3", "utf8"];

/// Client character sets under which nothing but an ASCII `SET …` passes: the trailing
/// byte of a multi-byte character can be an ASCII byte (0x5C `\`, a quote…), or (swe7)
/// letters stand where ASCII has `[ \ ] ^ { | } ~`.
const UNSAFE_CLIENT_CHARSETS: [&str; 6] = ["big5", "cp932", "gb18030", "gbk", "sjis", "swe7"];

/// The charset's name unless it is one of [`UTF8_CLIENT_CHARSETS`].
fn unsafe_client_charset(charset: Option<&str>) -> Option<String> {
    let cs = charset?.trim().to_ascii_lowercase();
    (!UTF8_CLIENT_CHARSETS.contains(&cs.as_str())).then_some(cs)
}

struct Inner {
    conn: Option<Conn>,
    modes: Modes,
    /// The session's client character set when it is not UTF-8 (see
    /// [`UTF8_CLIENT_CHARSETS`], [`UNSAFE_CLIENT_CHARSETS`]); `None` when it is.
    unsafe_charset: Option<String>,
    /// The last re-read of the modes failed (link still up): `modes` and
    /// `unsafe_charset` may be stale, so statements are refused until a re-read works.
    modes_unknown: bool,
    /// MariaDB only: (database, table) -> columns constrained by `json_valid(...)`.
    json_cache: HashMap<(String, String), HashSet<String>>,
}

struct MySession {
    inner: tokio::sync::Mutex<Inner>,
    lost: AtomicBool,
    canceller: Arc<MyCanceller>,
    version: String,
    mariadb: bool,
    /// `ddl_context` / `apply_ddl` answer (see `structure`): `structure_editing_ready` of the
    /// driver kind at connect, or a test session ([`connect_mysql_editing_structure`]).
    structure_editing: bool,
    /// What the handshake negotiated (#612), see [`open_session_conn`].
    tls: TlsState,
    /// `Session::server_identity`, read once at connect ([`read_server_identity`], #790).
    server: Option<String>,
}

struct MyCanceller {
    opts: Opts,
    /// Set when the session went through a relay: the KILL connection does too.
    route: Option<Route>,
    conn_id: u32,
    /// A statement is in flight on the session.
    running: AtomicBool,
    /// Sequence number of the current/last statement (bumped by `run`).
    seq: AtomicU64,
    /// Sequence of the statement a successful `KILL QUERY` was delivered for.
    cancelled_seq: AtomicU64,
    /// Sequence a cancel was requested for, recorded before the `KILL QUERY` is sent: an
    /// interrupted statement may return normally before `cancelled_seq` is stored, and
    /// `apply` must still roll back.
    requested_seq: AtomicU64,
    /// KILL attempts that may still reach the server (see [`KillInFlight`]).
    kills_in_flight: AtomicUsize,
    /// Notified each time an attempt stops being in flight.
    kill_done: tokio::sync::Notify,
}

/// One KILL attempt counted in [`MyCanceller::kills_in_flight`]; dropping it (attempt
/// finished, skipped, failed, or its future dropped) uncounts it and wakes the waiters.
struct KillInFlight<'a>(&'a MyCanceller);

impl<'a> KillInFlight<'a> {
    fn new(c: &'a MyCanceller) -> Self {
        c.kills_in_flight.fetch_add(1, Ordering::SeqCst);
        KillInFlight(c)
    }
}

impl Drop for KillInFlight<'_> {
    fn drop(&mut self) {
        self.0.kills_in_flight.fetch_sub(1, Ordering::SeqCst);
        self.0.kill_done.notify_waiters();
    }
}

impl MyCanceller {
    /// Called by the session once statement `seq` stopped running (`running` already
    /// false), before it runs anything else: waits (bounded) until no KILL attempt is in
    /// flight, since one would hit the next statement, then tells whether a `KILL QUERY`
    /// was delivered for `seq`. The server may send an interrupted statement's result
    /// before the KILL's own reply reaches the canceller, hence the wait first.
    async fn delivered(&self, seq: u64) -> bool {
        let idle = async {
            loop {
                let notified = self.kill_done.notified();
                tokio::pin!(notified);
                // Registered before the check, so a drop in between is not missed.
                notified.as_mut().enable();
                if self.kills_in_flight.load(Ordering::SeqCst) == 0 {
                    break;
                }
                notified.await;
            }
        };
        let _ = tokio::time::timeout(KILL_SETTLE_TIMEOUT, idle).await;
        self.cancelled_seq.load(Ordering::SeqCst) == seq
    }
}

#[async_trait]
impl Canceller for MyCanceller {
    async fn cancel(&self) -> AppResult<()> {
        if !self.running.load(Ordering::SeqCst) {
            return Ok(());
        }
        let target = self.seq.load(Ordering::SeqCst);
        self.requested_seq.store(target, Ordering::SeqCst);
        let mut conn = open_conn(&self.opts, self.route.as_ref()).await?;
        // `KILL QUERY` targets the connection, not the statement. Counted in flight BEFORE
        // the check (all SeqCst): either the check sees the statement ended (it returned
        // while this connection was opening, or a later one runs) and nothing is sent, or
        // the session, which clears `running` before waiting, sees this attempt and waits
        // for it (`delivered`).
        let in_flight = KillInFlight::new(self);
        if !self.running.load(Ordering::SeqCst) || self.seq.load(Ordering::SeqCst) != target {
            drop(in_flight);
            let _ = conn.disconnect().await;
            return Ok(());
        }
        let res = conn
            .query_drop(format!("KILL QUERY {}", self.conn_id))
            .await
            // The KILL runs on a session that is open: a server's answer keeps its mapping
            // there; only a transport failure is read as a failed attempt.
            .map_err(|e| map_err(&e, matches!(e, MyError::Server(_))));
        // Recorded only once the KILL was delivered, tagged with the statement it targeted,
        // and uncounted before the disconnect: the statement may be waiting for it.
        if res.is_ok() {
            self.cancelled_seq.store(target, Ordering::SeqCst);
        }
        drop(in_flight);
        let _ = conn.disconnect().await;
        res
    }
}

/// `sql` on an established session, its result dropped; the error mapped
/// ([`map_err`]). What [`retry::until_through`] sends.
async fn drop_on(conn: &mut Conn, sql: &str) -> AppResult<()> {
    conn.query_drop(sql).await.map_err(|e| map_err(&e, true))
}
/// Server refusals met while connecting, by number (the text follows `lc_messages`, and the
/// two servers number differently, so the union of both lists): none of them is fixed by a
/// password, so they are `Connection`, not `Query` (nor `Auth`: no password prompt).
/// - 1040 too many connections (`max_connections`), 1203 user over `max_user_connections`,
///   1226 user over a resource limit (`max_user_connections`, `max_connections_per_hour`);
/// - 1129 host blocked (`max_connect_errors`), 1130 host not allowed to connect;
/// - 1053 server shutdown in progress, 3032 MySQL "server is in offline mode";
/// - 1044 access denied to the default database, 1698 access denied where the password
///   plays no part (`unix_socket` / `auth_socket`), 1251 and 1524 authentication method or
///   plugin the server cannot use, 4151 (MariaDB) and 3118 (MySQL) account locked, 3159
///   MySQL `require_secure_transport`.
///
/// 1045 stays `Auth` in both phases (the only one a password fixes). On an open session
/// they keep the mapping below: 1226 may be a `max_questions` limit, 1044 / 1698 / 3159 a
/// privilege on a statement, 1053 a lost link.
const CONNECT_REFUSALS: [u16; 14] = [
    1040, 1044, 1053, 1129, 1130, 1203, 1226, 1251, 1524, 1698, 3032, 3118, 3159, 4151,
];

/// Maps an error. `live` = the error happened on an established session, so a transport
/// failure means the link is gone (ConnectionLost) rather than a failed connect attempt.
fn map_err(e: &MyError, live: bool) -> AppError {
    // A certificate the TLS handshake refused: typed, under the I/O error mysql_async keeps
    // (`IoError::Io` over tokio-rustls' `io::Error`, `IoError::Tls` over rustls' own).
    if let MyError::Io(_) = e
        && let Some(refused) = certificate_error(e)
    {
        return refused;
    }
    match e {
        MyError::Server(se) => {
            let kind = match se.code {
                1045 => ErrorKind::Auth,
                1317 => ErrorKind::Cancelled,
                // 1049 unknown database, 1094 unknown thread id (the target of a `KILL`).
                1049 | 1094 => ErrorKind::NotFound,
                // A refusal while connecting (see `CONNECT_REFUSALS`), before 1053 below.
                code if !live && CONNECT_REFUSALS.contains(&code) => ErrorKind::Connection,
                // 1053 server shutdown, 1927 MariaDB "Connection was killed",
                // 4031 MySQL 8 "disconnected by the server because of inactivity".
                2002 | 2003 | 2013 | 2006 | 1053 | 1927 | 4031 => ErrorKind::ConnectionLost,
                _ => ErrorKind::Query,
            };
            AppError::new(kind, se.message.clone())
                .with_code(se.code)
                .with_sqlstate(se.state.clone())
        }
        // The SSL mode asks for TLS, the server's greeting does not offer it.
        MyError::Driver(DriverError::NoClientSslFlagFromServer) => tls_unavailable(),
        MyError::Io(_) | MyError::Driver(mysql_async::DriverError::ConnectionClosed) => {
            AppError::new(
                if live {
                    ErrorKind::ConnectionLost
                } else {
                    ErrorKind::Connection
                },
                e.to_string(),
            )
        }
        MyError::Driver(_) => AppError::new(
            if live {
                ErrorKind::Query
            } else {
                ErrorKind::Connection
            },
            e.to_string(),
        ),
        _ => AppError::new(ErrorKind::Connection, e.to_string()),
    }
}

/// Fallible row conversion: `mysql_async`'s typed helpers (`exec::<T>`, `query_first::<T>`,
/// `collect::<T>`) call `from_row`, which panics on an unexpected value. The message never
/// includes the row (it may carry data).
fn from_rows<T: FromRow>(rows: Vec<Row>) -> AppResult<Vec<T>> {
    rows.into_iter()
        .map(|r| {
            T::from_row_opt(r).map_err(|_| {
                AppError::new(ErrorKind::Query, "unexpected value type in a metadata row")
            })
        })
        .collect()
}

/// The session-state query. The explicit LIMIT overrides `sql_select_limit` (which the
/// user can set to 0 to get an empty answer).
const SESSION_MODES_SQL: &str = "SELECT @@SESSION.sql_mode, @@SESSION.character_set_client LIMIT 1";

type JsonCache = HashMap<(String, String), HashSet<String>>;

/// What one statement sent (see `MySession::run_on`): its result sets in order (rows capped
/// together at `MAX_RESULT_ROWS`, sets at `MAX_RESULT_SETS`; `dropped`: the sets read past
/// that limit and not kept), and the affected rows of its final status (the OK packet of a
/// statement without rows, or the one that ends a `CALL`).
#[derive(Default)]
struct Sent {
    sets: Vec<ResultSet>,
    dropped: u64,
    affected: u64,
}

impl Sent {
    fn first(self) -> Option<ResultSet> {
        self.sets.into_iter().next()
    }

    fn outcome(self, elapsed: Duration) -> StatementOutcome {
        let mut sets = self.sets.into_iter();
        let result = sets.next();
        StatementOutcome {
            // A statement without rows reports its count, as always. Next to sets, the
            // status that ends a `CALL` keeps the count of the procedure's last statement
            // when it wrote rows (what the mysql client prints after the sets).
            rows_affected: (result.is_none() || self.affected > 0).then_some(self.affected),
            result,
            elapsed_ms: elapsed.as_millis() as u64,
            more: sets.collect(),
            sets_dropped: self.dropped,
        }
    }
}

/// A statement that failed, with the complete result sets it sent before its error
/// (a procedure that raises an error after a SELECT; see [`ExecFailure`]). Turns into its
/// `AppError` (the sets dropped) wherever a caller has no use for them.
struct RunFailure {
    error: AppError,
    received: Option<Sent>,
}

impl From<AppError> for RunFailure {
    fn from(error: AppError) -> Self {
        RunFailure {
            error,
            received: None,
        }
    }
}

impl From<RunFailure> for AppError {
    fn from(f: RunFailure) -> Self {
        f.error
    }
}

type RunResult<T> = Result<T, RunFailure>;

/// One result set as read off the wire, decoded once the statement's response is over
/// (the MariaDB JSON lookup needs the connection).
struct RawSet {
    cols: Vec<Column>,
    rows: Vec<Row>,
    truncated: bool,
}

/// The session's sql_mode flags and its unsafe client character set, if any.
async fn read_session_modes(conn: &mut Conn) -> Result<(Modes, Option<String>), AppError> {
    let row: Option<Row> = conn
        .query_first::<Row, _>(SESSION_MODES_SQL)
        .await
        .map_err(|e| map_err(&e, true))?;
    session_modes_from(from_rows(row.into_iter().collect())?)
}

/// Interprets the session-state rows. No row, or a NULL in either column, is an error:
/// never assume the defaults (fail closed).
fn session_modes_from(
    rows: Vec<(Option<String>, Option<String>)>,
) -> Result<(Modes, Option<String>), AppError> {
    match rows.into_iter().next() {
        Some((Some(mode), Some(charset))) => Ok((
            Modes::from_sql_mode(&mode),
            unsafe_client_charset(Some(&charset)),
        )),
        _ => Err(AppError::new(
            ErrorKind::Query,
            "session state could not be read",
        )),
    }
}

/// First column of the first row as text (`None` for no row or NULL), without panicking.
async fn query_first_string(conn: &mut Conn, sql: &str) -> Result<Option<String>, AppError> {
    let row: Option<Row> = conn
        .query_first::<Row, _>(sql)
        .await
        .map_err(|e| map_err(&e, true))?;
    let rows: Vec<(Option<String>,)> = from_rows(row.into_iter().collect())?;
    Ok(rows.into_iter().next().and_then(|r| r.0))
}

/// `SslOpts` for `ssl` (`None` = cleartext). `tls_name` overrides the name checked
/// against the certificate (the real host when TCP goes to a relay).
fn ssl_opts(ssl: &SslConfig, tls_name: Option<&str>) -> AppResult<Option<SslOpts>> {
    match ssl.mode {
        SslMode::Disable => return Ok(None),
        SslMode::VerifyCa => {
            return Err(AppError::new(
                ErrorKind::Invalid,
                "verify-ca is not supported for MySQL yet; use verify-full or require",
            ));
        }
        SslMode::Prefer | SslMode::Require | SslMode::VerifyFull => {}
    }
    let files = load_files(ssl)?;
    let mut o = SslOpts::default();
    if let Some(ca) = files.ca {
        o = o
            .with_root_certs(vec![ca.into()])
            .with_disable_built_in_roots(true);
    } else if ssl.mode == SslMode::VerifyFull {
        // Same roots as PostgreSQL: the OS store, else mysql_async's bundled Mozilla roots.
        let native: Vec<_> = native_roots()
            .into_iter()
            .map(|c| c.as_ref().to_vec().into())
            .collect();
        if !native.is_empty() {
            o = o.with_root_certs(native).with_disable_built_in_roots(true);
        }
    }
    if let Some((cert, key)) = files.identity {
        o = o.with_client_identity(Some(ClientIdentity::new(cert.into(), key.into())));
    }
    if matches!(ssl.mode, SslMode::Prefer | SslMode::Require) {
        o = o.with_danger_accept_invalid_certs(true);
    }
    Ok(Some(o.with_danger_tls_hostname_override(
        tls_name.map(str::to_string),
    )))
}

/// The name checked against the server certificate when it differs from the dialed host.
fn tls_name(p: &ConnectParams) -> Option<&str> {
    // Routed: each connection dials its own relay (`try_conn`), the name stays.
    p.route().is_some().then_some(p.host.as_str())
}

fn build_opts(p: &ConnectParams, ssl: Option<SslOpts>) -> Opts {
    OptsBuilder::default()
        .ip_or_hostname(p.host.clone())
        .tcp_port(p.port)
        .user(Some(p.user.clone()))
        .pass(p.password.clone())
        .db_name(p.database.clone())
        // Never silently swap the TCP endpoint for a unix socket reported by the server.
        .prefer_socket(false)
        // Rows affected = rows matched (see the module docs).
        .client_found_rows(true)
        .ssl_opts(ssl)
        .into()
}

/// Connects; the outer error is the timeout (or, routed, why the relay dropped the
/// connection), the inner one the driver's.
///
/// Routed (`route`): mysql_async dials TCP itself, so the connection goes through a
/// one-shot relay opened for it alone (`relay::OneShot`), which forwards one connection,
/// and only one that comes from this process.
///
/// The server picks the authentication plugin (#520). The ones mysql_async refuses are
/// outer errors in TableMax's words (`login_refusal`), and so is a panic of the driver on
/// what a server sends while logging in (mysql_common panics on a parsec exchange, a
/// malformed RSA key, a second switch after parsec…): it never reaches the caller, and
/// the error carries none of its text.
async fn try_conn(opts: &Opts, route: Option<&Route>) -> AppResult<Result<Conn, MyError>> {
    let timed = |opts: Opts| async move {
        // Nothing of the panicked future is used again: it is dropped as it is.
        let connecting =
            futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(Conn::new(opts)));
        match tokio::time::timeout(CONNECT_TIMEOUT, connecting).await {
            Err(_) => Err(AppError::new(ErrorKind::Connection, "connection timed out")),
            Ok(Err(_panic)) => Err(AppError::new(ErrorKind::Connection, LOGIN_FAILED)),
            Ok(Ok(Err(e))) => login_refusal(&e).map_or(Ok(Err(e)), Err),
            Ok(Ok(Ok(conn))) => Ok(Ok(conn)),
        }
    };
    let Some(route) = route else {
        return timed(opts.clone()).await;
    };
    let hop = OneShot::open(route).await?;
    let local = hop.local_addr();
    let via: Opts = OptsBuilder::from_opts(opts.clone())
        .ip_or_hostname(local.ip().to_string())
        .tcp_port(local.port())
        .into();
    let res = timed(via).await?;
    if res.is_err()
        && let Some(dropped) = hop.take_failure()
    {
        return Err(dropped);
    }
    Ok(res)
}

/// A panic of the driver while connecting (see `try_conn`).
const LOGIN_FAILED: &str = "this server's login exchange is one TableMax cannot complete \
                            (an authentication method it does not support, such as parsec, \
                            or a malformed reply)";

/// The authentication plugins mysql_async refuses, said in TableMax's words: of the
/// server's text, only a plugin name made of plain characters is shown.
fn login_refusal(e: &MyError) -> Option<AppError> {
    let message = match e {
        // Never answered, even over TLS: nothing is sent once the server asks for it.
        MyError::Driver(DriverError::CleartextPluginDisabled) => {
            "this server asks for mysql_clear_password authentication, which sends the \
             password as is: TableMax refuses it"
                .to_string()
        }
        MyError::Driver(DriverError::MysqlOldPasswordDisabled) => {
            "this server asks for mysql_old_password authentication, which is insecure: \
             TableMax refuses it"
                .to_string()
        }
        MyError::Driver(DriverError::UnknownAuthPlugin { name }) if plain_plugin_name(name) => {
            format!(
                "this server asks for {name} authentication, which TableMax does not support yet"
            )
        }
        MyError::Driver(DriverError::UnknownAuthPlugin { .. }) => {
            "this server asks for an unknown authentication method, which TableMax does not \
             support"
                .to_string()
        }
        // Only the authentication steps raise it (e.g. a second change of plugin). MariaDB's
        // `VIA ed25519 OR mysql_native_password` switches a second time on a wrong ed25519
        // password too: it stays `Auth`, where another password can help (#608).
        MyError::Driver(DriverError::UnexpectedPacket { .. }) => {
            return Some(AppError::new(
                ErrorKind::Auth,
                "unexpected reply from the server during authentication (TableMax follows one \
                 change of authentication method, not more)",
            ));
        }
        _ => return None,
    };
    // Not `Auth`: another password cannot get past it (#608).
    Some(AppError::new(ErrorKind::AuthUnsupported, message))
}

/// A plugin name as the servers name them (`dialog`, `auth_gssapi_client`).
fn plain_plugin_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

async fn open_conn(opts: &Opts, route: Option<&Route>) -> AppResult<Conn> {
    try_conn(opts, route).await?.map_err(|e| map_err(&e, false))
}

/// Closes `conn` at once, without reading what the server still sends of a result set
/// (#646). mysql_async has no call for it: `disconnect` reads the pending result to its end
/// before it sends `COM_QUIT`, and a dropped `Conn` does the same in a background task,
/// which for a huge result lasts as long as the server keeps sending. `disconnect` marks
/// the connection disconnected before that read, and a `Conn` so marked is dropped without
/// it: polled once, then dropped, `disconnect` closes the socket unread (mysql_async 0.37,
/// pinned by `tests/mysql_close_unread.rs`). The server sees the connection end at its next
/// write or read: a statement still running stops, its transaction is rolled back.
///
/// No `COM_QUIT` is sent and, over TLS, no close_notify: the server counts each such close
/// (every cancelled MySQL / MariaDB export) as an aborted client (`Aborted_clients`, and an
/// "Aborted connection" note in its error log at `log_error_verbosity = 3`). Harmless; this
/// is where it comes from.
pub fn close_unread(conn: Conn) {
    let _ = futures_util::FutureExt::now_or_never(conn.disconnect());
}

/// Opens the session connection and returns it with the options that worked: under
/// `Prefer`, a server without TLS support gets a second, cleartext attempt.
async fn open_session_conn(
    opts: Opts,
    mode: SslMode,
    route: Option<&Route>,
) -> AppResult<(Conn, Opts)> {
    match try_conn(&opts, route).await? {
        Ok(conn) => Ok((conn, opts)),
        Err(MyError::Driver(DriverError::NoClientSslFlagFromServer)) if mode == SslMode::Prefer => {
            let plain: Opts = OptsBuilder::from_opts(opts)
                .ssl_opts(None::<SslOpts>)
                .into();
            Ok((open_conn(&plain, route).await?, plain))
        }
        Err(e) => Err(map_err(&e, false)),
    }
}

pub async fn connect_mysql(p: &ConnectParams) -> AppResult<Arc<dyn Session>> {
    Ok(Arc::new(open_session(p).await?))
}

/// Tests only: a session whose structure editing (`ddl_context`, `apply_ddl`) works
/// whatever `structure_editing_ready` says for its kind, so the driver's integration tests
/// run before the interface offers it. The app never calls it: its sessions come from
/// [`connect_mysql`], where the capability decides.
#[doc(hidden)]
pub async fn connect_mysql_editing_structure(
    p: &ConnectParams,
) -> AppResult<Arc<dyn Session>> {
    let mut session = open_session(p).await?;
    session.structure_editing = true;
    Ok(Arc::new(session))
}

async fn open_session(p: &ConnectParams) -> AppResult<MySession> {
    let route = p.route();
    // Only the SSL settings go to the blocking thread (file reads), not the password.
    let ssl = {
        let (cfg, name) = (p.ssl.clone(), tls_name(p).map(str::to_string));
        off_runtime(move || ssl_opts(&cfg, name.as_deref())).await?
    };
    let built = build_opts(p, ssl);
    let (mut conn, opts) = open_session_conn(built, p.ssl.mode, route.as_ref()).await?;
    // mysql_async upgrades to TLS whenever the options carry SSL settings, or fails the
    // connect (`NoClientSslFlagFromServer`, a refused certificate): options that still carry
    // them on a connection that opened mean its handshake ran TLS. The `Prefer` retry of
    // `open_session_conn` returns them without: clear text.
    let tls = TlsState::negotiated(p.ssl.mode, opts.ssl_opts().is_some());
    let version = match query_first_string(&mut conn, "SELECT VERSION()").await {
        Ok(v) => v,
        Err(e) => {
            let _ = conn.disconnect().await;
            return Err(e);
        }
    };
    let conn_id = conn.id();
    let version = version.unwrap_or_default();
    let server = read_server_identity(&mut conn, version.contains("MariaDB")).await;
    let (modes, unsafe_charset) = match read_session_modes(&mut conn).await {
        Ok(v) => v,
        Err(e) => {
            let _ = conn.disconnect().await;
            return Err(e);
        }
    };
    // The canceller must keep working if the selected database is dropped.
    let cancel_opts: Opts = OptsBuilder::from_opts(opts).db_name(None::<String>).into();
    Ok(MySession {
        structure_editing: super::structure_editing_ready(p.kind),
        mariadb: version.contains("MariaDB"),
        inner: tokio::sync::Mutex::new(Inner {
            conn: Some(conn),
            json_cache: HashMap::new(),
            modes,
            unsafe_charset,
            modes_unknown: false,
        }),
        lost: AtomicBool::new(false),
        canceller: Arc::new(MyCanceller {
            opts: cancel_opts,
            route,
            conn_id,
            running: AtomicBool::new(false),
            seq: AtomicU64::new(0),
            cancelled_seq: AtomicU64::new(0),
            requested_seq: AtomicU64::new(0),
            kills_in_flight: AtomicUsize::new(0),
            kill_done: tokio::sync::Notify::new(),
        }),
        version,
        tls,
        server,
    })
}

/// The server identity of a session (`Session::server_identity`, #790), read once at
/// connect, never failing it:
/// - MySQL: `@@global.server_uuid`, drawn on the first start of a data directory and kept in
///   its `auto.cnf`: another server or a container replaced with a new data directory has
///   another one, while a container recreated on the same volume keeps it. A copy of the
///   data directory with its `auto.cnf` (a cloned volume, a restored file backup) keeps it
///   too, and is not told apart;
/// - MariaDB, which has no `server_uuid`: `@@global.server_id` and `@@global.port`. Not the
///   host name: it is the machine's (in Docker the container id), so recreating a container
///   on the same volume, restarting a pod or renaming a VM would refuse as "another server"
///   although the data is the same. The trade-off: `server_id` is 1 unless replication sets
///   it, so two MariaDB servers on the same port usually read alike and are told apart only
///   where replication gave them different `server_id`s; the table identity (#791:
///   `CREATE_TIME` and the columns) still refuses a table that is not the one read;
/// - either query refused (a MySQL-compatible engine without them): the other one, else
///   `None` (tabs bound on such a session are only compared with sessions that read none
///   either; the saved connection's own target check, #768, still applies).
///
/// Failover and proxies: a replica has its own `server_uuid` (MySQL) or, in a replication
/// setup, its own `server_id` (MariaDB), so a tab bound on the primary is refused after a
/// failover, through MySQL Router or not. A proxy that moves transactions between backends
/// (ProxySQL) is not seen: the identity is read once, on the backend that served the
/// connect.
async fn read_server_identity(conn: &mut Conn, mariadb: bool) -> Option<String> {
    const MYSQL: &str = "SELECT @@global.server_uuid";
    const MARIADB: &str =
        "SELECT CONCAT_WS(':', @@global.server_id, @@global.port)";
    let order = if mariadb { [MARIADB, MYSQL] } else { [MYSQL, MARIADB] };
    for sql in order {
        if let Ok(Some(found)) = query_first_string(conn, sql).await {
            let engine = if sql == MYSQL { "mysql:uuid" } else { "mariadb:id-port" };
            return Some(dml::server_identity_of(&format!("{engine}:{found}")));
        }
    }
    None
}

/// One significant token of the multi-statement lexer: whitespace and comments are not
/// tokens; strings and quoted identifiers are `Lit`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tok<'a> {
    Word(&'a str),
    Punct(u8),
    Lit,
}

impl Tok<'_> {
    fn is(&self, kw: &str) -> bool {
        matches!(self, Tok::Word(w) if w.eq_ignore_ascii_case(kw))
    }
    fn is_any(&self, kws: &[&str]) -> bool {
        kws.iter().any(|k| self.is(k))
    }
}

/// What [`lex`] read.
struct Lexed<'a> {
    toks: Vec<Tok<'a>>,
    /// An executable comment was seen (in either reading).
    exec_comment: bool,
    /// A comment without an end, or an executable comment that servers would not all
    /// end at the same place, see [`lex`]: nothing read after it can be trusted.
    untrusted: bool,
}

/// Index of the first `needle` in `b` at or after `from`.
fn find_bytes(b: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    b.get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|at| from + at)
}

/// Splits `sql` into tokens, seeing through '...', "...", `...`, `-- `, `#` and `/* */`
/// (honouring NO_BACKSLASH_ESCAPES / ANSI_QUOTES). The content of executable comments
/// (`/*! ... */`, `/*M! ... */`) is code, or a plain comment when `exec_as_comment`.
///
/// A server runs some executable comments and skips others (by version, and `/*M!` is
/// MariaDB's), and one it skips may hold a nested comment (it then ends at the second
/// `*/`). So each one must end at the same place however it is read, or the text is
/// `untrusted`: its content, read as code, must stop at the first `*/` after its opener
/// (no quote left open, no line comment running over it) and hold no `/*`. The readings
/// of the servers then differ only by which contents are code, never by where the rest
/// of the text starts. (A statement cannot end inside one: the servers refuse a `;` or
/// the end of the text there.) A comment that never ends is `untrusted` too.
fn lex(sql: &str, modes: Modes, exec_as_comment: bool) -> Lexed<'_> {
    let b = sql.as_bytes();
    let n = b.len();
    let mut out = Vec::new();
    let mut i = 0;
    let mut in_exec_comment = false;
    // Where the current executable comment ends when read as a plain comment.
    let mut exec_end = 0;
    let mut saw_exec_comment = false;
    let mut untrusted = false;
    let is_word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80;
    while i < n {
        // A quote, a comment or the end of another executable comment took the lexer
        // past the `*/` that ends this one for a server skipping it.
        if in_exec_comment && i > exec_end {
            untrusted = true;
        }
        if untrusted {
            // The text is refused whatever follows.
            break;
        }
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if in_exec_comment && b[i..].starts_with(b"*/") {
            in_exec_comment = false;
            i += 2;
            continue;
        }
        if c == b'#'
            || (b[i..].starts_with(b"--")
                && b.get(i + 2)
                    .is_none_or(|x| x.is_ascii_whitespace() || x.is_ascii_control()))
        {
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i..].starts_with(b"/*") {
            let exec = if b[i..].starts_with(b"/*!") {
                3
            } else if b[i..].starts_with(b"/*M!") {
                4
            } else {
                0
            };
            // The `*/` that ends it when it is a comment (plain, or skipped).
            let end = find_bytes(b, i + 2, b"*/");
            if end.is_none() {
                // A syntax error for the server, wherever it stands: after a `;` it
                // would run what comes before and then fail.
                untrusted = true;
            }
            if exec > 0 {
                saw_exec_comment = true;
                // One inside another, or a `/*` that a server skipping it would take
                // for a nested comment.
                let nested = end.is_some_and(|e| find_bytes(&b[..e + 2], i + 2, b"/*").is_some());
                if nested || in_exec_comment {
                    untrusted = true;
                }
            }
            if exec > 0 && !exec_as_comment {
                in_exec_comment = true;
                exec_end = end.unwrap_or(n);
                i += exec;
            } else {
                i = end.map_or(n, |e| e + 2);
            }
            continue;
        }
        match c {
            b'\'' | b'"' | b'`' => {
                i += 1;
                while i < n {
                    let escapes =
                        modes.backslash_escapes && c != b'`' && !(c == b'"' && modes.ansi_quotes);
                    if b[i] == b'\\' && escapes {
                        i += 2;
                    } else if b[i] == c {
                        if b.get(i + 1) == Some(&c) {
                            i += 2;
                        } else {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
                i += 1;
                out.push(Tok::Lit);
            }
            _ if is_word(c) => {
                let start = i;
                while i < n && is_word(b[i]) {
                    i += 1;
                }
                // Word bytes are ASCII or whole UTF-8 sequences (>= 0x80), so the slice is
                // on char boundaries.
                out.push(Tok::Word(&sql[start..i]));
            }
            _ => {
                out.push(Tok::Punct(c));
                i += 1;
            }
        }
    }
    Lexed {
        toks: out,
        exec_comment: saw_exec_comment,
        // Still inside one at the end: its `*/` was never read as its end.
        untrusted: untrusted || in_exec_comment,
    }
}

/// Open compound constructs of a stored-program body.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Frame {
    Block,
    If,
    CaseStmt,
    Loop,
    While,
    Repeat,
}

/// What ends the expression being skipped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Until {
    Then,
    Do,
    When,
    EndRepeat,
}

/// Position inside a compound body.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// The next token starts a statement.
    StmtStart,
    /// Right after a block's BEGIN (MariaDB may add NOT ATOMIC).
    AfterBegin,
    ExpectAtomic,
    /// A plain word at a statement start: a label if `:` follows, else a statement.
    PendingWord,
    /// After `label:`: BEGIN, LOOP, WHILE or REPEAT must follow.
    Label,
    /// Inside a non-compound statement: everything up to its `;` is ignored.
    Ordinary,
    /// Skipping a condition / operand up to THEN, DO, WHEN or END REPEAT; CASE … END
    /// expressions inside are counted.
    Expr {
        until: Until,
        case_depth: u32,
    },
    /// END at a statement start: the next token says what it closes.
    EndPending,
    /// END inside UNTIL …: must be END REPEAT.
    EndRepeatPending,
    /// After the END of a construct: an optional label, then `;` (or the end of input).
    AfterClose {
        label_allowed: bool,
    },
    DeclareStart,
    DeclareKind,
    DeclareFor,
    Cond,
    CondSqlstate {
        value_seen: bool,
    },
    CondNot,
    CondDone,
}

/// Routine header (after CREATE … PROCEDURE/FUNCTION), up to the first body token.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hdr {
    Name,
    Params(u32),
    Chars,
    Returns,
    TypeAfterName,
    TypeParen(u32),
    TypeName,
    CharacterSet,
    ExpectLit,
    /// Keywords still expected: (first alternatives, then optionally one more keyword).
    Expect(&'static [&'static str], Option<&'static [&'static str]>),
}

/// Trigger header: `… FOR EACH ROW [{FOLLOWS|PRECEDES} name]`, then the body.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TrigHdr {
    Scan(u8),
    AfterRow,
    OrderName,
    BodyNext,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Start,
    AfterCreate,
    /// After the `=` of `CREATE … DEFINER = `: the next token is the user, never a kind
    /// of object.
    DefinerValue,
    Routine(Hdr),
    Trigger(TrigHdr),
    /// Event header; true once DO was seen (the next token starts the body).
    Event(bool),
    BeginNot,
    BeginAtomic,
    Body,
    Plain,
}

/// What may stand between `CREATE` and `PROCEDURE` / `FUNCTION` / `TRIGGER` / `EVENT`
/// (with `DEFINER = user[@host]`): any other word makes the statement plain, as for the
/// objects that never take a body.
const CREATE_PREFIX: [&str; 4] = ["OR", "REPLACE", "DEFINER", "AGGREGATE"];

/// Type attributes allowed after `RETURNS <type> [(…)]`.
const TYPE_MODS: [&str; 7] = [
    "UNSIGNED", "SIGNED", "ZEROFILL", "BINARY", "ASCII", "UNICODE", "BYTE",
];

/// Words that never start a plain statement of a body. `DO` is not one of them: `DO expr`
/// is a statement, and the `DO` of a WHILE is read with its condition.
const CONTROL: [&str; 7] = ["END", "ELSE", "ELSEIF", "WHEN", "UNTIL", "THEN", "DECLARE"];

/// Follows the compound statement the tokens belong to (`CREATE PROCEDURE/FUNCTION/
/// TRIGGER/EVENT` whose body is a compound statement, MariaDB `BEGIN NOT ATOMIC … END`),
/// so that the `;` inside its body are not statement ends.
///
/// The server ends the CREATE at the end of the body statement; the tracker must never
/// believe a body is still open when the server has ended it, or a following statement
/// would run unseen. So it models where a statement STARTS: the body starts at the first
/// token after the routine characteristics / `FOR EACH ROW [FOLLOWS|PRECEDES x]` / event
/// `DO`; inside, a statement starts after `;`, BEGIN, `label:`, THEN, ELSE, DO (WHILE),
/// LOOP, REPEAT and a handler's condition list. Only a BEGIN/IF/CASE/LOOP/WHILE/REPEAT in
/// that position opens a construct (BEGIN and END are not reserved words: `select begin`
/// is a column), only an END there closes one, and it must close the innermost
/// construct (END IF, END CASE…). A body that does not start with a compound statement
/// is a plain statement. Words after `.`, `@` or `@@` are identifiers, and so is the
/// user of `CREATE DEFINER = user[@host]`; any word between `CREATE` and the kind of
/// object other than [`CREATE_PREFIX`] makes the statement plain (`CREATE VIEW`, `CREATE
/// TABLE`…: no body). Anything else unexpected sets `refuse` (fail closed).
struct Compound {
    phase: Phase,
    mode: Mode,
    stack: Vec<Frame>,
    after_ident_marker: bool,
    absorbed: bool,
    refuse: bool,
}

impl Compound {
    fn new(enabled: bool) -> Self {
        Compound {
            phase: if enabled { Phase::Start } else { Phase::Plain },
            mode: Mode::StmtStart,
            stack: Vec::new(),
            after_ident_marker: false,
            absorbed: false,
            refuse: false,
        }
    }

    /// Feeds one token other than `;`.
    fn feed(&mut self, tok: Tok<'_>) {
        // A word right after `.` or `@` is an identifier (`t.case`, `@begin`, `@@x`).
        let ident = self.after_ident_marker;
        self.after_ident_marker = matches!(tok, Tok::Punct(b'.' | b'@'));
        self.step(tok, ident);
    }

    fn step(&mut self, tok: Tok<'_>, ident: bool) {
        match self.phase {
            Phase::Start => {
                self.phase = if tok.is("CREATE") {
                    Phase::AfterCreate
                } else if tok.is("BEGIN") {
                    Phase::BeginNot
                } else {
                    Phase::Plain
                };
            }
            Phase::BeginNot => {
                self.phase = if tok.is("NOT") {
                    Phase::BeginAtomic
                } else {
                    Phase::Plain
                };
            }
            Phase::BeginAtomic => {
                if tok.is("ATOMIC") {
                    self.phase = Phase::Body;
                    self.stack.push(Frame::Block);
                    self.mode = Mode::StmtStart;
                } else {
                    self.phase = Phase::Plain;
                }
            }
            Phase::AfterCreate => {
                if tok == Tok::Punct(b'=') {
                    self.phase = Phase::DefinerValue;
                } else if ident || !matches!(tok, Tok::Word(_)) {
                    // The rest of a definer: `@host`, `()`, a quoted name.
                } else if tok.is_any(&["PROCEDURE", "FUNCTION"]) {
                    self.phase = Phase::Routine(Hdr::Name);
                } else if tok.is("TRIGGER") {
                    self.phase = Phase::Trigger(TrigHdr::Scan(0));
                } else if tok.is("EVENT") {
                    self.phase = Phase::Event(false);
                } else if !tok.is_any(&CREATE_PREFIX) {
                    self.phase = Phase::Plain;
                }
            }
            // `DEFINER = event` names a user: a word here is never the kind of object.
            Phase::DefinerValue => self.phase = Phase::AfterCreate,
            Phase::Routine(h) => self.routine(h, tok),
            Phase::Trigger(h) => self.trigger(h, tok),
            Phase::Event(false) => {
                if tok.is("DO") {
                    self.phase = Phase::Event(true);
                }
            }
            Phase::Event(true) => self.start_body(tok),
            Phase::Body => self.body(tok, ident),
            Phase::Plain => {}
        }
    }

    fn start_body(&mut self, tok: Tok<'_>) {
        self.phase = Phase::Body;
        self.mode = Mode::StmtStart;
        self.stmt_start(tok);
    }

    fn routine(&mut self, h: Hdr, tok: Tok<'_>) {
        let set = |s: &mut Self, h: Hdr| s.phase = Phase::Routine(h);
        match h {
            Hdr::Name => {
                if tok == Tok::Punct(b'(') {
                    set(self, Hdr::Params(1));
                }
            }
            Hdr::Params(d) => match tok {
                Tok::Punct(b'(') => set(self, Hdr::Params(d + 1)),
                Tok::Punct(b')') if d == 1 => set(self, Hdr::Chars),
                Tok::Punct(b')') => set(self, Hdr::Params(d - 1)),
                _ => {}
            },
            Hdr::Returns => match tok {
                Tok::Word(_) => set(self, Hdr::TypeAfterName),
                _ => self.phase = Phase::Plain,
            },
            Hdr::TypeAfterName => {
                if tok == Tok::Punct(b'(') {
                    set(self, Hdr::TypeParen(1));
                } else if tok.is_any(&["CHARSET", "COLLATE"]) {
                    set(self, Hdr::TypeName);
                } else if tok.is("CHARACTER") {
                    set(self, Hdr::CharacterSet);
                } else if !tok.is_any(&TYPE_MODS) {
                    self.chars(tok);
                }
            }
            Hdr::TypeParen(d) => match tok {
                Tok::Punct(b'(') => set(self, Hdr::TypeParen(d + 1)),
                Tok::Punct(b')') if d == 1 => set(self, Hdr::TypeAfterName),
                Tok::Punct(b')') => set(self, Hdr::TypeParen(d - 1)),
                _ => {}
            },
            Hdr::TypeName => match tok {
                Tok::Word(_) | Tok::Lit => set(self, Hdr::TypeAfterName),
                _ => self.phase = Phase::Plain,
            },
            Hdr::CharacterSet => {
                if tok.is("SET") {
                    set(self, Hdr::TypeName);
                } else {
                    self.phase = Phase::Plain;
                }
            }
            Hdr::ExpectLit => {
                if tok == Tok::Lit {
                    set(self, Hdr::Chars);
                } else {
                    self.phase = Phase::Plain;
                }
            }
            Hdr::Expect(now, then) => {
                if !tok.is_any(now) {
                    self.phase = Phase::Plain;
                } else if let Some(next) = then {
                    set(self, Hdr::Expect(next, None));
                } else {
                    set(self, Hdr::Chars);
                }
            }
            Hdr::Chars => self.chars(tok),
        }
    }

    /// Routine characteristics; the first other token starts the body.
    fn chars(&mut self, tok: Tok<'_>) {
        let next = if tok.is("RETURNS") {
            Hdr::Returns
        } else if tok.is("COMMENT") {
            Hdr::ExpectLit
        } else if tok.is("LANGUAGE") || tok.is("CONTAINS") || tok.is("NO") {
            Hdr::Expect(&["SQL"], None)
        } else if tok.is("NOT") {
            Hdr::Expect(&["DETERMINISTIC"], None)
        } else if tok.is("DETERMINISTIC") {
            Hdr::Chars
        } else if tok.is_any(&["READS", "MODIFIES"]) {
            Hdr::Expect(&["SQL"], Some(&["DATA"]))
        } else if tok.is("SQL") {
            Hdr::Expect(&["SECURITY"], Some(&["DEFINER", "INVOKER"]))
        } else {
            return self.start_body(tok);
        };
        self.phase = Phase::Routine(next);
    }

    fn trigger(&mut self, h: TrigHdr, tok: Tok<'_>) {
        let set = |s: &mut Self, h: TrigHdr| s.phase = Phase::Trigger(h);
        match h {
            TrigHdr::Scan(seen) => {
                let want = ["FOR", "EACH", "ROW"][seen as usize];
                if tok.is(want) {
                    set(
                        self,
                        if seen == 2 {
                            TrigHdr::AfterRow
                        } else {
                            TrigHdr::Scan(seen + 1)
                        },
                    );
                } else {
                    set(self, TrigHdr::Scan(u8::from(tok.is("FOR"))));
                }
            }
            TrigHdr::AfterRow => {
                if tok.is_any(&["FOLLOWS", "PRECEDES"]) {
                    set(self, TrigHdr::OrderName);
                } else {
                    self.start_body(tok);
                }
            }
            TrigHdr::OrderName => match tok {
                Tok::Word(_) | Tok::Lit => set(self, TrigHdr::BodyNext),
                _ => self.phase = Phase::Plain,
            },
            TrigHdr::BodyNext => self.start_body(tok),
        }
    }

    fn top(&self) -> Option<Frame> {
        self.stack.last().copied()
    }

    /// A token at a statement start (the stack may be empty: the routine body itself).
    fn stmt_start(&mut self, tok: Tok<'_>) {
        let root = self.stack.is_empty();
        if !matches!(tok, Tok::Word(_)) {
            // `(select 1)` or a stray token: a plain body, or not understood inside one.
            if root {
                self.phase = Phase::Plain;
            } else {
                self.refuse = true;
            }
            return;
        }
        let top = self.top();
        let (frame, mode) = if tok.is("BEGIN") {
            (Some(Frame::Block), Mode::AfterBegin)
        } else if tok.is("IF") {
            (
                Some(Frame::If),
                Mode::Expr {
                    until: Until::Then,
                    case_depth: 0,
                },
            )
        } else if tok.is("CASE") {
            (
                Some(Frame::CaseStmt),
                Mode::Expr {
                    until: Until::When,
                    case_depth: 0,
                },
            )
        } else if tok.is("LOOP") {
            (Some(Frame::Loop), Mode::StmtStart)
        } else if tok.is("WHILE") {
            (
                Some(Frame::While),
                Mode::Expr {
                    until: Until::Do,
                    case_depth: 0,
                },
            )
        } else if tok.is("REPEAT") {
            (Some(Frame::Repeat), Mode::StmtStart)
        } else if root {
            // The body is a plain statement (or `label:` before a compound one).
            if tok.is_any(&CONTROL) {
                self.phase = Phase::Plain;
            } else {
                self.mode = Mode::PendingWord;
            }
            return;
        } else if tok.is("DECLARE") {
            (None, Mode::DeclareStart)
        } else if tok.is("END") {
            (None, Mode::EndPending)
        } else if tok.is("ELSEIF") && top == Some(Frame::If) {
            (
                None,
                Mode::Expr {
                    until: Until::Then,
                    case_depth: 0,
                },
            )
        } else if tok.is("ELSE") && matches!(top, Some(Frame::If | Frame::CaseStmt)) {
            (None, Mode::StmtStart)
        } else if tok.is("WHEN") && top == Some(Frame::CaseStmt) {
            (
                None,
                Mode::Expr {
                    until: Until::Then,
                    case_depth: 0,
                },
            )
        } else if tok.is("UNTIL") && top == Some(Frame::Repeat) {
            (
                None,
                Mode::Expr {
                    until: Until::EndRepeat,
                    case_depth: 0,
                },
            )
        } else if tok.is_any(&CONTROL) {
            self.refuse = true;
            return;
        } else {
            (None, Mode::PendingWord)
        };
        if let Some(f) = frame {
            self.stack.push(f);
        }
        self.mode = mode;
    }

    fn body(&mut self, tok: Tok<'_>, ident: bool) {
        match self.mode {
            Mode::StmtStart => self.stmt_start(tok),
            Mode::AfterBegin => {
                if tok == Tok::Punct(b':') {
                    // `begin: …`: a label named begin, not worth the ambiguity.
                    self.refuse = true;
                } else if tok.is("NOT") {
                    self.mode = Mode::ExpectAtomic;
                } else {
                    self.mode = Mode::StmtStart;
                    self.stmt_start(tok);
                }
            }
            Mode::ExpectAtomic => {
                if tok.is("ATOMIC") {
                    self.mode = Mode::StmtStart;
                } else {
                    self.refuse = true;
                }
            }
            Mode::PendingWord => {
                if tok == Tok::Punct(b':') {
                    self.mode = Mode::Label;
                } else if self.stack.is_empty() {
                    self.phase = Phase::Plain;
                } else {
                    self.mode = Mode::Ordinary;
                }
            }
            Mode::Label => {
                if tok.is_any(&["BEGIN", "LOOP", "WHILE", "REPEAT"]) {
                    self.stmt_start(tok);
                } else {
                    self.refuse = true;
                }
            }
            Mode::Ordinary => {}
            Mode::Expr { until, case_depth } => {
                if ident {
                    return;
                }
                let expr = |d| Mode::Expr {
                    until,
                    case_depth: d,
                };
                if tok.is("CASE") {
                    self.mode = expr(case_depth + 1);
                } else if tok.is("END") {
                    if case_depth > 0 {
                        self.mode = expr(case_depth - 1);
                    } else if until == Until::EndRepeat {
                        self.mode = Mode::EndRepeatPending;
                    } else {
                        self.refuse = true;
                    }
                } else if case_depth > 0 {
                    // THEN / WHEN / ELSE of a CASE expression.
                } else if tok.is("THEN") && until == Until::Then {
                    self.mode = Mode::StmtStart;
                } else if tok.is("WHEN") && until == Until::When {
                    self.mode = expr_then();
                } else if tok.is("DO") && until == Until::Do {
                    self.mode = Mode::StmtStart;
                } else if tok.is_any(&["THEN", "WHEN", "DO"]) {
                    self.refuse = true;
                }
            }
            Mode::EndRepeatPending => {
                if tok.is("REPEAT") && self.top() == Some(Frame::Repeat) {
                    self.close(true);
                } else {
                    self.refuse = true;
                }
            }
            Mode::EndPending => {
                let ok = match self.top() {
                    Some(Frame::Block) => !tok.is_any(&["IF", "CASE", "LOOP", "WHILE", "REPEAT"]),
                    Some(Frame::If) => tok.is("IF"),
                    Some(Frame::CaseStmt) => tok.is("CASE"),
                    Some(Frame::Loop) => tok.is("LOOP"),
                    Some(Frame::While) => tok.is("WHILE"),
                    Some(Frame::Repeat) | None => false,
                };
                if !ok {
                    self.refuse = true;
                    return;
                }
                if self.top() == Some(Frame::Block) {
                    // `END label`: the label is this token.
                    self.close(true);
                    self.body(tok, ident);
                } else {
                    let label = matches!(self.top(), Some(Frame::Loop | Frame::While));
                    self.close(label);
                }
            }
            Mode::AfterClose { label_allowed } => {
                if label_allowed && matches!(tok, Tok::Word(_)) {
                    self.mode = Mode::AfterClose {
                        label_allowed: false,
                    };
                } else {
                    self.refuse = true;
                }
            }
            Mode::DeclareStart => {
                self.mode = if tok.is_any(&["CONTINUE", "EXIT", "UNDO"]) {
                    Mode::DeclareKind
                } else {
                    Mode::Ordinary
                };
            }
            Mode::DeclareKind => {
                self.mode = if tok.is("HANDLER") {
                    Mode::DeclareFor
                } else {
                    Mode::Ordinary
                };
            }
            Mode::DeclareFor => {
                if tok.is("FOR") {
                    self.mode = Mode::Cond;
                } else {
                    self.refuse = true;
                }
            }
            Mode::Cond => {
                if tok.is("SQLSTATE") {
                    self.mode = Mode::CondSqlstate { value_seen: false };
                } else if tok.is("NOT") {
                    self.mode = Mode::CondNot;
                } else if matches!(tok, Tok::Word(_)) {
                    self.mode = Mode::CondDone;
                } else {
                    self.refuse = true;
                }
            }
            Mode::CondSqlstate { value_seen } => {
                if !value_seen && tok.is("VALUE") {
                    self.mode = Mode::CondSqlstate { value_seen: true };
                } else if tok == Tok::Lit {
                    self.mode = Mode::CondDone;
                } else {
                    self.refuse = true;
                }
            }
            Mode::CondNot => {
                if tok.is("FOUND") {
                    self.mode = Mode::CondDone;
                } else {
                    self.refuse = true;
                }
            }
            Mode::CondDone => {
                if tok == Tok::Punct(b',') {
                    self.mode = Mode::Cond;
                } else {
                    // The handler's statement.
                    self.mode = Mode::StmtStart;
                    self.stmt_start(tok);
                }
            }
        }
    }

    /// Pops the innermost construct; an optional label and `;` follow.
    fn close(&mut self, label_allowed: bool) {
        self.stack.pop();
        self.mode = Mode::AfterClose { label_allowed };
    }

    /// A `;`: true when it is inside the compound body (not a statement end).
    fn semi(&mut self) -> bool {
        if self.phase != Phase::Body {
            return false;
        }
        self.after_ident_marker = false;
        let inside = match self.mode {
            Mode::StmtStart | Mode::AfterBegin => !self.stack.is_empty(),
            Mode::PendingWord if self.stack.is_empty() => {
                self.phase = Phase::Plain;
                false
            }
            Mode::PendingWord | Mode::Ordinary => true,
            Mode::EndPending if self.top() == Some(Frame::Block) => {
                self.stack.pop();
                !self.stack.is_empty()
            }
            Mode::AfterClose { .. } => !self.stack.is_empty(),
            _ => {
                self.refuse = true;
                false
            }
        };
        if inside {
            self.mode = Mode::StmtStart;
            self.absorbed = true;
        } else if !self.refuse && self.phase == Phase::Body {
            self.mode = Mode::AfterClose {
                label_allowed: false,
            };
        }
        inside
    }

    /// End of input: false when the input cannot be trusted to be one statement.
    fn finish(&mut self) -> bool {
        if self.refuse {
            return false;
        }
        if self.phase == Phase::Body
            && self.mode == Mode::EndPending
            && self.top() == Some(Frame::Block)
        {
            self.stack.pop();
        }
        // A body still open after swallowing a `;`: refuse (fail closed).
        !(self.absorbed && self.phase == Phase::Body && !self.stack.is_empty())
    }
}

const fn expr_then() -> Mode {
    Mode::Expr {
        until: Until::Then,
        case_depth: 0,
    }
}

/// True when `sql` holds more than one statement (a `;` followed by anything other than
/// whitespace or comments). Sees through '...', "...", `...`, `-- `, `#` and `/* */`,
/// honouring the session's NO_BACKSLASH_ESCAPES / ANSI_QUOTES modes. The `;` inside the
/// body of a compound statement (`CREATE PROCEDURE/FUNCTION/TRIGGER/EVENT … BEGIN … END`,
/// MariaDB `BEGIN NOT ATOMIC … END`) do not count, see [`Compound`].
///
/// Executable comments are read both ways: content as code (what the server runs), and
/// as a plain comment ending at the first `*/` (what a server below a `/*!50000`
/// version, or MySQL for MariaDB's `/*M!`, reads). Either reading finding a second
/// statement is enough. Both readings disable the compound tracker when one is present.
/// A server reads some as code and others as comments: [`lex`] refuses (`untrusted`)
/// the ones that would not end at the same place either way, so that what any server
/// reads is a part of the all-code reading, and a `;` followed by code in it is one here.
pub(crate) fn has_multiple_statements(sql: &str, modes: Modes) -> bool {
    scan_multiple_statements(sql, modes, false) || scan_multiple_statements(sql, modes, true)
}

/// One reading of [`has_multiple_statements`]; `exec_as_comment` reads executable
/// comments as plain comments.
fn scan_multiple_statements(sql: &str, modes: Modes, exec_as_comment: bool) -> bool {
    let lexed = lex(sql, modes, exec_as_comment);
    if lexed.untrusted {
        return true;
    }
    let mut compound = Compound::new(!lexed.exec_comment);
    let mut seen_semi = false;
    for tok in lexed.toks {
        // A real token: anything after a top-level ';' makes this a multi-statement input.
        if seen_semi {
            return true;
        }
        if tok == Tok::Punct(b';') {
            if !compound.semi() {
                seen_semi = true;
            }
        } else {
            compound.feed(tok);
        }
        if compound.refuse {
            return true;
        }
    }
    !compound.finish()
}

/// True when `sql` holds a dollar-quote word (`$$`, `$tag$…`): MySQL 9 reads a body
/// between such quotes (JavaScript routines) that the lexer cannot see through. Both
/// readings of executable comments are checked (see [`has_multiple_statements`]): text
/// inside a string in one reading can be live code in the other. Any word with two `$`
/// counts: the server starts a token in the middle of what is one word here after a
/// number (`1e1$$`) and after the version of an executable comment (`/*!50000$$`).
fn has_dollar_quote(sql: &str, modes: Modes) -> bool {
    [false, true].into_iter().any(|exec_as_comment| {
        lex(sql, modes, exec_as_comment)
            .toks
            .into_iter()
            .any(|t| match t {
                Tok::Word(w) => w.bytes().filter(|&c| c == b'$').count() > 1,
                _ => false,
            })
    })
}

/// True when `sql` holds a comment that never ends, or an executable comment that
/// servers would not all end at the same place (see [`lex`]).
fn has_untrusted_comment(sql: &str, modes: Modes) -> bool {
    [false, true]
        .into_iter()
        .any(|exec_as_comment| lex(sql, modes, exec_as_comment).untrusted)
}

/// Why `sql` must not be sent, checked before anything reaches the server: a client
/// character set other than UTF-8 (only ASCII statements pass, and under an
/// [`UNSAFE_CLIENT_CHARSETS`] one only an ASCII `SET …`, to switch back), a NUL byte (the
/// servers end a line comment there, the lexer at the end of the line), a `[` under
/// MariaDB's MSSQL mode, a dollar-quoted body, a comment the servers would not all read
/// alike, or more than one statement.
fn refusal(
    sql: &str,
    modes: Modes,
    unsafe_charset: Option<&str>,
    modes_unknown: bool,
) -> Option<AppError> {
    if modes_unknown {
        return Some(AppError::new(
            ErrorKind::Invalid,
            "session state could not be verified: reconnect",
        ));
    }
    if let Some(cs) = unsafe_charset {
        let set_only = UNSAFE_CLIENT_CHARSETS.contains(&cs);
        if set_only && !(sql.is_ascii() && first_word(sql) == "set") {
            return Some(AppError::new(
                ErrorKind::Invalid,
                format!("client character set {cs} is not supported: use SET NAMES utf8mb4"),
            ));
        }
        if !sql.is_ascii() {
            return Some(AppError::new(
                ErrorKind::Invalid,
                format!(
                    "client character set {cs}: only ASCII statements are supported, \
                     use SET NAMES utf8mb4"
                ),
            ));
        }
    }
    if sql.contains('\0') {
        return Some(AppError::new(
            ErrorKind::Invalid,
            "a NUL character is not supported in a statement",
        ));
    }
    if modes.bracket_quotes && sql.contains('[') {
        return Some(AppError::new(
            ErrorKind::Invalid,
            "sql_mode MSSQL: a statement holding [ is not supported",
        ));
    }
    if has_dollar_quote(sql, modes) {
        return Some(AppError::new(
            ErrorKind::Invalid,
            "dollar-quoted bodies are not supported",
        ));
    }
    if has_untrusted_comment(sql, modes) {
        return Some(AppError::new(ErrorKind::Invalid, UNTRUSTED_COMMENT));
    }
    if has_multiple_statements(sql, modes) {
        return Some(AppError::new(
            ErrorKind::Invalid,
            "execute accepts exactly one statement",
        ));
    }
    None
}

/// The refusal of [`has_untrusted_comment`].
const UNTRUSTED_COMMENT: &str = "a comment without an end, or a /*! … */ comment that not every \
     server reads the same way, is not supported";

/// What the single-statement guard answers for `sql` on a session whose `sql_mode` is
/// `sql_mode` (client character set: a safe one): `None` when the text would be sent,
/// else the refusal message. For the differential fuzz harness
/// (`tests/mysql_guard_fuzz.rs`), which compares it with what real servers run; the
/// driver itself goes through [`refusal`] with the session's state.
#[doc(hidden)]
pub fn guard_refusal(sql: &str, sql_mode: &str) -> Option<String> {
    guard_refusal_under(sql, sql_mode, "utf8mb4")
}

/// [`guard_refusal`] for a session whose client character set is `client_charset`.
#[doc(hidden)]
pub fn guard_refusal_under(sql: &str, sql_mode: &str, client_charset: &str) -> Option<String> {
    let charset = unsafe_client_charset(Some(client_charset));
    refusal(
        sql,
        Modes::from_sql_mode(sql_mode),
        charset.as_deref(),
        false,
    )
    .map(|e| e.message)
}

fn type_name(col: &Column) -> String {
    use ColumnType::*;
    let unsigned = col.flags().contains(ColumnFlags::UNSIGNED_FLAG);
    let binary = col.character_set() == BINARY_CHARSET;
    let base = match col.column_type() {
        MYSQL_TYPE_TINY => "tinyint",
        MYSQL_TYPE_SHORT => "smallint",
        MYSQL_TYPE_INT24 => "mediumint",
        MYSQL_TYPE_LONG => "int",
        MYSQL_TYPE_LONGLONG => "bigint",
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => "decimal",
        MYSQL_TYPE_FLOAT => "float",
        MYSQL_TYPE_DOUBLE => "double",
        MYSQL_TYPE_NULL => "null",
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 => "timestamp",
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => "date",
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => "time",
        MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 => "datetime",
        MYSQL_TYPE_YEAR => "year",
        MYSQL_TYPE_BIT => "bit",
        MYSQL_TYPE_JSON => "json",
        MYSQL_TYPE_ENUM => "enum",
        MYSQL_TYPE_SET => "set",
        MYSQL_TYPE_GEOMETRY => "geometry",
        MYSQL_TYPE_TINY_BLOB => {
            if binary {
                "tinyblob"
            } else {
                "tinytext"
            }
        }
        MYSQL_TYPE_MEDIUM_BLOB => {
            if binary {
                "mediumblob"
            } else {
                "mediumtext"
            }
        }
        MYSQL_TYPE_LONG_BLOB => {
            if binary {
                "longblob"
            } else {
                "longtext"
            }
        }
        MYSQL_TYPE_BLOB => {
            if binary {
                "blob"
            } else {
                "text"
            }
        }
        MYSQL_TYPE_VARCHAR | MYSQL_TYPE_VAR_STRING => {
            if binary {
                "varbinary"
            } else {
                "varchar"
            }
        }
        MYSQL_TYPE_STRING => {
            if col.flags().contains(ColumnFlags::ENUM_FLAG) {
                "enum"
            } else if col.flags().contains(ColumnFlags::SET_FLAG) {
                "set"
            } else if binary {
                "binary"
            } else {
                "char"
            }
        }
        _ => "unknown",
    };
    if unsigned && base.ends_with("int") {
        format!("{base} unsigned")
    } else {
        base.to_string()
    }
}

/// Re-types one text-protocol value from its column metadata; `full` keeps text and JSON
/// whole.
fn cell_from_value(col: &Column, v: &Value, force_json: bool, full: bool) -> CellValue {
    let bytes = match v {
        Value::NULL => return CellValue::Null,
        Value::Bytes(b) => b,
        // The text protocol only yields Bytes/NULL; stay total for anything else.
        Value::Int(i) => return int_value(*i),
        Value::UInt(u) => {
            return i64::try_from(*u)
                .map(int_value)
                .unwrap_or_else(|_| CellValue::BigInt(u.to_string()));
        }
        Value::Float(f) => return float_value(f64::from(*f)),
        Value::Double(f) => return float_value(*f),
        other => return CellValue::Temporal(other.as_sql(true).trim_matches('\'').to_string()),
    };
    use ColumnType::*;
    let as_str = || std::str::from_utf8(bytes).ok();
    if force_json && let Some(s) = as_str() {
        return json_cell(s.to_string(), full);
    }
    match col.column_type() {
        MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_INT24 | MYSQL_TYPE_LONG
        | MYSQL_TYPE_LONGLONG => match as_str() {
            Some(s) => match s.parse::<i64>() {
                Ok(i) => int_value(i),
                // BIGINT UNSIGNED above i64::MAX: keep the exact digits.
                Err(_) if s.parse::<u64>().is_ok() => CellValue::BigInt(s.to_string()),
                Err(_) => text_cell(s.to_string(), full),
            },
            None => bytes_value(bytes),
        },
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => match as_str() {
            Some(s) => CellValue::Decimal(s.to_string()),
            None => bytes_value(bytes),
        },
        MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE => match as_str() {
            Some(s) => s
                .parse::<f64>()
                .map(float_value)
                .unwrap_or_else(|_| text_cell(s.to_string(), full)),
            None => bytes_value(bytes),
        },
        MYSQL_TYPE_JSON => match as_str() {
            Some(s) => json_cell(s.to_string(), full),
            None => bytes_value(bytes),
        },
        MYSQL_TYPE_BIT | MYSQL_TYPE_GEOMETRY => bytes_value(bytes),
        MYSQL_TYPE_DATE
        | MYSQL_TYPE_NEWDATE
        | MYSQL_TYPE_TIME
        | MYSQL_TYPE_TIME2
        | MYSQL_TYPE_DATETIME
        | MYSQL_TYPE_DATETIME2
        | MYSQL_TYPE_TIMESTAMP
        | MYSQL_TYPE_TIMESTAMP2
        | MYSQL_TYPE_YEAR => match as_str() {
            Some(s) => CellValue::Temporal(s.to_string()),
            None => bytes_value(bytes),
        },
        // Strings, enums, sets, blobs: charset 63 means binary, anything else is text.
        _ => {
            if col.character_set() == BINARY_CHARSET {
                bytes_value(bytes)
            } else {
                match as_str() {
                    Some(s) => text_cell(s.to_string(), full),
                    None => bytes_value(bytes),
                }
            }
        }
    }
}

/// The first word of `sql`, lower-cased ("" when it starts with something else).
fn first_word(sql: &str) -> String {
    sql.trim_start()
        .split(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Whether `\` escapes in this session's string literals, for the SQL preview (#44). Fails
/// closed: only modes known on a live session can say no (NO_BACKSLASH_ESCAPES). The
/// preview is also the SQL a safe-mode confirmation shows; a single `\` before a quote
/// would reopen the literal on a server that escapes, so when unsure it is doubled.
fn literal_backslash_escapes(inner: &Inner, lost: bool) -> bool {
    lost || inner.modes_unknown || inner.modes.backslash_escapes
}

/// Applies the result of a re-read of the session modes to the session state. A failed
/// re-read leaves the state unknown (fail closed); only a lost link is returned, and the
/// caller marks the session lost (after a statement, `run_bound` still returns that
/// statement's own outcome; the pre-statement retry reports the loss).
fn absorb_reread(
    inner: &mut Inner,
    reread: Result<(Modes, Option<String>), AppError>,
) -> AppResult<()> {
    match reread {
        Ok((modes, charset)) => {
            inner.modes = modes;
            inner.unsafe_charset = charset;
            inner.modes_unknown = false;
            Ok(())
        }
        Err(e) if e.kind == ErrorKind::ConnectionLost => Err(e),
        Err(_) => {
            inner.modes_unknown = true;
            Ok(())
        }
    }
}

/// The pre-statement retry of a failed re-read: success clears the unknown state; a
/// second failure (or a lost link) is a lost session.
fn retry_reread(
    inner: &mut Inner,
    reread: Result<(Modes, Option<String>), AppError>,
) -> AppResult<()> {
    absorb_reread(inner, reread)?;
    if inner.modes_unknown {
        return Err(AppError::new(
            ErrorKind::ConnectionLost,
            "session state could not be verified: reconnect",
        ));
    }
    Ok(())
}

/// Statements that never change a table's definition.
const TABLE_READS: [&str; 8] = [
    "select", "with", "show", "describe", "desc", "explain", "table", "values",
];

/// Whether the JSON column cache may outlive `sql`: only a plain read keeps it. Anything
/// else may change a table, even with no keyword in sight (a leading comment, `EXECUTE`,
/// `CALL`, an anonymous block, an executable comment).
fn keeps_json_cache(sql: &str, modes: Modes) -> bool {
    let lexed = lex(sql, modes, false);
    // An untrusted text is refused before it runs: it keeps nothing either.
    !lexed.exec_comment
        && !lexed.untrusted
        && lexed.toks.first().is_some_and(|t| t.is_any(&TABLE_READS))
}

/// The CHECK clauses of one table (MariaDB JSON columns, see [`json_columns_in`]).
const JSON_CHECKS_SQL: &str = "SELECT CAST(CHECK_CLAUSE AS CHAR) \
     FROM information_schema.CHECK_CONSTRAINTS WHERE CONSTRAINT_SCHEMA = ? AND TABLE_NAME = ?";

/// Column names constrained by `json_valid(`col`)` in a CHECK clause.
fn json_columns_in(clause: &str, out: &mut HashSet<String>) {
    let mut rest = clause;
    while let Some(i) = rest.find("json_valid(`") {
        rest = &rest[i + "json_valid(`".len()..];
        if let Some(end) = rest.find("`)") {
            out.insert(rest[..end].replace("``", "`"));
            rest = &rest[end..];
        }
    }
}

impl MySession {
    fn gone() -> AppError {
        AppError::new(ErrorKind::ConnectionLost, "connection lost")
    }

    fn note_loss(&self, e: &AppError) {
        if e.kind == ErrorKind::ConnectionLost {
            self.lost.store(true, Ordering::SeqCst);
        }
    }

    /// An earlier re-read failed: try again before deciding anything. A second failure
    /// ends the session (reported as lost), so the manager's reconnect paths rebuild it
    /// instead of the session refusing everything forever.
    async fn recheck_session_state(&self, inner: &mut Inner) -> AppResult<()> {
        if inner.modes_unknown
            && let Some(conn) = inner.conn.as_mut()
        {
            let reread = read_session_modes(conn).await;
            if let Err(e) = retry_reread(inner, reread) {
                self.lost.store(true, Ordering::SeqCst);
                if let Some(c) = inner.conn.take() {
                    let _ = tokio::time::timeout(CONNECT_TIMEOUT, c.disconnect()).await;
                }
                return Err(e);
            }
        }
        Ok(())
    }

    async fn run(&self, sql: &str) -> RunResult<Sent> {
        self.run_bound(sql, &[], false, None).await
    }

    /// Runs one statement (with its bound parameters) under the connection lock.
    /// Returns what it sent (see [`Sent`]); `full` keeps text and JSON values whole.
    /// `cancel` is armed while this statement holds the lock, before anything of it runs,
    /// and disarmed (its `KILL QUERY`s ended) before the cleanup that follows it.
    async fn run_bound(
        &self,
        sql: &str,
        params: &[SqlParam],
        full: bool,
        cancel: Option<&StatementCancel>,
    ) -> RunResult<Sent> {
        if self.lost.load(Ordering::SeqCst) {
            return Err(Self::gone().into());
        }
        let mut guard = self.inner.lock().await;
        let inner = &mut *guard;
        self.recheck_session_state(inner).await?;
        // Checked under the lock: `modes` and the charset reflect every earlier statement.
        if let Some(e) = refusal(
            sql,
            inner.modes,
            inner.unsafe_charset.as_deref(),
            inner.modes_unknown,
        ) {
            return Err(e.into());
        }
        let Some(conn) = inner.conn.as_mut() else {
            return Err(Self::gone().into());
        };
        if self.mariadb && !keeps_json_cache(sql, inner.modes) {
            inner.json_cache.clear();
        }
        if let Some(cancel) = cancel {
            cancel.arm(self.canceller.clone())?;
        }
        let my_seq = self.canceller.seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.canceller.running.store(true, Ordering::SeqCst);
        let (out, prepared) = if params.is_empty() {
            (
                Self::run_on(conn, &mut inner.json_cache, self.mariadb, sql, full).await,
                false,
            )
        } else {
            Self::run_prepared(conn, &mut inner.json_cache, self.mariadb, sql, params, full).await
        };
        if let Some(cancel) = cancel {
            cancel.disarm().await;
        }
        self.canceller.running.store(false, Ordering::SeqCst);
        // Settled before the cleanup and the re-read below: a KILL still in flight would
        // otherwise hit them (and could leave the bound values set).
        let was_cancelled = self.canceller.delivered(my_seq).await;
        let link_lost = matches!(&out, Err(f) if f.error.kind == ErrorKind::ConnectionLost);
        if !params.is_empty() && !link_lost {
            Self::clear_prepared(conn, params.len(), prepared).await;
        }
        // After EVERY statement, success or error: a prepared, comment-wrapped or
        // dynamically built statement can change sql_mode or the client charset without
        // any keyword to spot. One cheap round trip.
        if !link_lost {
            let reread = read_session_modes(conn).await;
            // A link lost now only ends the session (the next call reports it): the
            // statement already ran, and a write may be applied, so its own outcome stands.
            if let Err(err) = absorb_reread(inner, reread) {
                self.note_loss(&err);
            }
        }
        match out {
            Err(f) => {
                self.note_loss(&f.error);
                // Sets received before an error go with the statement's own error only:
                // never with a cancel (one of them may be an interrupted `SLEEP()`'s) or a
                // lost link.
                if was_cancelled || f.error.kind != ErrorKind::Query {
                    Err(f.error.into())
                } else {
                    Err(f)
                }
            }
            // MySQL/MariaDB answer an interrupted `SELECT SLEEP()` (and similar) with a
            // normal result instead of error 1317. A cancel that landed while a
            // row-returning statement was running therefore reports Cancelled; DML is
            // never rewritten since its effects may have been applied.
            Ok(sent) if was_cancelled && !sent.sets.is_empty() => {
                Err(AppError::new(ErrorKind::Cancelled, "query cancelled").into())
            }
            Ok(sent) => Ok(sent),
        }
    }

    /// `sql` with `?` placeholders: values bound into session variables, then
    /// `PREPARE` / `EXECUTE .. USING` (text-protocol rows, see the module docs). Also
    /// returns whether the statement was prepared; [`Self::clear_prepared`] clears both.
    async fn run_prepared(
        conn: &mut Conn,
        json_cache: &mut JsonCache,
        mariadb: bool,
        sql: &str,
        params: &[SqlParam],
        full: bool,
    ) -> (RunResult<Sent>, bool) {
        let vars = param_vars(params.len());
        let mut set = format!("SET {SQL_VAR} = ?");
        let mut values = vec![Value::Bytes(sql.as_bytes().to_vec())];
        for (var, p) in vars.iter().zip(params) {
            match p {
                SqlParam::Text(t) => {
                    set.push_str(&format!(", {var} = ?"));
                    values.push(Value::Bytes(t.as_bytes().to_vec()));
                }
                SqlParam::Bytes(b) => {
                    set.push_str(&format!(", {var} = CAST(? AS BINARY)"));
                    values.push(Value::Bytes(b.clone()));
                }
            }
        }
        let live = |e: MyError| map_err(&e, true);
        if let Err(e) = conn.exec_drop(set, values).await {
            return (Err(live(e).into()), false);
        }
        if let Err(e) = conn
            .query_drop(format!("PREPARE {STMT_NAME} FROM {SQL_VAR}"))
            .await
        {
            return (Err(live(e).into()), false);
        }
        let exec = format!("EXECUTE {STMT_NAME} USING {}", vars.join(", "));
        (
            Self::run_on(conn, json_cache, mariadb, &exec, full).await,
            true,
        )
    }

    /// Neither the bound values (user data) nor the statement outlive a [`Self::run_prepared`]:
    /// cleared in one round trip (the variables first: a failed `DEALLOCATE` cannot skip
    /// them). `run_bound` runs it once the statement's cancel settled, so no `KILL QUERY`
    /// is aimed at it (`apply` after each statement of its transaction); sent again while
    /// a `KILL QUERY` still refuses it ([`retry::until_through`]). Best effort.
    async fn clear_prepared(conn: &mut Conn, params: usize, prepared: bool) {
        let clear: Vec<String> = std::iter::once(SQL_VAR.to_string())
            .chain(param_vars(params))
            .map(|v| format!("{v} = NULL"))
            .collect();
        let mut sql = format!("SET {}", clear.join(", "));
        if prepared {
            sql.push_str(&format!("; DEALLOCATE PREPARE {STMT_NAME}"));
        }
        let _ = retry::until_through(conn, &sql, |c, t| Box::pin(drop_on(c, t))).await;
    }

    /// Runs `sql` and reads everything it sends: every result set in order, then its final
    /// status, so the session stays in sync (a cancel still lands meanwhile). Only a `CALL`
    /// sends more than one set: one per SELECT its procedure runs, then an OK packet (the
    /// single-statement guard ran before, in `run_bound`; reading the sets adds no way
    /// in). At most `MAX_RESULT_ROWS` rows are kept for the whole statement (one more row
    /// marks its set truncated; a later set keeps its columns, and is truncated when it had
    /// rows) and at most `MAX_RESULT_SETS` sets (the rest is read and counted). An error
    /// after complete sets (a procedure's SIGNAL) comes back with them (`RunFailure`); an
    /// error inside a set drops that set.
    async fn run_on(
        conn: &mut Conn,
        json_cache: &mut JsonCache,
        mariadb: bool,
        sql: &str,
        full: bool,
    ) -> RunResult<Sent> {
        let mut qr = conn
            .query_iter(sql)
            .await
            .map_err(|e| map_err(&e, true))?;
        let mut raw: Vec<RawSet> = Vec::new();
        let mut kept = 0usize;
        let mut dropped = 0u64;
        let mut affected = 0u64;
        let read = async {
            // `columns` is `None` once nothing is pending: the response is over (or the
            // server sent an error, which `drop_result` below surfaces).
            while let Some(cols) = qr.columns() {
                if cols.is_empty() {
                    // A status without rows: a statement's count, or the OK packet that
                    // ends a CALL (after its sets).
                    affected = qr.affected_rows();
                    if qr.is_empty() {
                        break;
                    }
                    qr.next().await?;
                    continue;
                }
                let cols: Vec<Column> = cols.to_vec();
                let keep = raw.len() < MAX_RESULT_SETS;
                let mut rows: Vec<Row> = Vec::new();
                let mut truncated = false;
                // `next` ends the set with `None` and moves on to the next result.
                while let Some(row) = qr.next().await? {
                    if !keep {
                        continue;
                    }
                    if kept == MAX_RESULT_ROWS {
                        truncated = true;
                        continue;
                    }
                    rows.push(row);
                    kept += 1;
                }
                if keep {
                    raw.push(RawSet {
                        cols,
                        rows,
                        truncated,
                    });
                } else {
                    dropped += 1;
                }
            }
            Ok::<(), MyError>(())
        }
        .await;
        // Anything left (an error the server sent after the last set surfaces here).
        let read = match read {
            Ok(()) => qr.drop_result().await,
            Err(e) => {
                drop(qr);
                Err(e)
            }
        };
        let error = match read {
            Ok(()) => None,
            Err(e) => Some(map_err(&e, true)),
        };
        if let Some(error) = error {
            // Only the statement's own error keeps what came before it.
            if raw.is_empty() || error.kind != ErrorKind::Query {
                return Err(error.into());
            }
            let sets = match Self::decode_sets(conn, json_cache, mariadb, raw, full).await {
                Ok(sets) => sets,
                Err(_) => return Err(error.into()),
            };
            return Err(RunFailure {
                error,
                received: Some(Sent {
                    sets,
                    dropped,
                    affected: 0,
                }),
            });
        }
        Ok(Sent {
            sets: Self::decode_sets(conn, json_cache, mariadb, raw, full).await?,
            dropped,
            affected,
        })
    }

    async fn decode_sets(
        conn: &mut Conn,
        json_cache: &mut JsonCache,
        mariadb: bool,
        raw: Vec<RawSet>,
        full: bool,
    ) -> AppResult<Vec<ResultSet>> {
        let mut sets = Vec::with_capacity(raw.len());
        for set in raw {
            sets.push(Self::decode_set(conn, json_cache, mariadb, set, full).await?);
        }
        Ok(sets)
    }

    /// One set's values, typed from its columns.
    async fn decode_set(
        conn: &mut Conn,
        json_cache: &mut JsonCache,
        mariadb: bool,
        set: RawSet,
        full: bool,
    ) -> AppResult<ResultSet> {
        let RawSet {
            cols,
            rows,
            truncated,
        } = set;
        // MariaDB has no JSON column type (JSON = LONGTEXT + CHECK json_valid) and
        // mysql_async does not negotiate extended metadata: recover it from the catalog.
        let mut is_json = vec![false; cols.len()];
        if mariadb {
            for (i, c) in cols.iter().enumerate() {
                if !matches!(
                    c.column_type(),
                    ColumnType::MYSQL_TYPE_BLOB
                        | ColumnType::MYSQL_TYPE_LONG_BLOB
                        | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
                        | ColumnType::MYSQL_TYPE_TINY_BLOB
                        | ColumnType::MYSQL_TYPE_VAR_STRING
                        | ColumnType::MYSQL_TYPE_VARCHAR
                ) || c.character_set() == BINARY_CHARSET
                    || c.org_table_str().is_empty()
                {
                    continue;
                }
                let key = (c.schema_str().to_string(), c.org_table_str().to_string());
                if !json_cache.contains_key(&key) {
                    // Best-effort: a failed lookup must not turn a good SELECT into an error.
                    let lookup: Result<Vec<Row>, MyError> = conn
                        .exec(JSON_CHECKS_SQL, (key.0.clone(), key.1.clone()))
                        .await;
                    match lookup {
                        Ok(rows) => {
                            let mut set = HashSet::new();
                            // A clause that is NULL or not text simply holds no JSON column.
                            for (clause,) in
                                from_rows::<(Option<String>,)>(rows).unwrap_or_default()
                            {
                                if let Some(clause) = clause {
                                    json_columns_in(&clause, &mut set);
                                }
                            }
                            json_cache.insert(key.clone(), set);
                        }
                        Err(e) => {
                            let err = map_err(&e, true);
                            if matches!(err.kind, ErrorKind::ConnectionLost | ErrorKind::Cancelled)
                            {
                                return Err(err);
                            }
                        }
                    }
                }
                is_json[i] = json_cache
                    .get(&key)
                    .is_some_and(|set| set.contains(c.org_name_str().as_ref()));
            }
        }
        let out_rows = rows
            .iter()
            .map(|row| {
                cols.iter()
                    .enumerate()
                    .map(|(i, col)| match row.as_ref(i) {
                        Some(v) => cell_from_value(col, v, is_json[i], full),
                        None => CellValue::Null,
                    })
                    .collect()
            })
            .collect();
        let columns = cols
            .iter()
            .enumerate()
            .map(|(i, c)| ColumnMeta {
                name: c.name_str().to_string(),
                type_name: if is_json[i] {
                    "json".to_string()
                } else {
                    type_name(c)
                },
            })
            .collect();
        Ok(ResultSet {
            columns,
            rows: out_rows,
            truncated,
        })
    }

    /// `query` / `query_full` / `query_cancellable`; `full` keeps text and JSON values whole.
    async fn query_with(
        &self,
        stmt: &Statement,
        full: bool,
        cancel: Option<&StatementCancel>,
    ) -> AppResult<ResultSet> {
        let sent = self.run_bound(&stmt.sql, &stmt.params, full, cancel).await?;
        Ok(sent.first().unwrap_or(ResultSet {
            columns: vec![],
            rows: vec![],
            truncated: false,
        }))
    }

    /// `Session::apply`, and with a `guard` `Session::apply_guarded` ([`Self::apply_tx`]).
    async fn apply_with(
        &self,
        stmts: &[Statement],
        expect_one: &[bool],
        guard: Option<&dml::TableGuard>,
    ) -> AppResult<ApplyOutcome> {
        dml::check_apply_args(stmts, expect_one)?;
        if self.lost.load(Ordering::SeqCst) {
            return dml::lost_before_sending(Self::gone());
        }
        let mut held = self.inner.lock().await;
        let inner = &mut *held;
        // The same session guard as `run_bound` (unknown state, unsafe client charset).
        self.recheck_session_state(inner).await?;
        if stmts
            .iter()
            .any(|s| has_multiple_statements(&s.sql, inner.modes))
        {
            return Err(AppError::new(
                ErrorKind::Invalid,
                "apply accepts exactly one statement per change",
            ));
        }
        if let Some(e) = stmts.iter().find_map(|s| {
            refusal(
                &s.sql,
                inner.modes,
                inner.unsafe_charset.as_deref(),
                inner.modes_unknown,
            )
        }) {
            return Err(e);
        }
        let Some(conn) = inner.conn.as_mut() else {
            return Err(Self::gone());
        };
        let my_seq = self.canceller.seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.canceller.running.store(true, Ordering::SeqCst);
        let out = self
            .apply_on(conn, &mut inner.json_cache, stmts, expect_one, guard, my_seq)
            .await;
        self.canceller.running.store(false, Ordering::SeqCst);
        // Still under the lock: a KILL in flight would hit the session's next statement. A
        // cancel requested for this call already rolled it back (see `apply_tx`).
        self.canceller.delivered(my_seq).await;
        if let Err(e) = &out {
            self.note_loss(e);
        }
        if self.lost.load(Ordering::SeqCst)
            && let Some(c) = inner.conn.take()
        {
            let _ = c.disconnect().await;
        }
        out
    }

    /// The transaction of `apply`, on the locked connection. `my_seq` is the canceller
    /// sequence of this call: a cancel requested for it rolls the whole transaction back,
    /// even if its `KILL QUERY` is not (yet) delivered (an interrupted `SLEEP()` returns
    /// normally, so the request is checked after each step).
    async fn apply_on(
        &self,
        conn: &mut Conn,
        json_cache: &mut HashMap<(String, String), HashSet<String>>,
        stmts: &[Statement],
        expect_one: &[bool],
        guard: Option<&dml::TableGuard>,
        my_seq: u64,
    ) -> AppResult<ApplyOutcome> {
        let live = |e: MyError| map_err(&e, true);
        // Bounded lock waits for this transaction only: the session's value is restored.
        let bound = conn
            .query_drop(format!(
                "SET {LOCK_WAIT_VAR} = @@SESSION.innodb_lock_wait_timeout, \
                 SESSION innodb_lock_wait_timeout = {}",
                dml::apply_lock_timeout_secs()
            ))
            .await;
        if let Err(e) = bound {
            // No change was sent yet: a connection the server closed while it was idle is
            // only found out by this first statement.
            let e = live(e);
            self.note_loss(&e);
            return dml::lost_before_sending(e);
        }
        let out = self
            .apply_tx(conn, json_cache, stmts, expect_one, guard, my_seq)
            .await;
        // The transaction is over: no cancel is aimed at the restore (#815).
        self.stop_cancels(my_seq).await;
        let restore = format!(
            "SET SESSION innodb_lock_wait_timeout = {LOCK_WAIT_VAR}, {LOCK_WAIT_VAR} = NULL"
        );
        if !self.lost.load(Ordering::SeqCst)
            && let Err(e) =
                retry::until_through(conn, &restore, |c, t| Box::pin(drop_on(c, t))).await
        {
            // Not restored: the session would keep the commit's short lock wait for the
            // user's later statements. Lost, so `apply` drops the connection.
            self.note_loss(&e);
            self.lost.store(true, Ordering::SeqCst);
        }
        out
    }

    /// Inside the commit's transaction: `guard.object` is still the table whose identity
    /// ([`identity_of`]) the tab read (#791), else `Invalid` ([`dml::TABLE_REPLACED`]). A
    /// statement naming the table takes its shared metadata lock first, which a statement
    /// in a transaction keeps until the transaction ends: a `DROP`, a `RENAME` or an `ALTER`
    /// waits for the commit from then on, so the identity read after it is the one of the
    /// table the changes will reach. A table gone by then is refused the same way.
    async fn check_table(
        conn: &mut Conn,
        guard: &dml::TableGuard,
        server: Option<&str>,
    ) -> AppResult<()> {
        let live = |e: MyError| map_err(&e, true);
        let lock = format!(
            "SELECT 1 FROM {} LIMIT 0",
            qualified(Dialect::MySql, &guard.object)
        );
        if let Err(e) = conn.query_drop(lock).await {
            let e = live(e);
            // ER_BAD_DB_ERROR, ER_NO_SUCH_TABLE.
            if matches!(e.code, Some(1049 | 1146)) {
                return dml::check_identity(Dialect::MySql, guard, server, None);
            }
            return Err(e);
        }
        let at = (
            guard.object.schema.as_deref().unwrap_or_default(),
            guard.object.name.as_str(),
        );
        let rows: Vec<IdentityRow> = conn
            .exec(IDENTITY_SQL, (at.0, at.1, at.0, at.1))
            .await
            .map_err(live)?;
        dml::check_identity(Dialect::MySql, guard, server, identity_of_rows(rows).as_deref())
    }

    /// `apply_on` between `START TRANSACTION` and `COMMIT` / `ROLLBACK`, both sent with
    /// `AND NO CHAIN NO RELEASE` ([`COMMIT_NO_CHAIN`], [`MYSQL_ROLLBACK`]). With a `guard`,
    /// [`Self::check_table`] first.
    async fn apply_tx(
        &self,
        conn: &mut Conn,
        json_cache: &mut HashMap<(String, String), HashSet<String>>,
        stmts: &[Statement],
        expect_one: &[bool],
        guard: Option<&dml::TableGuard>,
        my_seq: u64,
    ) -> AppResult<ApplyOutcome> {
        let live = |e: MyError| map_err(&e, true);
        if let Err(e) = conn.query_drop("START TRANSACTION").await {
            // No change was sent yet.
            let e = live(e);
            self.note_loss(&e);
            return dml::lost_before_sending(e);
        }
        if let Some(guard) = guard {
            let mut checked = Self::check_table(conn, guard, self.server.as_deref()).await;
            if checked.is_ok() && self.canceller.requested_seq.load(Ordering::SeqCst) == my_seq {
                checked = Err(AppError::new(ErrorKind::Cancelled, "query cancelled"));
            }
            if let Err(e) = checked {
                self.note_loss(&e);
                self.rollback(conn, my_seq).await;
                // No change was sent yet.
                return dml::lost_before_sending(e);
            }
        }
        let mut affected = Vec::with_capacity(stmts.len());
        for (i, stmt) in stmts.iter().enumerate() {
            let mut result = if stmt.params.is_empty() {
                Self::run_on(conn, json_cache, self.mariadb, &stmt.sql, false).await
            } else {
                let (out, prepared) = Self::run_prepared(
                    conn,
                    json_cache,
                    self.mariadb,
                    &stmt.sql,
                    &stmt.params,
                    false,
                )
                .await;
                if !matches!(&out, Err(f) if f.error.kind == ErrorKind::ConnectionLost) {
                    Self::clear_prepared(conn, stmt.params.len(), prepared).await;
                }
                out
            }
            .map(|sent| sent.affected)
            .map_err(AppError::from);
            if self.canceller.requested_seq.load(Ordering::SeqCst) == my_seq {
                result = Err(AppError::new(ErrorKind::Cancelled, "query cancelled"));
            }
            if let Err(halt) = dml::record(i, expect_one[i], result, &mut affected) {
                self.rollback(conn, my_seq).await;
                return halt.into_result();
            }
        }
        match conn.query_drop(COMMIT_NO_CHAIN).await {
            Ok(()) => Ok(dml::applied(affected)),
            Err(e) => {
                let err = live(e);
                self.rollback(conn, my_seq).await;
                dml::commit_failed(affected, err)
            }
        }
    }

    /// Ends `apply`'s transaction. Its statements are over, so cancels stop first
    /// ([`Self::stop_cancels`]): the manager re-sends its cancel until `apply` returns, and
    /// nothing is left for it to stop (#815; MySQL 8.4 and MariaDB 11.4 do not refuse a
    /// `ROLLBACK` for a `KILL QUERY`, see [`retry`]). A `ROLLBACK` refused as cancelled all
    /// the same is sent again ([`retry::until_through`]). An open transaction must never
    /// outlive `apply`: when the `ROLLBACK` does not get through, the session is flagged
    /// lost and `apply` drops the connection (the server aborts the transaction).
    async fn rollback(&self, conn: &mut Conn, my_seq: u64) {
        self.stop_cancels(my_seq).await;
        let sent =
            retry::until_through(conn, MYSQL_ROLLBACK, |c, t| Box::pin(drop_on(c, t))).await;
        if sent.is_err() {
            self.lost.store(true, Ordering::SeqCst);
        }
    }

    /// Statement sequence `seq` sends nothing more a cancel should stop (only what ends
    /// it: `ROLLBACK`, settings put back): `running` is cleared, so a cancel sends no
    /// `KILL QUERY` any more, and one already on its way is waited for (bounded) before
    /// anything else is sent. Whether a `KILL QUERY` was delivered for `seq`.
    async fn stop_cancels(&self, seq: u64) -> bool {
        self.canceller.running.store(false, Ordering::SeqCst);
        self.canceller.delivered(seq).await
    }

    /// Bound-parameter metadata query under the connection lock.
    async fn exec_rows<T, P>(&self, sql: &str, params: P) -> AppResult<Vec<T>>
    where
        T: mysql_async::prelude::FromRow + Send + 'static,
        P: Into<mysql_async::Params> + Send,
    {
        self.exec_rows_then(sql, params, |_, rows| rows).await
    }

    /// [`Self::exec_rows`], then `then` with the session state, under the same lock.
    async fn exec_rows_then<T, P, R>(
        &self,
        sql: &str,
        params: P,
        then: impl FnOnce(&mut Inner, Vec<T>) -> R + Send,
    ) -> AppResult<R>
    where
        T: mysql_async::prelude::FromRow + Send + 'static,
        P: Into<mysql_async::Params> + Send,
    {
        if self.lost.load(Ordering::SeqCst) {
            return Err(Self::gone());
        }
        let mut guard = self.inner.lock().await;
        let inner = &mut *guard;
        let Some(conn) = inner.conn.as_mut() else {
            return Err(Self::gone());
        };
        let rows = conn.exec::<Row, _, _>(sql, params).await.map_err(|e| {
            let err = map_err(&e, true);
            self.note_loss(&err);
            err
        })?;
        Ok(then(inner, from_rows(rows)?))
    }

    /// `schema`, else the connection's current database (Invalid when none is selected).
    async fn schema_or_current(&self, schema: Option<&str>) -> AppResult<String> {
        if let Some(s) = schema {
            return Ok(s.to_string());
        }
        let cur: Vec<(Option<String>,)> = self.exec_rows("SELECT DATABASE()", ()).await?;
        cur.into_iter()
            .next()
            .and_then(|r| r.0)
            .ok_or_else(|| AppError::new(ErrorKind::Invalid, "no database selected"))
    }
}

/// `EXTRA` holds the keyword (case-insensitive, whitespace-separated).
fn extra_has(extra: &str, keyword: &str) -> bool {
    extra
        .split_whitespace()
        .any(|w| w.eq_ignore_ascii_case(keyword))
}

/// Generated column: `VIRTUAL GENERATED` / `STORED GENERATED` (MySQL, MariaDB 10.2+) or
/// `VIRTUAL` / `PERSISTENT` (older MariaDB). MySQL's `DEFAULT_GENERATED` is not one.
fn extra_generated(extra: &str) -> bool {
    ["VIRTUAL", "STORED", "PERSISTENT"]
        .iter()
        .any(|k| extra_has(extra, k))
}

/// `COLUMN_DEFAULT` as an SQL expression, the same for MySQL and MariaDB.
///
/// MariaDB already reports an expression: literals quoted (`'abc'`), no default or
/// DEFAULT NULL as `NULL`, functions as `current_timestamp()`. MySQL reports the raw value
/// of a literal (`abc`, a string `NULL` included) and an expression only when `EXTRA` says
/// `DEFAULT_GENERATED`; its literals are quoted here like MariaDB does (`'` doubled, `\`
/// escaped), except numbers and bit literals.
fn normalize_default(
    raw: Option<String>,
    data_type: &str,
    extra: &str,
    mariadb: bool,
) -> Option<String> {
    let raw = raw?;
    if mariadb {
        if raw.eq_ignore_ascii_case("NULL") {
            return None;
        }
        // MariaDB writes CURRENT_TIMESTAMP as a function call.
        let lower = raw.to_ascii_lowercase();
        if let Some(args) = lower.strip_prefix("current_timestamp(")
            && let Some(precision) = args.strip_suffix(')')
        {
            return Some(if precision.is_empty() {
                "CURRENT_TIMESTAMP".to_string()
            } else {
                format!("CURRENT_TIMESTAMP({precision})")
            });
        }
        return Some(raw);
    }
    if extra_has(extra, "DEFAULT_GENERATED") {
        return Some(raw);
    }
    let numeric = matches!(
        data_type.to_ascii_lowercase().as_str(),
        "tinyint"
            | "smallint"
            | "mediumint"
            | "int"
            | "integer"
            | "bigint"
            | "decimal"
            | "numeric"
            | "float"
            | "double"
            | "real"
            | "year"
    );
    if numeric || (data_type.eq_ignore_ascii_case("bit") && raw.starts_with("b'")) {
        return Some(raw);
    }
    Some(format!(
        "'{}'",
        raw.replace('\\', "\\\\").replace('\'', "''")
    ))
}

/// `COLUMN_TYPE` in MySQL 8.0.19+'s form, the same for MySQL and MariaDB: the display width
/// MariaDB and older MySQL write on integer types (`int(11)`, `bigint(20) unsigned`,
/// `year(4)`) is dropped, as MySQL 8 does, since it changes nothing stored or compared.
/// Kept where it means something, as MySQL 8 keeps it: a signed `tinyint(1)`, the boolean
/// convention clients and connectors rely on (`tinyint(1) unsigned` reads `tinyint
/// unsigned`), and any width of a ZEROFILL column (it pads the value shown); and MariaDB's
/// `year(2)`, a type of its own.
///
/// Display only: never used to restate a column in DDL (`ddl/mysql.rs` builds
/// `MyColumnDef` from the raw `COLUMN_TYPE`).
#[doc(hidden)]
pub fn integer_type(column_type: &str) -> String {
    let Some((base, rest)) = column_type.split_once('(') else {
        return column_type.to_string();
    };
    let Some((width, after)) = rest.split_once(')') else {
        return column_type.to_string();
    };
    let kind = base.trim().to_ascii_lowercase();
    let integer = matches!(
        kind.as_str(),
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint"
    );
    let has = |word: &str| {
        after
            .split_whitespace()
            .any(|w| w.eq_ignore_ascii_case(word))
    };
    let keep = has("zerofill")
        || (kind == "tinyint" && width.trim() == "1" && !has("unsigned"))
        || (kind == "year" && width.trim() != "4");
    if keep || !(integer || kind == "year") {
        return column_type.to_string();
    }
    format!("{base}{after}")
}

/// A foreign key action of `REFERENTIAL_CONSTRAINTS`, the same for MySQL and MariaDB:
/// `RESTRICT` reads `NO ACTION`. InnoDB runs both as one immediate check, MariaDB documents
/// them as synonyms, and a key declared without an action reads `NO ACTION` on MySQL but
/// `RESTRICT` on MariaDB. Kept as reported on an NDB table (MySQL Cluster), where
/// `NO ACTION` is a check deferred to the commit and `RESTRICT` an immediate one.
fn fk_action(rule: String, ndb: bool) -> String {
    if !ndb && rule.eq_ignore_ascii_case("RESTRICT") {
        "NO ACTION".to_string()
    } else {
        rule
    }
}

/// A table of the NDB engine (MySQL Cluster).
fn is_ndb(engine: Option<&str>) -> bool {
    engine.is_some_and(|e| e.eq_ignore_ascii_case("ndbcluster") || e.eq_ignore_ascii_case("ndb"))
}

/// `(major, minor, patch)` at the start of a `VERSION()` (`8.4.3`, `11.4.4-MariaDB-…`);
/// zeros for what cannot be read, which then counts as an old server.
fn version_triple(version: &str) -> (u32, u32, u32) {
    let mut parts = version
        .split(|c: char| !c.is_ascii_digit())
        .take(3)
        .map(|p| p.parse().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

/// The `information_schema.STATISTICS` reads of a functional key part's expression and of
/// a hidden index on this server, NULL / 0 where it has no such column (the read never
/// fails on an older server): `EXPRESSION` (MySQL 8.0.13+; MariaDB has none), and
/// `IS_VISIBLE = 'NO'` (MySQL 8.0+, `INVISIBLE`) or `IGNORED = 'YES'` (MariaDB 10.6+,
/// `IGNORED`).
fn statistics_reads(mariadb: bool, version: (u32, u32, u32)) -> (&'static str, &'static str) {
    if mariadb {
        let hidden = if version >= (10, 6, 0) {
            "CAST(IGNORED = 'YES' AS SIGNED)"
        } else {
            "0"
        };
        return ("CAST(NULL AS CHAR)", hidden);
    }
    let expression = if version >= (8, 0, 13) {
        "CAST(EXPRESSION AS CHAR)"
    } else {
        "CAST(NULL AS CHAR)"
    };
    let hidden = if version >= (8, 0, 0) {
        "CAST(IS_VISIBLE = 'NO' AS SIGNED)"
    } else {
        "0"
    };
    (expression, hidden)
}

/// MySQL's `STATISTICS.EXPRESSION` as SQL: it writes `'` as `\'` and `\` as `\\`
/// (``concat(`a`,_utf8mb4\'x\')``); read back to `'` and `\`, other text as is.
fn catalog_expression(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some(e @ ('\'' | '\\')) => out.push(e),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// One key part of an index, as `information_schema.STATISTICS` gives it.
struct KeyPart {
    /// `COLUMN_NAME`; `None` for a functional key part (MySQL 8.0.13+).
    column: Option<String>,
    /// The expression of a functional key part, as SQL ([`catalog_expression`]).
    expression: Option<String>,
    /// `SUB_PART`: the indexed prefix length (also 32 for a SPATIAL part, which takes none).
    sub_part: Option<i64>,
    /// `COLLATION = 'D'`.
    desc: bool,
}

impl KeyPart {
    /// What `IndexInfo.columns` lists: the column, else `(expression)`.
    fn shown(&self) -> String {
        match (&self.column, &self.expression) {
            (Some(c), _) => c.clone(),
            (None, Some(e)) => format!("({e})"),
            (None, None) => "(expression)".to_string(),
        }
    }

    /// The part in a definition: `` `col`(10) DESC ``, `(expr)`; `None` when unknown. No
    /// prefix length when `spatial`: the server reports one (32) that it refuses back.
    fn sql(&self, spatial: bool) -> Option<String> {
        let mut out = match (&self.column, &self.expression) {
            (Some(c), _) => quote_ident(Dialect::MySql, c),
            (None, Some(e)) => format!("({e})"),
            (None, None) => return None,
        };
        if let (Some(n), Some(_), false) = (self.sub_part, &self.column, spatial) {
            out.push_str(&format!("({n})"));
        }
        if self.desc {
            out.push_str(" DESC");
        }
        Some(out)
    }
}

/// The definition of a MySQL / MariaDB index on `table` (qualified, quoted): `CREATE
/// [UNIQUE | FULLTEXT | SPATIAL] INDEX … ON … (parts) [USING BTREE | HASH] [hidden]`, the
/// primary key as `ALTER TABLE … ADD PRIMARY KEY (parts) [USING …]`; `hidden` is the
/// server's keyword for an index the optimizer does not use (`INVISIBLE`, `IGNORED`). Names
/// are quoted, never spliced raw; `None` when a part is unknown. Left out: the index
/// COMMENT and a FULLTEXT `WITH PARSER`, which `STATISTICS` does not give (the server's
/// own DDL shows both).
fn my_index_definition(
    table: &str,
    name: &str,
    primary: bool,
    unique: bool,
    index_type: &str,
    hidden: Option<&str>,
    parts: &[KeyPart],
) -> Option<String> {
    let method = index_type.trim().to_ascii_uppercase();
    let spatial = method == "SPATIAL";
    let parts = parts
        .iter()
        .map(|p| p.sql(spatial))
        .collect::<Option<Vec<_>>>()?
        .join(", ");
    let mut using = match method.as_str() {
        "BTREE" | "HASH" => format!(" USING {method}"),
        _ => String::new(),
    };
    if let (Some(keyword), false) = (hidden, primary) {
        using.push_str(&format!(" {keyword}"));
    }
    if primary {
        return Some(format!(
            "ALTER TABLE {table} ADD PRIMARY KEY ({parts}){using}"
        ));
    }
    let kind = match method.as_str() {
        "FULLTEXT" => "FULLTEXT ",
        "SPATIAL" => "SPATIAL ",
        _ if unique => "UNIQUE ",
        _ => "",
    };
    Some(format!(
        "CREATE {kind}INDEX {} ON {table} ({parts}){using}",
        quote_ident(Dialect::MySql, name)
    ))
}

/// An index with what `table_info` needs beyond `IndexInfo`.
struct MyIndex {
    info: IndexInfo,
    /// A key part is an expression: never a row key (its text could match a column).
    expression: bool,
    /// The leading key parts that are whole columns (up to the first prefix or expression
    /// part), the only ones a foreign key can use; none for a FULLTEXT or SPATIAL index
    /// (issue #668, [`fk_can_use`]).
    fk_columns: Vec<String>,
}

// ---- Reads of one database or one of its tables in `information_schema` ----
//
// MariaDB fills an `information_schema` table from the constants written against THAT
// table (its WHERE clause, or the ON clause of an inner join); without one it reads every
// database of the server, opening the definition of every table. A constant in the ON
// clause of an outer join is not one, and neither is an equality with a column of the
// other table (`r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA`), even when that column has a
// constant of its own (#523). MySQL 8 reads its data dictionary through indexes either way.

/// Tables and views of a database (`list_objects`). The reader keeps `BASE TABLE`,
/// MariaDB's `SYSTEM VERSIONED` (a table with history, #545) and `VIEW`; a sequence, a
/// temporary table (MariaDB 11.2+ lists the session's own) and anything else stays out.
const LIST_OBJECTS_SQL: &str = "SELECT CAST(TABLE_NAME AS CHAR), CAST(TABLE_TYPE AS CHAR) \
     FROM information_schema.TABLES WHERE TABLE_SCHEMA = ?";

/// What the object list and the completion catalog show for a `TABLE_TYPE`: a table for a
/// base or a system-versioned table, a view; `None` for anything else (`SEQUENCE`,
/// `TEMPORARY`, `TEMPORARY SEQUENCE`, `SYSTEM VIEW`).
fn listed_kind(table_type: &str) -> Option<ObjectKind> {
    match table_type {
        "BASE TABLE" | "SYSTEM VERSIONED" => Some(ObjectKind::Table),
        "VIEW" => Some(ObjectKind::View),
        _ => None,
    }
}

/// The server's row estimate of one table (`count_rows`); NULL for a view.
const TABLE_ROWS_SQL: &str = "SELECT TABLE_ROWS FROM information_schema.TABLES \
     WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?";

/// The completion catalog of a database (`catalog`): one row for each table and view
/// (its type, no column), then one for each of its columns, in definition order. A union,
/// not `TABLES LEFT JOIN COLUMNS` (which kept objects without columns, such as a view whose
/// base table was dropped): MariaDB read the columns of every database for the inner side
/// of that join. Tables are `BASE TABLE`s and MariaDB's system-versioned tables (#545; their
/// implicit `ROW_START` / `ROW_END` are not in `COLUMNS`). `COLUMNS` also lists the columns
/// of objects that are neither a table nor a view (sequences): the reader drops those.
const CATALOG_SQL: &str = "SELECT CAST(TABLE_NAME AS CHAR) AS t, CAST(TABLE_TYPE AS CHAR) AS ty, \
     NULL AS c, NULL AS ct, 0 AS pos \
     FROM information_schema.TABLES \
     WHERE TABLE_SCHEMA = ? AND BINARY TABLE_SCHEMA = BINARY ? \
     AND TABLE_TYPE IN ('BASE TABLE', 'SYSTEM VERSIONED', 'VIEW') \
     UNION ALL \
     SELECT CAST(TABLE_NAME AS CHAR), NULL, CAST(COLUMN_NAME AS CHAR), \
     CAST(COLUMN_TYPE AS CHAR), ORDINAL_POSITION \
     FROM information_schema.COLUMNS \
     WHERE TABLE_SCHEMA = ? AND BINARY TABLE_SCHEMA = BINARY ? \
     ORDER BY BINARY t, pos";

/// The columns of a table as its identity counts them (#791): name, `COLUMN_TYPE`,
/// `IS_NULLABLE`, as [`COLUMNS_SQL`] reads them, in definition order.
type IdentityColumn = (String, String, String);

/// The identity of a table (`TableInfo::identity`, #791): a SHA-256, in hex, of its
/// `CREATE_TIME` (as `UNIX_TIMESTAMP`, so the session's `time_zone` does not matter) and
/// its columns ([`IdentityColumn`]). MySQL and MariaDB expose no id of a table to a user
/// without the `PROCESS` privilege (`INNODB_TABLES`), so this stands for one. MySQL 8.4 and
/// MariaDB 11.4 move `CREATE_TIME` on every `ALTER` (an index, a comment, a rename and back
/// included) and on `OPTIMIZE TABLE`, not on `ANALYZE` or `TRUNCATE`: any such change since
/// the read refuses the commit, as if the table had been replaced (the strict side). The one
/// re-creation it does not see is one in the same second (the column has a one-second
/// resolution) with the same columns. Where the engine keeps no `CREATE_TIME` (NULL) only
/// the columns are compared.
fn identity_of(created: Option<&str>, columns: &[IdentityColumn]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    // JSON: no two different lists serialize alike.
    let json = serde_json::to_vec(&(created, columns)).expect("strings always serialize");
    Sha256::digest(&json)
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// The identity of one table in one read ([`identity_of`] of the same values `table_info`
/// reads with [`TABLE_KIND_SQL`] and [`COLUMNS_SQL`]); no row when the table is gone. Each
/// view gets the database and the table as constants of its own (#523).
const IDENTITY_SQL: &str = "SELECT CAST(UNIX_TIMESTAMP(t.CREATE_TIME) AS CHAR), \
     CAST(c.COLUMN_NAME AS CHAR), CAST(c.COLUMN_TYPE AS CHAR), CAST(c.IS_NULLABLE AS CHAR) \
     FROM information_schema.TABLES t JOIN information_schema.COLUMNS c \
     ON c.TABLE_NAME = t.TABLE_NAME \
     WHERE t.TABLE_SCHEMA = ? AND t.TABLE_NAME = ? AND c.TABLE_SCHEMA = ? AND c.TABLE_NAME = ? \
     ORDER BY c.ORDINAL_POSITION";

/// A row of [`IDENTITY_SQL`].
type IdentityRow = (Option<String>, String, String, String);

/// [`identity_of`] the rows of [`IDENTITY_SQL`]; `None` without rows (no such table).
fn identity_of_rows(rows: Vec<IdentityRow>) -> Option<String> {
    let created = rows.first()?.0.clone();
    let columns: Vec<IdentityColumn> = rows.into_iter().map(|(_, n, t, null)| (n, t, null)).collect();
    Some(identity_of(created.as_deref(), &columns))
}

/// A row of [`COLUMNS_SQL`].
type ColumnRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// The columns of [`COLUMNS_SQL`]'s rows as [`identity_of`] counts them.
fn identity_columns(rows: &[ColumnRow]) -> Vec<IdentityColumn> {
    rows.iter()
        .map(|r| (r.0.clone(), r.1.clone(), r.3.clone()))
        .collect()
}

/// The type, engine and creation time of one object (`table_info`).
const TABLE_KIND_SQL: &str = "SELECT CAST(TABLE_TYPE AS CHAR), CAST(ENGINE AS CHAR), \
     CAST(UNIX_TIMESTAMP(CREATE_TIME) AS CHAR) FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?";

/// The columns of one table, in definition order (`table_info`).
const COLUMNS_SQL: &str = "SELECT CAST(COLUMN_NAME AS CHAR), CAST(COLUMN_TYPE AS CHAR), \
     CAST(DATA_TYPE AS CHAR), CAST(IS_NULLABLE AS CHAR), \
     CAST(COLUMN_DEFAULT AS CHAR), CAST(EXTRA AS CHAR), CAST(COLUMN_COMMENT AS CHAR) \
     FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
     ORDER BY ORDINAL_POSITION";

/// The key parts of one table's indexes, in key order (`table_info`), with what this
/// server can tell of them ([`statistics_reads`]).
fn indexes_sql(mariadb: bool, version: (u32, u32, u32)) -> String {
    let (expression, hidden) = statistics_reads(mariadb, version);
    format!(
        "SELECT CAST(INDEX_NAME AS CHAR), CAST(NON_UNIQUE AS SIGNED), \
         CAST(COLUMN_NAME AS CHAR), {expression}, CAST(SUB_PART AS SIGNED), \
         CAST(COLLATION AS CHAR), CAST(INDEX_TYPE AS CHAR), {hidden} \
         FROM information_schema.STATISTICS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
         ORDER BY INDEX_NAME, SEQ_IN_INDEX"
    )
}

/// The foreign keys of one table, one row per column in key order (`table_info`). Both
/// views get the database and the table as parameters of their own: joined on
/// `r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.TABLE_NAME = k.TABLE_NAME`, MariaDB
/// read the keys of every database for `r`. A key's schema is always its table's.
const FOREIGN_KEYS_SQL: &str = "SELECT CAST(k.CONSTRAINT_NAME AS CHAR), \
     CAST(k.COLUMN_NAME AS CHAR), \
     CAST(k.REFERENCED_TABLE_SCHEMA AS CHAR), CAST(k.REFERENCED_TABLE_NAME AS CHAR), \
     CAST(k.REFERENCED_COLUMN_NAME AS CHAR), CAST(r.UPDATE_RULE AS CHAR), \
     CAST(r.DELETE_RULE AS CHAR) \
     FROM information_schema.KEY_COLUMN_USAGE k \
     JOIN information_schema.REFERENTIAL_CONSTRAINTS r \
     ON r.CONSTRAINT_SCHEMA = ? AND r.TABLE_NAME = ? \
     AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME \
     WHERE k.TABLE_SCHEMA = ? AND k.TABLE_NAME = ? \
     AND k.REFERENCED_TABLE_NAME IS NOT NULL \
     ORDER BY k.CONSTRAINT_NAME, k.ORDINAL_POSITION";

/// The foreign keys that need an index on one table (issue #668), one row per key column:
/// side (0: a key of the table, on its referencing columns; 1: a key that references it,
/// on the referenced columns), the constraint, its table's database and name, the column of
/// THIS table, and the position in the key. InnoDB needs, on both sides, an index whose
/// first columns are the key's, in key order, without a prefix length; it creates the
/// referencing one if missing and refuses `DROP INDEX` of the last index that can serve
/// (1553 `ER_DROP_INDEX_FK`). Each arm gets its own constants (MariaDB fills
/// `information_schema` from them). It runs on every table open (`table_info`), so it must
/// stay cheap (PR #727, 3000 tables in 6 databases): MySQL 8.4 answers both arms from the
/// data dictionary, keys of any database included (16 ms warm, 29 ms after `FLUSH TABLES`);
/// MariaDB opens every table of the server for a referenced arm that names no database
/// (`Scanned all databases`: 165 ms warm, over 2 s cold), so there `{referenced}` keeps the
/// keys of the table's own database only (`Scanned 1 database`, 27 ms cold), and a key of
/// another database is left to the server, whose refusal is reported. Under a time limit
/// ([`FK_NEEDS_LIMIT`]; past it, nothing is marked) and bounded in rows (rows past the bound
/// only mean fewer marks). `{strict}`: [`fk_needs_sql`].
const FK_NEEDS_SQL: &str = "SELECT side, cname, tschema, tname, col, {strict} FROM (\
     SELECT 0 AS side, CAST(k.CONSTRAINT_NAME AS CHAR) AS cname, \
       CAST(k.TABLE_SCHEMA AS CHAR) AS tschema, CAST(k.TABLE_NAME AS CHAR) AS tname, \
       CAST(k.COLUMN_NAME AS CHAR) AS col, CAST(k.ORDINAL_POSITION AS SIGNED) AS pos \
     FROM information_schema.KEY_COLUMN_USAGE k \
     WHERE k.TABLE_SCHEMA = ? AND k.TABLE_NAME = ? AND k.REFERENCED_TABLE_NAME IS NOT NULL \
     UNION ALL \
     SELECT 1, CAST(k.CONSTRAINT_NAME AS CHAR), CAST(k.TABLE_SCHEMA AS CHAR), \
       CAST(k.TABLE_NAME AS CHAR), CAST(k.REFERENCED_COLUMN_NAME AS CHAR), \
       CAST(k.ORDINAL_POSITION AS SIGNED) \
     FROM information_schema.KEY_COLUMN_USAGE k \
     WHERE {referenced} k.REFERENCED_TABLE_SCHEMA = ? AND k.REFERENCED_TABLE_NAME = ?) u \
     ORDER BY side, tschema, tname, cname, pos LIMIT 10000";

/// [`FK_NEEDS_SQL`] for this server, without its time limit. Its last column says whether a
/// referenced key must be a whole UNIQUE key (MySQL 8.4 and later with
/// `restrict_fk_on_non_standard_key`, on by default: InnoDB then refuses to drop a UNIQUE
/// index on the key's columns even beside a longer UNIQUE or non-unique index that starts
/// with them); 0 elsewhere (MariaDB, MySQL before 8.4: any index whose first columns are the
/// key's can serve).
/// On MariaDB the referenced arm takes one more parameter first, the table's database
/// (`k.TABLE_SCHEMA = ?`): see [`FK_NEEDS_SQL`] and [`fk_needs_params`].
fn fk_needs_sql(mariadb: bool, version: (u32, u32, u32)) -> String {
    let strict = if !mariadb && version >= (8, 4, 0) {
        "CAST(@@SESSION.restrict_fk_on_non_standard_key AS SIGNED)"
    } else {
        "0"
    };
    let referenced = if mariadb { "k.TABLE_SCHEMA = ? AND" } else { "" };
    FK_NEEDS_SQL
        .replace("{strict}", strict)
        .replace("{referenced}", referenced)
}

/// The parameters of [`fk_needs_sql`] for table `db`.`name`.
fn fk_needs_params<'a>(mariadb: bool, db: &'a str, name: &'a str) -> Vec<&'a str> {
    if mariadb {
        vec![db, name, db, db, name]
    } else {
        vec![db, name, db, name]
    }
}

/// The outcome of an ADVISORY read (issue #668: the server refuses the drop anyway): its
/// rows; `None` (nothing marked, the table still opens) on any error but a lost connection
/// or a cancel, which keep failing the table open as every other read of it does. The
/// project has no log: the refusal of a later drop, from the server, is what the user sees.
fn advisory<T>(read: AppResult<T>) -> AppResult<Option<T>> {
    match read {
        Ok(rows) => Ok(Some(rows)),
        Err(e) if matches!(e.kind, ErrorKind::ConnectionLost | ErrorKind::Cancelled) => Err(e),
        Err(_) => Ok(None),
    }
}

/// The time limit of [`FK_NEEDS_SQL`]: short enough not to be felt on a table open.
const FK_NEEDS_LIMIT: Duration = Duration::from_millis(300);

/// Index `i`, whose foreign-key-usable leading columns are `usable`, can serve `need`: its
/// first columns are the key's, in key order (names compared without case, as MySQL does);
/// when `strict` and the key references the table, it is also UNIQUE and on the key's
/// columns only (any order). Erring on "can": InnoDB's own test also compares types; an
/// index counted here that InnoDB would not use only leaves the refusal to the server.
fn fk_can_use(i: &IndexInfo, usable: &[String], need: &FkNeed, strict: bool) -> bool {
    let cols = &need.columns;
    if strict && need.referenced {
        return i.unique
            && usable.len() == i.columns.len()
            && usable.len() == cols.len()
            && cols
                .iter()
                .all(|c| usable.iter().any(|u| u.eq_ignore_ascii_case(c)));
    }
    usable.len() >= cols.len()
        && usable
            .iter()
            .zip(cols)
            .all(|(u, c)| u.eq_ignore_ascii_case(c))
}

/// Functions and procedures of a database (`list_routines`), sorted by the reader
/// ([`routines_of`]). No `ORDER BY`: with one (a filesort), MariaDB 11.4 fills `ROUTINES`
/// from every row of `mysql.proc`; without, it reads that database's rows only, through the
/// key of `mysql.proc` (#545, measured with the `Handler_read_%` counters; 10.11.2 is the
/// first version that looks the database up at all, older ones read every row either way).
/// MySQL 8 reads its data dictionary through an index either way.
const ROUTINES_SQL: &str = "SELECT CAST(ROUTINE_NAME AS CHAR), CAST(ROUTINE_TYPE AS CHAR) \
     FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = ?";

/// The routines of `db` from the rows of [`ROUTINES_SQL`] (name, `ROUTINE_TYPE`): a
/// `PROCEDURE` is a procedure, a `FUNCTION` (aggregates included) a function. Any other type
/// is left out (#701): MariaDB's `PACKAGE` and `PACKAGE BODY` rows are neither callable
/// nor openable as a routine, and an unknown future type must not show up as a function.
/// Sorted by name without regard to case, as `ORDER BY ROUTINE_NAME` did under the view's case-insensitive
/// collation, then exactly, then procedures after functions: the same order whatever order
/// the server sends.
fn routines_of(db: &str, rows: Vec<(String, String)>) -> Vec<DbRoutine> {
    let mut out: Vec<DbRoutine> = rows
        .into_iter()
        .filter_map(|(name, ty)| {
            let kind = if ty.eq_ignore_ascii_case("PROCEDURE") {
                RoutineKind::Procedure
            } else if ty.eq_ignore_ascii_case("FUNCTION") {
                RoutineKind::Function
            } else {
                return None;
            };
            Some(DbRoutine {
                schema: Some(db.to_string()),
                name,
                kind,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| {
                matches!(a.kind, RoutineKind::Procedure).cmp(&matches!(b.kind, RoutineKind::Procedure))
            })
    });
    out
}

/// What a bound parameter of a [`one_database_reads`] statement is.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadParam {
    /// The database read.
    Database,
    /// A table of that database.
    Table,
}

/// Every `information_schema` read of this driver about one database or one of its
/// tables, as sent to a server of this version: a name, the SQL, and its parameters in
/// order. For the tests that check what the server reads for them (#523); the schema
/// graph's are `GRAPH_STATEMENTS` (test builds only).
#[doc(hidden)]
pub fn one_database_reads(version: &str) -> Vec<(&'static str, String, Vec<ReadParam>)> {
    use ReadParam::{Database as D, Table as T};
    let mariadb = version.contains("MariaDB");
    let mut out = vec![
        ("list_objects", LIST_OBJECTS_SQL.to_string(), vec![D]),
        ("count_rows", TABLE_ROWS_SQL.to_string(), vec![D, T]),
        ("catalog", CATALOG_SQL.to_string(), vec![D, D, D, D]),
        ("table kind", TABLE_KIND_SQL.to_string(), vec![D, T]),
        ("columns", COLUMNS_SQL.to_string(), vec![D, T]),
        (
            "indexes",
            indexes_sql(mariadb, version_triple(version)),
            vec![D, T],
        ),
        ("foreign keys", FOREIGN_KEYS_SQL.to_string(), vec![D, T, D, T]),
        ("routines", ROUTINES_SQL.to_string(), vec![D]),
    ];
    if mariadb {
        out.push(("json checks", JSON_CHECKS_SQL.to_string(), vec![D, T]));
    }
    out
}

#[cfg(test)]
mod one_database_reads_tests {
    use super::*;
    use crate::safety::{StatementClass, classify, star_outside_count};

    const VERSIONS: [&str; 4] = ["8.4.13", "8.0.12", "11.4.14-MariaDB-ubu2404", "10.5.2-MariaDB"];

    /// Each read is one read for the safe-mode classifier, names the columns it reads, and
    /// binds exactly the parameters it lists, the database first.
    #[test]
    fn reads_are_fixed_and_bound() {
        for version in VERSIONS {
            for (name, sql, params) in one_database_reads(version) {
                assert_eq!(classify(Dialect::MySql, &sql), StatementClass::Read, "{name}");
                assert!(!star_outside_count(Dialect::MySql, &sql), "{name}");
                assert_eq!(sql.matches('?').count(), params.len(), "{name}: {sql}");
                assert_eq!(params.first(), Some(&ReadParam::Database), "{name}");
            }
        }
    }

    /// Every `information_schema` view a read names gets the database as a constant of its
    /// own (#523): no outer join, and a schema column is only ever compared with a bound
    /// parameter, never with a column of the other view.
    #[test]
    fn every_view_gets_the_database_as_a_constant() {
        for version in VERSIONS {
            for (name, sql, _) in one_database_reads(version) {
                let views = sql.matches("information_schema.").count();
                let plain = sql.matches("_SCHEMA = ?").count();
                let exact = sql.matches("_SCHEMA = BINARY ?").count();
                assert!(views >= 1, "{name}: {sql}");
                assert!(plain >= views, "{name}: {sql}");
                assert_eq!(sql.matches("_SCHEMA = ").count(), plain + exact, "{name}: {sql}");
                for outer in ["LEFT JOIN", "RIGHT JOIN", "OUTER JOIN", "NATURAL"] {
                    assert!(!sql.contains(outer), "{outer} in {name}: {sql}");
                }
            }
        }
        // The one join left is an inner one, each view with the database and the table.
        let fk = FOREIGN_KEYS_SQL;
        assert_eq!(fk.matches("JOIN").count(), 1);
        for part in [
            "r.CONSTRAINT_SCHEMA = ?",
            "r.TABLE_NAME = ?",
            "k.TABLE_SCHEMA = ?",
            "k.TABLE_NAME = ?",
        ] {
            assert_eq!(fk.matches(part).count(), 1, "{part}");
        }
        assert_eq!(CATALOG_SQL.matches("JOIN").count(), 0);
    }

    /// #545: an `ORDER BY` on `ROUTINES` makes MariaDB read every row of `mysql.proc`.
    #[test]
    fn routines_read_is_not_sorted_by_the_server() {
        for version in VERSIONS {
            for (name, sql, _) in one_database_reads(version) {
                if sql.contains("information_schema.ROUTINES") {
                    assert!(!sql.contains("ORDER BY"), "{name}: {sql}");
                }
            }
        }
    }

    /// The catalog and the object list keep tables (base and system-versioned) and views,
    /// nothing else (#545).
    #[test]
    fn listed_kinds() {
        assert_eq!(listed_kind("BASE TABLE"), Some(ObjectKind::Table));
        assert_eq!(listed_kind("SYSTEM VERSIONED"), Some(ObjectKind::Table));
        assert_eq!(listed_kind("VIEW"), Some(ObjectKind::View));
        for other in ["SEQUENCE", "TEMPORARY", "TEMPORARY SEQUENCE", "SYSTEM VIEW", ""] {
            assert_eq!(listed_kind(other), None, "{other}");
        }
        assert!(CATALOG_SQL.contains("TABLE_TYPE IN ('BASE TABLE', 'SYSTEM VERSIONED', 'VIEW')"));
    }

    /// Server types to the contract's kinds, and one order whatever order the rows come in.
    #[test]
    fn routines_mapped_and_sorted() {
        let row = |n: &str, t: &str| (n.to_string(), t.to_string());
        let rows = vec![
            row("b_proc", "PROCEDURE"),
            row("Same", "PROCEDURE"),
            row("a_func", "FUNCTION"),
            row("same", "FUNCTION"),
            row("Same", "FUNCTION"),
            row("lower", "procedure"),
        ];
        let want = [
            ("a_func", RoutineKind::Function),
            ("b_proc", RoutineKind::Procedure),
            ("lower", RoutineKind::Procedure),
            ("Same", RoutineKind::Function),
            ("Same", RoutineKind::Procedure),
            ("same", RoutineKind::Function),
        ];
        let mut reversed = rows.clone();
        reversed.reverse();
        for input in [rows, reversed] {
            let got = routines_of("db", input);
            let got: Vec<(&str, RoutineKind)> =
                got.iter().map(|r| (r.name.as_str(), r.kind)).collect();
            assert_eq!(got, want);
        }
        // #701: packages and unknown types are skipped, never mapped to a function.
        let skipped = vec![
            row("pk", "PACKAGE"),
            row("pk", "PACKAGE BODY"),
            row("x", "SOMETHING NEW"),
            row("e", ""),
            row("f", "function"),
        ];
        let got = routines_of("db", skipped);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].name.as_str(), got[0].kind), ("f", RoutineKind::Function));
        assert!(routines_of("db", vec![row("f", "FUNCTION")])
            .iter()
            .all(|r| r.schema.as_deref() == Some("db")));
    }
}

impl MySession {
    /// The database of `obj`, else the session's current one.
    async fn database_of(&self, obj: &ObjectRef) -> AppResult<String> {
        if let Some(s) = &obj.schema {
            return Ok(s.clone());
        }
        let cur: Vec<(Option<String>,)> = self.exec_rows("SELECT DATABASE()", ()).await?;
        cur.into_iter()
            .next()
            .and_then(|r| r.0)
            .ok_or_else(|| AppError::new(ErrorKind::Invalid, "no database selected"))
    }

    /// The kind and engine of `db.name` from `information_schema.TABLES`: a table (base,
    /// MariaDB system-versioned or temporary) or a view. Anything else is not found, a
    /// MariaDB SEQUENCE among them (the object list shows none either).
    /// The kind, engine and `CREATE_TIME` of an object.
    async fn kind_of(&self, db: &str, name: &str) -> AppResult<(ObjectKind, Option<String>, Option<String>)> {
        let rows: Vec<(String, Option<String>, Option<String>)> = self
            .exec_rows(TABLE_KIND_SQL, (db, name))
            .await?;
        let Some((ty, engine, created)) = rows.into_iter().next() else {
            return Err(object_not_found(db, name));
        };
        match ty.as_str() {
            "BASE TABLE" | "SYSTEM VERSIONED" | "TEMPORARY" => Ok((ObjectKind::Table, engine, created)),
            "VIEW" | "SYSTEM VIEW" => Ok((ObjectKind::View, engine, created)),
            _ => Err(object_not_found(db, name)),
        }
    }

    /// The columns of a table, and what its identity counts of them ([`identity_columns`]).
    async fn columns_of(
        &self,
        db: &str,
        name: &str,
    ) -> AppResult<(Vec<ColumnInfo>, Vec<IdentityColumn>)> {
        let rows: Vec<ColumnRow> = self
            .exec_rows(COLUMNS_SQL, (db, name))
            .await?;
        let counted = identity_columns(&rows);
        // MariaDB has no JSON type: JSON is LONGTEXT + CHECK (json_valid(`col`)). Read now,
        // it also replaces the table's entry in the result-decoding cache (under the same
        // lock), so query results follow a structure refresh.
        let json = if self.mariadb {
            let key = (db.to_string(), name.to_string());
            self.exec_rows_then(
                JSON_CHECKS_SQL,
                (db, name),
                |inner, checks: Vec<(Option<String>,)>| {
                    let mut json = HashSet::new();
                    for clause in checks.into_iter().filter_map(|c| c.0) {
                        json_columns_in(&clause, &mut json);
                    }
                    inner.json_cache.insert(key, json.clone());
                    json
                },
            )
            .await?
        } else {
            HashSet::new()
        };
        let columns = rows
            .into_iter()
            .map(
                |(col, column_type, data_type, nullable, default, extra, comment)| {
                    let extra = extra.unwrap_or_default();
                    let is_json = data_type.eq_ignore_ascii_case("longtext") && json.contains(&col);
                    let type_name: String = if is_json {
                        "json".into()
                    } else {
                        integer_type(&column_type)
                    };
                    ColumnInfo {
                        default: normalize_default(default, &data_type, &extra, self.mariadb),
                        binary: is_binary(Dialect::MySql, &type_name),
                        base_type: type_name.clone(),
                        type_name,
                        name: col,
                        nullable: nullable == "YES",
                        auto_increment: extra_has(&extra, "auto_increment"),
                        generated: extra_generated(&extra),
                        comment: comment.filter(|c| !c.is_empty()),
                    }
                },
            )
            .collect();
        Ok((columns, counted))
    }

    async fn indexes_of(&self, db: &str, name: &str) -> AppResult<Vec<MyIndex>> {
        let hidden_keyword = if self.mariadb { "IGNORED" } else { "INVISIBLE" };
        type IndexRow = (
            String,
            i64,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
            String,
            i64,
        );
        let rows: Vec<IndexRow> = self
            .exec_rows(
                &indexes_sql(self.mariadb, version_triple(&self.version)),
                (db, name),
            )
            .await?;
        let table = qualified(
            Dialect::MySql,
            &ObjectRef {
                schema: Some(db.to_string()),
                name: name.to_string(),
            },
        );
        // Rows grouped by index, in key part order.
        let mut groups: Vec<(String, bool, String, bool, Vec<KeyPart>)> = Vec::new();
        for (index, non_unique, column, expression, sub_part, collation, index_type, hidden) in rows
        {
            if groups.last().is_none_or(|g| g.0 != index) {
                groups.push((index, non_unique == 0, index_type, hidden != 0, Vec::new()));
            }
            if let Some(g) = groups.last_mut() {
                g.4.push(KeyPart {
                    column,
                    expression: expression.as_deref().map(catalog_expression),
                    sub_part,
                    desc: collation.as_deref() == Some("D"),
                });
            }
        }
        let mut out: Vec<MyIndex> = groups
            .into_iter()
            .map(|(index, unique, index_type, hidden, parts)| {
                let primary = index == "PRIMARY";
                let fk_columns = if ["FULLTEXT", "SPATIAL"]
                    .iter()
                    .any(|t| index_type.eq_ignore_ascii_case(t))
                {
                    Vec::new()
                } else {
                    parts
                        .iter()
                        .map_while(|p| match (&p.column, p.sub_part) {
                            (Some(c), None) => Some(c.clone()),
                            _ => None,
                        })
                        .collect()
                };
                MyIndex {
                    fk_columns,
                    expression: parts.iter().any(|p| p.column.is_none()),
                    info: IndexInfo {
                        definition: my_index_definition(
                            &table,
                            &index,
                            primary,
                            unique,
                            &index_type,
                            hidden.then_some(hidden_keyword),
                            &parts,
                        ),
                        columns: parts.iter().map(KeyPart::shown).collect(),
                        primary,
                        name: index,
                        unique,
                        owner: None,
                    },
                }
            })
            .collect();
        out.sort_by(|a, b| index_order(&a.info, &b.info));
        Ok(out)
    }

    /// What needs an index of table `db`.`name` ([`FK_NEEDS_SQL`]), and whether a
    /// referenced key must be a whole UNIQUE key ([`fk_needs_sql`]); nothing when the read
    /// hits its time limit.
    async fn fk_needs(&self, db: &str, name: &str) -> AppResult<(Vec<FkNeed>, bool)> {
        type Row = (i64, String, String, String, Option<String>, i64);
        let sql = graph_statement(
            &fk_needs_sql(self.mariadb, version_triple(&self.version)),
            self.mariadb,
            FK_NEEDS_LIMIT,
        );
        let params = fk_needs_params(self.mariadb, db, name);
        let Some(rows) = advisory(self.exec_rows::<Row, _>(&sql, params).await)?
        else {
            return Ok((Vec::new(), false));
        };
        let strict = rows.first().is_some_and(|r| r.5 != 0);
        let mut needs: Vec<(i64, String, String, String, Vec<String>, bool)> = Vec::new();
        for (side, constraint, schema, table, column, _) in rows {
            let same = needs.last().is_some_and(|n| {
                n.0 == side && n.1 == constraint && n.2 == schema && n.3 == table
            });
            if !same {
                needs.push((side, constraint, schema, table, Vec::new(), true));
            }
            let need = needs.last_mut().expect("pushed above");
            match column {
                Some(c) => need.4.push(c),
                // A column this account may not see: the key is left out.
                None => need.5 = false,
            }
        }
        let needs = needs
            .into_iter()
            .filter(|n| n.5)
            .map(|(side, constraint, schema, table, columns, _)| FkNeed {
                table: (schema != db || table != name).then_some(ObjectRef {
                    schema: Some(schema),
                    name: table,
                }),
                constraint,
                columns,
                referenced: side == 1,
            })
            .collect();
        Ok((needs, strict))
    }

    /// The table's foreign keys; `ndb`: the table is of the NDB engine (see `fk_action`).
    async fn foreign_keys_of(
        &self,
        db: &str,
        name: &str,
        ndb: bool,
    ) -> AppResult<Vec<ForeignKeyInfo>> {
        type FkRow = (String, String, String, String, String, String, String);
        let rows: Vec<FkRow> = self
            .exec_rows(FOREIGN_KEYS_SQL, (db, name, db, name))
            .await?;
        let mut out: Vec<ForeignKeyInfo> = Vec::new();
        for (fk, column, ref_schema, ref_table, ref_column, on_update, on_delete) in rows {
            if out.last().is_none_or(|f| f.name != fk) {
                out.push(ForeignKeyInfo {
                    name: fk,
                    columns: Vec::new(),
                    ref_schema: Some(ref_schema),
                    ref_table,
                    ref_columns: Vec::new(),
                    on_update: fk_action(on_update, ndb),
                    on_delete: fk_action(on_delete, ndb),
                });
            }
            if let Some(f) = out.last_mut() {
                f.columns.push(column);
                f.ref_columns.push(ref_column);
            }
        }
        Ok(out)
    }
}

// ---- Schema graph for ER diagrams (`Session::schema_graph`) ----
//
// Four statements whatever the number of tables: the database and its table count, the
// columns, the unique keys, the foreign keys. Each one is a constant read of
// `information_schema` whose only inputs are bound parameters: the database name, compared
// twice (plain equality, which lets the server open that database only, and `BINARY`,
// which makes the comparison exact whatever `lower_case_table_names` and the collation of
// the view), and a row limit. MariaDB fills an `information_schema` table from the
// constants its WHERE clause gives THAT table, and without one it opens every table of
// every database of the server; a constant in the ON clause of an outer join is not one.
// So every view a statement reads gets the database as a parameter of its own, and tables
// and columns are read as a UNION, not as an outer join. Names come back as the server
// stores them; they are compared without case only where the server does so itself
// (`lower_case_table_names`), and never put into SQL.

use super::graph::{
    self, GraphBuilder, GraphCap, GraphColumn, GraphLimits, GraphLink, GraphRead, SchemaGraph,
    schema_not_found,
};

/// The session's own time limit, read before the four statements, so that the read takes
/// the smaller of its own and the one an administrator set (each statement's limit below
/// overrides the session's): MySQL `max_execution_time` in milliseconds, MariaDB
/// `max_statement_time` in seconds (read in microseconds). 0 is "none". Sent as it is, as
/// a plain query: in front of it, `SET STATEMENT max_statement_time` would answer itself.
const GRAPH_SESSION_LIMIT_MYSQL: &str = "SELECT CAST(@@SESSION.max_execution_time AS SIGNED)";
const GRAPH_SESSION_LIMIT_MARIADB: &str =
    "SELECT CAST(@@SESSION.max_statement_time * 1000000 AS SIGNED)";

/// The server errors of a statement stopped at its time limit: MySQL `ER_QUERY_TIMEOUT`
/// (hint), MariaDB `ER_STATEMENT_TIMEOUT` (`max_statement_time`).
const GRAPH_TIMEOUT_CODES: [u16; 2] = [3024, 1969];

/// 1 of 4. One row when this account sees the database: the server's
/// `lower_case_table_names`, and the number of its tables, counted up to the bound limit
/// (the cap + 1) and no further. Tables are `BASE TABLE`s and MariaDB's system-versioned
/// tables (a table with history is still a table that keys point to); views, sequences and
/// temporary tables are not.
const GRAPH_COUNT_SQL: &str = "SELECT \
     CAST(@@lower_case_table_names AS SIGNED), \
     (SELECT COUNT(*) FROM (SELECT 1 AS one FROM information_schema.TABLES \
     WHERE TABLE_SCHEMA = ? AND BINARY TABLE_SCHEMA = BINARY ? \
     AND TABLE_TYPE IN ('BASE TABLE', 'SYSTEM VERSIONED') LIMIT ?) AS counted) \
     FROM information_schema.SCHEMATA \
     WHERE SCHEMA_NAME = ? AND BINARY SCHEMA_NAME = BINARY ? LIMIT 1";

/// 2 of 4. One row for each table (no column; its engine in the type's place, for the
/// foreign key actions of an NDB table, `fk_action`), then one for each of its columns, in
/// definition order. No join: MariaDB would read the columns of every database for the
/// inner side of an outer join (see above). `COLUMNS` therefore gives the columns of views
/// too; the reader keeps those whose table came from `TABLES`, by its exact name. The type
/// is read one character past what the graph keeps (`graph::MAX_TYPE_CHARS`): the builder
/// tells a cut type from a whole one.
const GRAPH_COLUMNS_SQL: &str = "SELECT \
     CAST(TABLE_NAME AS CHAR) AS t, NULL AS c, CAST(ENGINE AS CHAR) AS ty, NULL AS n, 0 AS pos \
     FROM information_schema.TABLES \
     WHERE TABLE_SCHEMA = ? AND BINARY TABLE_SCHEMA = BINARY ? \
     AND TABLE_TYPE IN ('BASE TABLE', 'SYSTEM VERSIONED') \
     UNION ALL \
     SELECT CAST(TABLE_NAME AS CHAR), CAST(COLUMN_NAME AS CHAR), \
     CAST(LEFT(COLUMN_TYPE, 256) AS CHAR), CAST(IS_NULLABLE AS CHAR), ORDINAL_POSITION \
     FROM information_schema.COLUMNS \
     WHERE TABLE_SCHEMA = ? AND BINARY TABLE_SCHEMA = BINARY ? \
     ORDER BY BINARY t, pos LIMIT ?";

/// 3 of 4. The parts of every unique index, in index order. A part of a functional index
/// (MySQL 8) has no column name; a prefix part names its column.
const GRAPH_KEYS_SQL: &str = "SELECT \
     CAST(TABLE_NAME AS CHAR), CAST(INDEX_NAME AS CHAR), CAST(COLUMN_NAME AS CHAR) \
     FROM information_schema.STATISTICS \
     WHERE TABLE_SCHEMA = ? AND BINARY TABLE_SCHEMA = BINARY ? AND NON_UNIQUE = 0 \
     ORDER BY BINARY TABLE_NAME, BINARY INDEX_NAME, SEQ_IN_INDEX LIMIT ?";

/// 4 of 4. Each foreign key column with the column it references, in key order (the join
/// of `foreign_keys_of`). A key into another database names that database.
const GRAPH_LINKS_SQL: &str = "SELECT \
     CAST(k.TABLE_NAME AS CHAR), CAST(k.CONSTRAINT_NAME AS CHAR), \
     CAST(k.COLUMN_NAME AS CHAR), CAST(k.REFERENCED_TABLE_SCHEMA AS CHAR), \
     CAST(k.REFERENCED_TABLE_NAME AS CHAR), CAST(k.REFERENCED_COLUMN_NAME AS CHAR), \
     CAST(r.UPDATE_RULE AS CHAR), CAST(r.DELETE_RULE AS CHAR) \
     FROM information_schema.KEY_COLUMN_USAGE k \
     JOIN information_schema.REFERENTIAL_CONSTRAINTS r \
     ON r.CONSTRAINT_SCHEMA = ? AND BINARY r.CONSTRAINT_SCHEMA = BINARY ? \
     AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME \
     AND BINARY r.CONSTRAINT_NAME = BINARY k.CONSTRAINT_NAME \
     AND r.TABLE_NAME = k.TABLE_NAME AND BINARY r.TABLE_NAME = BINARY k.TABLE_NAME \
     WHERE k.TABLE_SCHEMA = ? AND BINARY k.TABLE_SCHEMA = BINARY ? \
     AND k.CONSTRAINT_SCHEMA = ? AND BINARY k.CONSTRAINT_SCHEMA = BINARY ? \
     AND k.REFERENCED_TABLE_NAME IS NOT NULL \
     ORDER BY BINARY k.TABLE_NAME, BINARY k.CONSTRAINT_NAME, k.ORDINAL_POSITION, \
     k.POSITION_IN_UNIQUE_CONSTRAINT LIMIT ?";

/// The four statements, in the order they run, without their time limit (tests only: they
/// look at their plans).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub const GRAPH_STATEMENTS: [&str; 4] = [
    GRAPH_COUNT_SQL,
    GRAPH_COLUMNS_SQL,
    GRAPH_KEYS_SQL,
    GRAPH_LINKS_SQL,
];

/// `sql` (one of the four statements above) with its time limit `limit`, for this
/// statement only (nothing is set on the session): MySQL reads it from a
/// `MAX_EXECUTION_TIME` hint (milliseconds; read-only `SELECT`s, 5.7.8 and later; MariaDB
/// reads the hint from 12.0), MariaDB from `SET STATEMENT max_statement_time=… FOR` in
/// front (seconds, 10.1.2 and later). Only integers are put into the text.
fn graph_statement(sql: &str, mariadb: bool, limit: Duration) -> String {
    // 0 would lift the bound.
    let ms = limit.as_millis().clamp(1, i32::MAX as u128);
    let hinted = match sql.strip_prefix("SELECT ") {
        Some(rest) => format!("SELECT /*+ MAX_EXECUTION_TIME({ms}) */ {rest}"),
        None => sql.to_string(),
    };
    if mariadb {
        let (whole, frac) = (ms / 1000, ms % 1000);
        let seconds = match frac {
            0 => whole.to_string(),
            _ => format!("{whole}.{}", format!("{frac:03}").trim_end_matches('0')),
        };
        format!("SET STATEMENT max_statement_time={seconds} FOR {hinted}")
    } else {
        hinted
    }
}

/// One row of a graph statement. The error never quotes the row: names are data.
fn graph_row<T: FromRow>(row: Row) -> AppResult<T> {
    T::from_row_opt(row)
        .map_err(|_| AppError::new(ErrorKind::Query, "unexpected value type in a metadata row"))
}

/// Whether `reported`, the database a foreign key says it references, is `db`, the one
/// being read: the same name, or, on a server that compares database names without case
/// (`lower_case_table_names` 1 or 2), the same name in another case. No two databases
/// differ only by case there, and such a server can report the referenced one in
/// lowercase. With 0 the two are different databases.
fn same_database(lower_case_table_names: i64, reported: &str, db: &str) -> bool {
    reported == db
        || (lower_case_table_names != 0 && reported.to_lowercase() == db.to_lowercase())
}

/// The unique index read so far: table, index name, and its columns, `None` once a part
/// had no column name (a functional index is not a key of columns).
type GraphKey = (String, String, Option<Vec<String>>);

fn add_graph_key(b: &mut GraphBuilder<'_>, (table, index, columns): GraphKey) -> AppResult<()> {
    match columns {
        Some(columns) => b.key(&table, index == "PRIMARY", columns),
        None => Ok(()),
    }
}

/// Hands the rows of `result` to `on_row` as they arrive. A row that cannot be read, or
/// that `on_row` refuses, does not stop the reading: the result is taken to its end (it is
/// bounded by its LIMIT), so the connection stays usable; the first error is returned.
async fn graph_drain<P, F>(
    mut result: mysql_async::QueryResult<'_, 'static, P>,
    on_row: &mut F,
) -> AppResult<()>
where
    P: mysql_async::prelude::Protocol,
    F: FnMut(Row) -> AppResult<()>,
{
    let live = |e: MyError| map_err(&e, true);
    let mut failed = None;
    while let Some(row) = result.next().await.map_err(live)? {
        if failed.is_none()
            && let Err(e) = on_row(row)
        {
            failed = Some(e);
        }
    }
    result.drop_result().await.map_err(live)?;
    failed.map_or(Ok(()), Err)
}

impl MySession {
    /// One statement of a schema graph (`text`, its time limit written in; without
    /// parameters, sent as a plain query): rows handed to `on_row` as they arrive (never
    /// collected), under the connection lock. It counts as the session's running statement
    /// like `run_bound` does, so `cancel` sends `KILL QUERY` and no KILL in flight outlives
    /// it. A cancel asked for while it ran ends the read as `Cancelled` even when the server
    /// had already answered, or when the `KILL` was never sent (the statement returned
    /// first): the next statement of the read does not start. A statement stopped at its
    /// time limit is the read's timeout ([`graph::timed_out`], named after `schema`). The
    /// session state is not re-read afterwards: these statements are constants that cannot
    /// change it. Nothing can be left unread for a later statement to meet: each one is
    /// prepared, run and read to its end before the next is sent.
    async fn graph_rows<F>(
        &self,
        schema: &str,
        text: &str,
        params: Vec<Value>,
        mut on_row: F,
    ) -> AppResult<()>
    where
        F: FnMut(Row) -> AppResult<()> + Send,
    {
        if self.lost.load(Ordering::SeqCst) {
            return Err(Self::gone());
        }
        let mut guard = self.inner.lock().await;
        let Some(conn) = guard.conn.as_mut() else {
            return Err(Self::gone());
        };
        let my_seq = self.canceller.seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.canceller.running.store(true, Ordering::SeqCst);
        let out = async {
            let live = |e: MyError| map_err(&e, true);
            if params.is_empty() {
                let result = conn.query_iter(text).await.map_err(live)?;
                graph_drain(result, &mut on_row).await
            } else {
                let result = conn.exec_iter(text, params).await.map_err(live)?;
                graph_drain(result, &mut on_row).await
            }
        }
        .await;
        self.canceller.running.store(false, Ordering::SeqCst);
        // Before anything else runs on the session: a KILL still on its way would hit it.
        let was_cancelled = self.canceller.delivered(my_seq).await
            || self.canceller.requested_seq.load(Ordering::SeqCst) == my_seq;
        match out {
            Err(e) if e.code.is_some_and(|c| GRAPH_TIMEOUT_CODES.contains(&c)) => {
                Err(graph::timed_out(schema))
            }
            Err(e) => {
                self.note_loss(&e);
                Err(e)
            }
            Ok(()) if was_cancelled => Err(AppError::new(ErrorKind::Cancelled, "query cancelled")),
            Ok(()) => Ok(()),
        }
    }

    /// The smaller of the read's time limit and the session's own (0: none).
    async fn graph_time_limit(&self, schema: &str, time: Duration) -> AppResult<Duration> {
        let (sql, unit) = if self.mariadb {
            (GRAPH_SESSION_LIMIT_MARIADB, Duration::from_micros(1))
        } else {
            (GRAPH_SESSION_LIMIT_MYSQL, Duration::from_millis(1))
        };
        let mut session: Option<i64> = None;
        self.graph_rows(schema, sql, Vec::new(), |row| {
            session = graph_row::<(Option<i64>,)>(row)?.0;
            Ok(())
        })
        .await?;
        Ok(match session.and_then(|n| u32::try_from(n).ok()) {
            Some(n) if n > 0 => time.min(unit * n),
            _ => time,
        })
    }

    /// `Session::schema_graph`: the four statements above, in order, each started before
    /// the read's deadline and bounded by the server at the read's time limit (or the
    /// session's, when smaller). The table cap is checked on the first one, before any
    /// column is read; the three others are counted as they arrive, and a schema past one
    /// of the read's limits is refused. A cancel asked for during one of them stops the
    /// read there. What the account may not see is simply absent (`information_schema`
    /// filters by privilege): a database it has no right on is `NotFound`, like one that
    /// does not exist.
    async fn read_schema_graph(
        &self,
        schema: Option<&str>,
        read: &mut GraphRead,
    ) -> AppResult<SchemaGraph> {
        let db = match schema {
            Some(s) => s.to_string(),
            None => {
                let cur: Vec<(Option<String>,)> = self.exec_rows("SELECT DATABASE()", ()).await?;
                let cur = cur.into_iter().next().and_then(|r| r.0);
                cur.ok_or_else(graph::no_default_schema)?
            }
        };
        read.set_schema(&db);
        let limits = *read.limits();
        let time = self.graph_time_limit(&db, limits.time).await?;
        let statement = |sql: &str| graph_statement(sql, self.mariadb, time);
        let name = || Value::from(db.as_str());
        let limit = |max: usize| Value::from(GraphLimits::rows_past(max));

        read.check_time()?;
        let mut head: Option<(i64, i64)> = None;
        self.graph_rows(
            &db,
            &statement(GRAPH_COUNT_SQL),
            vec![name(), name(), limit(limits.tables), name(), name()],
            |row| {
                head = Some(graph_row(row)?);
                Ok(())
            },
        )
        .await?;
        let Some((lower_case_table_names, tables)) = head else {
            return Err(schema_not_found(&db));
        };
        read.count_tables(u64::try_from(tables).unwrap_or(0))?;

        // A reference written in another case finds its table only where the server itself
        // compares table names without case. Where it does not (0), `orders` and `Orders`
        // are two tables, and a key to one that is missing must not be drawn to the other.
        let mut b = GraphBuilder::new(read, lower_case_table_names != 0);
        let mut tables: HashSet<String> = HashSet::new();
        // Tables of the NDB engine (MySQL Cluster): their RESTRICT stays RESTRICT.
        let mut ndb: HashSet<String> = HashSet::new();
        // One row per table and one per column, the columns of views included (read, then
        // left out): past that many rows, the database has more columns than a graph reads.
        let column_rows = limits.columns.saturating_add(limits.tables);
        let mut rows = 0usize;
        b.read().check_time()?;
        self.graph_rows(
            &db,
            &statement(GRAPH_COLUMNS_SQL),
            vec![name(), name(), name(), name(), limit(column_rows)],
            |row| {
                // The last value only sorts the rows (a table before its columns).
                type ColumnRow = (
                    String,
                    Option<String>,
                    Option<String>,
                    Option<String>,
                    Value,
                );
                let (table, column, ty, nullable, _position): ColumnRow = graph_row(row)?;
                rows += 1;
                match column {
                    None => {
                        b.table(&table)?;
                        if is_ndb(ty.as_deref()) {
                            b.read().charge(table.len())?;
                            ndb.insert(table.clone());
                        }
                        // This reader's own copy, in the set of tables.
                        b.read().charge(table.len())?;
                        tables.insert(table);
                    }
                    // The type as the Structure view shows it (`integer_type`); the builder
                    // cuts a long one.
                    Some(column) if tables.contains(&table) => {
                        let type_name = integer_type(&ty.unwrap_or_default());
                        b.read().count(GraphCap::Columns, 1)?;
                        b.read().charge(column.len() + type_name.len())?;
                        b.column(
                            &table,
                            GraphColumn {
                                name: column,
                                type_name,
                                nullable: nullable.as_deref() == Some("YES"),
                            },
                        )?;
                    }
                    // A column of a view: not a table of the graph.
                    Some(_) => {}
                }
                Ok(())
            },
        )
        .await?;
        if rows > column_rows {
            return Err(graph::too_large(&db, GraphCap::Columns, limits.columns));
        }

        let mut key: Option<GraphKey> = None;
        let mut rows = 0usize;
        b.read().check_time()?;
        self.graph_rows(
            &db,
            &statement(GRAPH_KEYS_SQL),
            vec![name(), name(), limit(limits.key_columns)],
            |row| {
                let (table, index, column): (String, String, Option<String>) = graph_row(row)?;
                rows += 1;
                b.read().count(GraphCap::KeyColumns, 1)?;
                if key.as_ref().is_none_or(|k| k.0 != table || k.1 != index)
                    && let Some(done) = key.replace((table, index, Some(Vec::new())))
                {
                    add_graph_key(&mut b, done)?;
                }
                if let Some((_, _, columns)) = key.as_mut() {
                    match column {
                        Some(column) => {
                            if let Some(columns) = columns.as_mut() {
                                b.read().charge(column.len())?;
                                columns.push(column);
                            }
                        }
                        None => *columns = None,
                    }
                }
                Ok(())
            },
        )
        .await?;
        if rows > limits.key_columns {
            return Err(graph::too_large(
                &db,
                GraphCap::KeyColumns,
                limits.key_columns,
            ));
        }
        if let Some(done) = key.take() {
            add_graph_key(&mut b, done)?;
        }

        let mut link: Option<GraphLink> = None;
        let mut rows = 0usize;
        b.read().check_time()?;
        self.graph_rows(
            &db,
            &statement(GRAPH_LINKS_SQL),
            vec![
                name(),
                name(),
                name(),
                name(),
                name(),
                name(),
                limit(limits.link_columns),
            ],
            |row| {
                type LinkRow = (
                    String,
                    String,
                    String,
                    Option<String>,
                    String,
                    Option<String>,
                    String,
                    String,
                );
                let (table, fk, column, ref_schema, ref_table, ref_column, on_update, on_delete): LinkRow =
                    graph_row(row)?;
                rows += 1;
                if link.as_ref().is_none_or(|l| l.table != table || l.name != fk) {
                    b.read().count(GraphCap::Links, 1)?;
                    // The actions as the Structure view shows them (`fk_action`).
                    let from_ndb = ndb.contains(&table);
                    // Another database stays named: the diagram draws its table as a
                    // ghost. This one is `None`, whatever case the server reports it in.
                    let ref_schema =
                        ref_schema.filter(|s| !same_database(lower_case_table_names, s, &db));
                    let on_update = fk_action(on_update, from_ndb);
                    let on_delete = fk_action(on_delete, from_ndb);
                    b.read().charge(
                        fk.len()
                            + table.len()
                            + ref_schema.as_ref().map_or(0, String::len)
                            + ref_table.len()
                            + on_update.len()
                            + on_delete.len(),
                    )?;
                    let next = GraphLink {
                        name: fk,
                        table,
                        columns: Vec::new(),
                        ref_schema,
                        ref_table,
                        ref_columns: Vec::new(),
                        on_update,
                        on_delete,
                    };
                    if let Some(done) = link.replace(next) {
                        b.link(done)?;
                    }
                }
                b.read().count(GraphCap::LinkColumns, 1)?;
                if let Some(l) = link.as_mut() {
                    b.read()
                        .charge(column.len() + ref_column.as_ref().map_or(0, String::len))?;
                    l.columns.push(column);
                    l.ref_columns.extend(ref_column);
                }
                Ok(())
            },
        )
        .await?;
        if rows > limits.link_columns {
            return Err(graph::too_large(
                &db,
                GraphCap::LinkColumns,
                limits.link_columns,
            ));
        }
        if let Some(done) = link.take() {
            b.link(done)?;
        }
        b.finish()
    }
}

#[cfg(test)]
mod schema_graph_tests {
    use super::*;
    use crate::safety::{StatementClass, classify, star_outside_count};

    const STATEMENTS: [&str; 4] = GRAPH_STATEMENTS;

    fn count(sql: &str, part: &str) -> usize {
        sql.matches(part).count()
    }

    /// Each statement is one read for the safe-mode classifier, names every column it
    /// reads, and holds nothing a session setting could read another way (`sql_mode`
    /// changes what `"` and `\` mean) nor anything but ASCII (so every client character
    /// set reads it the same).
    #[test]
    fn graph_statements_are_fixed_reads() {
        for sql in STATEMENTS {
            assert_eq!(classify(Dialect::MySql, sql), StatementClass::Read, "{sql}");
            assert!(!star_outside_count(Dialect::MySql, sql), "{sql}");
            assert!(sql.is_ascii(), "{sql}");
            for c in ['"', '\\', '`', ';', '#'] {
                assert!(!sql.contains(c), "{c} in {sql}");
            }
            assert!(!sql.contains("--"), "{sql}");
        }
    }

    /// Every `information_schema` view a statement reads is given the database as a
    /// parameter of its own, compared exactly as well, where MariaDB looks for it: never in
    /// the ON clause of an outer join (no statement has one).
    #[test]
    fn every_view_is_filtered_by_the_bound_database() {
        for (sql, views) in STATEMENTS.into_iter().zip([2, 2, 1, 2]) {
            assert_eq!(count(sql, "information_schema."), views, "{sql}");
            let plain = count(sql, "_SCHEMA = ?") + count(sql, " SCHEMA_NAME = ?");
            let exact = count(sql, "_SCHEMA = BINARY ?") + count(sql, " SCHEMA_NAME = BINARY ?");
            assert!(plain >= views, "{sql}");
            assert_eq!(plain, exact, "{sql}");
        }
        for sql in STATEMENTS {
            for outer in ["LEFT JOIN", "RIGHT JOIN", "OUTER JOIN", "NATURAL"] {
                assert_eq!(count(sql, outer), 0, "{outer} in {sql}");
            }
        }
        // Tables and columns: two reads of one view each, no join at all.
        assert_eq!(count(GRAPH_COLUMNS_SQL, "JOIN"), 0);
        assert_eq!(count(GRAPH_COLUMNS_SQL, " WHERE TABLE_SCHEMA = ?"), 2);
        // The one join left is an inner one, each side with its own parameter.
        assert_eq!(count(GRAPH_LINKS_SQL, "JOIN"), 1);
        for part in ["r.CONSTRAINT_SCHEMA = ?", "k.TABLE_SCHEMA = ?"] {
            assert_eq!(count(GRAPH_LINKS_SQL, part), 1, "{part}");
        }
    }

    /// Each statement ends with a row limit and gets its time limit when it is sent: the
    /// hint for MySQL, `SET STATEMENT` in front of the same read for MariaDB, both from
    /// the read's limit (never 0, which would lift the bound).
    #[test]
    fn every_statement_is_bounded_in_rows_and_time() {
        let thirty = Duration::from_secs(30);
        for sql in STATEMENTS {
            assert!(sql.starts_with("SELECT "), "{sql}");
            assert!(!sql.contains("/*"), "{sql}");
            assert!(
                sql.ends_with(" LIMIT ?") || sql.ends_with(" LIMIT 1"),
                "{sql}"
            );
            let rest = &sql["SELECT ".len()..];
            let mysql = graph_statement(sql, false, thirty);
            assert_eq!(
                mysql,
                format!("SELECT /*+ MAX_EXECUTION_TIME(30000) */ {rest}")
            );
            assert_eq!(
                graph_statement(sql, true, thirty),
                format!("SET STATEMENT max_statement_time=30 FOR {mysql}")
            );
            assert_eq!(
                graph_statement(sql, true, Duration::from_millis(1500)),
                format!(
                    "SET STATEMENT max_statement_time=1.5 FOR SELECT /*+ MAX_EXECUTION_TIME(1500) */ {rest}"
                )
            );
            assert_eq!(
                graph_statement(sql, true, Duration::ZERO),
                format!(
                    "SET STATEMENT max_statement_time=0.001 FOR SELECT /*+ MAX_EXECUTION_TIME(1) */ {rest}"
                )
            );
        }
        // The count stops at its own limit too, inside the statement.
        assert!(GRAPH_COUNT_SQL.contains("LIMIT ?) AS counted"));
        let read = format!("LEFT(COLUMN_TYPE, {})", graph::MAX_TYPE_CHARS + 1);
        assert!(GRAPH_COLUMNS_SQL.contains(&read));
        // The session's own limit is read as it is: no hint, no `SET STATEMENT`.
        for sql in [GRAPH_SESSION_LIMIT_MYSQL, GRAPH_SESSION_LIMIT_MARIADB] {
            assert_eq!(classify(Dialect::MySql, sql), StatementClass::Read, "{sql}");
            assert!(sql.starts_with("SELECT CAST(@@SESSION.max_"), "{sql}");
        }
    }

    #[test]
    fn same_database_follows_lower_case_table_names() {
        assert!(same_database(0, "shop", "shop"));
        assert!(!same_database(0, "shop", "Shop"));
        assert!(!same_database(0, "shop", "other"));
        for mode in [1, 2] {
            assert!(same_database(mode, "shop", "Shop"));
            assert!(same_database(mode, "éa", "Éa"));
            assert!(!same_database(mode, "shop", "shop2"));
        }
    }
}

#[async_trait]
impl SessionBase for MySession {
    fn server_version(&self) -> String {
        self.version.clone()
    }

    fn tls_state(&self) -> TlsState {
        self.tls
    }

    async fn list_schemas(&self) -> AppResult<Vec<String>> {
        let rows: Vec<(String,)> = self
            .exec_rows(
                "SELECT CAST(SCHEMA_NAME AS CHAR) FROM information_schema.SCHEMATA",
                (),
            )
            .await?;
        let mut out: Vec<String> = rows
            .into_iter()
            .map(|r| r.0)
            .filter(|s| !HIDDEN_SCHEMAS.contains(&s.to_ascii_lowercase().as_str()))
            .collect();
        out.sort();
        Ok(out)
    }

    async fn list_objects(&self, schema: Option<&str>) -> AppResult<Vec<DbObject>> {
        let db = match schema {
            Some(s) => s.to_string(),
            None => {
                let cur: Vec<(Option<String>,)> = self.exec_rows("SELECT DATABASE()", ()).await?;
                match cur.into_iter().next().and_then(|r| r.0) {
                    Some(d) => d,
                    None => {
                        return Err(AppError::new(ErrorKind::Invalid, "no database selected"));
                    }
                }
            }
        };
        let rows: Vec<(String, String)> = self
            .exec_rows(LIST_OBJECTS_SQL, (db.clone(),))
            .await?;
        let mut out: Vec<DbObject> = rows
            .into_iter()
            .filter_map(|(name, ty)| {
                let kind = listed_kind(&ty)?;
                Some(DbObject {
                    schema: Some(db.clone()),
                    name,
                    kind,
                })
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    async fn count_rows(&self, obj: &ObjectRef, exact_threshold: u64) -> AppResult<RowCount> {
        if let Some(schema) = &obj.schema {
            // TABLE_ROWS is NULL for views: fall through to the exact count.
            let rows: Vec<(Option<u64>,)> = self
                .exec_rows(TABLE_ROWS_SQL, (schema.clone(), obj.name.clone()))
                .await?;
            if let Some((Some(est),)) = rows.into_iter().next()
                && est > exact_threshold
            {
                return Ok(RowCount::Estimate(est));
            }
        }
        let q = qualified(Dialect::MySql, obj);
        let rs = self.run(&format!("SELECT COUNT(*) FROM {q}")).await?.first();
        match rs
            .and_then(|r| r.rows.into_iter().next())
            .map(|mut r| r.remove(0))
        {
            Some(CellValue::Int(n)) => Ok(RowCount::Exact(n.max(0) as u64)),
            Some(CellValue::BigInt(s)) => Ok(RowCount::Exact(s.parse().unwrap_or(u64::MAX))),
            _ => Err(AppError::new(ErrorKind::Query, "count returned no value")),
        }
    }

    fn is_lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        self.canceller.clone()
    }

    async fn close(&self) -> AppResult<()> {
        self.lost.store(true, Ordering::SeqCst);
        // Taking the lock waits for an in-flight query; cancel first if that matters.
        let conn = self.inner.lock().await.conn.take();
        if let Some(c) = conn {
            let _ = c.disconnect().await;
        }
        Ok(())
    }

    async fn catalog(&self, schema: Option<&str>) -> AppResult<Catalog> {
        let db = self.schema_or_current(schema).await?;
        // Table, type, column, column type; the last value only sorts the rows.
        type CatalogRow = (String, Option<String>, Option<String>, Option<String>, Value);
        let rows: Vec<CatalogRow> = self
            .exec_rows(CATALOG_SQL, (db.clone(), db.clone(), db.clone(), db.clone()))
            .await?;
        // Each table or view comes right before its columns (same exact name, position 0
        // first); a column whose object was not listed belongs to something else.
        let mut listed: Option<(String, ObjectKind)> = None;
        let mut grouped = Vec::with_capacity(rows.len());
        for (table, ty, column, col_type, _position) in rows {
            match (ty, column) {
                (Some(ty), _) => {
                    // The statement lists nothing else; a type it does not know is a table,
                    // as before.
                    let kind = listed_kind(&ty).unwrap_or(ObjectKind::Table);
                    listed = Some((table.clone(), kind));
                    grouped.push((table, kind, None));
                }
                (None, Some(name)) => {
                    if let Some((owner, kind)) = &listed
                        && *owner == table
                    {
                        let col = CatalogColumn {
                            name,
                            type_name: integer_type(&col_type.unwrap_or_default()),
                        };
                        grouped.push((table, *kind, Some(col)));
                    }
                }
                (None, None) => {}
            }
        }
        Ok(group_rows(Some(db), grouped))
    }

    async fn list_databases(&self) -> AppResult<Vec<String>> {
        self.list_schemas().await
    }
}

#[async_trait]
impl Session for MySession {
    async fn transaction_open(&self) -> AppResult<Option<bool>> {
        use mysql_async::consts::StatusFlags;
        let mut inner = self.inner.lock().await;
        let Some(conn) = inner.conn.as_mut() else {
            return Err(Self::gone());
        };
        if let Err(e) = conn.query_drop("DO 0").await {
            let e = map_err(&e, true);
            self.note_loss(&e);
            return Err(e);
        }
        Ok(conn.last_ok_packet().map(|ok| {
            let f = ok.status_flags();
            f.contains(StatusFlags::SERVER_STATUS_IN_TRANS)
                || !f.contains(StatusFlags::SERVER_STATUS_AUTOCOMMIT)
        }))
    }

    fn dialect(&self) -> Dialect {
        Dialect::MySql
    }

    async fn backslash_escapes(&self) -> bool {
        let lost = self.lost.load(Ordering::SeqCst);
        literal_backslash_escapes(&*self.inner.lock().await, lost)
    }

    async fn query(&self, stmt: &Statement) -> AppResult<ResultSet> {
        self.query_with(stmt, false, None).await
    }

    async fn query_full(&self, stmt: &Statement) -> AppResult<ResultSet> {
        self.query_with(stmt, true, None).await
    }

    async fn query_cancellable(
        &self,
        stmt: &Statement,
        cancel: &StatementCancel,
    ) -> AppResult<ResultSet> {
        self.query_with(stmt, false, Some(cancel)).await
    }

    async fn apply(&self, stmts: &[Statement], expect_one: &[bool]) -> AppResult<ApplyOutcome> {
        self.apply_with(stmts, expect_one, None).await
    }

    /// MySQL / MariaDB never skip a matched row: the probes are not needed (as in
    /// `apply_probed`'s default).
    async fn apply_guarded(
        &self,
        stmts: &[Statement],
        expect_one: &[bool],
        _probes: &[Option<Statement>],
        guard: &dml::TableGuard,
    ) -> AppResult<ApplyOutcome> {
        self.apply_with(stmts, expect_one, Some(guard)).await
    }

    async fn table_info(&self, obj: &ObjectRef) -> AppResult<TableInfo> {
        let db = self.database_of(obj).await?;
        // The creation time first: a change between it and the reads below makes the
        // metadata newer than the identity, never older (a commit is then refused, never
        // let through).
        let (kind, engine, created) = self.kind_of(&db, &obj.name).await?;
        let (columns, counted) = self.columns_of(&db, &obj.name).await?;
        let identity = Some(dml::bind_server(
            self.server.as_deref(),
            &identity_of(created.as_deref(), &counted),
        ));
        let indexes = self.indexes_of(&db, &obj.name).await?;
        let primary_key = indexes
            .iter()
            .find(|i| i.info.primary)
            .map(|i| i.info.columns.clone())
            .unwrap_or_default();
        let row_key = derive_row_key(
            &primary_key,
            indexes.iter().filter(|i| !i.expression).map(|i| &i.info),
            &columns,
        );
        let indexes: Vec<IndexInfo> = if kind == ObjectKind::Table {
            let (needs, strict) = self.fk_needs(&db, &obj.name).await?;
            let usable: Vec<Vec<String>> = indexes.iter().map(|i| i.fk_columns.clone()).collect();
            let mut infos: Vec<IndexInfo> = indexes.into_iter().map(|i| i.info).collect();
            // `serves` finds the index by name: names are unique within a table.
            let names: Vec<String> = infos.iter().map(|i| i.name.clone()).collect();
            mark_fk_owners(&mut infos, needs, |i, need| {
                names
                    .iter()
                    .position(|n| *n == i.name)
                    .is_some_and(|at| fk_can_use(i, &usable[at], need, strict))
            });
            infos
        } else {
            indexes.into_iter().map(|i| i.info).collect()
        };
        Ok(TableInfo {
            row_key,
            foreign_keys: self
                .foreign_keys_of(&db, &obj.name, is_ndb(engine.as_deref()))
                .await?,
            object: ObjectRef {
                schema: Some(db),
                name: obj.name.clone(),
            },
            kind,
            columns,
            primary_key,
            indexes,
            has_rowid: false,
            order_key: Vec::new(),
            identity,
        })
    }

    fn server_identity(&self) -> Option<&str> {
        self.server.as_deref()
    }

    async fn table_identity(&self, obj: &ObjectRef) -> AppResult<Option<String>> {
        let db = self.database_of(obj).await?;
        let rows: Vec<IdentityRow> = self
            .exec_rows(IDENTITY_SQL, (db.as_str(), obj.name.as_str(), db.as_str(), obj.name.as_str()))
            .await?;
        match identity_of_rows(rows) {
            Some(identity) => Ok(Some(dml::bind_server(self.server.as_deref(), &identity))),
            None => Err(object_not_found(&db, &obj.name)),
        }
    }

    async fn table_ddl(&self, obj: &ObjectRef) -> AppResult<String> {
        let db = self.database_of(obj).await?;
        let q = qualified(
            Dialect::MySql,
            &ObjectRef {
                schema: Some(db.clone()),
                name: obj.name.clone(),
            },
        );
        let ddl = match self.kind_of(&db, &obj.name).await?.0 {
            ObjectKind::Table => self
                .exec_rows::<(String, String), _>(&format!("SHOW CREATE TABLE {q}"), ())
                .await?
                .into_iter()
                .next()
                .map(|r| r.1),
            ObjectKind::View => self
                .exec_rows::<(String, String, String, String), _>(
                    &format!("SHOW CREATE VIEW {q}"),
                    (),
                )
                .await?
                .into_iter()
                .next()
                .map(|r| r.1),
        };
        ddl.ok_or_else(|| object_not_found(&db, &obj.name))
    }

    async fn execute(&self, sql: &str) -> AppResult<StatementOutcome> {
        self.execute_with_received(sql).await.map_err(|f| f.error)
    }

    async fn execute_with_received(&self, sql: &str) -> Result<StatementOutcome, ExecFailure> {
        let start = Instant::now();
        match self.run(sql).await {
            Ok(sent) => Ok(sent.outcome(start.elapsed())),
            Err(RunFailure { error, received }) => Err(ExecFailure {
                error,
                received: received.map(|sent| sent.outcome(start.elapsed())),
            }),
        }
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

    async fn list_routines(&self, schema: Option<&str>) -> AppResult<Vec<DbRoutine>> {
        let db = self.schema_or_current(schema).await?;
        let rows: Vec<(String, String)> = self
            .exec_rows(ROUTINES_SQL, (db.clone(),))
            .await?;
        Ok(routines_of(&db, rows))
    }

    async fn stream_rows(&self, stmt: &Statement, out: super::RowSender) -> AppResult<u64> {
        self.stream_with(stmt, &out).await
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

    async fn ddl_context(&self, obj: &ObjectRef) -> AppResult<super::ddl::DdlContext> {
        self.structure_context(obj).await
    }

    async fn apply_ddl_cancellable(
        &self,
        ctx: &super::ddl::DdlContext,
        plan: &super::ddl::DdlPlan,
        cancel: &StatementCancel,
    ) -> AppResult<super::ddl::StructureOutcome> {
        self.structure_apply(ctx, plan, cancel).await
    }
}

/// Structure editing: `ddl_context` and `apply_ddl` (`mysql/structure.rs`).
mod structure;
pub(crate) use structure::fragment_refusal as structure_fragment_refusal;
pub use structure::{
    AUTOCOMMIT_OFF, DDL_SYSTEM_TABLE, EMPTY_STRING_MODE, MSSQL_MODE, NOT_THIS_TABLE, NOT_UTF8,
    TABLE_IN_USE,
};

/// `Session::stream_rows`: the path of `run_bound` (same one-statement guard, cancel
/// bookkeeping and session-state re-read; parameters through session variables and
/// `EXECUTE`), with `query_iter` read row by row instead of collected, without the row cap,
/// every value whole, each batch sent as soon as it is full. The connection lock is held
/// for the whole stream. mysql_async reads the socket only as rows are taken, so a reader
/// that stops makes the server wait. A reader that goes away mid-stream: the connection is
/// closed without reading the rest ([`close_unread`]), then `KILL QUERY` is sent in the
/// background, and the session is lost: the only reader is an export, which closes its
/// own connection right after.
///
/// Before anything runs: the statement must be a plain read for the safe-mode classifier,
/// and it is prepared (never executed) for its result columns: none, refused. The same
/// metadata gives the MariaDB JSON columns (found in the catalog as `run_on` does; nothing
/// else can be queried once rows are being read).
///
/// `running` (what lets a cancel send `KILL QUERY`) is set only while the streamed statement
/// runs: binding the values before it and clearing them after it cannot be interrupted,
/// and the clearing waits until the KILLs aimed at the stream have landed.
mod stream {
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::Ordering;

    use mysql_async::consts::ColumnType;
    use mysql_async::prelude::Queryable;
    use mysql_async::{Column, Conn, Error as MyError, Row, Value};

    use super::{
        BINARY_CHARSET, JSON_CHECKS_SQL, MySession, SQL_VAR, STMT_NAME, absorb_reread,
        cell_from_value, close_unread, from_rows, json_columns_in, map_err, read_session_modes, refusal,
        type_name,
    };
    use crate::driver::query::{SqlParam, Statement};
    use crate::driver::{
        Canceller, ColumnMeta, Dialect, RowBatch, RowBuffer, RowSender, not_a_read,
        refuse_unless_read, stream_cancelled,
    };
    use crate::error::{AppResult, ErrorKind};
    use crate::value::{CellValue, bytes_whole};

    type JsonCache = HashMap<(String, String), HashSet<String>>;

    /// A value for a file: as [`cell_from_value`] with text and JSON whole. Every bytes
    /// cell of that decoder is the raw value: here it keeps all of it.
    fn whole_cell(col: &Column, v: &Value, force_json: bool) -> CellValue {
        match (cell_from_value(col, v, force_json, true), v) {
            (CellValue::Bytes { .. }, Value::Bytes(b)) => bytes_whole(b),
            (cell, _) => cell,
        }
    }

    /// The session variables of the `n` bound values.
    fn param_vars(n: usize) -> Vec<String> {
        (1..=n).map(|i| format!("@__tablemax_p{i}")).collect()
    }

    /// MariaDB: which of `cols` are JSON (LONGTEXT + CHECK json_valid), the catalog read
    /// through `json_cache` as `run_on` does.
    async fn json_flags(
        conn: &mut Conn,
        json_cache: &mut JsonCache,
        cols: &[Column],
    ) -> AppResult<Vec<bool>> {
        let mut is_json = vec![false; cols.len()];
        for (i, c) in cols.iter().enumerate() {
            if !matches!(
                c.column_type(),
                ColumnType::MYSQL_TYPE_BLOB
                    | ColumnType::MYSQL_TYPE_LONG_BLOB
                    | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
                    | ColumnType::MYSQL_TYPE_TINY_BLOB
                    | ColumnType::MYSQL_TYPE_VAR_STRING
                    | ColumnType::MYSQL_TYPE_VARCHAR
            ) || c.character_set() == BINARY_CHARSET
                || c.org_table_str().is_empty()
            {
                continue;
            }
            let key = (c.schema_str().to_string(), c.org_table_str().to_string());
            if !json_cache.contains_key(&key) {
                // Best-effort: a failed lookup must not turn a good SELECT into an error.
                let lookup: Result<Vec<Row>, MyError> = conn
                    .exec(JSON_CHECKS_SQL, (key.0.clone(), key.1.clone()))
                    .await;
                match lookup {
                    Ok(rows) => {
                        let mut set = HashSet::new();
                        for (clause,) in from_rows::<(Option<String>,)>(rows).unwrap_or_default() {
                            if let Some(clause) = clause {
                                json_columns_in(&clause, &mut set);
                            }
                        }
                        json_cache.insert(key.clone(), set);
                    }
                    Err(e) => {
                        let err = map_err(&e, true);
                        if matches!(err.kind, ErrorKind::ConnectionLost | ErrorKind::Cancelled) {
                            return Err(err);
                        }
                    }
                }
            }
            is_json[i] = json_cache
                .get(&key)
                .is_some_and(|set| set.contains(c.org_name_str().as_ref()));
        }
        Ok(is_json)
    }

    /// Before anything runs: `sql` prepared (never executed) for its result columns, then
    /// closed. A statement without columns is refused. On MariaDB, also which columns are
    /// JSON.
    async fn probe(
        conn: &mut Conn,
        json_cache: &mut JsonCache,
        sql: &str,
        mariadb: bool,
    ) -> AppResult<Option<Vec<bool>>> {
        let prepared = conn.prep(sql).await.map_err(|e| map_err(&e, true))?;
        let cols = prepared.columns();
        conn.close(prepared).await.map_err(|e| map_err(&e, true))?;
        if cols.is_empty() {
            return Err(not_a_read());
        }
        if mariadb {
            json_flags(conn, json_cache, &cols).await.map(Some)
        } else {
            Ok(None)
        }
    }

    /// The values into session variables, then `PREPARE` (see `run_prepared`): they never
    /// enter the SQL text.
    async fn bind(conn: &mut Conn, stmt: &Statement) -> AppResult<()> {
        let mut set = format!("SET {SQL_VAR} = ?");
        let mut values = vec![Value::Bytes(stmt.sql.as_bytes().to_vec())];
        for (var, p) in param_vars(stmt.params.len()).iter().zip(&stmt.params) {
            match p {
                SqlParam::Text(t) => {
                    set.push_str(&format!(", {var} = ?"));
                    values.push(Value::Bytes(t.as_bytes().to_vec()));
                }
                SqlParam::Bytes(b) => {
                    set.push_str(&format!(", {var} = CAST(? AS BINARY)"));
                    values.push(Value::Bytes(b.clone()));
                }
            }
        }
        let live = |e: MyError| map_err(&e, true);
        conn.exec_drop(set, values).await.map_err(live)?;
        conn.query_drop(format!("PREPARE {STMT_NAME} FROM {SQL_VAR}"))
            .await
            .map_err(live)
    }

    /// Neither the bound values (user data) nor the statement outlive the stream. Runs
    /// once no `KILL QUERY` can target the stream any more; retried for one that still
    /// landed. Best effort.
    async fn clear_bound(conn: &mut Conn, n: usize) {
        let clear: Vec<String> = std::iter::once(SQL_VAR.to_string())
            .chain(param_vars(n))
            .map(|v| format!("{v} = NULL"))
            .collect();
        let clear = format!("SET {}", clear.join(", "));
        for _ in 0..3 {
            match conn.query_drop(clear.as_str()).await {
                Ok(()) => break,
                Err(e) if map_err(&e, true).kind == ErrorKind::ConnectionLost => return,
                Err(_) => {}
            }
        }
        let _ = conn
            .query_drop(format!("DEALLOCATE PREPARE {STMT_NAME}"))
            .await;
    }

    impl MySession {
        pub(super) async fn stream_with(
            &self,
            stmt: &Statement,
            out: &RowSender,
        ) -> AppResult<u64> {
            refuse_unless_read(Dialect::MySql, &stmt.sql)?;
            if self.lost.load(Ordering::SeqCst) {
                return Err(Self::gone());
            }
            let mut guard = self.inner.lock().await;
            let inner = &mut *guard;
            self.recheck_session_state(inner).await?;
            if let Some(e) = refusal(
                &stmt.sql,
                inner.modes,
                inner.unsafe_charset.as_deref(),
                inner.modes_unknown,
            ) {
                return Err(e);
            }
            let Some(conn) = inner.conn.as_mut() else {
                return Err(Self::gone());
            };
            // A read changes no table: the JSON column cache stays valid.
            let json = probe(conn, &mut inner.json_cache, &stmt.sql, self.mariadb).await?;
            let my_seq = self.canceller.seq.fetch_add(1, Ordering::SeqCst) + 1;
            let res = if stmt.params.is_empty() {
                self.stream_running(conn, &stmt.sql, json, out).await
            } else {
                match bind(conn, stmt).await {
                    Ok(()) => {
                        let vars = param_vars(stmt.params.len()).join(", ");
                        let exec = format!("EXECUTE {STMT_NAME} USING {vars}");
                        self.stream_running(conn, &exec, json, out).await
                    }
                    Err(e) => Err(e),
                }
            };
            let res = match res {
                // The reader went away: the export ended (cancelled, or its file failed)
                // and closes this connection right after. Reading the rest of the result
                // first would last as long as the server keeps sending: what it had already
                // written to the socket buffers after an accepted KILL (seconds), the whole
                // result after a failed one (#646). Closed unread instead: the session is
                // lost, and the server ends the connection (its transaction rolled back).
                // The close stops a statement that writes rows at its next write; the KILL
                // that follows stops one in a phase that writes nothing (a sort). It opens
                // a connection of its own (TCP, TLS, login, maybe an SSH channel), so it
                // runs in the background: neither the close nor the export's end waits
                // for it. `running` stays set until then (`stream_running`); an "unknown
                // thread" answer (the connection already gone) is ignored like any other.
                Ok(None) => {
                    self.lost.store(true, Ordering::SeqCst);
                    if let Some(conn) = inner.conn.take() {
                        close_unread(conn);
                    }
                    let canceller = self.canceller.clone();
                    tokio::spawn(async move {
                        let _ = canceller.cancel().await;
                        canceller.running.store(false, Ordering::SeqCst);
                    });
                    return Err(stream_cancelled());
                }
                Ok(Some(n)) => Ok(n),
                Err(e) => Err(e),
            };
            // `running` is false again: settled before the cleanup and the re-read below,
            // which a KILL still in flight would otherwise hit.
            let was_cancelled = self.canceller.delivered(my_seq).await;
            let link_lost = matches!(&res, Err(e) if e.kind == ErrorKind::ConnectionLost);
            if !link_lost && !stmt.params.is_empty() {
                clear_bound(conn, stmt.params.len()).await;
            }
            if !link_lost {
                let reread = read_session_modes(conn).await;
                // As `run_bound`: a link lost now only ends the session (the next call
                // reports it); the stream's own outcome stands.
                if let Err(err) = absorb_reread(inner, reread) {
                    self.note_loss(&err);
                }
            }
            match res {
                Err(e) => {
                    self.note_loss(&e);
                    Err(e)
                }
                // An interrupted `SLEEP()` returns normally (see the module docs).
                Ok(_) if was_cancelled => Err(stream_cancelled()),
                Ok(n) => Ok(n),
            }
        }

        /// [`Self::stream_on`] with `running` set: only while it runs can a cancel send
        /// `KILL QUERY`. When the reader went away (`Ok(None)`) it stays set: the caller
        /// closes the connection, then sends the KILL and clears it.
        async fn stream_running(
            &self,
            conn: &mut Conn,
            sql: &str,
            json: Option<Vec<bool>>,
            out: &RowSender,
        ) -> AppResult<Option<u64>> {
            self.canceller.running.store(true, Ordering::SeqCst);
            let res = self.stream_on(conn, sql, json, out).await;
            if !matches!(res, Ok(None)) {
                self.canceller.running.store(false, Ordering::SeqCst);
            }
            res
        }

        /// The statement's rows into `out`: their count, or `None` when the reader went
        /// away (the rest of the result is unread; the caller closes the connection).
        async fn stream_on(
            &self,
            conn: &mut Conn,
            sql: &str,
            json: Option<Vec<bool>>,
            out: &RowSender,
        ) -> AppResult<Option<u64>> {
            let live = |e: MyError| map_err(&e, true);
            let mut qr = conn.query_iter(sql).await.map_err(live)?;
            let cols: Vec<Column> = qr.columns_ref().to_vec();
            let is_json = match json {
                Some(flags) if flags.len() == cols.len() => flags,
                _ => vec![false; cols.len()],
            };
            let metas = cols
                .iter()
                .zip(&is_json)
                .map(|(c, json)| ColumnMeta {
                    name: c.name_str().to_string(),
                    type_name: if *json {
                        "json".to_string()
                    } else {
                        type_name(c)
                    },
                })
                .collect();
            let mut buf = RowBuffer::default();
            let mut reader_gone = out.send(RowBatch::Columns(metas)).await.is_err();
            if !reader_gone {
                while let Some(row) = qr.next().await.map_err(live)? {
                    let cells = cols
                        .iter()
                        .enumerate()
                        .map(|(i, col)| match row.as_ref(i) {
                            Some(v) => whole_cell(col, v, is_json[i]),
                            None => CellValue::Null,
                        })
                        .collect();
                    if let Some(batch) = buf.push(cells)
                        && out.send(batch).await.is_err()
                    {
                        reader_gone = true;
                        break;
                    }
                }
            }
            if reader_gone {
                return Ok(None);
            }
            // Trailing result sets (e.g. the OK packet after CALL).
            qr.drop_result().await.map_err(live)?;
            buf.finish(out).await.map(Some)
        }
    }
}

/// `Session::insert_batches` (see `driver::bulk`), under the connection lock from the first
/// statement to the last, like `apply`.
///
/// - Values travel in the binary protocol (`exec_drop`: a prepared `INSERT`, parameters
///   apart from the text, no row to decode). mysql_async keeps the prepared statements by
///   their text, so each shape is prepared once. Text is sent as UTF-8: the import is
///   refused when the session's client character set is not UTF-8 (the server would read
///   the bytes as something else).
/// - The text of every `INSERT` and of every prelude statement passes the session's
///   one-statement guard ([`refusal`]) under the `sql_mode` read on this connection: at the
///   start, after each prelude statement, and again before the first row. The script
///   (`SET SESSION …`, `START TRANSACTION`, `COMMIT`, `ROLLBACK`) is the driver's own.
/// - Limits come from the server: `max_allowed_packet` bounds a statement's text (so the
///   parameters of one `INSERT`), its values, and one row (a larger one is refused with its
///   line before it is sent: the server would close the connection).
/// - All or nothing needs a target a `ROLLBACK` takes back for sure, checked before the
///   first row and failing closed (`target_refusal`): exactly one base table, on an engine
///   with transactions, without an `INSERT` trigger. A view, a sequence, a table that
///   `information_schema` does not show (a temporary one), MyISAM / Aria / MEMORY and a
///   table with an `INSERT` trigger are refused.
/// - The script sets `innodb_lock_wait_timeout` and a strict `sql_mode` for the import;
///   both are saved first and restored at the end, whatever the outcome. A session that
///   cannot be restored is closed (lost) rather than handed back with the import's mode.
/// - The warnings of each `INSERT` (the OK packet's count) are added up and the first
///   messages kept (`SHOW WARNINGS`): a value the server adjusted instead of refusing.
/// - `running` is set for the whole call, so a cancel sends `KILL QUERY` at any time; a
///   cancel requested for this call also ends it between two statements. A transaction
///   that cannot be rolled back, or a call dropped mid-way, ends the connection at once,
///   and nothing is sent on it after that.
mod bulk {
    use std::sync::atomic::Ordering;

    use async_trait::async_trait;
    use mysql_async::prelude::Queryable;
    use mysql_async::{Error as MyError, Row, Value};

    use super::{
        CONNECT_TIMEOUT, Inner, Modes, MySession, absorb_reread, drop_on, from_rows, map_err,
        read_session_modes, refusal, retry, unsafe_client_charset,
    };
    use crate::driver::Dialect;
    use crate::driver::bulk::{
        BulkLimits, BulkOutcome, BulkReceiver, BulkTarget, BulkWarnings, MAX_BATCH_BYTES,
        MAX_BATCH_PARAMS, MAX_BATCH_ROWS, MAX_WARNING_SAMPLES, RowLimit, TxExec, run_bulk,
    };
    use crate::driver::query::{SqlParam, Statement};
    use crate::error::{AppError, AppResult, ErrorKind};

    /// Session variables keeping the session's own settings during the import.
    const SAVED_LOCK_WAIT: &str = "@__tablemax_bulk_lock_wait";
    const SAVED_SQL_MODE: &str = "@__tablemax_bulk_sql_mode";
    /// Placeholders one prepared statement can hold (counted on 16 bits).
    const MAX_PLACEHOLDERS: usize = 65_535;
    /// Bytes of an `INSERT`'s text per placeholder at most (`(?), `).
    const TEXT_PER_PLACEHOLDER: usize = 5;
    /// Kept free in a packet for the command's own header.
    const PACKET_MARGIN: usize = 1024;

    const STATE_SQL: &str = "SELECT @@SESSION.sql_mode, @@SESSION.character_set_client, \
         @@max_allowed_packet LIMIT 1";
    /// What the target is: its kind, its engine and whether that engine has transactions.
    const TARGET_SQL: &str = "SELECT CAST(t.TABLE_TYPE AS CHAR), CAST(t.ENGINE AS CHAR), \
         CAST(e.TRANSACTIONS AS CHAR) \
         FROM information_schema.TABLES t \
         LEFT JOIN information_schema.ENGINES e ON e.ENGINE = t.ENGINE \
         WHERE t.TABLE_SCHEMA = COALESCE(?, DATABASE()) AND t.TABLE_NAME = ?";
    /// The triggers an `INSERT` into the target fires.
    const TRIGGERS_SQL: &str = "SELECT COUNT(*) FROM information_schema.TRIGGERS \
         WHERE EVENT_OBJECT_SCHEMA = COALESCE(?, DATABASE()) AND EVENT_OBJECT_TABLE = ? \
         AND EVENT_MANIPULATION = 'INSERT'";
    /// The only kinds of target whose rows a `ROLLBACK` takes back for sure (MariaDB lists
    /// a system-versioned table apart).
    const BASE_TABLE_TYPES: [&str; 2] = ["BASE TABLE", "SYSTEM VERSIONED"];

    /// Why the target (the rows of [`TARGET_SQL`], the count of [`TRIGGERS_SQL`]) cannot
    /// take an all-or-nothing import. Fails closed: whatever cannot be verified is
    /// refused. A view's rows go to its base tables, a sequence moves outside any
    /// transaction, an engine without transactions keeps what a rolled-back statement
    /// wrote (and the failing-line diagnosis would write it a second time), and so does
    /// whatever an `INSERT` trigger writes to such a table.
    pub(super) fn target_refusal(
        rows: &[(Option<String>, Option<String>, Option<String>)],
        insert_triggers: u64,
    ) -> Option<String> {
        let (kind, engine, transactions) = match rows {
            [one] => one,
            [] => {
                return Some(
                    "the table was not found: an import writes to an existing base table"
                        .to_string(),
                );
            }
            _ => return Some("the name matches more than one table".to_string()),
        };
        let kind = kind.as_deref().unwrap_or("");
        if !BASE_TABLE_TYPES.iter().any(|t| t.eq_ignore_ascii_case(kind)) {
            return Some(format!(
                "the target is not a base table ({}): an import could not be rolled back",
                kind.to_ascii_lowercase()
            ));
        }
        let transactional = transactions
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case("YES"));
        if !transactional {
            return Some(format!(
                "the table uses the {} engine, which has no transactions: a failed import \
                 could not be rolled back",
                engine.as_deref().unwrap_or("unknown")
            ));
        }
        if insert_triggers > 0 {
            return Some(
                "the table has an INSERT trigger: what a trigger writes may not be rolled \
                 back with the import"
                    .to_string(),
            );
        }
        None
    }

    /// Why `sql` must not be sent, under the session's state as last read: the one place
    /// the bulk insert asks the session's guard.
    fn session_guard(inner: &Inner, sql: &str) -> Option<AppError> {
        refusal(
            sql,
            inner.modes,
            inner.unsafe_charset.as_deref(),
            inner.modes_unknown,
        )
    }

    fn invalid(msg: impl Into<String>) -> AppError {
        AppError::new(ErrorKind::Invalid, msg)
    }

    struct MyExec<'a> {
        session: &'a MySession,
        inner: &'a mut Inner,
        /// The canceller sequence of this call.
        my_seq: u64,
        /// A transaction may be open on the connection.
        open: bool,
        /// The last `INSERT` text that passed the guard (the same text passes again).
        verified: Option<String>,
        warnings: BulkWarnings,
    }

    /// Dropped mid-transaction (the caller's task was aborted): the connection goes, and
    /// the server ends the transaction with it.
    impl Drop for MyExec<'_> {
        fn drop(&mut self) {
            if self.open {
                self.session.lost.store(true, Ordering::SeqCst);
                self.session.canceller.running.store(false, Ordering::SeqCst);
                drop(self.inner.conn.take());
            }
        }
    }

    impl MyExec<'_> {
        fn refused(&self, sql: &str) -> Option<AppError> {
            session_guard(self.inner, sql)
        }

        /// Notes a lost link on the session.
        fn seen<T>(&self, res: AppResult<T>) -> AppResult<T> {
            if let Err(e) = &res {
                self.session.note_loss(e);
            }
            res
        }

        async fn query_drop(&mut self, sql: &str) -> AppResult<()> {
            let Some(conn) = self.inner.conn.as_mut() else {
                return Err(MySession::gone());
            };
            let res = conn.query_drop(sql).await.map_err(|e| map_err(&e, true));
            self.seen(res)
        }

        /// The session's own lock wait and `sql_mode`, kept for [`Self::restore_session`].
        async fn save_session(&mut self) -> AppResult<()> {
            self.query_drop(&format!(
                "SET {SAVED_LOCK_WAIT} = @@SESSION.innodb_lock_wait_timeout, \
                 {SAVED_SQL_MODE} = @@SESSION.sql_mode"
            ))
            .await
        }

        /// Adds the warnings of the `INSERT` that just ran, with the first messages.
        async fn note_warnings(&mut self, count: u16) {
            self.warnings.count += u64::from(count);
            let room = MAX_WARNING_SAMPLES.saturating_sub(self.warnings.samples.len());
            let Some(conn) = self.inner.conn.as_mut().filter(|_| room > 0) else {
                return;
            };
            // Best effort: the count is what matters.
            let shown: Result<Vec<Row>, MyError> =
                conn.query(format!("SHOW WARNINGS LIMIT {room}")).await;
            if let Ok(rows) = shown {
                for (level, code, message) in
                    from_rows::<(String, u64, String)>(rows).unwrap_or_default()
                {
                    self.warnings.samples.push(format!("{level} {code}: {message}"));
                }
            }
        }
    }

    #[async_trait]
    impl TxExec for MyExec<'_> {
        async fn batch(&mut self, sql: &str) -> AppResult<()> {
            self.query_drop(sql).await
        }

        async fn prelude(&mut self, sql: &str) -> AppResult<()> {
            if let Some(e) = self.refused(sql) {
                return Err(e);
            }
            let out = self.query_drop(sql).await;
            // As after every statement the caller wrote: it can change sql_mode or the
            // client character set, which the guard of the next statement goes by.
            let lost = matches!(&out, Err(e) if e.kind == ErrorKind::ConnectionLost);
            if !lost && let Some(conn) = self.inner.conn.as_mut() {
                let reread = read_session_modes(conn).await;
                if let Err(e) = absorb_reread(self.inner, reread) {
                    self.session.note_loss(&e);
                }
            }
            out
        }

        async fn run(&mut self, stmt: &Statement) -> AppResult<u64> {
            if self.verified.as_deref() != Some(stmt.sql.as_str()) {
                if let Some(e) = self.refused(&stmt.sql) {
                    return Err(e);
                }
                self.verified = Some(stmt.sql.clone());
            }
            let values: Vec<Value> = stmt
                .params
                .iter()
                .map(|p| match p {
                    SqlParam::Text(t) => Value::Bytes(t.as_bytes().to_vec()),
                    SqlParam::Bytes(b) => Value::Bytes(b.clone()),
                })
                .collect();
            let Some(conn) = self.inner.conn.as_mut() else {
                return Err(MySession::gone());
            };
            let res = conn
                .exec_drop(stmt.sql.as_str(), values)
                .await
                .map_err(|e| map_err(&e, true));
            let (affected, warned) = (conn.affected_rows(), conn.get_warnings());
            self.seen(res)?;
            // An interrupted statement can return normally: the request itself counts.
            if self.session.canceller.requested_seq.load(Ordering::SeqCst) == self.my_seq {
                return Err(AppError::new(ErrorKind::Cancelled, "query cancelled"));
            }
            if warned > 0 {
                self.note_warnings(warned).await;
            }
            Ok(affected)
        }

        async fn limits(&mut self, target: &BulkTarget) -> AppResult<BulkLimits> {
            let Some(conn) = self.inner.conn.as_mut() else {
                return Err(MySession::gone());
            };
            let state: Result<Vec<Row>, MyError> = conn.query(STATE_SQL).await;
            let state = state.map_err(|e| map_err(&e, true));
            let state = self.seen(state)?;
            let Some((Some(mode), Some(charset), Some(packet))) =
                from_rows::<(Option<String>, Option<String>, Option<u64>)>(state)?
                    .into_iter()
                    .next()
            else {
                return Err(AppError::new(
                    ErrorKind::Query,
                    "session state could not be read",
                ));
            };
            // What the guard of every `INSERT` goes by from here on.
            self.inner.modes = Modes::from_sql_mode(&mode);
            self.inner.unsafe_charset = unsafe_client_charset(Some(&charset));
            self.inner.modes_unknown = false;
            if let Some(cs) = &self.inner.unsafe_charset {
                return Err(invalid(format!(
                    "client character set {cs}: an import needs UTF-8, use SET NAMES utf8mb4"
                )));
            }
            let Some(conn) = self.inner.conn.as_mut() else {
                return Err(MySession::gone());
            };
            let name = (target.object.schema.clone(), target.object.name.clone());
            let found: Result<Vec<Row>, MyError> = conn.exec(TARGET_SQL, name.clone()).await;
            let found = found.map_err(|e| map_err(&e, true));
            let found =
                from_rows::<(Option<String>, Option<String>, Option<String>)>(self.seen(found)?)?;
            let Some(conn) = self.inner.conn.as_mut() else {
                return Err(MySession::gone());
            };
            let triggers: Result<Vec<Row>, MyError> = conn.exec(TRIGGERS_SQL, name).await;
            let triggers = triggers.map_err(|e| map_err(&e, true));
            let triggers = from_rows::<(u64,)>(self.seen(triggers)?)?
                .first()
                .map_or(0, |row| row.0);
            if let Some(why) = target_refusal(&found, triggers) {
                return Err(invalid(why));
            }
            let packet = usize::try_from(packet).unwrap_or(usize::MAX);
            let room = packet.saturating_sub(PACKET_MARGIN);
            // The statement's text is sent whole when it is prepared: names, then the
            // placeholders.
            let head: usize = 64
                + target.object.schema.as_ref().map_or(0, |s| 2 * s.len() + 3)
                + 2 * target.object.name.len()
                + target.columns.iter().map(|c| 2 * c.name.len() + 4).sum::<usize>();
            let max_params = MAX_BATCH_PARAMS
                .min(MAX_PLACEHOLDERS)
                .min(room.saturating_sub(head) / TEXT_PER_PLACEHOLDER);
            if max_params < target.columns.len() {
                return Err(invalid(format!(
                    "the server's max_allowed_packet ({packet} bytes) is too small for one \
                     row of this table"
                )));
            }
            Ok(BulkLimits {
                max_rows: MAX_BATCH_ROWS,
                max_params,
                max_bytes: MAX_BATCH_BYTES.min(room),
                row_limit: Some(RowLimit {
                    bytes: room,
                    setting: "max_allowed_packet",
                }),
            })
        }

        fn take_warnings(&mut self) -> BulkWarnings {
            std::mem::take(&mut self.warnings)
        }

        /// The connection goes at once: the transaction is still open on it, and the
        /// server takes it back only when the connection ends. Nothing is sent on it any
        /// more (a `START TRANSACTION` would commit what is open).
        async fn abandon(&mut self) {
            self.session.lost.store(true, Ordering::SeqCst);
            if let Some(conn) = self.inner.conn.take() {
                let _ = tokio::time::timeout(CONNECT_TIMEOUT, conn.disconnect()).await;
            }
        }

        /// Held: `running` cleared and a `KILL QUERY` on its way waited for, so none
        /// lands on the `ROLLBACK`. Back on: the same sequence, so a cancel asked for
        /// this call (the manager keeps re-sending it) stops the diagnosis' statements.
        async fn cancels(&mut self, on: bool) {
            if on {
                self.session.canceller.running.store(true, Ordering::SeqCst);
            } else {
                self.session.stop_cancels(self.my_seq).await;
            }
        }
    }

    impl MySession {
        pub(super) async fn bulk_with(
            &self,
            prelude: &[String],
            target: &BulkTarget,
            mut rx: BulkReceiver,
            cancelled: &(dyn Fn() -> bool + Send + Sync),
            progress: &(dyn Fn(u64) + Send + Sync),
        ) -> AppResult<BulkOutcome> {
            if self.lost.load(Ordering::SeqCst) {
                return Err(Self::gone());
            }
            let mut guard = self.inner.lock().await;
            let inner = &mut *guard;
            // The same session guard as `run_bound` (unknown state, client charset).
            self.recheck_session_state(inner).await?;
            if let Some(e) = prelude.iter().find_map(|sql| session_guard(inner, sql)) {
                return Err(e);
            }
            if inner.conn.is_none() {
                return Err(Self::gone());
            }
            // The prelude may change a table's definition.
            inner.json_cache.clear();
            let my_seq = self.canceller.seq.fetch_add(1, Ordering::SeqCst) + 1;
            self.canceller.running.store(true, Ordering::SeqCst);
            let mut exec = MyExec {
                session: self,
                inner: &mut *inner,
                my_seq,
                open: true,
                verified: None,
                warnings: BulkWarnings::default(),
            };
            // A cancel requested for this call ends it at the next statement boundary,
            // even when its `KILL QUERY` met nothing to interrupt.
            let stop = || {
                cancelled() || self.canceller.requested_seq.load(Ordering::SeqCst) == my_seq
            };
            let saved = exec.save_session().await;
            let out = match &saved {
                Ok(()) => {
                    run_bulk(
                        &mut exec,
                        Dialect::MySql,
                        prelude,
                        target,
                        &mut rx,
                        &stop,
                        &|rows| progress(rows),
                    )
                    .await
                }
                Err(e) => Err(e.clone()),
            };
            // `run_bulk` returns with the transaction ended, or the session flagged lost.
            exec.open = false;
            drop(exec);
            self.canceller.running.store(false, Ordering::SeqCst);
            // Still under the lock: a KILL in flight would hit what follows.
            self.canceller.delivered(my_seq).await;
            if let Err(e) = &out {
                self.note_loss(e);
            }
            if saved.is_ok() {
                self.restore_session(inner).await;
            }
            if self.lost.load(Ordering::SeqCst)
                && let Some(c) = inner.conn.take()
            {
                let _ = tokio::time::timeout(CONNECT_TIMEOUT, c.disconnect()).await;
            }
            out
        }

        /// Puts back the session's own lock wait and `sql_mode`, then re-reads its state.
        /// Sent again while a late `KILL QUERY` refuses it ([`retry::until_through`]).
        async fn restore_session(&self, inner: &mut Inner) {
            let restore = format!(
                "SET SESSION innodb_lock_wait_timeout = {SAVED_LOCK_WAIT}, \
                 SESSION sql_mode = {SAVED_SQL_MODE}, \
                 {SAVED_LOCK_WAIT} = NULL, {SAVED_SQL_MODE} = NULL"
            );
            if self.lost.load(Ordering::SeqCst) {
                return;
            }
            let Some(conn) = inner.conn.as_mut() else {
                return;
            };
            let sent = retry::until_through(conn, &restore, |c, t| Box::pin(drop_on(c, t))).await;
            if let Err(e) = &sent {
                self.note_loss(e);
            }
            if sent.is_err() {
                // The session would keep the import's strict mode and lock wait: it is
                // not the session the caller had any more.
                self.lost.store(true, Ordering::SeqCst);
            }
            if self.lost.load(Ordering::SeqCst) {
                return;
            }
            if let Some(conn) = inner.conn.as_mut() {
                let reread = read_session_modes(conn).await;
                if let Err(e) = absorb_reread(inner, reread) {
                    self.note_loss(&e);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #791: the identity follows `CREATE_TIME` and every column's name, type and
    /// nullability, in order; no rows (the table is gone) is none.
    #[test]
    fn identity_of_follows_creation_time_and_columns() {
        let c = |n: &str, ty: &str, null: &str| -> IdentityColumn { (n.into(), ty.into(), null.into()) };
        let t1 = Some("2026-12-17 10:00:00");
        let base = vec![c("id", "int", "NO"), c("v", "varchar(20)", "YES")];
        let id = identity_of(t1, &base);
        assert_eq!(identity_of(t1, &base.clone()), id);
        let others: [(Option<&str>, Vec<IdentityColumn>); 7] = [
            (Some("2026-12-17 10:00:01"), base.clone()),
            (None, base.clone()),
            (t1, vec![c("id", "int", "NO"), c("v", "varchar(21)", "YES")]),
            (t1, vec![c("id", "int", "NO"), c("v", "varchar(20)", "NO")]),
            (t1, vec![c("v", "varchar(20)", "YES"), c("id", "int", "NO")]),
            (t1, vec![c("id", "int", "NO")]),
            (t1, vec![c("idv", "int", "NO"), c("", "varchar(20)", "YES")]),
        ];
        for (i, (created, cols)) in others.iter().enumerate() {
            assert_ne!(identity_of(*created, cols), id, "{i}");
        }
    }

    /// Issue #668: the foreign key read is advisory. Its errors (a time limit, a denied
    /// view, any server error) leave nothing marked and the table opens; a lost connection
    /// and a cancel still fail the table open.
    #[test]
    fn foreign_key_needs_read_is_advisory() {
        assert_eq!(advisory::<u8>(Ok(1)).unwrap(), Some(1));
        let mut timeout = AppError::new(ErrorKind::Query, "Query execution was interrupted");
        timeout.code = Some(3024);
        for e in [
            timeout,
            AppError::new(ErrorKind::Query, "SELECT command denied"),
            AppError::new(ErrorKind::Invalid, "anything else"),
        ] {
            assert_eq!(advisory::<u8>(Err(e)).unwrap(), None);
        }
        for kind in [ErrorKind::ConnectionLost, ErrorKind::Cancelled] {
            let e = advisory::<u8>(Err(AppError::new(kind, "gone"))).unwrap_err();
            assert_eq!(e.kind, kind);
        }
    }

    const DEFAULT: Modes = Modes {
        backslash_escapes: true,
        ansi_quotes: false,
        bracket_quotes: false,
    };
    const NBE: Modes = Modes {
        backslash_escapes: false,
        ..DEFAULT
    };

    #[test]
    fn integer_types_read_like_mysql_8() {
        for (raw, want) in [
            ("int(11)", "int"),
            ("int", "int"),
            ("int(10) unsigned", "int unsigned"),
            ("bigint(20) unsigned", "bigint unsigned"),
            ("smallint(5)", "smallint"),
            ("mediumint(9)", "mediumint"),
            ("tinyint(4)", "tinyint"),
            ("INT(11) UNSIGNED", "INT UNSIGNED"),
            ("year(4)", "year"),
            // The width means something there: kept.
            ("tinyint(1)", "tinyint(1)"),
            // MySQL 8 keeps the boolean width only when signed.
            ("tinyint(1) unsigned", "tinyint unsigned"),
            ("int(5) unsigned zerofill", "int(5) unsigned zerofill"),
            (
                "tinyint(3) unsigned zerofill",
                "tinyint(3) unsigned zerofill",
            ),
            ("year(2)", "year(2)"),
            // Not integer types.
            ("decimal(10,2)", "decimal(10,2)"),
            ("bit(1)", "bit(1)"),
            ("varchar(11)", "varchar(11)"),
            ("char(1)", "char(1)"),
            ("double", "double"),
            ("enum('int(11)','b')", "enum('int(11)','b')"),
        ] {
            assert_eq!(integer_type(raw), want, "{raw}");
        }
    }

    #[test]
    fn restrict_reads_no_action_except_on_ndb() {
        for rule in ["RESTRICT", "restrict", "NO ACTION"] {
            assert_eq!(fk_action(rule.into(), false), "NO ACTION", "{rule}");
        }
        for rule in ["CASCADE", "SET NULL", "SET DEFAULT"] {
            assert_eq!(fk_action(rule.into(), false), rule);
        }
        // NDB: NO ACTION is deferred, RESTRICT immediate.
        assert_eq!(fk_action("RESTRICT".into(), true), "RESTRICT");
        assert_eq!(fk_action("NO ACTION".into(), true), "NO ACTION");
        assert!(is_ndb(Some("ndbcluster")) && is_ndb(Some("NDBCLUSTER")) && is_ndb(Some("ndb")));
        assert!(!is_ndb(Some("InnoDB")) && !is_ndb(None));
    }

    #[test]
    fn index_definitions_quote_every_name() {
        let part = |column: Option<&str>, expression: Option<&str>, sub_part, desc| KeyPart {
            column: column.map(str::to_string),
            expression: expression.map(str::to_string),
            sub_part,
            desc,
        };
        let t = "`d`.`t``x`";
        let parts = [
            part(Some("a`b"), None, Some(10), false),
            part(Some("c"), None, None, true),
            part(None, Some("lower(`c`)"), None, false),
        ];
        assert_eq!(
            my_index_definition(t, "i`1", false, true, "BTREE", None, &parts).as_deref(),
            Some(
                "CREATE UNIQUE INDEX `i``1` ON `d`.`t``x` (`a``b`(10), `c` DESC, (lower(`c`))) USING BTREE"
            )
        );
        assert_eq!(
            my_index_definition(t, "PRIMARY", true, true, "BTREE", None, &parts[1..2]).as_deref(),
            Some("ALTER TABLE `d`.`t``x` ADD PRIMARY KEY (`c` DESC) USING BTREE")
        );
        assert_eq!(
            my_index_definition(t, "f", false, false, "FULLTEXT", None, &parts[1..2]).as_deref(),
            Some("CREATE FULLTEXT INDEX `f` ON `d`.`t``x` (`c` DESC)")
        );
        assert_eq!(
            my_index_definition(t, "s", false, false, "SPATIAL", None, &parts[1..2]).as_deref(),
            Some("CREATE SPATIAL INDEX `s` ON `d`.`t``x` (`c` DESC)")
        );
        // A SPATIAL part reports a prefix length (32) the server refuses back.
        let geometry = [part(Some("g"), None, Some(32), false)];
        assert_eq!(
            my_index_definition(t, "s", false, false, "SPATIAL", None, &geometry).as_deref(),
            Some("CREATE SPATIAL INDEX `s` ON `d`.`t``x` (`g`)")
        );
        // A hidden index carries the server's keyword; a primary key is never hidden.
        assert_eq!(
            my_index_definition(t, "v", false, false, "BTREE", Some("INVISIBLE"), &geometry)
                .as_deref(),
            Some("CREATE INDEX `v` ON `d`.`t``x` (`g`(32)) USING BTREE INVISIBLE")
        );
        assert_eq!(
            my_index_definition(t, "v", false, false, "BTREE", Some("IGNORED"), &parts[1..2])
                .as_deref(),
            Some("CREATE INDEX `v` ON `d`.`t``x` (`c` DESC) USING BTREE IGNORED")
        );
        assert_eq!(
            my_index_definition(
                t,
                "PRIMARY",
                true,
                true,
                "BTREE",
                Some("IGNORED"),
                &parts[1..2]
            )
            .as_deref(),
            Some("ALTER TABLE `d`.`t``x` ADD PRIMARY KEY (`c` DESC) USING BTREE")
        );
        assert_eq!(
            my_index_definition(t, "h", false, true, "HASH", None, &parts[1..2]).as_deref(),
            Some("CREATE UNIQUE INDEX `h` ON `d`.`t``x` (`c` DESC) USING HASH")
        );
        // A part neither column nor expression: no definition rather than a wrong one.
        let unknown = [part(None, None, None, false)];
        assert_eq!(
            my_index_definition(t, "u", false, false, "BTREE", None, &unknown),
            None
        );
        assert_eq!(unknown[0].shown(), "(expression)");
        assert_eq!(parts[2].shown(), "(lower(`c`))");
    }

    #[test]
    fn catalog_expressions_read_back_as_sql() {
        assert_eq!(
            catalog_expression(r"concat(`a`,_utf8mb4\'x\')"),
            "concat(`a`,_utf8mb4'x')"
        );
        // A backslash in the literal (`'x\\y'` in SQL) is escaped once more in the catalog.
        assert_eq!(
            catalog_expression(r"concat(`a`,_utf8mb4\'x\\\\y\')"),
            r"concat(`a`,_utf8mb4'x\\y')"
        );
        assert_eq!(catalog_expression("lower(`c`)"), "lower(`c`)");
        assert_eq!(catalog_expression(r"a\nb\"), r"a\nb\");
    }

    #[test]
    fn statistics_reads_follow_the_server_version() {
        assert_eq!(version_triple("8.4.3"), (8, 4, 3));
        assert_eq!(version_triple("11.4.4-MariaDB-ubu2404"), (11, 4, 4));
        assert_eq!(version_triple("8.0"), (8, 0, 0));
        assert_eq!(version_triple(""), (0, 0, 0));
        let mysql = |v| statistics_reads(false, version_triple(v));
        assert_eq!(
            mysql("8.4.3"),
            (
                "CAST(EXPRESSION AS CHAR)",
                "CAST(IS_VISIBLE = 'NO' AS SIGNED)"
            )
        );
        assert_eq!(
            mysql("8.0.12"),
            ("CAST(NULL AS CHAR)", "CAST(IS_VISIBLE = 'NO' AS SIGNED)")
        );
        assert_eq!(mysql("5.7.44"), ("CAST(NULL AS CHAR)", "0"));
        // Unreadable: the old server's reads, which every server has.
        assert_eq!(mysql("x"), ("CAST(NULL AS CHAR)", "0"));
        let mariadb = |v| statistics_reads(true, version_triple(v));
        assert_eq!(
            mariadb("11.4.4-MariaDB"),
            ("CAST(NULL AS CHAR)", "CAST(IGNORED = 'YES' AS SIGNED)")
        );
        assert_eq!(mariadb("10.5.27-MariaDB"), ("CAST(NULL AS CHAR)", "0"));
    }
    const ANSI: Modes = Modes {
        ansi_quotes: true,
        ..DEFAULT
    };

    #[test]
    fn preview_backslash_escapes_fail_closed() {
        let inner = |backslash_escapes: bool, modes_unknown: bool| Inner {
            conn: None,
            modes: Modes {
                backslash_escapes,
                ansi_quotes: false,
                bracket_quotes: false,
            },
            unsafe_charset: None,
            modes_unknown,
            json_cache: HashMap::new(),
        };
        // Only NO_BACKSLASH_ESCAPES read on a live session lets the preview show `\` single.
        assert!(!literal_backslash_escapes(&inner(false, false), false));
        assert!(literal_backslash_escapes(&inner(true, false), false));
        // Stale modes or a lost session: doubled (#44).
        assert!(literal_backslash_escapes(&inner(false, true), false));
        assert!(literal_backslash_escapes(&inner(false, false), true));
    }

    #[test]
    fn lexer_honours_no_backslash_escapes() {
        // Backslash is a plain char: the quote ends the string, so `;` is real.
        assert!(has_multiple_statements(
            r"select 'a\'; delete from t; select '",
            NBE
        ));
        assert!(has_multiple_statements(r"select 'a\'; select 2", NBE));
        assert!(!has_multiple_statements(r"select 'a\'", NBE));
        assert!(!has_multiple_statements(r"select 'a\' ;", NBE));
        // Default mode: the escaped quote keeps the string open.
        assert!(!has_multiple_statements(r"select 'a\'; select 2'", DEFAULT));
        assert!(!has_multiple_statements(
            r"select 'a\'; select 2; select '",
            DEFAULT
        ));
        assert!(!has_multiple_statements(r"select 'a\'; select 2", DEFAULT));
        assert!(has_multiple_statements(
            r"select 'a\'; select 2; select '",
            NBE
        ));
    }

    #[test]
    fn lexer_honours_ansi_quotes() {
        // "..." is an identifier: no backslash escapes, closes at the next quote.
        assert!(has_multiple_statements(
            r#"select "a\"; drop table t; -- ""#,
            ANSI
        ));
        assert!(!has_multiple_statements(
            r#"select "a\"; drop table t; -- ""#,
            DEFAULT
        ));
        // Doubled quotes still escape under ANSI_QUOTES.
        assert!(!has_multiple_statements(r#"select "a"";b""#, ANSI));
        // '...' strings keep backslash escapes under ANSI_QUOTES.
        assert!(!has_multiple_statements(r"select 'a\'; b'", ANSI));
    }

    #[test]
    fn sql_mode_parsing() {
        let m = Modes::from_sql_mode("STRICT_TRANS_TABLES,NO_BACKSLASH_ESCAPES,ANSI_QUOTES");
        assert_eq!(
            m,
            Modes {
                backslash_escapes: false,
                ansi_quotes: true,
                bracket_quotes: false,
            }
        );
        assert!(
            Modes::from_sql_mode("PIPES_AS_CONCAT,ANSI_QUOTES,IGNORE_SPACE,mssql").bracket_quotes
        );
        assert_eq!(Modes::from_sql_mode(""), DEFAULT);
    }

    fn inner() -> Inner {
        Inner {
            conn: None,
            modes: DEFAULT,
            unsafe_charset: None,
            modes_unknown: false,
            json_cache: HashMap::new(),
        }
    }

    #[test]
    fn an_empty_or_null_session_state_read_is_an_error() {
        let row = |m: Option<&str>, c: Option<&str>| (m.map(String::from), c.map(String::from));
        for rows in [
            vec![],
            vec![row(None, Some("utf8mb4"))],
            vec![row(Some(""), None)],
            vec![row(None, None)],
        ] {
            let e = session_modes_from(rows.clone()).expect_err(&format!("{rows:?}"));
            assert_eq!(e.kind, ErrorKind::Query);
            // ... which leaves the session state unknown, never the defaults.
            let mut st = inner();
            st.unsafe_charset = Some("gbk".into());
            absorb_reread(&mut st, Err(e)).unwrap();
            assert!(st.modes_unknown);
        }
        assert_eq!(
            session_modes_from(vec![row(Some("NO_BACKSLASH_ESCAPES"), Some("gbk"))]).unwrap(),
            (NBE, Some("gbk".into()))
        );
        assert_eq!(
            session_modes_from(vec![row(Some(""), Some("utf8mb4"))]).unwrap(),
            (DEFAULT, None)
        );
        assert!(SESSION_MODES_SQL.ends_with("LIMIT 1"));
    }

    #[test]
    fn a_second_failed_reread_is_a_lost_session() {
        let mut st = inner();
        st.modes_unknown = true;
        let e = retry_reread(&mut st, Err(AppError::new(ErrorKind::Query, "x"))).unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
        assert_eq!(e.message, "session state could not be verified: reconnect");
        assert!(retry_reread(&mut st, Ok((DEFAULT, None))).is_ok());
        assert!(!st.modes_unknown);
    }

    #[test]
    fn a_failed_reread_fails_closed_until_one_succeeds() {
        let mut st = inner();
        // A re-read that fails with the link up: state unknown, every statement refused.
        absorb_reread(&mut st, Err(AppError::new(ErrorKind::Query, "boom"))).unwrap();
        assert!(st.modes_unknown);
        for sql in ["select 1", "SET NAMES utf8mb4"] {
            let e = refusal(
                sql,
                st.modes,
                st.unsafe_charset.as_deref(),
                st.modes_unknown,
            )
            .expect(sql);
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(e.message, "session state could not be verified: reconnect");
        }
        // A lost link is reported, not swallowed.
        let lost = absorb_reread(&mut st, Err(AppError::new(ErrorKind::ConnectionLost, "x")));
        assert_eq!(lost.unwrap_err().kind, ErrorKind::ConnectionLost);
        // A successful re-read restores the state it read.
        absorb_reread(&mut st, Ok((NBE, Some("gbk".into())))).unwrap();
        assert!(!st.modes_unknown);
        assert_eq!(st.modes, NBE);
        assert_eq!(st.unsafe_charset.as_deref(), Some("gbk"));
        absorb_reread(&mut st, Ok((DEFAULT, None))).unwrap();
        assert!(refusal("select 1", st.modes, None, st.modes_unknown).is_none());
    }

    #[test]
    fn unsafe_client_charsets_are_recognised() {
        for cs in [
            "gbk", "GBK", "big5", "cp932", "gb18030", "sjis", "swe7", "latin1", "ascii", "binary",
            "ujis", "euckr", "hp8",
        ] {
            assert!(unsafe_client_charset(Some(cs)).is_some(), "{cs}");
        }
        for cs in ["utf8mb4", "utf8mb3", "utf8", " UTF8MB4 "] {
            assert_eq!(unsafe_client_charset(Some(cs)), None, "{cs}");
        }
        assert_eq!(unsafe_client_charset(None), None);
    }

    /// #51 (found in review): the server reads bytes above 0x7F by the table of its client
    /// character set. Where one is a control character, `--` before it starts a comment
    /// (what the lexer took for the rest of a string is a second statement); where 0xA0 is
    /// a space, `àINTO` (0xC3 0xA0 `INTO`) holds a keyword. `tests/mysql_guard_fuzz.rs`
    /// (`other_client_charsets_only_run_ascii`) sweeps every character set on real servers.
    #[test]
    fn a_client_charset_other_than_utf8_only_runs_ascii() {
        for cs in ["hp8", "latin1", "euckr", "binary", "ascii"] {
            let refused = |sql: &str| refusal(sql, DEFAULT, Some(cs), false);
            for sql in [
                "select 1 --\u{80000} '\n; delete from t -- '",
                "select 1 \u{e0}into @a",
                "select 'é'",
                "set @x = 'é'",
            ] {
                let e = refused(sql).expect(sql);
                assert_eq!(e.kind, ErrorKind::Invalid);
                assert_eq!(
                    e.message,
                    format!(
                        "client character set {cs}: only ASCII statements are supported, \
                         use SET NAMES utf8mb4"
                    )
                );
            }
            for sql in [
                "select 1",
                "insert into t values ('a')",
                "SET NAMES utf8mb4",
            ] {
                assert!(refused(sql).is_none(), "{cs}: {sql}");
            }
            assert_eq!(
                refused("select 1; delete from t").unwrap().message,
                "execute accepts exactly one statement"
            );
        }
        // swe7 has letters where ASCII has `[ \ ] ^ { | } ~`: as strict as the multi-byte ones.
        let e = refusal("select 1", DEFAULT, Some("swe7"), false).unwrap();
        assert_eq!(
            e.message,
            "client character set swe7 is not supported: use SET NAMES utf8mb4"
        );
        assert!(refusal("SET NAMES utf8mb4", DEFAULT, Some("swe7"), false).is_none());
        assert!(guard_refusal_under("select 'é'", "", "utf8mb3").is_none());
        assert!(guard_refusal_under("select 'é'", "", "koi8r").is_some());
        assert!(guard_refusal("select 'é'", "").is_none());
    }

    /// #51 (found in review): under MariaDB's MSSQL mode `[…]` is a quoted identifier, and
    /// a quote inside it is no quote.
    #[test]
    fn brackets_are_refused_under_mssql() {
        let mssql =
            Modes::from_sql_mode("PIPES_AS_CONCAT,ANSI_QUOTES,IGNORE_SPACE,MSSQL,NO_KEY_OPTIONS");
        assert!(mssql.bracket_quotes && mssql.ansi_quotes);
        for sql in [
            "select 1 as [']; delete from t -- ']",
            "select [a] from t",
            "select '$[0]'",
        ] {
            let e = refusal(sql, mssql, None, false).expect(sql);
            assert_eq!(
                e.message,
                "sql_mode MSSQL: a statement holding [ is not supported"
            );
        }
        assert!(refusal("select a from t", mssql, None, false).is_none());
        // Elsewhere `[` is a character like another.
        assert!(refusal("select '$[0]'", DEFAULT, None, false).is_none());
        assert!(!Modes::from_sql_mode("ANSI_QUOTES").bracket_quotes);
    }

    #[test]
    fn unsafe_client_charset_refuses_everything_but_an_ascii_set() {
        let refused = |sql: &str| refusal(sql, DEFAULT, Some("gbk"), false);
        for sql in [
            "select '中\\'; drop table t; -- '",
            "select 1",
            "set @x = '中'",
            "/*!40101 SET NAMES utf8mb4 */",
        ] {
            let e = refused(sql).expect(sql);
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(
                e.message,
                "client character set gbk is not supported: use SET NAMES utf8mb4"
            );
        }
        for sql in [
            "SET NAMES utf8mb4",
            "set character set utf8mb4",
            "SET NAMES latin1;",
        ] {
            assert!(refused(sql).is_none(), "{sql}");
        }
        // The ASCII SET still goes through the single-statement check.
        assert_eq!(
            refused("SET NAMES utf8mb4; drop table t").unwrap().message,
            "execute accepts exactly one statement"
        );
        // A safe charset changes nothing.
        assert!(refusal("select '中\\'; x'", DEFAULT, None, false).is_none());
    }

    #[test]
    fn dollar_quoted_bodies_are_refused() {
        for sql in [
            "create function f() returns int language javascript as $$ return 1; $$",
            "create function f() returns int language javascript as $js$return 1$js$",
            "create function f() returns int language javascript as $$ ' $$; drop table t; -- '",
            "select $$x$$",
            // Inside a string when the executable comment is read as code, live when a
            // server below its version reads it as a plain comment.
            "select 1 /*!99999 ' */ $$ return 1 $$ -- '",
        ] {
            let e = refusal(sql, DEFAULT, None, false).expect(sql);
            assert_eq!(e.message, "dollar-quoted bodies are not supported", "{sql}");
        }
        for sql in ["select 1 as a$b", "select `$$`", "select '$$'", "select $a"] {
            assert!(refusal(sql, DEFAULT, None, false).is_none(), "{sql}");
        }
    }

    #[test]
    fn only_plain_reads_keep_the_json_cache() {
        for sql in [
            "select * from t",
            "  WITH x AS (select 1) select * from x",
            "/* c */ SHOW TABLES",
            "-- c\nexplain select 1",
            "desc t",
        ] {
            assert!(keeps_json_cache(sql, DEFAULT), "{sql}");
        }
        for sql in [
            "alter table t add j json",
            "/* c */ alter table t add j json",
            "-- c\nALTER TABLE t ADD j json",
            "# c\ndrop table t",
            "EXECUTE s",
            "CALL p()",
            "BEGIN NOT ATOMIC ALTER TABLE t ADD j json; END",
            "/*! ALTER TABLE t ADD j json */",
            "/*M!100000 ALTER TABLE t ADD j json */",
            "select 1 /*!, 2 */",
            "insert into t values (1)",
            "(select 1)",
            "",
        ] {
            assert!(!keeps_json_cache(sql, DEFAULT), "{sql}");
        }
    }

    #[test]
    fn multi_statement_lexer() {
        for single in [
            "select 1",
            "select 1;",
            "select 1; ",
            "select 1 ; -- trailing",
            "select 1 /* ; */ ;  # x",
            "select 'a;b', \"c;d\", `e;f`",
            "select 'it''s; fine'",
            "select 'esc\\'; still string'",
            "select 1 -- ; select 2",
        ] {
            assert!(!has_multiple_statements(single, DEFAULT), "{single}");
        }
        for multi in [
            "select 1; select 2",
            "select 1;select 2",
            "select 1;;",
            "select 1 ; -- c\n select 2",
            "select 1 /*! ; select 2 */",
            "select 1 /*M! ; select 2 */",
            "select 'x'; drop table t",
            // `--` without trailing whitespace is not a comment in MySQL.
            "select 1 --;x\n",
            "select 1 -- c\n; select 2",
        ] {
            assert!(has_multiple_statements(multi, DEFAULT), "{multi}");
        }
    }

    /// A server below an executable comment's version (or MySQL, for MariaDB's `/*M!`)
    /// reads it as a plain comment ending at the first `*/`: both readings are checked.
    #[test]
    fn executable_comments_are_read_both_ways() {
        for multi in [
            "select 1 /*!99999 ' */ ; delete from t -- ' */",
            "select 1 /*M! ' */ ; delete from t -- ' */",
            "select 1 /*M!100100 \" */ ; delete from t -- \" */",
            "select 1 /*!80000 ` */ ; delete from t -- ` */",
            "select 1 /*! ' */ ; delete from t -- ' */",
        ] {
            for modes in [DEFAULT, NBE, ANSI] {
                assert!(has_multiple_statements(multi, modes), "{multi}");
            }
        }
        for single in [
            "select 1 /*!50000 , 2 */",
            "select /*!50000 STRAIGHT_JOIN */ 1",
            "select 1 /*M!100100 , 2 */ ;",
        ] {
            assert!(!has_multiple_statements(single, DEFAULT), "{single}");
        }
    }

    /// #51, differential fuzzing: MySQL 8.4 and MariaDB 11.4 ran the statement after the
    /// `;` of texts like these (`CORPUS` in `tests/mysql_guard_fuzz.rs`), which the two
    /// readings (all executable comments as code, all as comments) both took for one
    /// statement. A server runs some executable comments and skips others, and a skipped
    /// one may hold one nested comment.
    #[test]
    fn executable_comments_must_read_the_same_on_every_server() {
        for multi in [
            // Skipped, with a nested comment: the server ends it at the second `*/`.
            "select 1 /*!99999 /* */ # */; delete from t",
            "select 1 /*!99999 /* */ ' */; delete from t -- '",
            "select 1 /*M!999999 /* */ # */; delete from t",
            "select 1 /*!50700 /* */ # */; delete from t",
            "select 1 /*!99999 '/*' */ ' */; delete from t -- '",
            "select 1 /*!99999 /*/ # */; delete from t",
            // The first skipped, the second run: its quote opens a string that ends
            // outside, and the `*/` after that closes it.
            "select 1 /*!99999 ' */ /*! ' */ ' */ ; delete from t -- '",
            "select 1 /*!50700 ' */ /*! ' */ ' */ ; delete from t -- '",
            "select 1 /*M! ' */ /*! ' */ ' */ ; delete from t -- '",
            "select 1 /*!99999 ' */ /*! ' */ ' ; delete from t -- '",
            "select 1 /*!50700 ' */ /*! ' */ ' ; delete from t -- '",
            "select 1 /*M! ' */ /*! ' */ ' ; delete from t -- '",
            "select 1 /*M!100100 \" */ /*!50000 \" */ \" ; delete from t -- \"",
            "select 1 /*!99999 ` */ /*! ` */ ` ; delete from t -- `",
            // Content that does not end where the comment does: a quote left open, a
            // line comment over the end, no end at all, another one inside.
            "select 1 /*! ' */",
            "select 1 /*!50000 -- */\n",
            "select 1 /*!50000 # */\n",
            "select 1 /*!50000 , 2",
            "select 1 /*! /*! 2 */ */",
            "select 1 /*!50000 /* c */ , 2 */",
        ] {
            for modes in [DEFAULT, NBE, ANSI] {
                assert!(has_multiple_statements(multi, modes), "{multi}");
            }
        }
        // What mysqldump and mariadb-dump write stays one statement.
        for single in [
            "/*!40101 SET @OLD_SQL_MODE=@@SQL_MODE, SQL_MODE='NO_AUTO_VALUE_ON_ZERO' */",
            "/*!40103 SET TIME_ZONE='+00:00' */;",
            "/*!40000 ALTER TABLE `t` DISABLE KEYS */;",
            "/*M!999999\\- enable the sandbox mode */",
            "/*!50001 CREATE ALGORITHM=UNDEFINED */\n/*!50013 DEFINER=`root`@`localhost` SQL SECURITY DEFINER */\n\
             /*!50001 VIEW `v` AS select 'a;b' AS `c`,\"d\" AS `e` */;",
            "CREATE TABLE t (a int) /*!50100 PARTITION BY HASH (a) PARTITIONS 2 */",
            "select /*!50000 STRAIGHT_JOIN */ 1 /*!99999 , 'x' */ /*M! , 2 */ ;",
            "select 1 /*!*/",
        ] {
            assert!(!has_multiple_statements(single, DEFAULT), "{single}");
        }
    }

    /// #51: after a `;`, a comment that never ends is a second statement for the
    /// server (a syntax error, once the first has run).
    #[test]
    fn a_comment_without_an_end_is_refused() {
        for sql in [
            "select 1;/*",
            "select 1 ; /* never closed",
            "select 1;/*+ ",
            "select 1;/*!",
            "select 1;/*M!100000 ",
            "insert into t values (1);/*/",
            "select 1 /* never closed",
        ] {
            assert!(has_multiple_statements(sql, DEFAULT), "{sql}");
        }
        let said = |sql: &str| refusal(sql, DEFAULT, None, false).map(|e| e.message);
        assert_eq!(said("select 1;/*").as_deref(), Some(UNTRUSTED_COMMENT));
        assert_eq!(
            said("select 1 /*!99999 /* */ # */; delete from t").as_deref(),
            Some(UNTRUSTED_COMMENT)
        );
        assert_eq!(
            said("select 1; delete from t").as_deref(),
            Some("execute accepts exactly one statement")
        );
        assert!(!has_multiple_statements("select 1;/**/", DEFAULT));
        assert!(!has_multiple_statements(
            "select 1; /* closed */ -- c",
            DEFAULT
        ));
    }

    /// #51: the servers end a line comment at a NUL byte (what follows it after a `;`
    /// is a second statement), and older ones a quoted identifier too.
    #[test]
    fn a_nul_byte_is_refused() {
        for sql in [
            "select 1 as `a\0; delete from t -- `",
            "select 1 as \"a\0; delete from t -- \"",
            "select 1; #\0 delete from t",
            "select 1; --\0 delete from t",
            "select 'a\0b'",
            "\0",
        ] {
            for modes in [DEFAULT, NBE, ANSI] {
                let e = refusal(sql, modes, None, false).expect(sql);
                assert_eq!(e.kind, ErrorKind::Invalid, "{sql:?}");
                assert_eq!(
                    e.message, "a NUL character is not supported in a statement",
                    "{sql:?}"
                );
            }
        }
        assert!(refusal(r"select 'a\0b'", DEFAULT, None, false).is_none());
        assert!(guard_refusal("select 1; #\0 delete from t", "").is_some());
        assert!(guard_refusal("select 1; # delete from t", "ANSI_QUOTES").is_none());
    }

    /// #51: the fuzzer's list of bodies refused for no reason was led by the `DO`
    /// statement, taken for the `DO` of a loop.
    #[test]
    fn a_do_statement_is_a_statement() {
        for single in [
            "create procedure p() begin do 1; do sleep(0), release_lock('x'); end",
            "create procedure p() begin if @a then do 1; else do 2; end if; end;",
            "create procedure p() loop do 1; end loop",
            "create procedure p() begin while @a do do 1; end while; end",
            "create procedure p() begin do begin; select 1; end",
            "create procedure p() do 1",
            "begin not atomic do 1; do 2; end",
        ] {
            assert!(!has_multiple_statements(single, DEFAULT), "{single}");
        }
        for multi in [
            "create procedure p() do 1; drop table x",
            "create procedure p() do begin; drop table x; end",
            "create procedure p() begin do begin; end; drop table x; end",
            "create procedure p() begin do 1; end; drop table x",
            // `do` is no label.
            "create procedure p() begin do: loop select 1; end loop; end; drop table x; end loop",
            "create event e on schedule every 1 day do do begin; drop table x; end",
        ] {
            assert!(has_multiple_statements(multi, DEFAULT), "{multi}");
        }
    }

    /// #51: a keyword standing for a name before the kind of object (`DEFINER = event`)
    /// started a body that the server does not have; with `do` and `begin` as column
    /// names (neither is a reserved word) its `;` was swallowed with what follows it.
    #[test]
    fn a_name_before_the_object_kind_starts_no_body() {
        for multi in [
            "create definer=event view v as select do begin from t; drop table x; end",
            "create definer = event view v as select do begin from t; drop table x; end",
            "create definer=event procedure p() select do begin from t; drop table x; end",
            "create definer=root@event view v as select do begin from t; drop table x; end",
            "create definer=`root`@event view v as select do begin from t; drop table x; end",
            "create or replace definer=event sql security invoker view v as select do begin from t; \
             drop table x; end",
            "create algorithm=merge definer=event view v as select do begin from t; drop table x; end",
            "create temporary table event as select do begin from t; drop table x; end",
            "create unique index event on t (a); drop table x",
            "create foo event e on schedule every 1 day do begin select 1; end; drop table x",
        ] {
            assert!(has_multiple_statements(multi, DEFAULT), "{multi}");
        }
        for single in [
            "create definer=event procedure p() begin select 1; select 2; end",
            "create definer = event@procedure function f() returns int begin return 1; end;",
            "create definer=`trigger`@`%` trigger t before insert on x for each row begin set new.a = 1; end",
            "create or replace definer=current_user() aggregate function f(x int) returns int \
             begin return 1; end",
            "create or replace definer = 'function'@'event' event e on schedule every 1 day do \
             begin select 1; select 2; end",
            "create definer=event view v as select do begin from t",
        ] {
            assert!(!has_multiple_statements(single, DEFAULT), "{single}");
        }
    }

    #[test]
    fn compound_bodies_are_one_statement() {
        for single in [
            "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END",
            "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END;",
            "create definer=`root`@`%` procedure p(in n int)\nbegin\n declare i int default 0;\n \
             declare continue handler for sqlexception begin set i = -1; end;\n \
             lbl: while i < n do set i = i + 1; if i = 2 then iterate lbl; elseif i > 5 then leave lbl; \
             else set @x = 1; end if; end while lbl;\n \
             repeat set i = i - 1; until i <= 0 end repeat;\n \
             case n when 1 then select case when i then 1 else 2 end; else begin select 3; end; end case;\n \
             inner_block: begin select if(i, 1, 2), repeat('a', 2); end inner_block;\nend",
            "CREATE FUNCTION f(x INT) RETURNS INT DETERMINISTIC BEGIN DECLARE y INT; SET y = x * 2; RETURN y; END",
            "CREATE TRIGGER t BEFORE INSERT ON x FOR EACH ROW BEGIN SET NEW.a = 1; SET NEW.b = 2; END",
            "CREATE TRIGGER t BEFORE INSERT ON x FOR EACH ROW FOLLOWS o BEGIN SET NEW.a = 1; END",
            "CREATE EVENT e ON SCHEDULE EVERY 1 DAY DO BEGIN DELETE FROM t; INSERT INTO t VALUES (1); END",
            "BEGIN NOT ATOMIC SELECT 1; SELECT 2; END",
            "CREATE PROCEDURE p() lbl: BEGIN SELECT 'a;b'; /* ; */ SELECT 2; -- ;\n END lbl",
            // Characteristics before the body, and compound bodies other than BEGIN.
            "CREATE DEFINER=CURRENT_USER() FUNCTION f(a DECIMAL(10,2)) RETURNS VARCHAR(20) CHARACTER SET utf8mb4 \
             COLLATE utf8mb4_bin COMMENT 'x; y' LANGUAGE SQL NOT DETERMINISTIC READS SQL DATA \
             SQL SECURITY INVOKER BEGIN DECLARE s VARCHAR(20); SET s = 'a'; RETURN s; END",
            "CREATE PROCEDURE p() MODIFIES SQL DATA lbl: LOOP SELECT 1; LEAVE lbl; END LOOP lbl",
            "CREATE PROCEDURE p() IF @a THEN SELECT 1; ELSE SELECT 2; END IF",
            "CREATE PROCEDURE p() BEGIN DECLARE EXIT HANDLER FOR SQLSTATE VALUE '23000', NOT FOUND, 1062 \
             BEGIN SELECT 1; END; WHILE (SELECT CASE WHEN @a THEN 1 ELSE 0 END) DO SELECT 2; END WHILE; \
             IF CASE @x WHEN 1 THEN 1 END = 1 THEN SELECT t.begin, t.end, @case FROM t; END IF; END",
        ] {
            assert!(!has_multiple_statements(single, DEFAULT), "{single}");
        }
    }

    #[test]
    fn compound_bodies_never_hide_a_second_statement() {
        for multi in [
            "CREATE PROCEDURE p() BEGIN SELECT 1; END; SELECT 2",
            "create procedure p() begin select 1; end; drop table x; end",
            // `begin` used as an identifier is not a block opener.
            "create procedure p() begin select begin from t; end; drop table x; end",
            "create procedure begin() select 1; drop table x; end",
            "create procedure p() begin select case when a then begin else 0 end from t; end; drop table x; end",
            "create procedure p() begin declare c condition for 1; \
             declare exit handler for begin begin select 1; end; end; drop table x; end",
            // Executable comments are not trusted inside a compound body.
            "create procedure p() begin /*!99999 case */ end; drop table x;",
            "create procedure p() begin /*!1 end */ ; drop table x; end",
            // An unterminated body that swallowed a `;` is refused.
            "create procedure p() begin select 1; drop table x",
            // Not a compound statement at all.
            "BEGIN; SELECT 1",
            "CREATE PROCEDURE p() SELECT 1; SELECT 2",
            "create table function (begin int); select 1",
            "CREATE PROCEDURE p() BEGIN SELECT 1; END x y; SELECT 2",
            // Review round 1: a BEGIN / CASE that is not at a statement start opens nothing
            // (each of these ran `DROP TABLE x` on MySQL 8.4 and MariaDB 11.4).
            "create procedure p() select begin from t; drop table x; end",
            "create procedure p() update t set begin = 1; drop table x; end",
            "create procedure p() set @begin = 1; drop table x; end",
            "create trigger tr before insert on y for each row insert into l select begin from t2; drop table x; end",
            "create event e on schedule every 1 day do select begin from t; drop table x; end",
            "create procedure p() begin declare continue handler for sqlexception select begin from t; end; drop table x; end",
            "create procedure p() begin set @case = 1; end; drop table x; end",
            "create procedure p() begin select t.case from t; end; drop table x; end",
            // More of the same family.
            "create procedure p() begin select @@begin; end; drop table x; end",
            "create function f() returns int return (select begin from t); drop table x; end",
            "create procedure p() comment 'begin' select 1; drop table x; end",
            "create procedure p() begin if t.end then select 1; end if; end; drop table x; end",
            "create procedure p() begin if begin then select 1; end if; end; drop table x; end if; end",
            // Structure errors fail closed.
            "create procedure p() begin end if; select 1; end",
            "create procedure p() begin select 1; else select 2; end",
            "create procedure p() begin begin: loop leave begin; end loop; end",
            "create procedure p() begin if a then select 1; end; end; drop table x",
        ] {
            assert!(has_multiple_statements(multi, DEFAULT), "{multi}");
        }
    }

    /// Review round 2: single statements of every shape the tracker knows, each also
    /// followed by `; drop table x` (which must be refused).
    const ROUND2_SINGLES: [&str; 25] = [
        "create function f() returns int return (select 1)",
        "create function f() returns decimal(10,2) deterministic return 1",
        "create function f() returns varchar(10) charset utf8mb4 collate utf8mb4_bin return 'a'",
        "create procedure p() comment 'begin' select 1",
        "create procedure p() comment 'x;y' language sql not deterministic contains sql sql security invoker select 1",
        "create definer = root@localhost procedure p() select 1",
        "create definer=current_user() procedure p() select 1",
        "create definer=`a`@`%` trigger tr before insert on y for each row set new.a = 1",
        "create procedure if not exists p() select 1",
        "create trigger tr before insert on y for each row set new.a = 1",
        "create trigger tr before insert on y for each row follows other set new.a = 1",
        "create event e on schedule every 1 day do begin select 1; end",
        "create event e on schedule every 1 day do select 1",
        "create procedure p() begin end",
        "create procedure p() l: begin select 1; end l",
        "create procedure p() begin not atomic select 1; end",
        "create procedure p() begin if x then select case when a then 1 else 2 end from t; end if; end",
        "create procedure p() begin select case `end` when 1 then 2 end from t; end",
        "create procedure p() begin select t.`end` from t; end",
        "create procedure p() begin -- end;\n select 1; end",
        "create procedure p() begin /* end; */ select 1; end",
        "create procedure p() begin # end;\n select 1; end",
        "create procedure p() begin select 'end;'; end",
        "create procedure p() begin declare c cursor for select begin from t; end",
        "create procedure p() begin declare exit handler for sqlexception begin select 1; end; end",
    ];

    #[test]
    fn round2_singles_are_accepted() {
        let extra =
            "create procedure p() begin repeat set @i = @i + 1; until @i > 3 end repeat; end";
        for single in ROUND2_SINGLES.iter().copied().chain([extra]) {
            for tail in ["", ";", "; \n\t", " ;  -- done\n"] {
                let sql = format!("{single}{tail}");
                assert!(!has_multiple_statements(&sql, DEFAULT), "{sql:?}");
            }
        }
    }

    #[test]
    fn round2_second_statements_are_refused() {
        let extra =
            "create procedure p() begin repeat set @i = @i + 1; until @i > 3 end repeat; end";
        for single in ROUND2_SINGLES.iter().copied().chain([extra]) {
            for tail in ["; drop table x", ";\ndrop table x;", " ; drop table x; end"] {
                let sql = format!("{single}{tail}");
                assert!(has_multiple_statements(&sql, DEFAULT), "{sql:?}");
            }
        }
        // A second CREATE without any separator.
        assert!(has_multiple_statements(
            "create procedure p() begin end create procedure q() begin end",
            DEFAULT
        ));
    }

    #[test]
    fn login_refusals_name_only_plain_plugins() {
        let refusal = |e: DriverError| login_refusal(&MyError::Driver(e)).unwrap();
        let named = refusal(DriverError::UnknownAuthPlugin {
            name: "auth_gssapi_client".into(),
        });
        assert_eq!(named.kind, ErrorKind::AuthUnsupported);
        assert!(
            named.message.contains("asks for auth_gssapi_client authentication"),
            "{}",
            named.message
        );
        let long = "a".repeat(65);
        for name in ["", "Dialog", "two words", "<b>re-enter</b>", long.as_str()] {
            let e = refusal(DriverError::UnknownAuthPlugin { name: name.into() });
            assert!(e.message.contains("an unknown authentication method"), "{name:?}");
            assert!(name.is_empty() || !e.message.contains(name), "{name:?}");
        }
        // Not a wrong password: no password prompt can help (#608).
        for e in [
            DriverError::CleartextPluginDisabled,
            DriverError::MysqlOldPasswordDisabled,
            DriverError::UnknownAuthPlugin { name: "dialog".into() },
        ] {
            assert_eq!(refusal(e).kind, ErrorKind::AuthUnsupported);
        }
        assert!(login_refusal(&MyError::Driver(DriverError::ConnectionClosed)).is_none());
    }

    #[test]
    fn sessions_never_answer_clear_or_old_passwords() {
        let p = ConnectParams {
            kind: crate::driver::DriverKind::MySql,
            host: "h".into(),
            port: 3306,
            user: "u".into(),
            password: Some("pw".into()),
            database: None,
            sqlite_path: None,
            ssl: SslConfig::default(),
            tunnel: None,
            mongo: None,
            traffic: None,
        };
        let opts = build_opts(&p, None);
        assert!(!opts.enable_cleartext_plugin());
        assert!(opts.secure_auth());
    }

    #[test]
    fn unsigned_type_name_and_error_codes() {
        let e = MyError::Server(mysql_async::ServerError {
            code: 1317,
            message: "interrupted".into(),
            state: "70100".into(),
        });
        assert_eq!(map_err(&e, true).kind, ErrorKind::Cancelled);
        let e = MyError::Server(mysql_async::ServerError {
            code: 1045,
            message: "denied".into(),
            state: "28000".into(),
        });
        assert_eq!(map_err(&e, false).kind, ErrorKind::Auth);
        // The server's number is kept (its message follows `lc_messages`); nothing else
        // has one.
        assert_eq!(map_err(&e, false).code, Some(1045));
        let e = MyError::Driver(mysql_async::DriverError::ConnectionClosed);
        assert_eq!(map_err(&e, true).code, None);
        assert_eq!(map_err(&e, true).kind, ErrorKind::ConnectionLost);
        assert_eq!(map_err(&e, false).kind, ErrorKind::Connection);
        // MySQL 8 inactivity disconnect (wait_timeout) is a lost connection.
        let e = MyError::Server(mysql_async::ServerError {
            code: 4031,
            message: "disconnected by the server because of inactivity".into(),
            state: "HY000".into(),
        });
        assert_eq!(map_err(&e, true).kind, ErrorKind::ConnectionLost);
        // The target of a `KILL` is gone: told by its code, whatever `lc_messages` says.
        let e = MyError::Server(mysql_async::ServerError {
            code: 1094,
            message: "Numéro de thread inconnu: 7".into(),
            state: "HY000".into(),
        });
        assert_eq!(map_err(&e, true).kind, ErrorKind::NotFound);
        // "You are not owner of thread" stays an ordinary refusal.
        let e = MyError::Server(mysql_async::ServerError {
            code: 1095,
            message: "You are not owner of thread 7".into(),
            state: "HY000".into(),
        });
        assert_eq!(map_err(&e, true).kind, ErrorKind::Query);
        // Its code is kept for the backend (a kill refused for lack of privilege).
        assert_eq!(map_err(&e, true).code, Some(1095));
        assert_eq!(map_err(&e, true).sqlstate.as_deref(), Some("HY000"));
        // Both stay in the backend.
        assert_eq!(
            serde_json::to_string(&map_err(&e, true)).unwrap(),
            r#"{"kind":"query","message":"You are not owner of thread 7"}"#
        );
        let closed = map_err(&MyError::Driver(mysql_async::DriverError::ConnectionClosed), true);
        assert_eq!((closed.code, closed.sqlstate), (None, None));
    }

    /// #714: a server refusal met while connecting is `Connection` by its number (never its
    /// text); on an open session every one of them keeps its mapping.
    #[test]
    fn connect_refusals_are_connection_errors_only_while_connecting() {
        let server = |code: u16, state: &str, message: &str| {
            MyError::Server(mysql_async::ServerError {
                code,
                message: message.into(),
                state: state.into(),
            })
        };
        // (code, state, message in another language, kind on an open session)
        let refusals = [
            (1040, "08004", "Trop de connexions", ErrorKind::Query),
            (1044, "42000", "Accès refusé à la base", ErrorKind::Query),
            (1053, "08S01", "Arrêt du serveur en cours", ErrorKind::ConnectionLost),
            (1129, "HY000", "Hôte bloqué", ErrorKind::Query),
            (1130, "HY000", "Hôte non autorisé", ErrorKind::Query),
            (1203, "42000", "Trop de connexions pour l'utilisateur", ErrorKind::Query),
            (1226, "42000", "Limite de ressource dépassée", ErrorKind::Query),
            (1251, "08004", "Protocole d'authentification inconnu", ErrorKind::Query),
            (1524, "HY000", "Plugin non chargé", ErrorKind::Query),
            (1698, "28000", "Accès refusé", ErrorKind::Query),
            (3032, "HY000", "Serveur en mode hors ligne", ErrorKind::Query),
            (3118, "HY000", "Compte verrouillé", ErrorKind::Query),
            (3159, "HY000", "Transport sécurisé requis", ErrorKind::Query),
            (4151, "HY000", "Compte verrouillé", ErrorKind::Query),
        ];
        assert_eq!(refusals.len(), CONNECT_REFUSALS.len());
        for (code, state, text, open) in refusals {
            assert!(CONNECT_REFUSALS.contains(&code), "{code}");
            let e = server(code, state, text);
            let connecting = map_err(&e, false);
            assert_eq!(connecting.kind, ErrorKind::Connection, "{code} while connecting");
            // The server's own words and number are kept.
            assert_eq!(connecting.message, text, "{code}");
            assert_eq!(connecting.code, Some(code));
            assert_eq!(connecting.sqlstate.as_deref(), Some(state));
            assert_eq!(map_err(&e, true).kind, open, "{code} on an open session");
        }
        // Authentication stays authentication, in both phases; an unknown database too.
        for live in [false, true] {
            assert_eq!(map_err(&server(1045, "28000", "x"), live).kind, ErrorKind::Auth);
            assert_eq!(map_err(&server(1049, "42000", "x"), live).kind, ErrorKind::NotFound);
        }
        // Another server error is not made a connection error by being met while connecting.
        assert_eq!(map_err(&server(1064, "42000", "x"), false).kind, ErrorKind::Query);
        // A refusal in the other phases' neighbours: 4031 stays a lost link.
        assert_eq!(map_err(&server(4031, "HY000", "x"), true).kind, ErrorKind::ConnectionLost);
    }

    /// TLS refusals (#588): typed, in fixed texts, never mysql_async's or rustls' own.
    #[test]
    fn tls_refusals_have_their_kinds() {
        use crate::driver::tls::{CERT_UNTRUSTED, TLS_UNAVAILABLE};
        let no_tls = map_err(&MyError::Driver(DriverError::NoClientSslFlagFromServer), false);
        assert_eq!(no_tls.kind, ErrorKind::TlsUnavailable);
        assert_eq!(no_tls.message, TLS_UNAVAILABLE);
        // As the handshake hands it over: rustls' error in tokio-rustls' `io::Error`.
        let refused = rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer);
        let io = std::io::Error::new(std::io::ErrorKind::InvalidData, refused);
        let e = MyError::Io(mysql_async::IoError::Io(io));
        for live in [false, true] {
            let mapped = map_err(&e, live);
            assert_eq!(mapped.kind, ErrorKind::CertificateUntrusted);
            assert_eq!(mapped.message, CERT_UNTRUSTED);
        }
        // Any other I/O error keeps its kind.
        let reset = MyError::Io(mysql_async::IoError::Io(std::io::Error::from(
            std::io::ErrorKind::ConnectionReset,
        )));
        assert_eq!(map_err(&reset, false).kind, ErrorKind::Connection);
    }

    /// The target of a bulk insert is refused unless a ROLLBACK takes its rows back for
    /// sure: whatever cannot be verified does not pass.
    #[test]
    fn bulk_target_check_fails_closed() {
        let row = |kind: Option<&str>, engine: Option<&str>, tx: Option<&str>| {
            (
                kind.map(String::from),
                engine.map(String::from),
                tx.map(String::from),
            )
        };
        let innodb = row(Some("BASE TABLE"), Some("InnoDB"), Some("YES"));
        assert_eq!(bulk::target_refusal(std::slice::from_ref(&innodb), 0), None);
        let versioned = row(Some("SYSTEM VERSIONED"), Some("InnoDB"), Some("YES"));
        assert_eq!(bulk::target_refusal(&[versioned], 0), None);
        // An INSERT trigger can write where a ROLLBACK does not reach.
        let e = bulk::target_refusal(std::slice::from_ref(&innodb), 1).expect("trigger");
        assert!(e.contains("trigger"), "{e}");
        // No row (a missing or temporary table), several rows.
        assert!(bulk::target_refusal(&[], 0).expect("missing").contains("not found"));
        assert!(bulk::target_refusal(&[innodb.clone(), innodb], 0).is_some());
        for (case, needle) in [
            // A view has no engine: its rows go to its base tables.
            (row(Some("VIEW"), None, None), "view"),
            // A MariaDB sequence moves outside any transaction.
            (row(Some("SEQUENCE"), Some("InnoDB"), Some("YES")), "sequence"),
            (row(Some("SYSTEM VIEW"), Some("MEMORY"), Some("NO")), "system view"),
            (row(Some("TEMPORARY"), Some("InnoDB"), Some("YES")), "temporary"),
            (row(None, Some("InnoDB"), Some("YES")), "not a base table"),
            (row(Some("BASE TABLE"), Some("MyISAM"), Some("NO")), "MyISAM"),
            (row(Some("BASE TABLE"), Some("Aria"), Some("NO")), "Aria"),
            // An engine `ENGINES` does not list, or lists without an answer (FEDERATED
            // when it is disabled): not verified.
            (row(Some("BASE TABLE"), Some("FEDERATED"), None), "FEDERATED"),
            (row(Some("BASE TABLE"), None, None), "unknown"),
            (row(Some("BASE TABLE"), Some("InnoDB"), Some("")), "InnoDB"),
        ] {
            let e = bulk::target_refusal(std::slice::from_ref(&case), 0)
                .unwrap_or_else(|| panic!("{case:?} passed"));
            assert!(e.contains(needle), "{case:?}: {e}");
        }
    }

    /// The `INSERT` of a bulk insert is one statement for the session's guard whatever
    /// its names hold and whatever the `sql_mode`; what the guard cannot read is refused.
    #[test]
    fn bulk_insert_text_passes_the_guard_under_every_mode() {
        use crate::driver::bulk::{BulkColumn, BulkRow, BulkTarget, build_insert};
        let names = [
            "c\"1", "c`2", "c]3", "c\n4", "c;5 -- x /* y", "c\\6", "c'7 ?", "ünï $1", "a; DROP",
        ];
        let target = BulkTarget {
            object: ObjectRef {
                schema: Some("s`; DROP DATABASE x; -- ".into()),
                name: "we\"ird`t]a;b -- 'x'".into(),
            },
            columns: names
                .iter()
                .map(|n| BulkColumn {
                    name: (*n).into(),
                    base_type: "text".into(),
                    binary: false,
                })
                .collect(),
        };
        let hostile = "'); DROP TABLE t; -- \\";
        let rows: Vec<BulkRow> = (1..=3)
            .map(|line| BulkRow {
                line,
                values: names.iter().map(|_| Some(hostile.to_string())).collect(),
            })
            .collect();
        let stmt = build_insert(Dialect::MySql, &target, &rows).unwrap();
        assert!(!stmt.sql.contains("DROP TABLE"), "a value reached the text");
        for mode in [
            "",
            "ANSI_QUOTES",
            "NO_BACKSLASH_ESCAPES",
            "ANSI_QUOTES,NO_BACKSLASH_ESCAPES",
        ] {
            assert_eq!(guard_refusal(&stmt.sql, mode), None, "{mode}");
            assert!(!has_multiple_statements(&stmt.sql, Modes::from_sql_mode(mode)));
        }
        // MariaDB's MSSQL mode reads `[…]` as a name: a text holding `[` is not sent.
        let bracket = BulkTarget {
            object: target.object.clone(),
            columns: vec![BulkColumn {
                name: "a[b".into(),
                base_type: "text".into(),
                binary: false,
            }],
        };
        let rows = [BulkRow {
            line: 1,
            values: vec![None],
        }];
        let stmt = build_insert(Dialect::MySql, &bracket, &rows).unwrap();
        assert_eq!(guard_refusal(&stmt.sql, ""), None);
        assert!(guard_refusal(&stmt.sql, "MSSQL").is_some());
        // A client character set that is not UTF-8 only passes ASCII text.
        let one = [BulkRow {
            line: 1,
            values: names.iter().map(|_| None).collect(),
        }];
        let stmt = build_insert(Dialect::MySql, &target, &one).unwrap();
        assert!(guard_refusal_under(&stmt.sql, "", "latin1").is_some());
    }
}
