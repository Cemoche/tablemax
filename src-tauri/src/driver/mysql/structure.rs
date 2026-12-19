//! Structure editing on MySQL / MariaDB: `Session::ddl_context` and `Session::apply_ddl`
//! (plan `2026-12-08-tablemax-structure-editing-01.md`, Task 9). The SQL is written by
//! `ddl::mysql`, whose `MyContext` documents what binds this module.
//!
//! Refused before anything is read: a table of a system schema (`mysql`,
//! `information_schema`, `performance_schema`, `sys`), a connection whose character sets
//! are not UTF-8 (`character_set_client`, `_connection`, `_results`: the catalog text read
//! and the statement sent would be converted, `漢` coming back as `?`), and the sql_mode
//! flags under which a restated definition would not mean what the catalog says
//! ([`refused_sql_mode`]).
//!
//! **The context** is the table's `TableInfo` (the code of `table_info`) and a `MyContext`
//! read under one hold of the connection lock ([`read_dialect`]): the session's sql_mode
//! and client character set, every column as `information_schema.COLUMNS` reports it
//! (`COLUMN_TYPE` raw, never the display form of `TableInfo`, which a `MODIFY` would write
//! back), what only `SHOW CREATE TABLE` shows of a column (MySQL's `COLUMN_FORMAT` and
//! `STORAGE`, MariaDB's column `CHECK`), the SRID of geometry columns, and the indexes.
//! A column's definition is read by an allow-list ([`scan_column`]): every attribute
//! `SHOW CREATE TABLE` prints must be one the generator restates from `COLUMNS`, with the
//! same value there; anything else (an attribute this code does not know included) makes
//! the column's `MODIFY` / `CHANGE` refused ([`MyColumnDef::unsupported_attribute`]),
//! never silently dropped. Catalog text restated verbatim (the type, an expression default,
//! `ON UPDATE`) must also stay inside its place in the `ALTER` ([`fits_in_place`]).
//! `TableInfo` and the locked read must agree (columns, indexes), or the table changed
//! between them and both are read again.
//!
//! **The commit** holds the connection lock from its first check to its last statement
//! ([`MySession::structure_apply`]):
//! 1. the session state is read again: the sql_mode and client character set must be the
//!    context's (the literals of the `ALTER` were escaped for them: under another
//!    `NO_BACKSLASH_ESCAPES` a `\'` ends a string early inside the one statement, which no
//!    single-statement guard can see), not MariaDB's `MSSQL`, autocommit on; then each
//!    statement passes the session guard (`refusal`: client character set, dollar quotes,
//!    exactly one statement) and the plan's own shape ([`shape_refusal`]): an `ALTER TABLE`
//!    of the context's table and nothing else, made only of the clauses `ddl::mysql::plan`
//!    writes, naming only that table's columns and indexes, with no comment and no option
//!    the plan never writes — nothing is sent otherwise;
//! 2. `SET SESSION lock_wait_timeout = <ddl::ddl_lock_timeout_secs>` bounds the wait for
//!    the table's metadata lock; the session's own value is restored on every path, and a
//!    session where that fails is dropped as lost. The OK packet of that `SET` says whether
//!    a transaction is open (`SERVER_STATUS_IN_TRANS`, both servers, no privilege needed,
//!    unlike `information_schema.INNODB_TRX`): an `ALTER` would commit it, so the commit is
//!    refused;
//! 3. the context is read again and must equal the one the plan was written from: a
//!    `MODIFY` restates whole definitions, so a stale one would silently undo what another
//!    connection changed meanwhile. **What is left open**: nothing holds the definition
//!    between that read and the `ALTER` taking its metadata lock. When another
//!    connection's DDL is already queued on the table (waiting behind a transaction that
//!    read it), the read is not blocked by that pending exclusive lock and passes; our
//!    `ALTER` queues behind the other one and, once that one has run, restates the
//!    definitions read before it: the other change is reverted, and the outcome says
//!    applied, with no warning. Closing it needs `LOCK TABLES … WRITE` around the read and
//!    the `ALTER` (it commits implicitly and blocks every reader of the table for the whole
//!    `ALTER`): left to the owner, a gate before the capability is turned on;
//! 4. the statements: one `ALTER TABLE` at step 1 (atomic on InnoDB). A server error is an
//!    outcome that is not applied; a metadata lock wait past the bound is [`TABLE_IN_USE`];
//!    a `KILL QUERY` (Cancel) rolls the `ALTER` back, which is checked by reading the table
//!    again (`Cancelled`, or an unknown outcome when it cannot be confirmed); a lost
//!    connection leaves the outcome unknown (`Err(ConnectionLost)`). A plan of several
//!    statements must carry `DdlNote::NonTransactional`; statement k failing after k
//!    applied is the outcome `{ applied: false, failed_index: k, committed: k }`. The
//!    user's Cancel (`StatementCancel`, which a `KILL QUERY` landing between two statements
//!    does not stop) is checked before each step: nothing more is sent, `Cancelled`
//!    before the first statement, else that same not-applied outcome. The `ALTER` names no
//!    `ALGORITHM` or `LOCK`: their defaults already take the most concurrent algorithm and
//!    the least restrictive lock the server supports for the operation, while an explicit
//!    `LOCK=NONE` refuses the whole statement where it is not supported (tables of other
//!    engines than InnoDB, a column type change, which needs a copy, on most servers),
//!    which the context cannot tell; the preview says instead what may copy or lock the
//!    table (`ddl::mysql::plan`). A metadata lock wait is bounded by `lock_wait_timeout`;
//!    the `ALTER` itself has no time bound: it runs until it ends or is cancelled.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::Ordering;

use mysql_async::consts::StatusFlags;
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Error as MyError, Row};

use super::{
    Inner, Modes, MySession, Tok, absorb_reread, drop_on, extra_generated, extra_has, from_rows,
    lex, map_err, refusal, retry, unsafe_client_charset,
};
use crate::driver::ddl::mysql::{MyColumnDef, MyContext, unquote_mariadb_default};
use crate::driver::ddl::{
    self, DDL_TX_OPEN, DdlContext, DdlNote, DdlPlan, DialectContext, STRUCTURE_CHANGED,
    StructureOutcome, TableAction,
};
use crate::driver::cancel::StatementCancel;
use crate::driver::meta::TableInfo;
use crate::driver::sql::{qualified, quote_ident};
use crate::driver::{Dialect, ObjectKind, ObjectRef, Session};
use crate::error::{AppError, AppResult, ErrorKind};

/// A commit whose wait for the table's metadata lock ran past `ddl::ddl_lock_timeout_secs`
/// (server error 1205): another connection uses the table (an open transaction that read
/// it, a long query, a backup). Nothing changed.
pub const TABLE_IN_USE: &str = "the table is in use by another connection and was not released \
     in time: nothing was changed";
/// [`TABLE_IN_USE`] for a later statement of a plan of several: the earlier ones stayed.
const TABLE_IN_USE_PARTIAL: &str = "the table is in use by another connection and was not \
     released in time: the statements before this one stayed applied";
/// The table could not be read again right before the `ALTER` (a lock held by another
/// connection, a privilege): nothing was sent.
const TABLE_UNREADABLE: &str =
    "the table could not be read again before the change: nothing was run";
/// A table of `mysql`, `information_schema`, `performance_schema` or `sys`.
pub const DDL_SYSTEM_TABLE: &str = "the structure of a system table cannot be changed";
/// A character set of the connection is not UTF-8: the catalog text read for the plan (a
/// comment, an enum value, a default) and the statement sent back would be converted, and
/// `漢` would come back as `?`.
pub const NOT_UTF8: &str = "the connection's character sets are not UTF-8: structure changes \
     are not supported (SET NAMES utf8mb4)";
/// `autocommit = 0` on the session: the `ALTER` would commit the work in progress.
pub const AUTOCOMMIT_OFF: &str = "autocommit is off on this connection and an ALTER TABLE \
     would commit the work in progress: nothing was run";
/// MariaDB's `MSSQL` sql_mode reads `[…]` as a name, which the guards do not model.
pub const MSSQL_MODE: &str = "sql_mode MSSQL: structure changes are not supported in this mode";
/// MariaDB's `EMPTY_STRING_IS_NULL`: a restated `DEFAULT ''` would become `DEFAULT NULL`.
pub const EMPTY_STRING_MODE: &str = "sql_mode EMPTY_STRING_IS_NULL: a restated empty default \
     would become NULL, structure changes are not supported in this mode";
const TYPE_NAMES_MODE: &str = "sql_mode ORACLE or MAXDB: some type names read differently, \
     structure changes are not supported in this mode";
const SHOW_OPTIONS_MODE: &str = "sql_mode NO_FIELD_OPTIONS, NO_KEY_OPTIONS or NO_TABLE_OPTIONS: \
     table definitions are shown without some attributes, structure changes are not supported \
     in this mode";
/// A `KILL QUERY` interrupted the `ALTER` and the table could not be read back.
const CANCEL_UNREAD: &str = "the structure change was interrupted and the table could not be \
     read back: it may or may not have changed";
/// A `KILL QUERY` interrupted the `ALTER` and the table read back is not the one it started
/// from: the change, or someone else's, went through.
const CANCEL_CHANGED: &str = "the structure change was interrupted but the table is no longer \
     as it was: the change may have been applied, reload the table to check";
const STATE_UNKNOWN: &str = "session state could not be verified: reconnect";
/// The table changed between the two reads of one `ddl_context` (twice in a row).
const READ_RACE: &str = "the table changed while it was read: try again";
const NOT_A_TABLE: &str = "only a table can be altered";
const NO_DATABASE: &str = "no database selected";
/// A plan this driver cannot run as it says (all or nothing, a SQLite rebuild).
const NOT_A_MYSQL_PLAN: &str = "this plan cannot run on MySQL / MariaDB: DDL is not transactional";
/// Several statements that do not say they are not all or nothing.
const SEVERAL_STATEMENTS: &str =
    "a structure commit of several statements must be marked as not all or nothing";
/// The longest server message an outcome keeps (the servers cut theirs at 512 bytes).
const MAX_ERROR_CHARS: usize = 512;

// Why a column's MODIFY / CHANGE is refused (`MyColumnDef::unsupported_attribute`, shown
// as "column "c" has <reason> and cannot be modified yet"). Fixed texts: nothing read from
// the catalog is echoed.
const UNREAD: &str = "a definition that could not be read";
const OTHER: &str = "an attribute that cannot be restated yet";
const UNSAFE_TEXT: &str = "a type or default that cannot be restated safely";
const UNREAD_DEFAULT: &str = "a default that could not be read";
const UNREAD_SRID: &str = "a spatial reference that could not be read";

const STATE_SQL: &str = "SELECT @@SESSION.sql_mode, @@SESSION.character_set_client, \
     @@SESSION.character_set_connection, @@SESSION.character_set_results, \
     @@SESSION.autocommit, @@SESSION.lock_wait_timeout LIMIT 1";

/// The schemas of the servers themselves (ASCII case-insensitive).
const SYSTEM_SCHEMAS: [&str; 4] = ["mysql", "information_schema", "performance_schema", "sys"];

/// The character sets a structure commit accepts for `character_set_client` and
/// `character_set_connection` (and `character_set_results`, which may also be NULL: no
/// conversion).
const UTF8_CHARSETS: [&str; 3] = ["utf8mb4", "utf8mb3", "utf8"];

const STATISTICS_SQL: &str = "SELECT CAST(INDEX_NAME AS CHAR), CAST(NON_UNIQUE AS SIGNED), \
     CAST(COLUMN_NAME AS CHAR) FROM information_schema.STATISTICS \
     WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY INDEX_NAME, SEQ_IN_INDEX";

const GEOMETRY_SQL: &str = "SELECT CAST(G_GEOMETRY_COLUMN AS CHAR), CAST(SRID AS SIGNED) \
     FROM information_schema.GEOMETRY_COLUMNS WHERE G_TABLE_SCHEMA = ? AND G_TABLE_NAME = ?";

const GEOMETRY_TYPES: [&str; 8] = [
    "geometry",
    "point",
    "linestring",
    "polygon",
    "multipoint",
    "multilinestring",
    "multipolygon",
    "geometrycollection",
];

/// The session settings a plan depends on, read under the connection lock.
#[derive(Debug, Clone)]
struct SessionState {
    sql_mode: String,
    client_charset: String,
    connection_charset: String,
    /// `None`: NULL, results sent without conversion.
    results_charset: Option<String>,
    autocommit: bool,
    /// The session's own value, restored after the commit.
    lock_wait_timeout: u64,
}

impl SessionState {
    /// Why a structure change is refused under this state, if it is: a character set that is
    /// not UTF-8 (the catalog text read and the statement sent would be converted), or a
    /// sql_mode flag under which a restated definition would not mean what the catalog says
    /// ([`refused_sql_mode`]).
    fn refusal(&self) -> Option<&'static str> {
        let utf8 = |cs: &str| UTF8_CHARSETS.iter().any(|u| cs.trim().eq_ignore_ascii_case(u));
        if !utf8(&self.client_charset)
            || !utf8(&self.connection_charset)
            || !self.results_charset.as_deref().is_none_or(utf8)
        {
            return Some(NOT_UTF8);
        }
        refused_sql_mode(&self.sql_mode)
    }

    /// What the session guard keeps of it (see `absorb_reread`).
    fn guard_state(&self) -> (Modes, Option<String>) {
        (
            Modes::from_sql_mode(&self.sql_mode),
            unsafe_client_charset(Some(&self.client_charset)),
        )
    }
}

/// Each index of the table by exact name: unique, and its parts in order (`None`: an
/// expression).
type Shape = BTreeMap<String, (bool, Vec<Option<String>>)>;

/// What one read under the lock returns.
struct DialectRead {
    my: MyContext,
    shape: Shape,
}

/// How [`read_dialect`] reads: the server, the table, the session's guard state.
struct Reader<'a> {
    mariadb: bool,
    version: (u32, u32, u32),
    target: &'a ObjectRef,
    modes: Modes,
    unsafe_charset: Option<&'a str>,
}

fn invalid(message: &str) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

fn cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "query cancelled")
}

fn not_applied(index: usize, committed: usize, error: AppError) -> StructureOutcome {
    StructureOutcome {
        applied: false,
        failed_index: Some(index),
        error: Some(error),
        committed,
    }
}

/// A server error as an outcome shows it: its kind, its message cut at
/// [`MAX_ERROR_CHARS`].
fn bounded(e: AppError) -> AppError {
    if e.message.chars().count() <= MAX_ERROR_CHARS {
        return e;
    }
    let mut message: String = e.message.chars().take(MAX_ERROR_CHARS).collect();
    message.push('…');
    AppError::new(e.kind, message)
}

/// `(major, minor, patch)` of `VERSION()` (`8.4.3`, `11.4.4-MariaDB-ubu2404`); zeros when
/// it does not read (the generator then restates a rename, which every server takes).
fn version_of(v: &str) -> (u32, u32, u32) {
    let mut parts = v.split('.').map(|p| {
        p.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse::<u32>()
            .ok()
    });
    match (
        parts.next().flatten(),
        parts.next().flatten(),
        parts.next().flatten(),
    ) {
        (Some(a), Some(b), Some(c)) => (a, b, c),
        _ => (0, 0, 0),
    }
}

/// The sql_mode has `STRICT_TRANS_TABLES` or `STRICT_ALL_TABLES`.
fn is_strict(sql_mode: &str) -> bool {
    sql_mode.split(',').map(str::trim).any(|m| {
        m.eq_ignore_ascii_case("STRICT_TRANS_TABLES") || m.eq_ignore_ascii_case("STRICT_ALL_TABLES")
    })
}

/// Why a structure change is refused under `sql_mode`, if it is: MariaDB's `MSSQL` (`[…]`
/// quotes a name, which the guards do not model); `EMPTY_STRING_IS_NULL` (a restated
/// `DEFAULT ''` would become `DEFAULT NULL`); `ORACLE` and `MAXDB` (they read some type
/// names differently, so a restated type would change); `NO_FIELD_OPTIONS`,
/// `NO_KEY_OPTIONS`, `NO_TABLE_OPTIONS` (`SHOW CREATE TABLE` then leaves attributes out, and
/// the definitions are checked against it).
fn refused_sql_mode(sql_mode: &str) -> Option<&'static str> {
    let has = |flag: &str| sql_mode.split(',').any(|m| m.trim().eq_ignore_ascii_case(flag));
    if has("MSSQL") {
        Some(MSSQL_MODE)
    } else if has("EMPTY_STRING_IS_NULL") {
        Some(EMPTY_STRING_MODE)
    } else if has("ORACLE") || has("MAXDB") {
        Some(TYPE_NAMES_MODE)
    } else if has("NO_FIELD_OPTIONS") || has("NO_KEY_OPTIONS") || has("NO_TABLE_OPTIONS") {
        Some(SHOW_OPTIONS_MODE)
    } else {
        None
    }
}

/// A table of a system schema ([`SYSTEM_SCHEMAS`]).
fn is_system_schema(schema: Option<&str>) -> bool {
    schema.is_some_and(|s| SYSTEM_SCHEMAS.iter().any(|x| s.eq_ignore_ascii_case(x)))
}

/// The table with its database (`table_info` always names it).
fn target_of(info: &TableInfo) -> AppResult<ObjectRef> {
    match &info.object.schema {
        Some(db) => Ok(ObjectRef {
            schema: Some(db.clone()),
            name: info.object.name.clone(),
        }),
        None => Err(invalid(NO_DATABASE)),
    }
}

/// What this driver runs: not all or nothing, no SQLite rebuild, and several statements
/// only when the plan says they are not all or nothing.
fn check_plan(plan: &DdlPlan) -> AppResult<()> {
    if plan.statements.is_empty() {
        return Err(invalid("nothing to change"));
    }
    if plan.transactional || plan.rebuild {
        return Err(invalid(NOT_A_MYSQL_PLAN));
    }
    if plan.statements.len() > 1 && !plan.notes.contains(&DdlNote::NonTransactional) {
        return Err(invalid(SEVERAL_STATEMENTS));
    }
    Ok(())
}

/// `info` (read by `table_info`) and the locked read describe the same table: column names
/// in order with their nullability and generation, and the same indexes.
fn agrees(info: &TableInfo, my: &MyContext, shape: &Shape) -> bool {
    info.columns.len() == my.columns.len()
        && info
            .columns
            .iter()
            .zip(&my.columns)
            .all(|(c, d)| c.name == d.name && c.nullable == d.nullable && c.generated == d.generated)
        && shape.len() == info.indexes.len()
        && info.indexes.iter().all(|ix| {
            shape.get(&ix.name).is_some_and(|(unique, parts)| {
                *unique == ix.unique
                    && parts.len() == ix.columns.len()
                    && parts.iter().zip(&ix.columns).all(|(p, c)| match p {
                        Some(p) => p == c,
                        // An expression part: `TableInfo` shows it in parentheses.
                        None => c.starts_with('('),
                    })
            })
        })
}

/// Whether catalog text restated verbatim (a type, an expression default, `ON UPDATE`)
/// stays in its place inside the `ALTER`, read by the driver's own lexer with the session's
/// modes, executable comments read both ways: quotes closed, parentheses balanced, no `,`
/// outside them, no `;`, no comment running to the end of the line, no NUL. The server
/// writes these texts, but a definition it prints in a way that does not read back (or a
/// crafted one) must not add or swallow a clause of the `ALTER`.
fn fits_in_place(text: &str, modes: Modes) -> bool {
    if text.is_empty() || text.contains('\0') {
        return false;
    }
    let probe = format!("{text} ;");
    [false, true].into_iter().all(|exec_as_comment| {
        let lexed = lex(&probe, modes, exec_as_comment);
        if lexed.untrusted {
            return false;
        }
        let Some((last, body)) = lexed.toks.split_last() else {
            return false;
        };
        if *last != Tok::Punct(b';') {
            return false;
        }
        let mut depth = 0usize;
        for t in body {
            match t {
                Tok::Punct(b'(') => depth += 1,
                Tok::Punct(b')') => match depth.checked_sub(1) {
                    Some(d) => depth = d,
                    None => return false,
                },
                Tok::Punct(b',') if depth == 0 => return false,
                Tok::Punct(b';') => return false,
                _ => {}
            }
        }
        depth == 0
    })
}

/// MySQL's `COLUMN_DEFAULT` of an expression (`DEFAULT_GENERATED`) escapes the text with
/// backslashes (`concat(_utf8mb4\'a\\\'\')` for `concat(_utf8mb4'a\'')`): `\\` and `\'`
/// read back; any other escape is not expected and reads as `None`.
fn unescape_mysql_expression(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next()? {
                e @ ('\\' | '\'') => out.push(e),
                _ => return None,
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// The default of a column for [`MyColumnDef::default`], from `COLUMN_DEFAULT` (`raw`,
/// `None` for SQL NULL): `(default, is_expression)`, or why it cannot be restated.
///
/// MariaDB writes an SQL expression: `NULL` (explicit or implicit DEFAULT NULL, which
/// nothing restated means too) is no default, a single quoted literal is its value,
/// anything else an expression.
/// MySQL writes a literal's raw value, an expression only with `DEFAULT_GENERATED` in
/// `EXTRA` (escaped, see [`unescape_mysql_expression`]), a BIT default as `b'…'` and a
/// BINARY / VARBINARY one as `0x…` (both restated bare).
fn catalog_default(
    raw: Option<String>,
    data_type: &str,
    extra: &str,
    mariadb: bool,
) -> Result<(Option<String>, bool), &'static str> {
    let Some(raw) = raw else {
        return Ok((None, false));
    };
    if mariadb {
        // Every nullable column without a default reads `NULL`: restated, `DEFAULT NULL`
        // would make the column's change to NOT NULL fail.
        if raw.eq_ignore_ascii_case("NULL") {
            return Ok((None, false));
        }
        if raw.starts_with('\'')
            && let Some(literal) = unquote_mariadb_default(&raw)
        {
            return Ok((Some(literal), false));
        }
        return Ok((Some(raw), true));
    }
    if extra_has(extra, "DEFAULT_GENERATED") {
        return unescape_mysql_expression(&raw)
            .map(|e| (Some(e), true))
            .ok_or(UNREAD_DEFAULT);
    }
    let ty = data_type.to_ascii_lowercase();
    if ty == "bit" && raw.starts_with("b'") {
        return Ok((Some(raw), true));
    }
    if matches!(ty.as_str(), "binary" | "varbinary") && !raw.is_empty() {
        let hex = raw
            .strip_prefix("0x")
            .is_some_and(|h| !h.is_empty() && h.chars().all(|c| c.is_ascii_hexdigit()));
        return if hex {
            Ok((Some(raw), true))
        } else {
            Err(UNREAD_DEFAULT)
        };
    }
    Ok((Some(raw), false))
}

/// The `ON UPDATE` expression of `EXTRA` (`DEFAULT_GENERATED on update CURRENT_TIMESTAMP(3)`,
/// MariaDB's `on update current_timestamp()`).
fn on_update_of(extra: &str) -> Option<String> {
    const KEY: &str = "on update ";
    let at = extra.to_ascii_lowercase().find(KEY)?;
    let expr: String = extra[at + KEY.len()..]
        .trim_start()
        .chars()
        .take_while(|c| !c.is_whitespace())
        .collect();
    (!expr.is_empty()).then_some(expr)
}

// ---- What `apply_ddl` runs: only what `ddl::mysql::plan` writes for the context's table ----

/// A statement that is not one `ALTER TABLE` of the context's table made of the clauses
/// `ddl::mysql::plan` writes (`apply_ddl` is a second line of defence: the manager plans on
/// the backend, but nothing here relies on it).
pub const NOT_THIS_TABLE: &str = "a structure commit may only alter the table it was planned for";
const UNKNOWN_CLAUSE: &str = "a structure commit holds a clause the plan never writes";
const OPTION_REFUSED: &str = "a structure commit holds an option the plan never writes";
const COMMENT_REFUSED: &str = "a structure commit cannot hold a comment";
const UNREADABLE: &str = "a structure commit that does not read as one statement";

/// The one executable comment the plan writes: MariaDB's `COMPRESSED`, inside a restated
/// `COLUMN_TYPE` (`blob /*M!100301 COMPRESSED*/`), byte for byte.
const COMPRESSED_MARKER: &[u8] = b"/*M!100301 COMPRESSED*/";

/// Words that may follow a column definition inside its clause without a comma (position,
/// keys, references, partitioning, table options) and that the plan never writes there:
/// typed types and defaults are single expressions, so one of these at the top level of a
/// definition came from elsewhere.
const DEFINITION_DENIED: [&str; 26] = [
    "FIRST",
    "AFTER",
    "REFERENCES",
    "FOREIGN",
    "CONSTRAINT",
    "PRIMARY",
    "UNIQUE",
    "KEY",
    "PARTITION",
    "PARTITIONS",
    "REMOVE",
    "ALGORITHM",
    "LOCK",
    "FORCE",
    "VALIDATION",
    "ENGINE",
    "ENGINE_ATTRIBUTE",
    "SECONDARY_ENGINE",
    "SECONDARY_ENGINE_ATTRIBUTE",
    "STORAGE",
    "COLUMN_FORMAT",
    "ORDER",
    "CONVERT",
    "DISCARD",
    "IMPORT",
    "TABLESPACE",
];

/// `text` split at its top-level commas, under the session's quoting rules: each piece and
/// the words it has outside quotes and parentheses (uppercased). `Err` for a comment of
/// any kind outside quotes (but [`COMPRESSED_MARKER`]), a `;`, a NUL, a quote that does
/// not end or parentheses that do not balance.
fn top_level(text: &str, modes: Modes) -> Result<Vec<(&str, Vec<String>)>, &'static str> {
    let b = text.as_bytes();
    let n = b.len();
    let is_word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80;
    let mut out = Vec::new();
    let mut words = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    let mut i = 0;
    while i < n {
        let c = b[i];
        match c {
            b'\'' | b'"' | b'`' => {
                let escapes = modes.backslash_escapes && c != b'`' && !(c == b'"' && modes.ansi_quotes);
                i += 1;
                loop {
                    if i >= n {
                        return Err(UNREADABLE);
                    }
                    if b[i] == b'\\' && escapes {
                        i += 2;
                    } else if b[i] == c {
                        if b.get(i + 1) == Some(&c) {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            b'/' if b[i..].starts_with(b"/*") => {
                if !b[i..].starts_with(COMPRESSED_MARKER) {
                    return Err(COMMENT_REFUSED);
                }
                i += COMPRESSED_MARKER.len();
            }
            b'#' => return Err(COMMENT_REFUSED),
            b'-' if b[i..].starts_with(b"--")
                && b
                    .get(i + 2)
                    .is_none_or(|x| x.is_ascii_whitespace() || x.is_ascii_control()) =>
            {
                return Err(COMMENT_REFUSED);
            }
            b';' | b'\0' => return Err(UNREADABLE),
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.checked_sub(1).ok_or(UNREADABLE)?;
                i += 1;
            }
            b',' if depth == 0 => {
                out.push((&text[start..i], std::mem::take(&mut words)));
                i += 1;
                start = i;
            }
            _ if is_word(c) => {
                let from = i;
                while i < n && is_word(b[i]) {
                    i += 1;
                }
                if depth == 0 {
                    words.push(text[from..i].to_ascii_uppercase());
                }
            }
            _ => i += 1,
        }
    }
    if depth != 0 {
        return Err(UNREADABLE);
    }
    out.push((&text[start..], words));
    Ok(out)
}

/// The backtick-quoted name `s` starts with (`` `a``b` ``) and what follows it.
fn quoted_name(s: &str) -> Option<(&str, &str)> {
    let b = s.as_bytes();
    if b.first() != Some(&b'`') {
        return None;
    }
    let mut i = 1;
    loop {
        match *b.get(i)? {
            b'`' if b.get(i + 1) == Some(&b'`') => i += 2,
            b'`' => return Some((&s[..=i], &s[i + 1..])),
            _ => i += 1,
        }
    }
}

/// The quoted name `r` starts with when it is one of `info`'s columns, and what follows.
fn known_column<'a>(r: &'a str, info: &TableInfo) -> Option<(&'a str, &'a str)> {
    quoted_name(r)
        .filter(|(q, _)| info.columns.iter().any(|c| quote_ident(Dialect::MySql, &c.name) == *q))
}

/// `s` is backtick-quoted names separated by `, ` (an index's columns as the plan writes
/// them; a name may hold `, ` itself).
fn names_list(s: &str) -> bool {
    let mut rest = s;
    loop {
        let Some((_, after)) = quoted_name(rest) else {
            return false;
        };
        if after.is_empty() {
            return true;
        }
        match after.strip_prefix(", ") {
            Some(next) => rest = next,
            None => return false,
        }
    }
}

/// `s` is exactly one backtick-quoted name.
fn only_a_name(s: &str) -> bool {
    quoted_name(s).is_some_and(|(_, rest)| rest.is_empty())
}

/// Why `sql` must not run as part of a structure commit of `info`'s table, if it must not:
/// it must be `ALTER TABLE <the table> ` followed by clauses `ddl::mysql::plan` writes, each
/// naming only that table's columns and indexes (dropped, renamed, modified) or new ones
/// (added), its column definitions free of a comment or an option the plan never writes,
/// and at most one `RENAME TO` the same database.
fn shape_refusal(sql: &str, info: &TableInfo, modes: Modes) -> Option<&'static str> {
    let head = format!("ALTER TABLE {} ", qualified(Dialect::MySql, &info.object));
    let Some(rest) = sql.strip_prefix(&head) else {
        return Some(NOT_THIS_TABLE);
    };
    let clauses = match top_level(rest, modes) {
        Ok(clauses) => clauses,
        Err(why) => return Some(why),
    };
    let mut renamed = false;
    clauses.iter().find_map(|(clause, words)| {
        clause_refusal(clause.trim_start(), words, info, &mut renamed)
    })
}

/// One clause of [`shape_refusal`]; `words`: its top-level words.
fn clause_refusal(
    clause: &str,
    words: &[String],
    info: &TableInfo,
    renamed: &mut bool,
) -> Option<&'static str> {
    let ident = |name: &str| quote_ident(Dialect::MySql, name);
    if let Some(r) = clause.strip_prefix("DROP INDEX ") {
        let known = info.indexes.iter().any(|i| !i.primary && ident(&i.name) == r);
        return (!known).then_some(NOT_THIS_TABLE);
    }
    if let Some(r) = clause.strip_prefix("DROP COLUMN ") {
        let known = info.columns.iter().any(|c| ident(&c.name) == r);
        return (!known).then_some(NOT_THIS_TABLE);
    }
    if let Some(r) = clause.strip_prefix("RENAME COLUMN ") {
        let Some((_, rest)) = known_column(r, info) else {
            return Some(NOT_THIS_TABLE);
        };
        let ok = rest.strip_prefix(" TO ").is_some_and(only_a_name);
        return (!ok).then_some(UNKNOWN_CLAUSE);
    }
    if let Some(r) = clause.strip_prefix("MODIFY COLUMN ") {
        let Some((old, rest)) = known_column(r, info) else {
            return Some(NOT_THIS_TABLE);
        };
        return match rest.strip_prefix(' ') {
            Some(definition) => definition_refusal(definition, words, Some(old)),
            None => Some(UNKNOWN_CLAUSE),
        };
    }
    if let Some(r) = clause.strip_prefix("CHANGE COLUMN ") {
        let Some((_, rest)) = known_column(r, info) else {
            return Some(NOT_THIS_TABLE);
        };
        let Some(r) = rest.strip_prefix(' ') else {
            return Some(UNKNOWN_CLAUSE);
        };
        return match quoted_name(r) {
            Some((new, rest)) => match rest.strip_prefix(' ') {
                Some(definition) => definition_refusal(definition, words, Some(new)),
                None => Some(UNKNOWN_CLAUSE),
            },
            None => Some(UNKNOWN_CLAUSE),
        };
    }
    if let Some(r) = clause.strip_prefix("ADD COLUMN ") {
        return match quoted_name(r).and_then(|(_, rest)| rest.strip_prefix(' ')) {
            Some(definition) => definition_refusal(definition, words, None),
            None => Some(UNKNOWN_CLAUSE),
        };
    }
    if let Some(r) = clause
        .strip_prefix("ADD UNIQUE INDEX ")
        .or_else(|| clause.strip_prefix("ADD INDEX "))
    {
        let ok = quoted_name(r)
            .and_then(|(_, rest)| rest.strip_prefix(" ("))
            .and_then(|rest| rest.strip_suffix(')'))
            .is_some_and(names_list);
        return (!ok).then_some(UNKNOWN_CLAUSE);
    }
    if let Some(r) = clause.strip_prefix("RENAME TO ") {
        let same_database = info
            .object
            .schema
            .as_deref()
            .map(|db| format!("{}.", ident(db)))
            .and_then(|db| r.strip_prefix(db.as_str()).map(only_a_name));
        if *renamed || same_database != Some(true) {
            return Some(NOT_THIS_TABLE);
        }
        *renamed = true;
        return None;
    }
    Some(UNKNOWN_CLAUSE)
}

/// Whether a top-level word of a column definition is an option the plan never writes
/// there: the one rule of [`definition_refusal`] (commit) and of [`fragment_refusal`]
/// (preview).
fn denied_word(word: &str) -> bool {
    DEFINITION_DENIED.contains(&word)
}

/// What [`shape_refusal`] would refuse in `text` as a typed type or default: a top-level
/// word of [`DEFINITION_DENIED`], or a `CHECK` (the plan writes `NULL` / `NOT NULL` after
/// a typed type and more after a default, so the one `CHECK` [`definition_refusal`] takes,
/// last in the definition, can never come from a fragment). Read under every sql_mode
/// quoting the session may have, since the fragment check does not know it; `ddl::fragment`
/// asks it, so a preview refuses what the commit would (#606).
pub(crate) fn fragment_refusal(text: &str) -> Option<&'static str> {
    for mode in ["", "NO_BACKSLASH_ESCAPES", "ANSI_QUOTES", "ANSI_QUOTES,NO_BACKSLASH_ESCAPES"] {
        let clauses = match top_level(text, Modes::from_sql_mode(mode)) {
            Ok(clauses) => clauses,
            Err(why) => return Some(why),
        };
        let refused = clauses
            .iter()
            .flat_map(|(_, words)| words)
            .any(|w| denied_word(w) || w == "CHECK");
        if refused {
            return Some(OPTION_REFUSED);
        }
    }
    None
}

/// A column definition the plan writes: no top-level word of [`DEFINITION_DENIED`], and a
/// `CHECK` only as MariaDB's JSON check of the column itself, last (`column`: its final
/// quoted name; an added column gets none).
fn definition_refusal(
    definition: &str,
    words: &[String],
    column: Option<&str>,
) -> Option<&'static str> {
    if definition.is_empty() || words.iter().any(|w| denied_word(w)) {
        return Some(OPTION_REFUSED);
    }
    let checks = words.iter().filter(|w| *w == "CHECK").count();
    let json = column.is_some_and(|c| definition.ends_with(&format!(" CHECK (json_valid({c}))")));
    match checks {
        0 => None,
        1 if json => None,
        _ => Some(OPTION_REFUSED),
    }
}

// ---- Reading a column's definition in `SHOW CREATE TABLE` ----

/// One token of a `SHOW CREATE TABLE` text.
#[derive(Debug, Clone, PartialEq)]
enum Part {
    /// Letters, digits, `_`, `$`, `.` and non-ASCII characters: keywords, names, numbers.
    Word(String),
    /// A quoted name (`` `a``b` ``, `"a"` under `ANSI_QUOTES`), unquoted.
    Name(String),
    /// A string literal.
    Str,
    Open,
    Close,
    Comma,
    Punct(char),
    /// A plain comment (`/* … */`, `-- …`, `# …`).
    Comment,
}

/// A [`Part`] and the bytes it covers.
#[derive(Debug)]
struct Lexeme {
    part: Part,
    start: usize,
    end: usize,
}

/// The tokens of `text` as `SHOW CREATE TABLE` prints it: strings always with backslash
/// escapes (both servers double a `\` whatever the sql_mode), `"…"` a name under
/// `ANSI_QUOTES`; executable comments (`/*!80023 INVISIBLE */`, `/*M!100301 COMPRESSED*/`)
/// read as their content. `None` when a quote or comment does not end, or executable
/// comments nest.
fn lexemes(text: &str, ansi_quotes: bool) -> Option<Vec<Lexeme>> {
    let b = text.as_bytes();
    let n = b.len();
    let mut out = Vec::new();
    let mut i = 0;
    let mut in_exec = false;
    let is_word = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'.') || c >= 0x80;
    let push = |out: &mut Vec<Lexeme>, part, start, end| out.push(Lexeme { part, start, end });
    while i < n {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if in_exec && b[i..].starts_with(b"*/") {
            in_exec = false;
            i += 2;
            continue;
        }
        if b[i..].starts_with(b"/*") {
            let opener = if b[i..].starts_with(b"/*!") {
                3
            } else if b[i..].starts_with(b"/*M!") {
                4
            } else {
                0
            };
            if opener > 0 {
                if in_exec {
                    return None;
                }
                in_exec = true;
                i += opener;
                while i < n && b[i].is_ascii_digit() {
                    i += 1;
                }
                continue;
            }
            let end = b[i + 2..].windows(2).position(|w| w == b"*/")? + i + 4;
            push(&mut out, Part::Comment, i, end);
            i = end;
            continue;
        }
        if c == b'#' || b[i..].starts_with(b"-- ") {
            let start = i;
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            push(&mut out, Part::Comment, start, i);
            continue;
        }
        let start = i;
        match c {
            b'\'' | b'"' | b'`' => {
                let name = c == b'`' || (c == b'"' && ansi_quotes);
                let mut value = Vec::new();
                i += 1;
                loop {
                    let x = *b.get(i)?;
                    if x == b'\\' && !name {
                        value.push(x);
                        value.push(*b.get(i + 1)?);
                        i += 2;
                    } else if x == c {
                        if b.get(i + 1) == Some(&c) {
                            value.push(c);
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        value.push(x);
                        i += 1;
                    }
                }
                let part = if name {
                    Part::Name(String::from_utf8(value).ok()?)
                } else {
                    Part::Str
                };
                push(&mut out, part, start, i);
            }
            b'(' => {
                i += 1;
                push(&mut out, Part::Open, start, i);
            }
            b')' => {
                i += 1;
                push(&mut out, Part::Close, start, i);
            }
            b',' => {
                i += 1;
                push(&mut out, Part::Comma, start, i);
            }
            _ if is_word(c) => {
                while i < n && is_word(b[i]) {
                    i += 1;
                }
                // Word bytes are ASCII or whole UTF-8 sequences: on char boundaries.
                push(&mut out, Part::Word(text[start..i].to_string()), start, i);
            }
            _ => {
                i += 1;
                push(&mut out, Part::Punct(c as char), start, i);
            }
        }
    }
    (!in_exec).then_some(out)
}

/// What starts a table element that is not a column.
const KEY_WORDS: [&str; 11] = [
    "PRIMARY",
    "KEY",
    "UNIQUE",
    "INDEX",
    "FULLTEXT",
    "SPATIAL",
    "CONSTRAINT",
    "CHECK",
    "FOREIGN",
    "PERIOD",
    "VECTOR",
];

/// The definition of each column in a `CREATE TABLE` text: name → byte range of what
/// follows the name, up to the `,` or `)` that ends it. A name seen twice maps to `None`.
/// `None` when the text does not read as one `CREATE TABLE … ( … )`.
fn column_spans(
    create: &str,
    ansi_quotes: bool,
) -> Option<HashMap<String, Option<(usize, usize)>>> {
    let lx = lexemes(create, ansi_quotes)?;
    let open = lx.iter().position(|l| l.part == Part::Open)?;
    // Each element: its first lexeme and the byte where it ends.
    let mut elements: Vec<(usize, usize)> = Vec::new();
    let mut depth = 0usize;
    let mut start = open + 1;
    let mut closed = false;
    for (k, l) in lx.iter().enumerate().skip(open) {
        match l.part {
            Part::Open => depth += 1,
            Part::Close => {
                depth -= 1;
                if depth == 0 {
                    elements.push((start, l.start));
                    closed = true;
                    break;
                }
            }
            Part::Comma if depth == 1 => {
                elements.push((start, l.start));
                start = k + 1;
            }
            _ => {}
        }
    }
    if !closed {
        return None;
    }
    let mut out: HashMap<String, Option<(usize, usize)>> = HashMap::new();
    for (first, end) in elements {
        let Some(first) = lx.get(first).filter(|l| l.start < end) else {
            continue;
        };
        let name = match &first.part {
            Part::Name(n) => n.clone(),
            Part::Word(w) if !KEY_WORDS.iter().any(|k| w.eq_ignore_ascii_case(k)) => w.clone(),
            _ => continue,
        };
        out.entry(name)
            .and_modify(|seen| *seen = None)
            .or_insert(Some((first.end, end)));
    }
    Some(out)
}

/// The attributes `SHOW CREATE TABLE` prints after a column's type.
#[derive(Debug, Default, PartialEq)]
struct Seen {
    not_null: bool,
    /// `DEFAULT …`: `Some(true)` for `DEFAULT NULL`.
    default: Option<bool>,
    on_update: bool,
    auto_increment: bool,
    invisible: bool,
    comment: bool,
    charset: bool,
    collate: bool,
    generated: bool,
    srid: bool,
    json_check: bool,
}

/// Reads a column's definition (`text`: what follows its name in `SHOW CREATE TABLE`) by
/// an allow-list: `column_type` first, then only attributes the generator restates (plus
/// a generated column's expression and an SRID, which make it refuse the `MODIFY` itself).
/// `Err`: why its `MODIFY` / `CHANGE` must be refused.
fn scan_column(
    text: &str,
    column_type: &str,
    name: &str,
    mariadb: bool,
    ansi_quotes: bool,
) -> Result<Seen, &'static str> {
    let text = text.trim_start();
    let ty = column_type.as_bytes();
    if text.len() < ty.len() || !text.as_bytes()[..ty.len()].eq_ignore_ascii_case(ty) {
        return Err(UNREAD);
    }
    let rest = &text[ty.len()..];
    if !rest.is_empty() && !rest.starts_with(|c: char| c.is_ascii_whitespace()) {
        return Err(UNREAD);
    }
    let lx = lexemes(rest, ansi_quotes).ok_or(UNREAD)?;
    attributes(&lx, name, mariadb)
}

fn attributes(lx: &[Lexeme], name: &str, mariadb: bool) -> Result<Seen, &'static str> {
    let word = |k: usize| match lx.get(k).map(|l| &l.part) {
        Some(Part::Word(w)) => Some(w.to_ascii_uppercase()),
        _ => None,
    };
    let is = |k: usize, w: &str| word(k).as_deref() == Some(w);
    let mut seen = Seen::default();
    let mut i = 0;
    while i < lx.len() {
        let Some(w) = word(i) else {
            return Err(match lx[i].part {
                Part::Comment => "a comment",
                _ => OTHER,
            });
        };
        i = match w.as_str() {
            "NOT" if is(i + 1, "NULL") => {
                seen.not_null = true;
                i + 2
            }
            "NULL" | "VISIBLE" => i + 1,
            "CHARACTER" if is(i + 1, "SET") && word(i + 2).is_some() => {
                seen.charset = true;
                i + 3
            }
            "CHARSET" if word(i + 1).is_some() => {
                seen.charset = true;
                i + 2
            }
            "COLLATE" if word(i + 1).is_some() => {
                seen.collate = true;
                i + 2
            }
            "DEFAULT" => {
                let (next, null) = value(lx, i + 1).ok_or(OTHER)?;
                seen.default = Some(null);
                next
            }
            "ON" if is(i + 1, "UPDATE") => {
                seen.on_update = true;
                value(lx, i + 2).ok_or(OTHER)?.0
            }
            "AUTO_INCREMENT" => {
                seen.auto_increment = true;
                i + 1
            }
            "INVISIBLE" => {
                seen.invisible = true;
                i + 1
            }
            "COMMENT" if lx.get(i + 1).is_some_and(|l| l.part == Part::Str) => {
                seen.comment = true;
                i + 2
            }
            "GENERATED" if is(i + 1, "ALWAYS") && is(i + 2, "AS") => {
                seen.generated = true;
                generated_tail(lx, i + 3).ok_or(OTHER)?
            }
            "AS" => {
                seen.generated = true;
                generated_tail(lx, i + 1).ok_or(OTHER)?
            }
            "SRID" if word(i + 1).is_some_and(|n| n.chars().all(|c| c.is_ascii_digit())) => {
                seen.srid = true;
                i + 2
            }
            "CHECK" if mariadb && is_json_check(lx, i + 1, name) => {
                seen.json_check = true;
                i + 7
            }
            "CHECK" => return Err("a CHECK constraint"),
            "COLUMN_FORMAT" => return Err("COLUMN_FORMAT"),
            "STORAGE" => return Err("STORAGE"),
            "COMPRESSED" => return Err("COMPRESSED"),
            "ENGINE_ATTRIBUTE" | "SECONDARY_ENGINE_ATTRIBUTE" => {
                return Err("an engine attribute");
            }
            "WITH" | "WITHOUT" => return Err("a system versioning clause"),
            _ => return Err(OTHER),
        };
    }
    Ok(seen)
}

/// The index after the parenthesized group opening at `k`.
fn group_end(lx: &[Lexeme], k: usize) -> Option<usize> {
    if lx.get(k)?.part != Part::Open {
        return None;
    }
    let mut depth = 0usize;
    for (j, l) in lx.iter().enumerate().skip(k) {
        match l.part {
            Part::Open => depth += 1,
            Part::Close => {
                depth -= 1;
                if depth == 0 {
                    return Some(j + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// One default or `ON UPDATE` value at `i`: a string (with a `b` / `x` / `_charset`
/// prefix), a word (`NULL`, a number, `CURRENT_TIMESTAMP`) or a function call, a
/// parenthesized expression, after an optional sign. The index after it, and whether it is
/// `NULL`.
fn value(lx: &[Lexeme], i: usize) -> Option<(usize, bool)> {
    let mut k = i;
    if matches!(lx.get(k)?.part, Part::Punct('-' | '+')) {
        k += 1;
    }
    let at = lx.get(k)?;
    match &at.part {
        Part::Str => Some((k + 1, false)),
        Part::Open => Some((group_end(lx, k)?, false)),
        Part::Word(w) => {
            if let Some(next) = lx.get(k + 1)
                && next.start == at.end
            {
                match next.part {
                    Part::Str => return Some((k + 2, false)),
                    Part::Open => return Some((group_end(lx, k + 1)?, false)),
                    _ => {}
                }
            }
            Some((k + 1, k == i && w.eq_ignore_ascii_case("NULL")))
        }
        _ => None,
    }
}

/// After `GENERATED ALWAYS AS` / `AS`: `(expr)` and an optional storage word.
fn generated_tail(lx: &[Lexeme], i: usize) -> Option<usize> {
    let end = group_end(lx, i)?;
    Some(match lx.get(end).map(|l| &l.part) {
        Some(Part::Word(w))
            if ["VIRTUAL", "STORED", "PERSISTENT"]
                .iter()
                .any(|s| w.eq_ignore_ascii_case(s)) =>
        {
            end + 1
        }
        _ => end,
    })
}

/// `(json_valid(<name>))` at `i`: MariaDB's JSON column check, which the generator restates.
fn is_json_check(lx: &[Lexeme], i: usize, name: &str) -> bool {
    let part = |k: usize| lx.get(i + k).map(|l| &l.part);
    part(0) == Some(&Part::Open)
        && matches!(part(1), Some(Part::Word(w)) if w.eq_ignore_ascii_case("json_valid"))
        && part(2) == Some(&Part::Open)
        && matches!(part(3), Some(Part::Name(n) | Part::Word(n)) if n == name)
        && part(4) == Some(&Part::Close)
        && part(5) == Some(&Part::Close)
}

/// `seen` (what `SHOW CREATE TABLE` prints) says nothing that `def` (what the generator
/// restates, read from `COLUMNS`) does not: otherwise a `MODIFY` would drop it.
fn consistent(seen: &Seen, def: &MyColumnDef) -> bool {
    // A default in COLUMNS that is not printed, or one printed (other than NULL) that
    // COLUMNS does not report.
    let default_differs = matches!(
        (def.default.is_some(), seen.default),
        (true, None) | (false, Some(false))
    );
    seen.not_null != def.nullable
        && seen.on_update == def.on_update.is_some()
        && seen.auto_increment == def.auto_increment
        && seen.invisible == def.invisible
        && seen.comment != def.comment.is_empty()
        && (def.charset.is_some() || !seen.charset)
        && (def.collation.is_some() || !seen.collate)
        && seen.generated == def.generated
        && (def.srid.is_some() || !seen.srid)
        && !default_differs
}

// ---- Reads under the connection lock ----

/// `sql_mode`, the client, connection and results character sets, `autocommit`,
/// `lock_wait_timeout`.
type StateRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<u64>,
);

async fn read_state(conn: &mut Conn) -> AppResult<SessionState> {
    let row: Option<Row> = conn
        .query_first::<Row, _>(STATE_SQL)
        .await
        .map_err(|e| map_err(&e, true))?;
    let rows: Vec<StateRow> = from_rows(row.into_iter().collect())?;
    match rows.into_iter().next() {
        Some((
            Some(sql_mode),
            Some(client_charset),
            Some(connection_charset),
            results_charset,
            Some(autocommit),
            Some(lock_wait_timeout),
        )) => Ok(SessionState {
            sql_mode,
            client_charset,
            connection_charset,
            results_charset,
            autocommit: autocommit == 1,
            lock_wait_timeout,
        }),
        _ => Err(AppError::new(
            ErrorKind::Query,
            "session state could not be read",
        )),
    }
}

type ColumnRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
);

fn columns_sql(srs_id: bool) -> String {
    format!(
        "SELECT CAST(COLUMN_NAME AS CHAR), CAST(COLUMN_TYPE AS CHAR), CAST(DATA_TYPE AS CHAR), \
         CAST(IS_NULLABLE AS CHAR), CAST(COLUMN_DEFAULT AS CHAR), CAST(EXTRA AS CHAR), \
         CAST(CHARACTER_SET_NAME AS CHAR), CAST(COLLATION_NAME AS CHAR), \
         CAST(COLUMN_COMMENT AS CHAR), {} \
         FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? \
         ORDER BY ORDINAL_POSITION",
        if srs_id {
            "CAST(SRS_ID AS SIGNED)"
        } else {
            "NULL"
        }
    )
}

async fn exec<T: mysql_async::prelude::FromRow + Send + 'static>(
    conn: &mut Conn,
    sql: &str,
    target: (&str, &str),
) -> AppResult<Vec<T>> {
    let rows = conn
        .exec::<Row, _, _>(sql, target)
        .await
        .map_err(|e| map_err(&e, true))?;
    from_rows(rows)
}

/// The generator's context of `r.target` (and its indexes) under the caller's hold of the
/// connection lock, `state` being the session state read just before under it. A view
/// gets no columns (structure changes refuse it before the generator).
async fn read_dialect(
    conn: &mut Conn,
    r: &Reader<'_>,
    kind: ObjectKind,
    state: &SessionState,
) -> AppResult<DialectRead> {
    let mut my = MyContext {
        mariadb: r.mariadb,
        version: r.version,
        backslash_escapes: r.modes.backslash_escapes,
        strict: is_strict(&state.sql_mode),
        sql_mode: state.sql_mode.clone(),
        client_charset: state.client_charset.clone(),
        connection_charset: state.connection_charset.clone(),
        results_charset: state.results_charset.clone(),
        columns: Vec::new(),
    };
    if kind != ObjectKind::Table {
        return Ok(DialectRead {
            my,
            shape: Shape::new(),
        });
    }
    let db = r.target.schema.as_deref().ok_or_else(|| invalid(NO_DATABASE))?;
    let table = r.target.name.as_str();
    let srs_id = !r.mariadb && r.version >= (8, 0, 3);
    let rows: Vec<ColumnRow> = exec(conn, &columns_sql(srs_id), (db, table)).await?;

    // MariaDB keeps a column's REF_SYSTEM_ID out of SHOW CREATE TABLE.
    let mut srids: Option<HashMap<String, i64>> = Some(HashMap::new());
    let geometry = rows
        .iter()
        .any(|row| GEOMETRY_TYPES.contains(&row.2.to_ascii_lowercase().as_str()));
    if r.mariadb && geometry {
        let read: AppResult<Vec<(String, Option<i64>)>> = exec(conn, GEOMETRY_SQL, (db, table)).await;
        srids = match read {
            Ok(found) => Some(
                found
                    .into_iter()
                    .filter_map(|(c, s)| s.map(|s| (c, s)))
                    .collect(),
            ),
            Err(e) if matches!(e.kind, ErrorKind::ConnectionLost | ErrorKind::Cancelled) => {
                return Err(e);
            }
            // Unknown: every geometry column refuses its MODIFY.
            Err(_) => None,
        };
    }

    let show = format!("SHOW CREATE TABLE {}", qualified(Dialect::MySql, r.target));
    if let Some(e) = refusal(&show, r.modes, r.unsafe_charset, false) {
        return Err(e);
    }
    let created: Option<Row> = conn
        .query_first::<Row, _>(show)
        .await
        .map_err(|e| map_err(&e, true))?;
    let created: Vec<(String, String)> = from_rows(created.into_iter().collect())?;
    let create = created.into_iter().next().map(|r| r.1).unwrap_or_default();
    let spans = column_spans(&create, r.modes.ansi_quotes).unwrap_or_default();

    let stats: Vec<(String, i64, Option<String>)> = exec(conn, STATISTICS_SQL, (db, table)).await?;
    let mut shape = Shape::new();
    for (index, non_unique, column) in stats {
        shape
            .entry(index)
            .or_insert_with(|| (non_unique == 0, Vec::new()))
            .1
            .push(column);
    }

    for row in rows {
        let span = spans.get(&row.0).copied().flatten();
        let definition = span.map(|(a, b)| &create[a..b]);
        my.columns
            .push(column_def(row, definition, srids.as_ref(), r));
    }
    Ok(DialectRead { my, shape })
}

/// One column for the generator: `COLUMNS` (`row`), its `SHOW CREATE TABLE` definition, the
/// MariaDB SRIDs (`None`: unknown).
fn column_def(
    row: ColumnRow,
    definition: Option<&str>,
    srids: Option<&HashMap<String, i64>>,
    r: &Reader<'_>,
) -> MyColumnDef {
    let (name, column_type, data_type, nullable, raw_default, extra, charset, collation, comment, srs_id) =
        row;
    let extra = extra.unwrap_or_default();
    let mut unsupported: Option<&'static str> = None;
    let (default, default_is_expression) =
        catalog_default(raw_default, &data_type, &extra, r.mariadb).unwrap_or_else(|reason| {
            unsupported = Some(reason);
            (None, false)
        });
    let geometry = GEOMETRY_TYPES.contains(&data_type.to_ascii_lowercase().as_str());
    let srid = if r.mariadb {
        match srids {
            Some(found) => found.get(&name).copied().filter(|&s| s != 0),
            None if geometry => {
                unsupported.get_or_insert(UNREAD_SRID);
                None
            }
            None => None,
        }
    } else {
        srs_id
    };
    // Out of range: still an SRID (the MODIFY is refused), never dropped.
    let srid = srid.map(|s| u32::try_from(s).unwrap_or(u32::MAX));
    let mut def = MyColumnDef {
        on_update: on_update_of(&extra),
        auto_increment: extra_has(&extra, "auto_increment"),
        invisible: extra_has(&extra, "INVISIBLE"),
        generated: extra_generated(&extra),
        nullable: nullable == "YES",
        comment: comment.unwrap_or_default(),
        name,
        column_type,
        default,
        default_is_expression,
        charset,
        collation,
        srid,
        json_check: false,
        unsupported_attribute: None,
    };
    let restated = [
        Some(def.column_type.as_str()),
        def.default.as_deref().filter(|_| def.default_is_expression),
        def.on_update.as_deref(),
    ];
    if restated
        .into_iter()
        .flatten()
        .any(|t| !fits_in_place(t, r.modes))
    {
        unsupported.get_or_insert(UNSAFE_TEXT);
    }
    match definition.map(|d| {
        scan_column(
            d,
            &def.column_type,
            &def.name,
            r.mariadb,
            r.modes.ansi_quotes,
        )
    }) {
        Some(Ok(seen)) => {
            def.json_check = r.mariadb && seen.json_check;
            if !consistent(&seen, &def) {
                unsupported.get_or_insert(UNREAD);
            }
            // Restated only as the server prints them: MySQL 8 records a character set or
            // collation given explicitly, so restating the table's default would print it
            // in the definition from then on.
            if !seen.charset {
                def.charset = None;
            }
            if !seen.collate {
                def.collation = None;
            }
        }
        Some(Err(reason)) => {
            unsupported.get_or_insert(reason);
        }
        None => {
            unsupported.get_or_insert(UNREAD);
        }
    }
    def.unsupported_attribute = unsupported.map(String::from);
    def
}

impl MySession {
    /// Marks a statement sequence running (a cancel may now send `KILL QUERY`): its
    /// canceller sequence number.
    fn start_sequence(&self) -> u64 {
        let seq = self.canceller.seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.canceller.running.store(true, Ordering::SeqCst);
        seq
    }

    /// Ends what [`Self::start_sequence`] started, once no `KILL QUERY` is in flight (one
    /// would hit the session's next statement): whether one was delivered for `seq`.
    async fn end_sequence(&self, seq: u64) -> bool {
        self.canceller.running.store(false, Ordering::SeqCst);
        self.canceller.delivered(seq).await
    }

    /// A cancel was asked for `seq`, delivered or not yet.
    fn cancel_requested(&self, seq: u64) -> bool {
        self.canceller.requested_seq.load(Ordering::SeqCst) == seq
    }

    /// The commit must stop before its next step: a `KILL QUERY` was asked for its
    /// sequence, or the user's Cancel (`Session::apply_ddl_cancellable`) is requested — a
    /// `KILL QUERY` that came while no statement ran met nothing.
    fn stopped(&self, stop: &Stop<'_>) -> bool {
        self.cancel_requested(stop.seq) || stop.cancel.is_requested()
    }

    /// The session state, read under the caller's hold of the lock and kept as the guard's
    /// state (`absorb_reread`). Refused: an unreadable state (never a fallback), a character
    /// set that is not UTF-8, and the sql_mode flags of [`refused_sql_mode`].
    async fn state_on(&self, inner: &mut Inner) -> AppResult<SessionState> {
        let conn = inner.conn.as_mut().ok_or_else(Self::gone)?;
        match read_state(conn).await {
            Ok(state) => {
                absorb_reread(inner, Ok(state.guard_state()))?;
                if let Some(why) = state.refusal() {
                    return Err(invalid(why));
                }
                Ok(state)
            }
            Err(e) => {
                let kind = e.kind;
                // A lost link ends here (`ConnectionLost`); anything else leaves the state
                // unknown, which the session guard then refuses until a re-read works.
                absorb_reread(inner, Err(e))?;
                Err(if kind == ErrorKind::Cancelled {
                    cancelled()
                } else {
                    invalid(STATE_UNKNOWN)
                })
            }
        }
    }

    /// `Session::ddl_context`: `table_info`, then the generator's context under one hold of
    /// the lock (cancellable); read again once if they disagree (the table changed between).
    pub(super) async fn structure_context(&self, obj: &ObjectRef) -> AppResult<DdlContext> {
        if !self.structure_editing {
            return Err(ddl::not_available());
        }
        if is_system_schema(obj.schema.as_deref()) {
            return Err(invalid(DDL_SYSTEM_TABLE));
        }
        for _ in 0..2 {
            let info = self.table_info(obj).await?;
            // The session's current database when `obj` names none.
            if is_system_schema(info.object.schema.as_deref()) {
                return Err(invalid(DDL_SYSTEM_TABLE));
            }
            let target = target_of(&info)?;
            let read = self.locked_read(&target, info.kind).await?;
            if info.kind != ObjectKind::Table || agrees(&info, &read.my, &read.shape) {
                return Ok(DdlContext {
                    info,
                    dialect: DialectContext::MySql(read.my),
                });
            }
        }
        Err(invalid(READ_RACE))
    }

    async fn locked_read(&self, target: &ObjectRef, kind: ObjectKind) -> AppResult<DialectRead> {
        if self.lost.load(Ordering::SeqCst) {
            return Err(Self::gone());
        }
        let mut guard = self.inner.lock().await;
        let inner = &mut *guard;
        self.recheck_session_state(inner).await?;
        let seq = self.start_sequence();
        let out = match self.state_on(inner).await {
            Ok(state) => self.read_with_state(inner, target, kind, &state).await,
            Err(e) => Err(e),
        };
        let killed = self.end_sequence(seq).await;
        let out = match out {
            Ok(_) if killed => Err(cancelled()),
            other => other,
        };
        if let Err(e) = &out {
            self.note_loss(e);
        }
        out
    }

    /// [`read_dialect`] on the locked session.
    async fn read_with_state(
        &self,
        inner: &mut Inner,
        target: &ObjectRef,
        kind: ObjectKind,
        state: &SessionState,
    ) -> AppResult<DialectRead> {
        let charset = inner.unsafe_charset.clone();
        let reader = Reader {
            mariadb: self.mariadb,
            version: version_of(&self.version),
            target,
            modes: inner.modes,
            unsafe_charset: charset.as_deref(),
        };
        let conn = inner.conn.as_mut().ok_or_else(Self::gone)?;
        read_dialect(conn, &reader, kind, state).await
    }

    /// `Session::apply_ddl` (module documentation, "The commit").
    pub(super) async fn structure_apply(
        &self,
        ctx: &DdlContext,
        plan: &DdlPlan,
        cancel: &StatementCancel,
    ) -> AppResult<StructureOutcome> {
        if !self.structure_editing {
            return Err(ddl::not_available());
        }
        let DialectContext::MySql(want) = &ctx.dialect else {
            return Err(ddl::not_available());
        };
        check_plan(plan)?;
        if ctx.info.kind != ObjectKind::Table {
            return Err(invalid(NOT_A_TABLE));
        }
        if is_system_schema(ctx.info.object.schema.as_deref()) {
            return Err(invalid(DDL_SYSTEM_TABLE));
        }
        let target = target_of(&ctx.info)?;
        if self.lost.load(Ordering::SeqCst) {
            return Err(Self::gone());
        }
        if cancel.is_requested() {
            return Err(cancelled());
        }
        let mut guard = self.inner.lock().await;
        let inner = &mut *guard;
        self.recheck_session_state(inner).await?;
        let seq = self.start_sequence();
        let expect = Expect {
            info: &ctx.info,
            want,
            target: &target,
            action: ddl::table_action::action_of_plan(ctx, plan),
        };
        let stop = Stop { seq, cancel };
        let out = self.apply_locked(inner, &expect, plan, &stop).await;
        // A KILL delivered after the statements ran changes nothing: an applied change is
        // reported applied (`Session::apply_ddl`: a late cancel never hides a change).
        self.end_sequence(seq).await;
        // An ALTER can change a MariaDB JSON column: the result-decoding cache goes.
        inner.json_cache.clear();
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

    /// Steps 1 and 2 of the commit, then the rest ([`Self::alter_on`]) with the lock wait
    /// bound set; the session's own bound is restored on every path.
    async fn apply_locked(
        &self,
        inner: &mut Inner,
        expect: &Expect<'_>,
        plan: &DdlPlan,
        stop: &Stop<'_>,
    ) -> AppResult<StructureOutcome> {
        let seq = stop.seq;
        let state = self.state_on(inner).await?;
        // The literals of the plan were written for the context's session state.
        if state.sql_mode != expect.want.sql_mode
            || state.client_charset != expect.want.client_charset
            || state.connection_charset != expect.want.connection_charset
            || state.results_charset != expect.want.results_charset
            || inner.modes.backslash_escapes != expect.want.backslash_escapes
        {
            return Err(invalid(STRUCTURE_CHANGED));
        }
        if !state.autocommit {
            return Err(invalid(AUTOCOMMIT_OFF));
        }
        for sql in &plan.statements {
            if let Some(e) = refusal(
                sql,
                inner.modes,
                inner.unsafe_charset.as_deref(),
                inner.modes_unknown,
            ) {
                return Err(e);
            }
            // A truncate or a drop of this very table passes only as the exact plan the
            // generator writes for it (`ddl::table_action`); anything else must be the
            // `ALTER` the structure generator writes.
            if expect.action.is_none()
                && let Some(why) = shape_refusal(sql, expect.info, inner.modes)
            {
                return Err(invalid(why));
            }
        }
        if self.stopped(stop) {
            return Err(cancelled());
        }
        let charset = inner.unsafe_charset.clone();
        let reader = Reader {
            mariadb: self.mariadb,
            version: version_of(&self.version),
            target: expect.target,
            modes: inner.modes,
            unsafe_charset: charset.as_deref(),
        };
        let conn = inner.conn.as_mut().ok_or_else(Self::gone)?;
        let bound = conn
            .query_drop(format!(
                "SET SESSION lock_wait_timeout = {}",
                ddl::ddl_lock_timeout_secs()
            ))
            .await
            .map_err(|e| map_err(&e, true));
        let out = match bound {
            Ok(()) => {
                self.alter_on(conn, &reader, expect, &state, plan, stop)
                    .await
            }
            Err(e) => Err(e),
        };
        // Nothing a cancel should stop is sent any more: a `KILL QUERY` could only refuse
        // the restore (#815). `structure_apply` ends the sequence again (a no-op then).
        self.end_sequence(seq).await;
        self.restore_lock_wait(conn, state.lock_wait_timeout).await;
        out
    }

    /// Steps 2 (the transaction state), 3 and 4 of the commit, the lock wait bound set.
    async fn alter_on(
        &self,
        conn: &mut Conn,
        reader: &Reader<'_>,
        expect: &Expect<'_>,
        state: &SessionState,
        plan: &DdlPlan,
        stop: &Stop<'_>,
    ) -> AppResult<StructureOutcome> {
        // The status flags of the `SET`'s OK packet: the session's transaction state now.
        match conn.last_ok_packet().map(|ok| ok.status_flags()) {
            Some(f) if f.contains(StatusFlags::SERVER_STATUS_IN_TRANS) => {
                return Err(invalid(DDL_TX_OPEN));
            }
            Some(f) if !f.contains(StatusFlags::SERVER_STATUS_AUTOCOMMIT) => {
                return Err(invalid(AUTOCOMMIT_OFF));
            }
            Some(_) => {}
            None => return Err(invalid(STATE_UNKNOWN)),
        }
        unchanged(conn, reader, expect, state).await?;
        if self.stopped(stop) {
            return Err(cancelled());
        }
        let mut done = 0;
        for (k, sql) in plan.statements.iter().enumerate() {
            if k > 0 && self.stopped(stop) {
                return Ok(not_applied(k, done, cancelled()));
            }
            if let Err(e) = conn.query_drop(sql.as_str()).await {
                return failed(conn, reader, expect, state, k, done, e).await;
            }
            done += 1;
        }
        Ok(StructureOutcome {
            applied: true,
            failed_index: None,
            error: None,
            committed: done,
        })
    }

    /// Puts the session's own `lock_wait_timeout` back, sent again while a late `KILL QUERY`
    /// refuses it ([`retry::until_through`]). A session that keeps the short bound would
    /// make every later statement of the user's fail early on a lock: when it does not get
    /// through it is marked lost, and `structure_apply` drops its connection.
    async fn restore_lock_wait(&self, conn: &mut Conn, secs: u64) {
        if self.lost.load(Ordering::SeqCst) {
            return;
        }
        let sql = format!("SET SESSION lock_wait_timeout = {secs}");
        if retry::until_through(conn, &sql, |c, t| Box::pin(drop_on(c, t)))
            .await
            .is_err()
        {
            self.lost.store(true, Ordering::SeqCst);
        }
    }
}

/// What stops a commit between its steps: its canceller sequence and the user's Cancel.
struct Stop<'a> {
    seq: u64,
    cancel: &'a StatementCancel,
}

/// What a commit expects to find: the context's table and the generator's context.
struct Expect<'a> {
    info: &'a TableInfo,
    want: &'a MyContext,
    target: &'a ObjectRef,
    /// The plan is this table action's exact plan (`ddl::table_action::action_of_plan`).
    action: Option<TableAction>,
}

/// Step 3: the table is still the one of the context (`Invalid` [`STRUCTURE_CHANGED`]
/// otherwise). A lost link or a cancel keeps its error; any other failure of the read (a
/// lock another connection holds, the table gone) is [`TABLE_UNREADABLE`]: not a change
/// anyone saw.
async fn unchanged(
    conn: &mut Conn,
    reader: &Reader<'_>,
    expect: &Expect<'_>,
    state: &SessionState,
) -> AppResult<()> {
    match read_dialect(conn, reader, ObjectKind::Table, state).await {
        Ok(now) if now.my == *expect.want && agrees(expect.info, &now.my, &now.shape) => Ok(()),
        Ok(_) => Err(invalid(STRUCTURE_CHANGED)),
        Err(e) if matches!(e.kind, ErrorKind::ConnectionLost | ErrorKind::Cancelled) => Err(e),
        Err(_) => Err(invalid(TABLE_UNREADABLE)),
    }
}

/// The outcome of statement `k` failing with `e`, `done` statements applied before it.
async fn failed(
    conn: &mut Conn,
    reader: &Reader<'_>,
    expect: &Expect<'_>,
    state: &SessionState,
    k: usize,
    done: usize,
    e: MyError,
) -> AppResult<StructureOutcome> {
    let code = match &e {
        MyError::Server(se) => Some(se.code),
        _ => None,
    };
    let err = map_err(&e, true);
    match err.kind {
        // The link went during the statement: applied or not, nobody knows.
        ErrorKind::ConnectionLost | ErrorKind::Connection | ErrorKind::Io => Err(err),
        // A `KILL QUERY` that interrupted a `TRUNCATE`: its rows may be gone or not, and
        // reading the structure back cannot tell. Unknown, never "nothing changed". (A
        // `DROP` reads back as a table that cannot be read: unknown below too.)
        ErrorKind::Cancelled if matches!(expect.action, Some(TableAction::Truncate { .. })) => {
            Err(AppError::new(ErrorKind::Connection, ddl::TRUNCATE_INTERRUPTED))
        }
        // A `KILL QUERY` rolls an `ALTER` back; read the table to be sure.
        ErrorKind::Cancelled if done == 0 => match unchanged(conn, reader, expect, state).await {
            Ok(()) => Err(cancelled()),
            Err(e) if e.kind == ErrorKind::ConnectionLost => Err(e),
            // Read back, and not as it was.
            Err(e) if e.message == STRUCTURE_CHANGED => {
                Err(AppError::new(ErrorKind::Connection, CANCEL_CHANGED))
            }
            Err(_) => Err(AppError::new(ErrorKind::Connection, CANCEL_UNREAD)),
        },
        ErrorKind::Cancelled => Ok(not_applied(k, done, cancelled())),
        _ => Ok(not_applied(k, done, server_refusal(code, err, done))),
    }
}

/// Said after the server's text of a statement refused for a privilege (1142
/// ER_TABLEACCESS_DENIED, 1044 ER_DBACCESS_DENIED, 1227 ER_SPECIFIC_ACCESS_DENIED).
pub(crate) const DDL_PRIVILEGE: &str =
    "Changing the structure of a table takes the ALTER privilege on it (DROP to truncate or drop it).";
/// Said after the server's text of a statement stopped by the server's time limit (3024
/// ER_QUERY_TIMEOUT, MySQL `max_execution_time`; 1969 ER_STATEMENT_TIMEOUT, MariaDB
/// `max_statement_time`): no cancel of this app, a limit of the session or the account.
pub(crate) const DDL_TIME_LIMIT: &str =
    "The server's time limit for a statement stopped it (max_execution_time / max_statement_time): no cancel was sent from this app.";

/// A statement the server refused (`code`: its error number, `done`: statements applied
/// before it), as the outcome reports it (#560 gate 8): the lock wait bound
/// ([`TABLE_IN_USE`]), a privilege, the server's time limit; any other refusal is the
/// server's text, bounded.
fn server_refusal(code: Option<u16>, err: AppError, done: usize) -> AppError {
    let with = |hint: &str| {
        let e = bounded(err.clone());
        AppError::new(ErrorKind::Query, format!("{}\n{hint}", e.message))
    };
    match code {
        // ER_LOCK_WAIT_TIMEOUT: the metadata lock did not come within the bound.
        Some(1205) => AppError::new(
            ErrorKind::Query,
            if done == 0 {
                TABLE_IN_USE
            } else {
                TABLE_IN_USE_PARTIAL
            },
        ),
        Some(1142 | 1044 | 1227) => with(DDL_PRIVILEGE),
        Some(3024 | 1969) => with(DDL_TIME_LIMIT),
        _ => bounded(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::meta::{ColumnInfo, IndexInfo};

    /// #560 gate 8: refusals by error number.
    #[test]
    fn refusals_are_told_apart_by_error_number() {
        let server = |code: u16| AppError::new(ErrorKind::Query, "server text").with_code(code);
        let r = server_refusal(Some(1205), server(1205), 0);
        assert_eq!((r.kind, r.message.as_str()), (ErrorKind::Query, TABLE_IN_USE));
        assert_eq!(server_refusal(Some(1205), server(1205), 1).message, TABLE_IN_USE_PARTIAL);
        for code in [1142, 1044, 1227] {
            let r = server_refusal(Some(code), server(code), 0);
            assert_eq!(r.kind, ErrorKind::Query);
            assert_eq!(r.message, format!("server text\n{DDL_PRIVILEGE}"), "{code}");
        }
        for code in [3024, 1969] {
            let r = server_refusal(Some(code), server(code), 0);
            assert_eq!(r.message, format!("server text\n{DDL_TIME_LIMIT}"), "{code}");
        }
        let long = AppError::new(ErrorKind::Query, "x".repeat(MAX_ERROR_CHARS + 50));
        let r = server_refusal(Some(1142), long, 0);
        assert!(r.message.ends_with(DDL_PRIVILEGE));
        assert!(r.message.chars().count() <= MAX_ERROR_CHARS + 2 + DDL_PRIVILEGE.len());
        assert_eq!(server_refusal(Some(1064), server(1064), 0).message, "server text");
        assert_eq!(server_refusal(None, server(1), 0).message, "server text");
    }

    /// MySQL 8.4's `SHOW CREATE TABLE` of a table with most column attributes.
    const MYSQL_CREATE: &str = r"CREATE TABLE `t` (
  `id` int unsigned NOT NULL AUTO_INCREMENT,
  `a` varchar(20) CHARACTER SET latin1 COLLATE latin1_bin NOT NULL DEFAULT 'it''s \\ x' COMMENT 'c''1, (x',
  `ts` timestamp(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3) ON UPDATE CURRENT_TIMESTAMP(3),
  `inv` int DEFAULT '7' /*!80023 INVISIBLE */,
  `b` bit(3) DEFAULT b'101',
  `u` char(36) DEFAULT (uuid()),
  `ex` varchar(20) DEFAULT (concat(_latin1'a\'',_latin1'b\\c')),
  `cf` int /*!50606 COLUMN_FORMAT FIXED */ DEFAULT NULL,
  `st` int /*!50606 STORAGE DISK */ DEFAULT NULL,
  `g` int GENERATED ALWAYS AS ((`nn` + 1)) VIRTUAL,
  `e` enum('x''y','z') DEFAULT 'z',
  `p` point NOT NULL /*!80003 SRID 4326 */,
  `we``ird, name` int DEFAULT NULL,
  PRIMARY KEY (`id`),
  KEY `i` (`a`,`b`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci";

    /// MariaDB 11.4's.
    const MARIA_CREATE: &str = r"CREATE TABLE `t` (
  `ck` int(11) DEFAULT NULL CHECK (`ck` > 0),
  `cp` blob /*M!100301 COMPRESSED*/ DEFAULT NULL,
  `j` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_bin DEFAULT NULL CHECK (json_valid(`j`)),
  `ts` timestamp(3) NOT NULL DEFAULT current_timestamp(3) ON UPDATE current_timestamp(3),
  `ex` varchar(20) DEFAULT concat('a\'','b\\c'),
  `num` int(11) DEFAULT -3,
  `iv` int(11) INVISIBLE DEFAULT NULL COMMENT 'z',
  `y` int(11) DEFAULT NULL WITHOUT SYSTEM VERSIONING,
  CONSTRAINT `tbl_ck` CHECK (`n` > 0)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_uca1400_ai_ci";

    fn definition<'a>(create: &'a str, name: &str, ansi: bool) -> &'a str {
        let spans = column_spans(create, ansi).expect("reads");
        let (a, b) = spans.get(name).copied().flatten().expect(name);
        &create[a..b]
    }

    fn scan(create: &str, name: &str, ty: &str, mariadb: bool) -> Result<Seen, &'static str> {
        scan_column(definition(create, name, false), ty, name, mariadb, false)
    }

    fn modes(sql_mode: &str) -> Modes {
        Modes::from_sql_mode(sql_mode)
    }

    #[test]
    fn versions_read_on_both_servers() {
        assert_eq!(version_of("8.4.13"), (8, 4, 13));
        assert_eq!(version_of("11.4.4-MariaDB-ubu2404"), (11, 4, 4));
        assert_eq!(version_of("8.0.36-log"), (8, 0, 36));
        assert_eq!(version_of("garbage"), (0, 0, 0));
        assert_eq!(version_of("8.4"), (0, 0, 0));
    }

    #[test]
    fn strict_modes() {
        assert!(is_strict("ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_DATE"));
        assert!(is_strict("strict_all_tables"));
        assert!(!is_strict("NO_ENGINE_SUBSTITUTION"));
        assert!(!is_strict(""));
    }

    #[test]
    fn every_column_of_show_create_is_found() {
        let spans = column_spans(MYSQL_CREATE, false).unwrap();
        for name in [
            "id", "a", "ts", "inv", "b", "u", "ex", "cf", "st", "g", "e", "p",
        ] {
            assert!(spans.get(name).copied().flatten().is_some(), "{name}");
        }
        // A quoted name with a doubled backtick, a comma and a space.
        assert_eq!(
            definition(MYSQL_CREATE, "we`ird, name", false).trim(),
            "int DEFAULT NULL"
        );
        // Keys and constraints are not columns.
        assert_eq!(spans.len(), 13);
        assert_eq!(column_spans(MARIA_CREATE, false).unwrap().len(), 8);
        // A comment holding `, (` does not end the column.
        assert!(definition(MYSQL_CREATE, "a", false).ends_with("COMMENT 'c''1, (x'"));
        // ANSI_QUOTES and sql_quote_show_create = 0.
        let ansi = "CREATE TABLE \"t\" (\n  \"a\"\"b\" int(11) DEFAULT NULL,\n  \"c\" int\n)";
        assert_eq!(definition(ansi, "a\"b", true).trim(), "int(11) DEFAULT NULL");
        let bare = "CREATE TABLE t (\n  a int(11) DEFAULT NULL,\n  KEY i (a)\n)";
        assert_eq!(definition(bare, "a", false).trim(), "int(11) DEFAULT NULL");
        assert_eq!(column_spans(bare, false).unwrap().len(), 1);
        // Unreadable texts.
        assert!(column_spans("CREATE TABLE `t` (\n  `a` int DEFAULT 'x\n)", false).is_none());
        assert!(column_spans("CREATE TABLE `t` (\n  `a` int", false).is_none());
        assert!(column_spans("CREATE TABLE `t` (`a` int /*!80023 INVISIBLE )", false).is_none());
    }

    #[test]
    fn restated_attributes_are_read() {
        let seen = scan(MYSQL_CREATE, "a", "varchar(20)", false).unwrap();
        assert_eq!(
            seen,
            Seen {
                not_null: true,
                default: Some(false),
                comment: true,
                charset: true,
                collate: true,
                ..Seen::default()
            }
        );
        let seen = scan(MYSQL_CREATE, "ts", "timestamp(3)", false).unwrap();
        assert!(seen.not_null && seen.on_update && seen.default == Some(false));
        let seen = scan(MYSQL_CREATE, "inv", "int", false).unwrap();
        assert!(seen.invisible);
        assert_eq!(
            scan(MYSQL_CREATE, "id", "int unsigned", false).unwrap(),
            Seen {
                not_null: true,
                auto_increment: true,
                ..Seen::default()
            }
        );
        for (name, ty) in [("b", "bit(3)"), ("u", "char(36)"), ("ex", "varchar(20)")] {
            assert_eq!(
                scan(MYSQL_CREATE, name, ty, false).unwrap().default,
                Some(false),
                "{name}"
            );
        }
        assert!(scan(MYSQL_CREATE, "g", "int", false).unwrap().generated);
        assert!(scan(MYSQL_CREATE, "p", "point", false).unwrap().srid);
        assert_eq!(
            scan(MYSQL_CREATE, "e", "enum('x''y','z')", false).unwrap().default,
            Some(false)
        );
        assert_eq!(
            scan(MYSQL_CREATE, "we`ird, name", "int", false).unwrap().default,
            Some(true)
        );
        // MariaDB: the JSON check of the column itself, COMPRESSED inside COLUMN_TYPE,
        // unquoted defaults.
        let j = scan(MARIA_CREATE, "j", "longtext", true).unwrap();
        assert!(j.json_check && j.charset && j.collate && j.default == Some(true));
        assert!(scan(MARIA_CREATE, "cp", "blob /*M!100301 COMPRESSED*/", true).is_ok());
        assert!(scan(MARIA_CREATE, "ts", "timestamp(3)", true).unwrap().on_update);
        assert!(scan(MARIA_CREATE, "ex", "varchar(20)", true).is_ok());
        assert_eq!(
            scan(MARIA_CREATE, "num", "int(11)", true).unwrap().default,
            Some(false)
        );
        let iv = scan(MARIA_CREATE, "iv", "int(11)", true).unwrap();
        assert!(iv.invisible && iv.comment);
    }

    #[test]
    fn attributes_that_are_not_restated_are_refused() {
        assert_eq!(scan(MYSQL_CREATE, "cf", "int", false), Err("COLUMN_FORMAT"));
        assert_eq!(scan(MYSQL_CREATE, "st", "int", false), Err("STORAGE"));
        assert_eq!(
            scan(MARIA_CREATE, "ck", "int(11)", true),
            Err("a CHECK constraint")
        );
        assert_eq!(
            scan(MARIA_CREATE, "y", "int(11)", true),
            Err("a system versioning clause")
        );
        // COMPRESSED outside COLUMN_TYPE, a check on another column, a type that is not
        // COLUMN_TYPE, an unknown word, a plain comment, an engine attribute.
        for (text, ty, why) in [
            ("blob COMPRESSED DEFAULT NULL", "blob", "COMPRESSED"),
            (
                "longtext DEFAULT NULL CHECK (json_valid(`other`))",
                "longtext",
                "a CHECK constraint",
            ),
            ("int(11) DEFAULT NULL", "int", UNREAD),
            ("int DEFAULT NULL", "int(11)", UNREAD),
            ("int DEFAULT NULL SPARSE", "int", OTHER),
            ("int /* x */ DEFAULT NULL", "int", "a comment"),
            ("int ENGINE_ATTRIBUTE='{}'", "int", "an engine attribute"),
            ("int DEFAULT", "int", OTHER),
            ("int GENERATED ALWAYS AS ROW START", "int", OTHER),
        ] {
            assert_eq!(scan_column(text, ty, "j", true, false), Err(why), "{text}");
        }
        // MySQL has no column-level CHECK in SHOW CREATE TABLE: any is refused.
        assert_eq!(
            scan_column(
                "longtext CHECK (json_valid(`j`))",
                "longtext",
                "j",
                false,
                false
            ),
            Err("a CHECK constraint")
        );
    }

    fn def(name: &str) -> MyColumnDef {
        MyColumnDef {
            name: name.into(),
            column_type: "int".into(),
            nullable: true,
            ..MyColumnDef::default()
        }
    }

    #[test]
    fn what_show_create_says_must_be_restated() {
        let plain = Seen::default();
        assert!(consistent(&plain, &def("a")));
        // NOT NULL printed, nullable in COLUMNS.
        let not_null = Seen {
            not_null: true,
            ..Seen::default()
        };
        assert!(!consistent(&not_null, &def("a")));
        // A default printed that COLUMNS does not report, or the reverse.
        let with_default = Seen {
            default: Some(false),
            ..Seen::default()
        };
        assert!(!consistent(&with_default, &def("a")));
        let defaulted = MyColumnDef {
            default: Some("1".into()),
            ..def("a")
        };
        assert!(!consistent(&plain, &defaulted));
        assert!(consistent(&with_default, &defaulted));
        // DEFAULT NULL is what nothing restates.
        let null = Seen {
            default: Some(true),
            ..Seen::default()
        };
        assert!(consistent(&null, &def("a")));
        for seen in [
            Seen {
                on_update: true,
                ..Seen::default()
            },
            Seen {
                auto_increment: true,
                ..Seen::default()
            },
            Seen {
                invisible: true,
                ..Seen::default()
            },
            Seen {
                comment: true,
                ..Seen::default()
            },
            Seen {
                charset: true,
                ..Seen::default()
            },
            Seen {
                collate: true,
                ..Seen::default()
            },
            Seen {
                generated: true,
                ..Seen::default()
            },
            Seen {
                srid: true,
                ..Seen::default()
            },
        ] {
            assert!(!consistent(&seen, &def("a")), "{seen:?}");
        }
    }

    #[test]
    fn catalog_defaults_per_server() {
        let lit = |v: &str| Ok((Some(v.to_string()), false));
        let expr = |v: &str| Ok((Some(v.to_string()), true));
        // MariaDB: an SQL expression.
        assert_eq!(catalog_default(None, "int", "", true), Ok((None, false)));
        assert_eq!(catalog_default(Some("NULL".into()), "int", "", true), Ok((None, false)));
        assert_eq!(
            catalog_default(Some(r"'it''s \\ x'".into()), "varchar", "", true),
            lit(r"it's \ x")
        );
        assert_eq!(catalog_default(Some("'NULL'".into()), "varchar", "", true), lit("NULL"));
        assert_eq!(catalog_default(Some("-3".into()), "int", "", true), expr("-3"));
        assert_eq!(
            catalog_default(Some("current_timestamp(3)".into()), "timestamp", "", true),
            expr("current_timestamp(3)")
        );
        assert_eq!(
            catalog_default(Some("'a' + 1".into()), "int", "", true),
            expr("'a' + 1")
        );
        // MySQL: raw literals, escaped expressions, bit and binary defaults.
        assert_eq!(catalog_default(None, "int", "", false), Ok((None, false)));
        assert_eq!(catalog_default(Some("7".into()), "int", "", false), lit("7"));
        assert_eq!(catalog_default(Some("NULL".into()), "varchar", "", false), lit("NULL"));
        assert_eq!(catalog_default(Some("0x41".into()), "varchar", "", false), lit("0x41"));
        assert_eq!(
            catalog_default(
                Some(r"concat(_latin1\'a\\\'\')".into()),
                "varchar",
                "DEFAULT_GENERATED",
                false
            ),
            expr(r"concat(_latin1'a\'')")
        );
        assert_eq!(
            catalog_default(Some(r"x\n".into()), "varchar", "DEFAULT_GENERATED", false),
            Err(UNREAD_DEFAULT)
        );
        assert_eq!(catalog_default(Some("b'101'".into()), "bit", "", false), expr("b'101'"));
        assert_eq!(
            catalog_default(Some("0x6162".into()), "varbinary", "", false),
            expr("0x6162")
        );
        assert_eq!(catalog_default(Some(String::new()), "varbinary", "", false), lit(""));
        assert_eq!(
            catalog_default(Some("ab".into()), "binary", "", false),
            Err(UNREAD_DEFAULT)
        );
    }

    #[test]
    fn on_update_comes_from_extra() {
        assert_eq!(
            on_update_of("DEFAULT_GENERATED on update CURRENT_TIMESTAMP(3)").as_deref(),
            Some("CURRENT_TIMESTAMP(3)")
        );
        assert_eq!(
            on_update_of("on update current_timestamp()").as_deref(),
            Some("current_timestamp()")
        );
        assert_eq!(on_update_of("DEFAULT_GENERATED"), None);
        assert_eq!(on_update_of(""), None);
    }

    #[test]
    fn restated_catalog_text_stays_in_its_place() {
        let stock = modes("");
        let no_escapes = modes("NO_BACKSLASH_ESCAPES");
        for ok in [
            "int unsigned",
            "decimal(10,2) unsigned zerofill",
            "enum('a,b','c')",
            "blob /*M!100301 COMPRESSED*/",
            "concat(_latin1'a', 'b')",
            "CURRENT_TIMESTAMP(3)",
        ] {
            assert!(fits_in_place(ok, stock), "{ok}");
            assert!(fits_in_place(ok, no_escapes), "{ok}");
        }
        for bad in [
            "",
            "1), DROP COLUMN `x`, MODIFY `y` int DEFAULT (1",
            "int, DROP COLUMN x",
            "int; DROP TABLE t",
            "enum('a",
            "int -- rest",
            "int # rest",
            "int /* open",
            "int\0",
            "(1",
            "1)",
        ] {
            assert!(!fits_in_place(bad, stock), "{bad:?}");
        }
        // A backslash that ends a string early in one mode only.
        let quote = r"concat('a\'', 'b')";
        assert!(fits_in_place(quote, stock));
        assert!(!fits_in_place(quote, no_escapes));
    }

    fn plan(statements: &[&str], notes: Vec<DdlNote>) -> DdlPlan {
        DdlPlan {
            statements: statements.iter().map(|s| s.to_string()).collect(),
            transactional: false,
            notes,
            rebuild: false,
        }
    }

    #[test]
    fn only_plans_this_driver_can_run() {
        assert!(check_plan(&plan(&["ALTER TABLE t DROP COLUMN a"], vec![])).is_ok());
        assert_eq!(
            check_plan(&plan(&[], vec![])).unwrap_err().message,
            "nothing to change"
        );
        let two = ["ALTER TABLE t DROP COLUMN a", "ALTER TABLE t RENAME TO u"];
        assert_eq!(
            check_plan(&plan(&two, vec![])).unwrap_err().message,
            SEVERAL_STATEMENTS
        );
        assert!(check_plan(&plan(&two, vec![DdlNote::NonTransactional])).is_ok());
        let all_or_nothing = DdlPlan {
            transactional: true,
            ..plan(&["ALTER TABLE t DROP COLUMN a"], vec![])
        };
        assert_eq!(
            check_plan(&all_or_nothing).unwrap_err().message,
            NOT_A_MYSQL_PLAN
        );
        let rebuild = DdlPlan {
            rebuild: true,
            ..plan(&["ALTER TABLE t DROP COLUMN a"], vec![])
        };
        assert_eq!(check_plan(&rebuild).unwrap_err().message, NOT_A_MYSQL_PLAN);
    }

    fn info(columns: &[&str], indexes: Vec<IndexInfo>) -> TableInfo {
        TableInfo {
            object: ObjectRef {
                schema: Some("db".into()),
                name: "t".into(),
            },
            kind: ObjectKind::Table,
            columns: columns
                .iter()
                .map(|c| ColumnInfo {
                    name: c.to_string(),
                    type_name: "int".into(),
                    base_type: "int".into(),
                    nullable: true,
                    default: None,
                    auto_increment: false,
                    generated: false,
                    binary: false,
                    comment: None,
                })
                .collect(),
            primary_key: vec![],
            indexes,
            foreign_keys: vec![],
            row_key: None,
            has_rowid: false,
            identity: None,
            order_key: vec![],
        }
    }

    fn index(name: &str, columns: &[&str], unique: bool) -> IndexInfo {
        IndexInfo {
            name: name.into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unique,
            primary: name == "PRIMARY",
            definition: None,
            owner: None,
        }
    }

    #[test]
    fn table_info_and_the_locked_read_must_agree() {
        let my = MyContext {
            columns: vec![def("a"), def("b")],
            ..MyContext::default()
        };
        let shape: Shape = [
            ("i".to_string(), (false, vec![Some("a".to_string()), None])),
            ("u".to_string(), (true, vec![Some("b".to_string())])),
        ]
        .into_iter()
        .collect();
        let indexes = || vec![index("i", &["a", "(`a` + 1)"], false), index("u", &["b"], true)];
        assert!(agrees(&info(&["a", "b"], indexes()), &my, &shape));
        // A column added, renamed or reordered; an index more, less or changed.
        assert!(!agrees(&info(&["a", "b", "c"], indexes()), &my, &shape));
        assert!(!agrees(&info(&["b", "a"], indexes()), &my, &shape));
        assert!(!agrees(&info(&["a", "b"], vec![index("i", &["a", "(x)"], false)]), &my, &shape));
        let mut more = indexes();
        more.push(index("k", &["a"], false));
        assert!(!agrees(&info(&["a", "b"], more), &my, &shape));
        let changed = vec![index("i", &["a", "(`a` + 1)"], false), index("u", &["b"], false)];
        assert!(!agrees(&info(&["a", "b"], changed), &my, &shape));
        let not_null = MyContext {
            columns: vec![
                MyColumnDef {
                    nullable: false,
                    ..def("a")
                },
                def("b"),
            ],
            ..MyContext::default()
        };
        assert!(!agrees(&info(&["a", "b"], indexes()), &not_null, &shape));
    }

    fn reader<'a>(target: &'a ObjectRef, mariadb: bool, sql_mode: &str) -> Reader<'a> {
        Reader {
            mariadb,
            version: if mariadb { (11, 4, 4) } else { (8, 4, 3) },
            target,
            modes: modes(sql_mode),
            unsafe_charset: None,
        }
    }

    fn row(name: &str, ty: &str, data_type: &str, default: Option<&str>, extra: &str) -> ColumnRow {
        (
            name.into(),
            ty.into(),
            data_type.into(),
            "YES".into(),
            default.map(String::from),
            Some(extra.into()),
            None,
            None,
            Some(String::new()),
            None,
        )
    }

    #[test]
    fn columns_combine_columns_and_show_create() {
        let target = ObjectRef {
            schema: Some("db".into()),
            name: "t".into(),
        };
        let my = reader(&target, false, "STRICT_TRANS_TABLES");
        let maria = reader(&target, true, "STRICT_TRANS_TABLES");
        // MySQL `ex`: the expression read back from COLUMN_DEFAULT's escaping.
        let ex = column_def(
            row(
                "ex",
                "varchar(20)",
                "varchar",
                Some(r"concat(_latin1\'a\\\'\',_latin1\'b\\\\c\')"),
                "DEFAULT_GENERATED",
            ),
            Some(definition(MYSQL_CREATE, "ex", false)),
            None,
            &my,
        );
        assert_eq!(ex.default.as_deref(), Some(r"concat(_latin1'a\'',_latin1'b\\c')"));
        assert!(ex.default_is_expression);
        assert_eq!(ex.unsupported_attribute, None);
        // A character set SHOW CREATE TABLE does not print is not restated.
        let mut shown = row("ex", "varchar(20)", "varchar", None, "");
        shown.6 = Some("utf8mb4".into());
        shown.7 = Some("utf8mb4_0900_ai_ci".into());
        let plain = column_def(shown.clone(), Some(" varchar(20) DEFAULT NULL"), None, &my);
        assert_eq!((plain.charset, plain.collation), (None, None));
        let collated = column_def(
            shown,
            Some(" varchar(20) COLLATE utf8mb4_0900_ai_ci DEFAULT NULL"),
            None,
            &my,
        );
        assert_eq!(
            (collated.charset, collated.collation.as_deref()),
            (None, Some("utf8mb4_0900_ai_ci"))
        );
        // COLUMN_FORMAT only shows in SHOW CREATE TABLE.
        let cf = column_def(
            row("cf", "int", "int", None, ""),
            Some(definition(MYSQL_CREATE, "cf", false)),
            None,
            &my,
        );
        assert_eq!(cf.unsupported_attribute.as_deref(), Some("COLUMN_FORMAT"));
        // No definition found: refused.
        let lost = column_def(row("zz", "int", "int", None, ""), None, None, &my);
        assert_eq!(lost.unsupported_attribute.as_deref(), Some(UNREAD));
        // MariaDB JSON: the check is restated.
        let j = column_def(
            (
                "j".into(),
                "longtext".into(),
                "longtext".into(),
                "YES".into(),
                Some("NULL".into()),
                Some(String::new()),
                Some("utf8mb4".into()),
                Some("utf8mb4_bin".into()),
                Some(String::new()),
                None,
            ),
            Some(definition(MARIA_CREATE, "j", false)),
            Some(&HashMap::new()),
            &maria,
        );
        assert!(j.json_check);
        assert_eq!(j.default, None);
        assert_eq!(
            (j.charset.as_deref(), j.collation.as_deref()),
            (Some("utf8mb4"), Some("utf8mb4_bin"))
        );
        assert_eq!(j.unsupported_attribute, None);
        // MariaDB geometry whose SRID could not be read.
        let p = column_def(
            row("p", "point", "point", None, ""),
            Some(" point DEFAULT NULL"),
            None,
            &maria,
        );
        assert_eq!(p.unsupported_attribute.as_deref(), Some(UNREAD_SRID));
        let srids: HashMap<String, i64> = [("p".to_string(), 4326)].into_iter().collect();
        let p = column_def(
            row("p", "point", "point", None, ""),
            Some(" point DEFAULT NULL"),
            Some(&srids),
            &maria,
        );
        assert_eq!(p.srid, Some(4326));
        // A type that would reach past its place.
        let odd = column_def(
            row("o", "int, DROP COLUMN x", "int", None, ""),
            Some(" int, DROP COLUMN x DEFAULT NULL"),
            None,
            &my,
        );
        assert_eq!(odd.unsupported_attribute.as_deref(), Some(UNSAFE_TEXT));
    }

    /// `db`.`t`: a primary key, a text column, a MariaDB JSON column, a compressed one and a
    /// name with a backtick.
    fn guarded(mariadb: bool) -> (TableInfo, MyContext) {
        let mut info = info(
            &["id", "a", "j", "cp", "x`y"],
            vec![index("PRIMARY", &["id"], true), index("i", &["a"], false)],
        );
        info.primary_key = vec!["id".into()];
        let my = MyContext {
            mariadb,
            version: if mariadb { (11, 4, 4) } else { (8, 4, 3) },
            columns: vec![
                MyColumnDef {
                    nullable: false,
                    ..def("id")
                },
                MyColumnDef {
                    column_type: "varchar(10)".into(),
                    charset: Some("latin1".into()),
                    default: Some(r"it's \ x".into()),
                    comment: "c'1".into(),
                    ..def("a")
                },
                MyColumnDef {
                    column_type: "longtext".into(),
                    json_check: mariadb,
                    ..def("j")
                },
                MyColumnDef {
                    column_type: "blob /*M!100301 COMPRESSED*/".into(),
                    ..def("cp")
                },
                def("x`y"),
            ],
            ..MyContext::default()
        };
        (info, my)
    }

    #[test]
    fn every_plan_the_generator_writes_passes_the_guard() {
        use crate::driver::ddl::{AlterOp, ColumnDefault, ColumnPatch, NewColumn, NewIndex};
        let ops = vec![
            AlterOp::DropIndex { name: "i".into() },
            AlterOp::DropColumn { name: "x`y".into() },
            AlterOp::AlterColumn {
                name: "a".into(),
                patch: ColumnPatch {
                    comment: Some("', DROP TABLE `victim`; -- x".into()),
                    ..ColumnPatch::default()
                },
            },
            AlterOp::AlterColumn {
                name: "j".into(),
                patch: ColumnPatch {
                    name: Some("k".into()),
                    nullable: Some(false),
                    ..ColumnPatch::default()
                },
            },
            AlterOp::AlterColumn {
                name: "cp".into(),
                patch: ColumnPatch {
                    comment: Some("z".into()),
                    ..ColumnPatch::default()
                },
            },
            AlterOp::AddColumn {
                column: NewColumn {
                    name: "n, m".into(),
                    type_name: "enum('a,b', 'c')".into(),
                    nullable: false,
                    default: ColumnDefault::Expression("'a,b'".into()),
                    comment: Some(r"e\'f /* g */".into()),
                },
            },
            AlterOp::AddIndex {
                index: NewIndex {
                    name: "u".into(),
                    columns: vec!["a".into(), "n, m".into()],
                    unique: true,
                },
            },
            AlterOp::RenameTable { name: "t`2".into() },
        ];
        let rename_only = vec![AlterOp::AlterColumn {
            name: "a".into(),
            patch: ColumnPatch {
                name: Some("b".into()),
                ..ColumnPatch::default()
            },
        }];
        for mariadb in [false, true] {
            for sql_mode in ["", "NO_BACKSLASH_ESCAPES", "ANSI_QUOTES"] {
                let (info, base) = guarded(mariadb);
                let my = MyContext {
                    backslash_escapes: !sql_mode.contains("NO_BACKSLASH"),
                    ..base
                };
                for ops in [&ops, &rename_only] {
                    let plan = crate::driver::ddl::mysql::plan(&info, &my, ops)
                        .unwrap_or_else(|e| panic!("{mariadb} {sql_mode}: {e:?}"));
                    for sql in &plan.statements {
                        assert_eq!(
                            shape_refusal(sql, &info, modes(sql_mode)),
                            None,
                            "{mariadb} {sql_mode}: {sql}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn anything_else_is_refused() {
        let (info, _) = guarded(true);
        let t = "ALTER TABLE `db`.`t` ";
        for (sql, why) in [
            ("ALTER TABLE `db`.`victim` DROP COLUMN `a`", NOT_THIS_TABLE),
            ("ALTER TABLE `db`.`t`DROP COLUMN `a`", NOT_THIS_TABLE),
            ("ALTER TABLE `t` DROP COLUMN `a`", NOT_THIS_TABLE),
            ("CREATE INDEX `i2` ON `db`.`victim` (`a`)", NOT_THIS_TABLE),
            ("CREATE INDEX `i2` ON `db`.`t` (`a`)", NOT_THIS_TABLE),
            ("DROP INDEX `i` ON `db`.`t`", NOT_THIS_TABLE),
            ("DROP TABLE `db`.`t`", NOT_THIS_TABLE),
            ("RENAME TABLE `db`.`t` TO `db`.`u`", NOT_THIS_TABLE),
            ("TRUNCATE TABLE `db`.`t`", NOT_THIS_TABLE),
            ("alter table `db`.`t` DROP COLUMN `a`", NOT_THIS_TABLE),
        ] {
            assert_eq!(shape_refusal(sql, &info, modes("")), Some(why), "{sql}");
        }
        for (clauses, why) in [
            ("DROP COLUMN `zz`", NOT_THIS_TABLE),
            ("DROP COLUMN `a` CASCADE", NOT_THIS_TABLE),
            ("DROP INDEX `PRIMARY`", NOT_THIS_TABLE),
            ("DROP INDEX `other`", NOT_THIS_TABLE),
            ("DROP PRIMARY KEY", UNKNOWN_CLAUSE),
            ("DROP FOREIGN KEY `f`", UNKNOWN_CLAUSE),
            ("MODIFY COLUMN `zz` int NULL", NOT_THIS_TABLE),
            ("CHANGE COLUMN `zz` `a` int NULL", NOT_THIS_TABLE),
            ("RENAME COLUMN `zz` TO `a`", NOT_THIS_TABLE),
            ("RENAME COLUMN `a` TO `b` FIRST", UNKNOWN_CLAUSE),
            ("RENAME TO `other`.`t`", NOT_THIS_TABLE),
            ("RENAME TO `u`", NOT_THIS_TABLE),
            ("RENAME TO `db`.`u`,\n  RENAME TO `db`.`v`", NOT_THIS_TABLE),
            ("RENAME INDEX `i` TO `k`", UNKNOWN_CLAUSE),
            ("ADD COLUMN `n` int NULL,\n  ALGORITHM=INPLACE", UNKNOWN_CLAUSE),
            ("ADD COLUMN `n` int NULL,\n  LOCK=NONE", UNKNOWN_CLAUSE),
            ("ADD COLUMN `n` int NULL,\n  ENGINE=MyISAM", UNKNOWN_CLAUSE),
            ("ADD COLUMN `n` int NULL,\n  OWNER TO x", UNKNOWN_CLAUSE),
            ("ADD COLUMN `n` int NULL,\n  ADD FOREIGN KEY (`n`) REFERENCES `victim` (`id`)", UNKNOWN_CLAUSE),
            ("ADD CONSTRAINT `c` CHECK (`a` > 0)", UNKNOWN_CLAUSE),
            ("ADD PRIMARY KEY (`a`)", UNKNOWN_CLAUSE),
            ("ADD INDEX `k` (`a`) USING HASH", UNKNOWN_CLAUSE),
            ("ADD INDEX `k` (`a`(10))", UNKNOWN_CLAUSE),
            ("ADD FULLTEXT INDEX `k` (`a`)", UNKNOWN_CLAUSE),
            ("ADD COLUMN n int NULL", UNKNOWN_CLAUSE),
            ("ADD COLUMN `n` int NULL FIRST", OPTION_REFUSED),
            ("MODIFY COLUMN `a` int NULL AFTER `id`", OPTION_REFUSED),
            ("CHANGE COLUMN `a` `b` int NULL AFTER `id`", OPTION_REFUSED),
            ("ADD COLUMN `n` int NULL REFERENCES `victim` (`id`)", OPTION_REFUSED),
            ("ADD COLUMN `n` int PRIMARY KEY", OPTION_REFUSED),
            ("ADD COLUMN `n` int UNIQUE KEY", OPTION_REFUSED),
            ("ADD COLUMN `n` int NULL PARTITION BY HASH (`id`)", OPTION_REFUSED),
            ("ADD COLUMN `n` int NULL CHECK (`n` > 0)", OPTION_REFUSED),
            ("MODIFY COLUMN `a` longtext NULL CHECK (json_valid(`j`))", OPTION_REFUSED),
            ("MODIFY COLUMN `j` longtext NULL CHECK (`j` > 0)", OPTION_REFUSED),
            ("ADD COLUMN `n` int /*!80000 , DROP COLUMN `a` */", COMMENT_REFUSED),
            ("ADD COLUMN `n` int /* x */ NULL", COMMENT_REFUSED),
            ("ADD COLUMN `n` int /*M!100301 COMPRESSED */", COMMENT_REFUSED),
            ("ADD COLUMN `n` int NULL -- x", COMMENT_REFUSED),
            ("ADD COLUMN `n` int NULL # x", COMMENT_REFUSED),
            ("ADD COLUMN `n` int NULL; DROP TABLE `db`.`t`", UNREADABLE),
            ("ADD COLUMN `n` int NULL COMMENT 'open", UNREADABLE),
            ("ADD COLUMN `n` int(1 NULL", UNREADABLE),
            ("ADD COLUMN `n` int) NULL", UNREADABLE),
            ("ADD COLUMN `n` int NULL\0", UNREADABLE),
        ] {
            let sql = format!("{t}{clauses}");
            assert_eq!(shape_refusal(&sql, &info, modes("")), Some(why), "{sql}");
        }
        // The JSON check of the column itself is what the plan writes.
        let json = format!("{t}MODIFY COLUMN `j` longtext NULL CHECK (json_valid(`j`))");
        assert_eq!(shape_refusal(&json, &info, modes("")), None);
        // A quote that ends early in one mode only: the clause after it is read as code
        // under NO_BACKSLASH_ESCAPES (the session state check refuses the mode change).
        let quote = format!(r"{t}ADD COLUMN `n` int NULL COMMENT 'a\', CHECK (1)");
        assert_eq!(shape_refusal(&quote, &info, modes("")), Some(UNREADABLE));
        assert_eq!(
            shape_refusal(&quote, &info, modes("NO_BACKSLASH_ESCAPES")),
            Some(UNKNOWN_CLAUSE)
        );
    }

    fn state(sql_mode: &str, client: &str, connection: &str, results: Option<&str>) -> SessionState {
        SessionState {
            sql_mode: sql_mode.into(),
            client_charset: client.into(),
            connection_charset: connection.into(),
            results_charset: results.map(String::from),
            autocommit: true,
            lock_wait_timeout: 50,
        }
    }

    #[test]
    fn sessions_that_would_change_what_is_restated_are_refused() {
        let ok = "STRICT_TRANS_TABLES,NO_ENGINE_SUBSTITUTION";
        for (client, connection, results) in [
            ("utf8mb4", "utf8mb4", Some("utf8mb4")),
            ("utf8mb3", "utf8", None),
            ("UTF8MB4", "utf8mb4", Some("utf8mb3")),
        ] {
            assert_eq!(state(ok, client, connection, results).refusal(), None);
        }
        for (client, connection, results) in [
            ("latin1", "utf8mb4", Some("utf8mb4")),
            ("utf8mb4", "latin1", Some("utf8mb4")),
            ("utf8mb4", "utf8mb4", Some("latin1")),
            ("utf8mb4", "utf8mb4", Some("binary")),
            ("gbk", "gbk", Some("gbk")),
        ] {
            assert_eq!(
                state(ok, client, connection, results).refusal(),
                Some(NOT_UTF8),
                "{client} {connection} {results:?}"
            );
        }
        for (mode, why) in [
            ("ANSI_QUOTES,MSSQL,NO_FIELD_OPTIONS", MSSQL_MODE),
            ("STRICT_TRANS_TABLES,empty_string_is_null", EMPTY_STRING_MODE),
            ("PIPES_AS_CONCAT,ORACLE,NO_FIELD_OPTIONS", TYPE_NAMES_MODE),
            ("MAXDB", TYPE_NAMES_MODE),
            ("NO_FIELD_OPTIONS", SHOW_OPTIONS_MODE),
            ("NO_KEY_OPTIONS", SHOW_OPTIONS_MODE),
            ("NO_TABLE_OPTIONS", SHOW_OPTIONS_MODE),
        ] {
            assert_eq!(state(mode, "utf8mb4", "utf8mb4", None).refusal(), Some(why), "{mode}");
        }
        // Flags that only look alike.
        assert_eq!(refused_sql_mode("NO_BACKSLASH_ESCAPES,ANSI_QUOTES,PIPES_AS_CONCAT"), None);
        assert_eq!(refused_sql_mode(""), None);
    }

    #[test]
    fn system_schemas() {
        for s in ["mysql", "MySQL", "information_schema", "PERFORMANCE_SCHEMA", "sys"] {
            assert!(is_system_schema(Some(s)), "{s}");
        }
        for s in ["mysqlx", "sys2", "app", "tablemax_test"] {
            assert!(!is_system_schema(Some(s)), "{s}");
        }
        assert!(!is_system_schema(None));
    }

    #[test]
    fn server_messages_are_bounded() {
        let long = AppError::new(ErrorKind::Query, "x".repeat(MAX_ERROR_CHARS + 10));
        let cut = bounded(long);
        assert_eq!(cut.kind, ErrorKind::Query);
        assert_eq!(cut.message.chars().count(), MAX_ERROR_CHARS + 1);
        assert!(cut.message.ends_with('…'));
        let short = bounded(AppError::new(ErrorKind::Query, "Duplicate entry"));
        assert_eq!(short.message, "Duplicate entry");
    }
}
