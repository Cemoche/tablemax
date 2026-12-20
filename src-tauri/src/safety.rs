//! Safe mode: classifies SQL statements as reads or writes and decides which statements
//! of a batch need a confirmation before anything of the batch is sent.

use serde::Serialize;

use crate::driver::Dialect;
pub use crate::store::SafeMode;
use crate::store::{ConnectionConfig, EnvTag};

pub mod clickhouse;
mod side_effects;
mod tsql;

pub use clickhouse::{OutputClause, clickhouse_output};
pub use tsql::sql_server_single_dml;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StatementClass {
    Read,
    Write,
}

/// The connection's safe mode; `None` ("Default (by environment)") is `ConfirmWrites`
/// on a `prod` connection and `Off` otherwise.
pub fn effective_safe_mode(cfg: &ConnectionConfig) -> SafeMode {
    match cfg.safe_mode {
        Some(mode) => mode,
        None if cfg.env_tag == EnvTag::Prod => SafeMode::ConfirmWrites,
        None => SafeMode::Off,
    }
}

/// The stricter of two modes (`Off` < `ConfirmWrites` < `ConfirmAll`).
pub fn stricter(a: SafeMode, b: SafeMode) -> SafeMode {
    let rank = |m| match m {
        SafeMode::Off => 0,
        SafeMode::ConfirmWrites => 1,
        SafeMode::ConfirmAll => 2,
    };
    if rank(a) >= rank(b) { a } else { b }
}

/// Indices of the statements to confirm before the batch may run (empty: run it).
pub fn needs_confirmation(mode: SafeMode, classes: &[StatementClass]) -> Vec<usize> {
    let confirm = |c: &StatementClass| match mode {
        SafeMode::Off => false,
        SafeMode::ConfirmAll => true,
        SafeMode::ConfirmWrites => *c == StatementClass::Write,
    };
    (0..classes.len())
        .filter(|&i| confirm(&classes[i]))
        .collect()
}

/// Classifies one statement, strictly: it is a `Read` only when it is
/// - a query: first significant word (after comments and opening parentheses) `SELECT`,
///   `WITH`, `VALUES` or `TABLE` (PostgreSQL);
/// - `SHOW …`;
/// - `EXPLAIN` / `DESCRIBE` / `DESC` without `ANALYZE` (it runs the statement) whose
///   explained statement is itself a read query (an allow-list, see [`explain_is_read`]),
///   or in MySQL a bare table name (`DESCRIBE t [col]`);
///
/// and nothing in it (outside strings, quoted identifiers and comments) writes or locks:
/// `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `INTO`, `LOCK`, a `REPLACE` that is not a
/// function call, `FOR UPDATE | SHARE | NO KEY UPDATE | KEY SHARE`, or a call of a
/// built-in function with side effects (`pg_terminate_backend`, `nextval`, `GET_LOCK`,
/// `load_extension`…: the per-dialect list and its rule are in [`side_effects`], the
/// matching in [`calls_side_effect_function`]). Everything else is a `Write`: other
/// statements, more code after a `;`, empty input, and anything the lexer cannot read
/// (unterminated string, quoted identifier or comment).
///
/// The keyword checks look at every depth, not only the top level (PostgreSQL also
/// locks rows for a `FOR UPDATE` in a subquery). What is unknown here is lexed every
/// way, and the statement is a `Read` only when it is one under all readings:
/// - server settings that change how strings end (MySQL `NO_BACKSLASH_ESCAPES` /
///   `ANSI_QUOTES`, PostgreSQL `standard_conforming_strings`);
/// - MySQL / MariaDB executable comments (`/*! … */`, `/*!50000 … */`, `/*M! … */`):
///   each one as code, and as a plain comment ending at the first `*/` (a server below
///   the version, or MySQL for `/*M!`, skips it), in every combination: a server runs
///   some and skips others. More than [`MAX_EXEC_COMMENTS`] of them, a `/*` inside one
///   (a skipped comment may nest another) or a version of more than five digits (the
///   sixth is code for MySQL, version for MariaDB) is a `Write`.
///
/// SQL Server is read by its own module ([`tsql`]): there `sql` is a whole batch, in
/// which statements follow each other without a `;`, so the rule is stricter (only
/// `SELECT` and `WITH`, and no word that starts another statement anywhere). **For SQL
/// Server a `Read` may be several statements** (`select 1 select 2`, `select 1;
/// select 2`), each of them a read: "one statement" is not part of the answer there, and
/// a caller that needs it (a row stream, a widget) has to check it another way.
///
/// ClickHouse is read by its own module too ([`clickhouse`]): one statement, lexed
/// four ways (comments nested or not, heredocs as strings or not), a `Read` only for
/// `SELECT`, `WITH`, `SHOW`, `DESCRIBE`, `EXISTS` and `EXPLAIN` of a query, and never
/// when it calls a table function outside a short list of local ones (`url`, `remote`,
/// `file`… make the server connect out or read its files), a scalar function with the
/// same reach, or sets a setting outside a list of harmless ones.
///
/// Limit: functions are known by name only. A `SELECT` calling a user-defined function
/// that writes, or a function of an extension that is not in the list, is still a `Read`.
pub fn classify(dialect: Dialect, sql: &str) -> StatementClass {
    // A NUL byte ends a comment or a quoted identifier on some servers (MySQL), is a
    // syntax error on others, and never belongs in a statement.
    if sql.contains('\0') {
        return StatementClass::Write;
    }
    if dialect == Dialect::SqlServer {
        return tsql::classify(sql);
    }
    if dialect == Dialect::ClickHouse {
        return clickhouse::classify(sql);
    }
    let readings = lexings(dialect);
    // Fail closed: a dialect with no reading has no reads.
    if readings.is_empty() {
        return StatementClass::Write;
    }
    let chars: Vec<char> = sql.chars().collect();
    let exec_readings = exec_readings(dialect, sql);
    for &lexing in readings {
        for exec_code in 0..exec_readings {
            match tokens(
                &chars,
                Lexing {
                    exec_code,
                    ..lexing
                },
            ) {
                Some(toks) if classify_tokens(dialect, &toks) == StatementClass::Read => {}
                _ => return StatementClass::Write,
            }
        }
    }
    StatementClass::Read
}

/// Whether `sql`, run in a SQL tab session, may change what the later statements of that
/// session do, so that classifying them one by one no longer holds (#643). ClickHouse
/// only: its SQL tab runs in a server session (`session_id`), where a `SET` stays in force
/// for every later request (`SET stream_like_engine_allow_direct_select = 1` makes a
/// `SELECT` from a Kafka table consume messages; `SET dialect = 'prql'` makes the server
/// read later texts as another language). See [`clickhouse::changes_session`].
pub fn changes_session(dialect: Dialect, sql: &str) -> bool {
    dialect == Dialect::ClickHouse && clickhouse::changes_session(sql)
}

/// The class of `sql` run in a SQL tab session: [`classify`], except that every statement
/// of a session where an earlier one may have changed the settings
/// (`session_changed`, see [`changes_session`]) is a `Write`, until the session is replaced
/// (a new SQL tab session, or a reconnect). Safe mode then asks before each statement of
/// that session: what it reads can no longer be told from its text.
pub fn classify_in_session(dialect: Dialect, session_changed: bool, sql: &str) -> StatementClass {
    if session_changed && dialect == Dialect::ClickHouse {
        return StatementClass::Write;
    }
    classify(dialect, sql)
}

/// The classes of a batch run in order in one session ([`classify_in_session`]): a
/// statement after one that [`changes_session`] is a `Write`.
pub fn classify_batch(
    dialect: Dialect,
    session_changed: bool,
    statements: &[String],
) -> Vec<StatementClass> {
    let mut changed = session_changed;
    statements
        .iter()
        .map(|sql| {
            let class = classify_in_session(dialect, changed, sql);
            changed |= changes_session(dialect, sql);
            class
        })
        .collect()
}

/// Executable comments a MySQL statement may hold and still be read every way (each one
/// as code or as a comment: 2^n readings); with more it is a `Write`.
const MAX_EXEC_COMMENTS: u32 = 4;

/// How many ways the MySQL executable comments of `sql` are read: each one a reading can
/// meet doubles them (none, or another dialect: one). Reading `n` of them has bit `i` of
/// [`Lexing::exec_code`] set when the `i`th comment is code.
fn exec_readings(dialect: Dialect, sql: &str) -> u32 {
    let exec_comments = if dialect == Dialect::MySql {
        sql.matches("/*!").count() + sql.matches("/*M!").count()
    } else {
        0
    };
    1 << exec_comments.min(MAX_EXEC_COMMENTS as usize)
}

/// True when `sql` has a `*` other than the one of `count(*)` (`t.*`, `DISTINCT *`,
/// `SELECT*FROM`, in a subquery…) under any reading [`classify`] knows, or cannot be read
/// to its end. A `*` in a string literal, a quoted identifier or a comment does not count
/// and none of them can hide one; a MySQL executable comment is code. For statements that
/// must name every column they read (`driver::accounts`). Fails closed: a dialect with no
/// reading (SQL Server for now) always has one.
#[cfg(test)]
pub(crate) fn star_outside_count(dialect: Dialect, sql: &str) -> bool {
    let chars: Vec<char> = sql.chars().collect();
    let readings = lexings(dialect);
    // Every reading of the executable comments too: one of them is the code reading.
    let exec_readings = exec_readings(dialect, sql);
    let star = |lexing: Lexing| match tokens(&chars, lexing) {
        None => true,
        Some(toks) => toks.iter().enumerate().any(|(k, t)| {
            let count = k >= 2
                && toks[k - 1] == Tok::Open
                && toks[k - 2] == Tok::Word("COUNT".into())
                && toks.get(k + 1) == Some(&Tok::Close);
            *t == Tok::Punct('*') && !count
        }),
    };
    readings.is_empty()
        || readings.iter().any(|&lexing| {
            (0..exec_readings).any(|exec_code| {
                star(Lexing {
                    exec_code,
                    ..lexing
                })
            })
        })
}

/// For metrics board widgets (`driver::readonly`, a barrier of its own next to
/// [`classify`]): true when, under every reading [`classify`] knows (string syntaxes,
/// MySQL executable comments as code and as comments), `sql` is one statement whose first
/// token is one of `keywords` (upper case) and holds none of `banned` as a word. Only `;`
/// may follow the first `;`. Fails closed like [`classify`]: a NUL byte, a text a reading
/// cannot read to its end, or a dialect with no reading (SQL Server for now) is false.
pub(crate) fn one_statement_starting_with(
    dialect: Dialect,
    sql: &str,
    keywords: &[&str],
    banned: &[&str],
) -> bool {
    if sql.contains('\0') {
        return false;
    }
    let readings = lexings(dialect);
    let chars: Vec<char> = sql.chars().collect();
    let exec_readings = exec_readings(dialect, sql);
    let fits = |toks: &[Tok]| {
        matches!(toks.first(), Some(first) if is_word(first, keywords))
            && toks
                .iter()
                .skip_while(|t| **t != Tok::Semi)
                .all(|t| *t == Tok::Semi)
            && !toks.iter().any(|t| is_word(t, banned))
    };
    !readings.is_empty()
        && readings.iter().all(|&lexing| {
            (0..exec_readings).all(|exec_code| {
                tokens(
                    &chars,
                    Lexing {
                        exec_code,
                        ..lexing
                    },
                )
                .is_some_and(|toks| fits(&toks))
            })
        })
}

/// Whether `text` is one SQL expression that cannot reach past the place it is written
/// into (a column type or default inside a DDL statement: `ddl::fragment`), under every
/// reading of the lexer that [`classify`] uses (server settings that change how strings
/// end, MySQL executable comments): no NUL character; every string, quoted identifier and
/// dollar-quoted string closed; parentheses balanced; no `;`; no comment of any kind (`--`,
/// `/* */`, MySQL `#`, executable comments `/*! */` / `/*M! */` and optimizer hints); no `,`
/// outside parentheses; something to read. `Err` is the reason, from the server's default
/// reading when it fails there, else a hint about backslashes (the only thing the other
/// readings change once comments are refused). Fails closed, like [`classify`]: a dialect
/// with no reading (SQL Server for now) has no expression.
pub(crate) fn single_expression(dialect: Dialect, text: &str) -> Result<(), &'static str> {
    let readings = lexings(dialect);
    if readings.is_empty() {
        return Err("cannot be read in this SQL dialect yet");
    }
    if text.contains('\0') {
        return Err("contains a NUL character");
    }
    let chars: Vec<char> = text.chars().collect();
    for (n, &lexing) in readings.iter().enumerate() {
        if let Err(reason) = one_expression(&chars, lexing) {
            return Err(if n == 0 {
                reason
            } else {
                "a backslash in quotes reads differently under another server setting \
                 (write a quote as '')"
            });
        }
    }
    Ok(())
}

/// [`single_expression`] under one reading.
fn one_expression(chars: &[char], lexing: Lexing) -> Result<(), &'static str> {
    const UNBALANCED: &str = "unbalanced parentheses";
    let mut comment = false;
    let toks = lex(chars, lexing, &mut comment);
    if comment {
        return Err("comments are not allowed");
    }
    let toks = toks.ok_or("unterminated quote")?;
    if toks.is_empty() {
        return Err("empty");
    }
    let mut depth = 0usize;
    for t in &toks {
        match t {
            Tok::Semi => return Err("a ';' would end the statement"),
            Tok::Open => depth += 1,
            Tok::Close => depth = depth.checked_sub(1).ok_or(UNBALANCED)?,
            Tok::Punct(',') if depth == 0 => {
                return Err("more than one expression (a ',' outside parentheses)");
            }
            _ => {}
        }
    }
    if depth == 0 { Ok(()) } else { Err(UNBALANCED) }
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    /// An unquoted word (keyword or identifier), uppercased.
    Word(String),
    Open,
    Close,
    Semi,
    /// A string literal or a quoted identifier (never a keyword). Carries its text,
    /// uppercased like a word, when it is short enough to be a name (see [`quoted`]):
    /// `"pg_terminate_backend"(1)` calls the function.
    Quoted(Option<String>),
    /// A number or a parameter (`$1`).
    Literal,
    /// Any other character (operators, `,`, `.`, `=`…).
    Punct(char),
}

/// One reading of the string syntax (see [`classify`]).
#[derive(Debug, Clone, Copy)]
struct Lexing {
    dialect: Dialect,
    /// Backslash escapes in `'…'` (MySQL by default, PostgreSQL with
    /// `standard_conforming_strings = off`).
    single_backslash: bool,
    /// Backslash escapes in `"…"` (MySQL without `ANSI_QUOTES`).
    double_backslash: bool,
    /// MySQL / MariaDB: bit `n` set reads the content of the statement's `n`th
    /// executable comment as code; clear, as a plain comment ending at the first `*/`
    /// (what a server below a `/*!50000` version, or MySQL for MariaDB's `/*M!`, reads).
    /// Unversioned `/*! … */` is always run, but is read both ways too: a statement
    /// whose readings differ is not worth trusting.
    exec_code: u32,
}

fn lexings(dialect: Dialect) -> &'static [Lexing] {
    const fn l(dialect: Dialect, single_backslash: bool, double_backslash: bool) -> Lexing {
        Lexing {
            dialect,
            single_backslash,
            double_backslash,
            exec_code: 0,
        }
    }
    const PG: &[Lexing] = &[
        l(Dialect::Postgres, false, false),
        l(Dialect::Postgres, true, false),
    ];
    const MYSQL: &[Lexing] = &[
        // Default, NO_BACKSLASH_ESCAPES, ANSI_QUOTES ([`classify`] adds the readings of
        // the executable comments to each).
        l(Dialect::MySql, true, true),
        l(Dialect::MySql, false, false),
        l(Dialect::MySql, true, false),
    ];
    const SQLITE: &[Lexing] = &[l(Dialect::Sqlite, false, false)];
    match dialect {
        Dialect::Postgres => PG,
        Dialect::MySql => MYSQL,
        Dialect::Sqlite => SQLITE,
        // T-SQL has its own reader (`tsql`, for `classify` only). This lexer has no
        // T-SQL reading, so what is built on it (`star_outside_count`,
        // `one_statement_starting_with`, `single_expression`) still fails closed.
        Dialect::SqlServer => &[],
        // ClickHouse has its own reader as well (`clickhouse`, for `classify` and
        // `clickhouse_output`): board queries and DDL fragments stay refused.
        Dialect::ClickHouse => &[],
    }
}

/// The byte order mark, U+FEFF (see its SQLite case in [`tokens`]).
const BOM: char = '\u{feff}';

/// Whitespace for the SQL lexers (ASCII only: other characters can be identifier parts).
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

fn is_word_start(c: char, dialect: Dialect) -> bool {
    c.is_ascii_alphabetic()
        || c == '_'
        || !c.is_ascii()
        || (c == '$' && dialect != Dialect::Postgres)
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$' || !c.is_ascii()
}

/// Index just past the closing `quote` of a literal or quoted identifier whose content
/// starts at `i` (a doubled quote is an escaped one); `None` when unterminated.
fn skip_quoted(chars: &[char], mut i: usize, quote: char, backslash: bool) -> Option<usize> {
    while i < chars.len() {
        let c = chars[i];
        if backslash && c == '\\' {
            i += 2;
        } else if c == quote {
            if chars.get(i + 1) == Some(&quote) {
                i += 2;
            } else {
                return Some(i + 1);
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Longest quoted text kept as a possible function name: identifiers have at most 64
/// characters in MySQL and 63 bytes in PostgreSQL, and no listed name comes close.
const MAX_NAME_CHARS: usize = 64;

/// The token of a string literal or quoted identifier with this `content` (the text
/// between its quotes, escapes left as written: a listed name has nothing to escape).
fn quoted(content: &[char]) -> Tok {
    Tok::Quoted((content.len() <= MAX_NAME_CHARS).then(|| {
        content
            .iter()
            .collect::<String>()
            .trim()
            .to_ascii_uppercase()
    }))
}

fn starts_with(chars: &[char], i: usize, s: &str) -> bool {
    (i..).zip(s.chars()).all(|(j, c)| chars.get(j) == Some(&c))
}

fn find(chars: &[char], from: usize, s: &[char]) -> Option<usize> {
    (from..=chars.len().checked_sub(s.len())?).find(|&j| chars[j..j + s.len()] == *s)
}

/// The statement's significant tokens (comments dropped), or `None` when it cannot be
/// read to its end.
fn tokens(chars: &[char], lx: Lexing) -> Option<Vec<Tok>> {
    lex(chars, lx, &mut false)
}

/// [`tokens`], also setting `saw_comment` as soon as a comment starts (executable comments
/// included, whether read as code or as a comment), even when the text cannot be read to
/// its end.
fn lex(chars: &[char], lx: Lexing, saw_comment: &mut bool) -> Option<Vec<Tok>> {
    let mysql = lx.dialect == Dialect::MySql;
    let pg = lx.dialect == Dialect::Postgres;
    let n = chars.len();
    let mut out = Vec::new();
    // Inside a MySQL executable comment, whose content is code.
    let mut in_exec = false;
    // Executable comments met so far.
    let mut exec_seen = 0;
    let mut i = 0;
    while i < n {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if is_space(c) {
            i += 1;
        } else if (c == '-'
            && next == Some('-')
            // MySQL: `--` starts a comment only before an ASCII space or control
            // character (U+0085 and the like are identifier characters).
            && (!mysql
                || chars
                    .get(i + 2)
                    .is_none_or(|&c| is_space(c) || c.is_ascii_control())))
            || (c == '#' && mysql)
        {
            *saw_comment = true;
            // To the end of the line: `\n`, and for PostgreSQL `\r` too.
            while i < n && chars[i] != '\n' && !(pg && chars[i] == '\r') {
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            *saw_comment = true;
            let exec = mysql && (starts_with(chars, i, "/*!") || starts_with(chars, i, "/*M!"));
            let as_code = exec && (lx.exec_code >> exec_seen) & 1 == 1;
            if exec {
                exec_seen += 1;
                if exec_seen > MAX_EXEC_COMMENTS {
                    return None;
                }
            }
            if as_code {
                if in_exec {
                    return None;
                }
                in_exec = true;
                i += if chars[i + 2] == '!' { 3 } else { 4 };
                // The optional minimum server version: five digits (`/*!50000 …`).
                // Fewer are code; of more, MySQL reads five and MariaDB six.
                match chars[i..].iter().take_while(|c| c.is_ascii_digit()).count() {
                    0..=4 => {}
                    5 => i += 5,
                    _ => return None,
                }
            } else {
                // PostgreSQL comments nest; MySQL and SQLite ones end at the first `*/`
                // (a nested `/*` inside an executable comment is not looked at here).
                let mut depth = 1;
                i += 2;
                while depth > 0 {
                    if i >= n {
                        return None;
                    }
                    if starts_with(chars, i, "*/") {
                        depth -= 1;
                        i += 2;
                    } else if exec && starts_with(chars, i, "/*") {
                        // A server skipping an executable comment lets it hold one
                        // nested comment, and ends it at the second `*/`.
                        return None;
                    } else if pg && starts_with(chars, i, "/*") {
                        depth += 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
        } else if c == '*' && next == Some('/') && in_exec {
            in_exec = false;
            i += 2;
        } else if c == '\'' || c == '"' || (c == '`' && !pg) {
            let backslash = match c {
                '\'' => lx.single_backslash,
                '"' => mysql && lx.double_backslash,
                _ => false,
            };
            let end = skip_quoted(chars, i + 1, c, backslash)?;
            out.push(quoted(&chars[i + 1..end - 1]));
            i = end;
        } else if c == '[' && lx.dialect == Dialect::Sqlite {
            let end = i + 1 + chars[i + 1..].iter().position(|&c| c == ']')?;
            out.push(quoted(&chars[i + 1..end]));
            i = end + 1;
        } else if c == '$' && pg {
            i += 1;
            if next.is_some_and(|c| c.is_ascii_digit()) {
                // A parameter: `$1`.
                while i < n && chars[i].is_ascii_digit() {
                    i += 1;
                }
                out.push(Tok::Literal);
            } else {
                let mut j = i;
                while j < n && is_word_char(chars[j]) && chars[j] != '$' {
                    j += 1;
                }
                if chars.get(j) == Some(&'$') {
                    // A dollar-quoted string: `$$…$$` or `$tag$…$tag$`.
                    let delim = &chars[i - 1..=j];
                    let end = find(chars, j + 1, delim)?;
                    i = end + delim.len();
                    out.push(Tok::Quoted(None));
                } else {
                    out.push(Tok::Punct('$'));
                }
            }
        } else if is_word_start(c, lx.dialect) {
            if lx.dialect == Dialect::Sqlite && c == BOM {
                // SQLite skips a byte order mark at the start of a token like a space:
                // `\u{feff}update` is `UPDATE`.
                i += 1;
                continue;
            }
            let start = i;
            while i < n && is_word_char(chars[i]) {
                i += 1;
            }
            let word = chars[start..i]
                .iter()
                .collect::<String>()
                .to_ascii_uppercase();
            if lx.dialect == Dialect::Sqlite && word.contains(BOM) {
                // Inside a name it should be part of it; not worth trusting.
                return None;
            }
            if pg && word == "E" && chars.get(i) == Some(&'\'') {
                // PostgreSQL escape string: E'…' always takes backslash escapes.
                i = skip_quoted(chars, i + 1, '\'', true)?;
                out.push(Tok::Quoted(None));
            } else {
                out.push(Tok::Word(word));
            }
        } else if c.is_ascii_digit() {
            while i < n && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            // An exponent belongs to the number: in `1e1into` the keyword is `into`.
            if matches!(chars.get(i), Some('e' | 'E')) {
                let digits = i + 1 + usize::from(matches!(chars.get(i + 1), Some('+' | '-')));
                if chars.get(digits).is_some_and(char::is_ascii_digit) {
                    i = digits;
                    while i < n && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            out.push(Tok::Literal);
        } else {
            out.push(match c {
                '(' => Tok::Open,
                ')' => Tok::Close,
                ';' => Tok::Semi,
                c => Tok::Punct(c),
            });
            i += 1;
        }
    }
    (!in_exec).then_some(out)
}

fn is_word(t: &Tok, words: &[&str]) -> bool {
    matches!(t, Tok::Word(w) if words.contains(&w.as_str()))
}

/// True when a token writes or locks anywhere in the statement, or the statement calls
/// a function with side effects ([`calls_side_effect_function`]).
fn writes_or_locks(dialect: Dialect, toks: &[Tok]) -> bool {
    toks.iter().enumerate().any(|(i, t)| {
        let next = toks.get(i + 1);
        is_word(t, &["INSERT", "UPDATE", "DELETE", "MERGE", "INTO", "LOCK"])
            || (is_word(t, &["REPLACE"]) && next != Some(&Tok::Open))
            || (is_word(t, &["FOR"])
                && next.is_some_and(|n| is_word(n, &["UPDATE", "SHARE", "NO", "KEY"])))
    }) || calls_side_effect_function(dialect, toks)
}

/// True when the statement uses a built-in function with side effects: one of the
/// dialect's list in [`side_effects`], which states the rule and its limits.
///
/// A call is a name directly before a `(` (comments and whitespace are not tokens),
/// at any depth (CTE, subquery, `WHERE`, `FROM f(…)`), compared without case. Only the
/// last part of a qualified name counts (`pg_catalog.pg_terminate_backend`, but also a
/// user function of that name in another schema), and a quoted name is a name
/// (`"pg_terminate_backend"(1)`, MySQL `` `get_lock`(…) ``, SQLite `[load_extension](…)`;
/// string quotes too: no query has a string right before a `(`).
///
/// PostgreSQL also calls `f(x)` when it is written `x.f`, without any `(`
/// (`(1234).pg_terminate_backend`, `(pid).pg_cancel_backend`, `('s'::regclass).nextval`,
/// `pid.pg_cancel_backend` for a column `pid`): there, a listed name directly after a
/// `.` is a call. This takes a column or a relation named like a listed function for
/// one (`t.setval`, `public.dblink_log`).
///
/// Fails closed where the name cannot be compared:
/// - PostgreSQL `U&"…"`, with or without `UESCAPE`, before a `(` or after a `.`: its
///   Unicode escapes are not decoded;
/// - MySQL / MariaDB names with a non-ASCII character: both servers look loadable
///   functions up through an accent-insensitive collation (`sql_udf.cc`). Native
///   functions are not (`gét_lock` does not exist on MySQL 8.4 and MariaDB 11.4).
///
/// Other forms without a `(`: MariaDB `NEXT VALUE FOR seq` and `seq.nextval`, and the
/// names in [`side_effects::bare`] (SQLite table-valued functions are tables too).
///
/// `SHOW` and `EXPLAIN` are checked like queries: MySQL and MariaDB evaluate the
/// condition of `SHOW … WHERE`, and run the subquery of a derived table to explain
/// the query around it (`EXPLAIN SELECT * FROM (SELECT GET_LOCK(…)) t` takes the lock).
fn calls_side_effect_function(dialect: Dialect, toks: &[Tok]) -> bool {
    let pg = dialect == Dialect::Postgres;
    let name_at = |i: usize| match toks.get(i)? {
        Tok::Word(w) => Some(w.as_str()),
        Tok::Quoted(q) => q.as_deref(),
        _ => None,
    };
    let listed = |name: &str| {
        side_effects::is_listed(dialect, name) || (dialect == Dialect::MySql && !name.is_ascii())
    };
    toks.iter().enumerate().any(|(i, t)| match t {
        Tok::Open => {
            i > 0 && (name_at(i - 1).is_some_and(listed) || (pg && is_unicode_quoted(&toks[..i])))
        }
        Tok::Word(_) | Tok::Quoted(Some(_)) => {
            let name = name_at(i).unwrap_or_default();
            let after_dot = i > 0 && toks[i - 1] == Tok::Punct('.');
            side_effects::bare(dialect)
                .iter()
                .any(|b| name.eq_ignore_ascii_case(b))
                || (name == "NEXT"
                    && is_word_at(toks, i + 1, "VALUE")
                    && is_word_at(toks, i + 2, "FOR"))
                || (after_dot
                    && match dialect {
                        Dialect::Postgres => listed(name) || starts_unicode_quoted(&toks[i..]),
                        Dialect::MySql => name == "NEXTVAL",
                        Dialect::Sqlite => false,
                        // Never reached (`lexings` has no T-SQL or ClickHouse reading:
                        // both have their own reader); closed.
                        Dialect::SqlServer | Dialect::ClickHouse => true,
                    })
        }
        _ => false,
    })
}

fn is_word_at(toks: &[Tok], i: usize, word: &str) -> bool {
    matches!(toks.get(i), Some(Tok::Word(w)) if w == word)
}

/// True when `toks` ends with a PostgreSQL Unicode-escaped identifier: `U&"…"`, with
/// an optional `UESCAPE '…'`.
fn is_unicode_quoted(toks: &[Tok]) -> bool {
    let toks = match toks {
        [head @ .., Tok::Word(w), Tok::Quoted(_)] if w == "UESCAPE" => head,
        _ => toks,
    };
    matches!(toks, [.., Tok::Word(u), Tok::Punct('&'), Tok::Quoted(_)] if u == "U")
}

/// True when `toks` starts with a PostgreSQL Unicode-escaped identifier: `U&"…"`.
fn starts_unicode_quoted(toks: &[Tok]) -> bool {
    matches!(toks, [Tok::Word(u), Tok::Punct('&'), Tok::Quoted(_), ..] if u == "U")
}

/// Classifies one reading of a statement. MySQL and MariaDB get a second look when a
/// word has a non-ASCII character: the classifier reads it as the server does with a
/// UTF-8 client character set (the driver's), where it is an identifier character.
/// With a single-byte one (after `SET NAMES latin1`) each of its UTF-8 bytes is a
/// character of its own, and some are spaces (the second byte of `à` and of a no-break
/// space is one in latin1): `SELECT 1 AS à INTO @v` without the spaces writes `@v`. So
/// the statement must also be a read with every such word cut at these characters.
fn classify_tokens(dialect: Dialect, toks: &[Tok]) -> StatementClass {
    let class = classify_reading(dialect, toks);
    let non_ascii_word = |t: &Tok| matches!(t, Tok::Word(w) if !w.is_ascii());
    if class == StatementClass::Write
        || dialect != Dialect::MySql
        || !toks.iter().any(non_ascii_word)
    {
        return class;
    }
    let mut cut = Vec::with_capacity(toks.len());
    for tok in toks {
        match tok {
            Tok::Word(w) if !w.is_ascii() => cut.extend(
                w.split(|c: char| !c.is_ascii())
                    .filter(|part| !part.is_empty())
                    .map(|part| Tok::Word(part.to_string())),
            ),
            other => cut.push(other.clone()),
        }
    }
    classify_reading(dialect, &cut)
}

fn classify_reading(dialect: Dialect, toks: &[Tok]) -> StatementClass {
    // Code after a `;` is another statement (some drivers run them all in one call).
    let end = toks
        .iter()
        .position(|t| *t == Tok::Semi)
        .unwrap_or(toks.len());
    if toks[end..].iter().any(|t| *t != Tok::Semi) {
        return StatementClass::Write;
    }
    if is_read(dialect, &toks[..end]) {
        StatementClass::Read
    } else {
        StatementClass::Write
    }
}

fn is_read(dialect: Dialect, toks: &[Tok]) -> bool {
    match toks.first() {
        Some(Tok::Word(w)) if w == "SHOW" => !writes_or_locks(dialect, toks),
        Some(Tok::Word(w)) if matches!(w.as_str(), "EXPLAIN" | "DESCRIBE" | "DESC") => {
            explain_is_read(dialect, &toks[1..])
        }
        _ => query_is_read(dialect, toks),
    }
}

/// A query that only reads: `SELECT`, `WITH`, `VALUES` or (PostgreSQL) `TABLE`, possibly
/// parenthesized, with nothing in it that writes or locks.
fn query_is_read(dialect: Dialect, toks: &[Tok]) -> bool {
    let Some(Tok::Word(first)) = toks.iter().find(|t| **t != Tok::Open) else {
        return false;
    };
    let read = match first.as_str() {
        "SELECT" | "WITH" | "VALUES" => true,
        "TABLE" => dialect == Dialect::Postgres,
        _ => false,
    };
    read && !writes_or_locks(dialect, toks)
}

/// What follows `EXPLAIN` / `DESCRIBE` / `DESC`. A read only without `ANALYZE` (it runs
/// the statement) and when, past the options, what is explained is itself a read query
/// (an allow-list: `EXPLAIN (…) CREATE TABLE … AS`, `EXECUTE …` are writes), or, in
/// MySQL, a bare table name with an optional column (`DESCRIBE t [col]`).
///
/// PostgreSQL takes any identifier as an option name, quoted ones included
/// (`("analyze")`, `U&"…"`): its option list may only hold unquoted words, numbers and
/// commas.
fn explain_is_read(dialect: Dialect, rest: &[Tok]) -> bool {
    if rest.iter().any(|t| is_word(t, &["ANALYZE", "ANALYSE"])) {
        return false;
    }
    let mut rest = rest;
    if dialect == Dialect::Postgres && rest.first() == Some(&Tok::Open) {
        let Some(close) = matching_close(rest) else {
            return false;
        };
        let plain = |t: &Tok| matches!(t, Tok::Word(_) | Tok::Literal | Tok::Punct(','));
        if !rest[1..close].iter().all(plain) {
            return false;
        }
        rest = &rest[close + 1..];
    } else {
        loop {
            rest = match rest {
                [Tok::Word(w), tail @ ..]
                    if matches!(w.as_str(), "VERBOSE" | "EXTENDED" | "PARTITIONS") =>
                {
                    tail
                }
                [Tok::Word(q), Tok::Word(p), tail @ ..] if q == "QUERY" && p == "PLAN" => tail,
                [Tok::Word(f), Tok::Punct('='), Tok::Word(_), tail @ ..] if f == "FORMAT" => tail,
                _ => break,
            };
        }
    }
    query_is_read(dialect, rest) || (dialect == Dialect::MySql && is_bare_name(dialect, rest))
}

/// Index of the `)` closing the `(` at `toks[0]`.
fn matching_close(toks: &[Tok]) -> Option<usize> {
    let mut depth = 0usize;
    for (i, t) in toks.iter().enumerate() {
        match t {
            Tok::Open => depth += 1,
            Tok::Close => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Statement keywords never taken for a table name in [`is_bare_name`] (a table named
/// like one has to be quoted there).
const STATEMENT_WORDS: &[&str] = &[
    "SELECT",
    "WITH",
    "VALUES",
    "TABLE",
    "SHOW",
    "EXPLAIN",
    "DESCRIBE",
    "DESC",
    "EXECUTE",
    "CREATE",
    "ALTER",
    "DROP",
    "TRUNCATE",
    "RENAME",
    "CALL",
    "DO",
    "SET",
    "DECLARE",
    "PREPARE",
    "DEALLOCATE",
    "GRANT",
    "REVOKE",
    "LOAD",
    "HANDLER",
    "OPTIMIZE",
    "REPAIR",
    "CHECK",
    "FLUSH",
    "KILL",
    "RESET",
    "PURGE",
    "INSTALL",
    "UNINSTALL",
    "COPY",
];

/// `name`, `schema.name` (each part an unquoted non-keyword word or a quoted name), then
/// at most one more such part (a column) or a pattern string, and nothing else.
fn is_bare_name(dialect: Dialect, toks: &[Tok]) -> bool {
    let part = |t: Option<&Tok>| match t {
        Some(Tok::Word(w)) => !STATEMENT_WORDS.contains(&w.as_str()),
        Some(Tok::Quoted(_)) => true,
        _ => false,
    };
    if !part(toks.first()) || writes_or_locks(dialect, toks) {
        return false;
    }
    let mut i = 1;
    while toks.get(i) == Some(&Tok::Punct('.')) && part(toks.get(i + 1)) {
        i += 2;
    }
    if part(toks.get(i)) {
        i += 1;
    }
    i == toks.len()
}

#[cfg(test)]
mod tests {

    /// #643: on ClickHouse, a statement after one that may change the session's settings is
    /// a write, in the same batch and in the batches after it; other dialects are not
    /// concerned.
    #[test]
    fn a_session_whose_settings_changed_has_no_reads() {
        use StatementClass::{Read, Write};
        let batch = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let ch = Dialect::ClickHouse;
        assert_eq!(
            classify_batch(
                ch,
                false,
                &batch(&["SELECT 1", "SET dialect = 'prql'", "SELECT 1"])
            ),
            [Read, Write, Write]
        );
        assert_eq!(
            classify_batch(ch, false, &batch(&["SELECT 1", "SHOW TABLES"])),
            [Read, Read]
        );
        assert_eq!(classify_batch(ch, true, &batch(&["SELECT 1"])), [Write]);
        assert!(changes_session(ch, "SET max_threads = 1"));
        assert!(!changes_session(ch, "SELECT 1"));
        assert_eq!(classify_in_session(ch, true, "SELECT 1"), Write);
        assert_eq!(classify_in_session(ch, false, "SELECT 1"), Read);
        for d in [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite] {
            assert!(!changes_session(d, "SET search_path = x"));
            assert_eq!(
                classify_batch(d, true, &batch(&["SET x = 1", "SELECT 1"])),
                [Write, Read]
            );
        }
    }
    use super::*;
    use crate::driver::DriverKind;
    use crate::driver::tls::SslConfig;
    use crate::store::{ConnectionStore, EnvTag, PasswordMode};
    use StatementClass::{Read, Write};

    const ALL: [Dialect; 3] = [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite];

    fn check(dialects: &[Dialect], cases: &[&str], want: StatementClass) {
        for &d in dialects {
            for sql in cases {
                assert_eq!(classify(d, sql), want, "{d:?}: {sql:?}");
            }
        }
    }

    #[test]
    fn reads_are_reads() {
        check(
            &ALL,
            &[
                "select 1",
                "SELECT * FROM t WHERE a = 1 ORDER BY b DESC",
                "  (select a from t)",
                "((select 1))",
                "(select 1) union (select 2)",
                "select 1;",
                "select 1 ;  \n",
                "show tables",
                "SHOW COLUMNS FROM t",
                "explain select * from t",
                "explain select 'analyze'",
                "with a as (select 1) select * from a",
                "with recursive c(x) as (select 1 union all select x + 1 from c where x < 3) \
                 select * from c",
                "values (1)",
                "/* leading */ select 1",
                "-- leading\nselect 1",
                "select 1 -- ; delete from t",
                "select 1 /* ; delete from t */",
                "select ';' as x",
                "select '/* ; delete from t */'",
                "select 'it''s; delete from t'",
                "select \"delete\" from t",
                "select \"a\"\"; delete from t\" from t",
                "select substring('abc' from 1 for 2)",
                "select replace(name, 'a', 'b') from t",
            ],
            Read,
        );
        check(
            &[Dialect::Postgres],
            &[
                "table t",
                "TABLE public.t",
                "select $$; delete from t$$",
                "select $body$ ; delete from t $body$",
                "select $a$ $b$ ; delete $b$ $a$",
                "select e'it\\'s ; delete from t'",
                "select E'\\\\'",
                "select a$b$ from t",
                "select $1",
                "explain (format json) select 1",
                "explain (verbose, costs 0, format json) select * from t",
                "explain verbose select 1",
                "select 1 # 2",
                "select 1 --x; delete from t",
                "select 1 /* a /* b */ ; delete from t */",
            ],
            Read,
        );
        check(
            &[Dialect::MySql],
            &[
                "describe t",
                "desc t",
                "DESCRIBE db.t",
                "describe `t` `col`",
                "describe t 'a%'",
                "explain t",
                "explain format=json select 1",
                "explain extended select 1",
                "select 1 /*!50000 , 2 */",
                "select `delete` from t",
                "select `a``; delete from t` from t",
                "select 1 # ; delete from t",
                "select 1 --1",
                "select 1 -- ; delete from t",
                "select 'a\\\\' from t",
                "select \"a ; delete\" from t",
                "select 1 /*+ BKA(t) */",
            ],
            Read,
        );
        check(
            &[Dialect::Sqlite],
            &[
                "explain query plan select * from t",
                "explain select 1",
                "select [delete] from t",
                "select [a;delete from t] from t",
                "select `a; delete` from t",
                "select 'C:\\' from t",
            ],
            Read,
        );
    }

    #[test]
    fn writes_are_writes() {
        check(
            &ALL,
            &[
                "insert into t values (1)",
                "update t set a = 1",
                "delete from t",
                "merge into t using s on t.id = s.id when matched then delete",
                "create table x(a int)",
                "drop table t",
                "alter table t add b int",
                "truncate t",
                "grant select on t to u",
                "revoke select on t from u",
                "set search_path = x",
                "use db",
                "call p()",
                "do $$begin end$$",
                "copy t to stdout",
                "vacuum",
                "analyze t",
                "begin",
                "start transaction",
                "commit",
                "rollback",
                "replace into t values (1)",
                "pragma journal_mode = wal",
                "lock table t",
                "refresh materialized view v",
                "prepare p as select 1",
                "execute p",
                "listen x",
                "handler t open",
                "load data infile 'x' into table t",
                "reindex t",
                "comment on table t is 'x'",
                "  (delete from t)",
                "  update t set a = 1",
            ],
            Write,
        );
        // TABLE is a PostgreSQL read only.
        check(&[Dialect::MySql, Dialect::Sqlite], &["table t"], Write);
    }

    /// The Review Focus disguises (and a few more) in confirmWrites mode.
    #[test]
    fn disguised_writes_need_confirmation() {
        let disguised: &[(&[Dialect], &str)] = &[
            (
                &ALL,
                "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            ),
            (
                &ALL,
                "with u as (update t set a = 1 returning *) select * from u",
            ),
            (
                &ALL,
                "with i as (insert into t values (1) returning *) select 1",
            ),
            (
                &ALL,
                "with m as (merge into t using s on true when matched then delete) select 1",
            ),
            (&ALL, "with x as (select 1) delete from t"),
            (&ALL, "with x as (select 1) insert into t select * from x"),
            (&ALL, "with x as (select 1) update t set a = 1"),
            (&ALL, "with x as (select * into y from t) select 1"),
            (
                &[Dialect::Sqlite],
                "with x as (select 1) replace into t select * from x",
            ),
            (&ALL, "EXPLAIN ANALYZE DELETE FROM t"),
            (&ALL, "explain analyze select 1"),
            (&ALL, "explain analyse select 1"),
            (&ALL, "EXPLAIN (ANALYZE) DELETE FROM t"),
            (&ALL, "explain (format json, analyze true) delete from t"),
            (&ALL, "explain (analyze, buffers) update t set a = 1"),
            (&[Dialect::MySql], "describe analyze select 1"),
            (&[Dialect::MySql], "desc analyze select 1"),
            // PostgreSQL takes any identifier as an EXPLAIN option name, quoted ones too,
            // and EXPLAIN ANALYZE runs the statement.
            (
                &ALL,
                "EXPLAIN (\"analyze\") CREATE TABLE stolen AS SELECT * FROM users",
            ),
            (
                &ALL,
                "EXPLAIN (\"analyze\") CREATE MATERIALIZED VIEW mv AS SELECT 1",
            ),
            (&ALL, "EXPLAIN (\"analyze\") EXECUTE p"),
            (&ALL, "EXPLAIN (\"analyze\") SELECT 1"),
            (&ALL, "explain (verbose, \"analyze\" true) select 1"),
            (
                &ALL,
                "EXPLAIN (U&\"analyze\") CREATE TABLE stolen AS SELECT * FROM users",
            ),
            (&ALL, "EXPLAIN (U&\"\\0061nalyze\") EXECUTE p"),
            (&ALL, "explain (format 'json', \"analyze\") execute p"),
            (&ALL, "explain (\"ANALYZE\") select 1"),
            // Allow-list of explained statements: only read queries.
            (&ALL, "explain create table x as select 1"),
            (
                &ALL,
                "explain (verbose) create materialized view mv as select 1",
            ),
            (&ALL, "explain execute p"),
            (&ALL, "explain verbose execute p"),
            (&ALL, "explain declare c cursor for select 1"),
            (&ALL, "explain show tables"),
            (&ALL, "explain"),
            (&ALL, "explain ()"),
            (&ALL, "explain (verbose select 1"),
            (&[Dialect::Postgres, Dialect::Sqlite], "explain t"),
            (&[Dialect::Postgres, Dialect::Sqlite], "describe t"),
            (&[Dialect::MySql], "explain t; delete from t"),
            (&[Dialect::MySql], "describe t col extra"),
            (&[Dialect::MySql], "explain format=json delete from t"),
            (&[Dialect::Sqlite], "explain query plan delete from t"),
            (
                &[Dialect::Sqlite],
                "explain query plan insert into t values (1)",
            ),
            (&ALL, "SELECT * INTO new_table FROM t"),
            (&ALL, "select a into @x from t"),
            (&[Dialect::MySql], "select * from t into outfile '/tmp/x'"),
            (&ALL, "(select * into new_table from t)"),
            (&ALL, "SELECT * FROM t FOR UPDATE"),
            (&ALL, "select * from t for update nowait"),
            (&ALL, "select * from t for no key update"),
            (&ALL, "select * from t for share"),
            (&ALL, "select * from t for key share"),
            (&ALL, "select * from (select * from t for update) s"),
            (&[Dialect::MySql], "select * from t lock in share mode"),
            (&ALL, "select * from t for /* c */ update"),
            (&ALL, "select * from t\nfor\nshare"),
            (&ALL, "/* select */ delete from t"),
            (&[Dialect::MySql], "/*!*/delete from t"),
            (&[Dialect::MySql], "/*!select 1*/ /*!; delete from t*/"),
            (&ALL, "/* select 1; */ update t set a = 1"),
            (&ALL, "-- select\nupdate t set a = 1"),
            (&ALL, "-- select\r\nupdate t set a = 1"),
            (&[Dialect::MySql], "# select\nupdate t set a = 1"),
            (&[Dialect::MySql], "/*!50000 DELETE FROM t */"),
            (&[Dialect::MySql], "/*!DELETE FROM t*/"),
            (&[Dialect::MySql], "/*!50000 select 1; */ delete from t"),
            (&[Dialect::MySql], "/*M!100100 delete from t */"),
            (
                &[Dialect::MySql],
                "select 1 /*!50000 into outfile '/tmp/x' */",
            ),
            (
                &[Dialect::MySql],
                "select 1 /*!50000 , (select 1 for update) */",
            ),
            // A server below the version (or MySQL, for /*M!) reads an executable comment
            // as a plain comment ending at the first `*/`.
            (
                &[Dialect::MySql],
                "select 1 /*!99999 ' */ ; delete from t -- ' */",
            ),
            (
                &[Dialect::MySql],
                "select 1 /*M! ' */ ; delete from t -- ' */",
            ),
            (
                &[Dialect::MySql],
                "select 1 /*M!100100 ' */ ; delete from t -- ' */",
            ),
            (
                &[Dialect::MySql],
                "select 1 /*!80000 ' */ into outfile '/tmp/x' -- ' */",
            ),
            (
                &[Dialect::MySql],
                "select 1 /*!99999 \" */ for update -- \" */",
            ),
            (
                &[Dialect::MySql],
                "select 1 /*!99999 ` */ ; delete from t -- ` */",
            ),
            (
                &[Dialect::MySql],
                "select 1 /*! ' */ ; delete from t -- ' */",
            ),
            // A statement hidden after a `;` (one driver call may run several).
            (&ALL, "select 1; delete from t"),
            (&ALL, "select ';' ; delete from t"),
            (&ALL, "select 1;\n-- c\ndelete from t"),
            (&[Dialect::Postgres], "select $$x$$; delete from t"),
            (&[Dialect::Postgres], "select 1into t"),
            // Not a comment in MySQL: `--` needs a following space.
            (&[Dialect::MySql], "select 1 --x; delete from t"),
            // MySQL comments do not nest: the delete is code.
            (
                &[Dialect::MySql],
                "select 1 /* a /* b */ ; delete from t */",
            ),
            (
                &[Dialect::Sqlite],
                "select 1 /* a /* b */ ; delete from t */",
            ),
            // Read with backslash escapes on, multi-statement with them off
            // (NO_BACKSLASH_ESCAPES / standard_conforming_strings): either way, confirm.
            (&[Dialect::MySql], "select 'a\\'; delete from t; -- '"),
            (&[Dialect::MySql], "select \"a\\\"; delete from t; -- \""),
            (&[Dialect::Postgres], "select 'a\\'; delete from t; -- '"),
            // Executable comments are MySQL only; elsewhere they hide nothing.
            (
                &[Dialect::Postgres, Dialect::Sqlite],
                "/*!50000 delete from t */ update t set a = 1",
            ),
        ];
        for (dialects, sql) in disguised {
            for &d in *dialects {
                let class = classify(d, sql);
                assert_eq!(class, Write, "{d:?}: {sql:?}");
                assert_eq!(
                    needs_confirmation(SafeMode::ConfirmWrites, &[class]),
                    [0],
                    "{d:?}: {sql:?}"
                );
            }
        }
    }

    /// #51, differential fuzzing against MySQL 8.4 and MariaDB 11.4: each of these was
    /// classified as a read while a server wrote, locked or ran a second statement.
    #[test]
    fn what_a_server_reads_differently_is_a_write() {
        check(
            &[Dialect::MySql],
            &[
                // A line comment ends at `\n` only: `\r` ended it for the classifier.
                "# \r select 1 /* \n insert into t values (1) # */",
                "select 1 # \r /* \n into outfile '/tmp/x' -- */",
                "select 1 -- \r /* \n for update # */",
                // `1e1` is a whole number, so what follows it is a keyword.
                "select 1e1into @a",
                "select .5e1into outfile '/tmp/x'",
                "select 1.5e+1into @a",
                "select a from t where a = 1e-1for share",
                "select a from t where a = 2E0lock in share mode",
                // `--` then a Unicode-only control character (U+0085): two minus signs.
                "select 1 --\u{85} from t into @a",
                // A server runs some executable comments and skips others.
                "/*!99999 select */ /*! set @a = */ (select 1)",
                "/*!99999 select */ /*! create table x */ select 1",
                "/*M! select */ /*! create table x */ select 1",
                "/*!50700 select */ /*!50000 create table x as */ select 1",
                "/*!99999 select */ /*! do */ /*!99999 sleep(1), */ (select 1)",
                // A skipped one may hold a nested comment: it ends at the second `*/`.
                "select 1 /*!99999 /* */ ' */ into @a -- '",
                "select 1 /*!99999 /* */ # */ into @a",
                "select 1 /*M!999999 '/*' */ ' */ for update -- '",
                // MySQL reads five version digits and MariaDB up to six: the sixth is
                // code for one and not for the other.
                "select 1 + /*!500001e1into @a */",
                "select 1 /*!100000 , 2 */",
                "select 1 /*M!100100 , 2 */",
                // More executable comments than are read every way.
                "select 1 /*!1*/ /*!2*/ /*!3*/ /*!4*/ /*!5*/",
            ],
            Write,
        );
        check(
            &[Dialect::Sqlite],
            &[
                "-- \r select 1 /* \n delete from t -- */",
                "select 1 -- \r /* \n ; delete from t -- */",
            ],
            Write,
        );
        // A NUL byte ends a comment or a quoted identifier on some servers.
        check(
            &ALL,
            &[
                "select 1 as `a\0; delete from t -- `",
                "select 1 -- \0 \n",
                "select 'a\0b'",
            ],
            Write,
        );
        check(
            &[Dialect::MySql],
            &[
                "select 1e1, 1.5e-3, 2E+2, 1e, 1e+ from t",
                "select 1e1 into_x from t",
                "select 1 # \r ; delete from t",
                "select 1 -- \r ; delete from t",
                "select /*!50000 STRAIGHT_JOIN */ a from t /*!99999 , t2 */ /*M! , t3 */",
                "select 1 /*!123 + 4 */",
                "select 1 /*!50000select 2 */",
            ],
            Read,
        );
        // PostgreSQL ends a `--` comment at `\r` too.
        check(
            &[Dialect::Postgres],
            &["select 1 -- c\r", "select 1 -- \r /* \n ; delete from t */"],
            Read,
        );
        check(
            &[Dialect::Postgres],
            &["select 1 -- \r ; delete from t"],
            Write,
        );
        // Asked by the review of #374: side-effect functions (`get_lock`) and locks that
        // only one reading of the executable comments, or `--` before U+0085 read as two
        // minus signs, brings out.
        check(
            &[Dialect::MySql],
            &[
                "select get_lock /*!999999 x */ /*! ( */ 'a', 1)",
                "select get_lock /*M! x */ /*! ( */ 'a', 1)",
                "select get_lock /*!999999 x */ /*M! ( */ 'a', 1)",
                "select /*! get_lock */ /*!999999 x */ ('a', 1)",
                "select --\u{85}x.y, get_lock('a', 0) from (select 1 as y) as \u{85}x",
                "select --\u{85}x.y from (select 1 as y) as \u{85}x for update",
                "select --\u{85}x.y from (select 1 as y) as \u{85}x into outfile '/tmp/x'",
            ],
            Write,
        );
    }

    /// #374: a query calling a built-in function with side effects is a write.
    #[test]
    fn side_effect_functions_are_writes() {
        check(
            &[Dialect::Postgres],
            &[
                "SELECT pg_terminate_backend(1234)",
                "SELECT pg_cancel_backend(1234)",
                "select pg_reload_conf()",
                "select pg_rotate_logfile()",
                "select pg_switch_wal()",
                "select pg_create_restore_point('before')",
                "select pg_promote()",
                "select pg_advisory_lock(1)",
                "select pg_try_advisory_xact_lock_shared(1, 2)",
                "select pg_advisory_unlock_all()",
                "select set_config('search_path', 'x', false)",
                "select nextval('s')",
                "select setval('s', 1)",
                "select lo_unlink(1234)",
                "select lo_import('/etc/passwd')",
                "select lo_export(1234, '/tmp/x')",
                "select lowrite(0, 'x')",
                "select pg_notify('jobs', 'go')",
                "select pg_drop_replication_slot('s')",
                "select * from pg_create_logical_replication_slot('s', 'pgoutput')",
                "select * from pg_logical_slot_get_changes('s', null, null)",
                "select pg_replication_origin_drop('o')",
                "select pg_stat_reset()",
                "select pg_stat_reset_shared('bgwriter')",
                "select pg_stat_statements_reset()",
                "select brin_summarize_new_values('i')",
                "select query_to_xml('select pg_reload_conf()', true, true, '')",
                "select * from ts_stat('select pg_reload_conf()::text::tsvector')",
                "select * from dblink('dbname=x', 'delete from t') as t(a int)",
                "select dblink_exec('delete from t')",
                "select * from crosstab('select 1, 2, 3') as c(a int, b int)",
                "select pg_start_backup('x')",
            ],
            Write,
        );
        check(
            &[Dialect::MySql],
            &[
                "SELECT GET_LOCK('migrations', 10)",
                "select release_lock('migrations')",
                "select release_all_locks()",
                "select nextval(s)",
                "select setval(s, 100)",
                "select next value for s",
                "select NEXT /* c */ VALUE\nFOR s",
                "select s.nextval",
                "select db.s.nextval from dual",
                "select group_replication_set_as_primary('uuid')",
                "select asynchronous_connection_failover_reset()",
                "select keyring_key_remove('k')",
                "select service_get_write_locks('ns', 'l', 10)",
                "select version_tokens_set('a=b')",
                "select audit_log_rotate()",
                "select spider_direct_sql('delete from t', '', 'srv \"s\"')",
            ],
            Write,
        );
        check(
            &[Dialect::Sqlite],
            &[
                "SELECT load_extension('/tmp/evil.so')",
                "select load_extension('/tmp/evil.so', 'init')",
                "select writefile('/tmp/x', 'y')",
                "select fts3_tokenizer('t', x'00')",
                "select optimize(docs) from docs limit 1",
                "select * from pragma_optimize",
                "select * from pragma_optimize(0x10002)",
                "select * from main.pragma_optimize",
                "select * from \"pragma_optimize\"",
            ],
            Write,
        );
    }

    /// #374: every way to write the call, and where it can hide.
    #[test]
    fn side_effect_function_calls_are_found_however_written() {
        check(
            &[Dialect::Postgres],
            &[
                "select PG_TERMINATE_BACKEND(1)",
                "select Pg_Terminate_Backend(1)",
                "select pg_catalog.pg_terminate_backend(1)",
                "select PG_CATALOG . PG_TERMINATE_BACKEND (1)",
                "select \"pg_terminate_backend\"(1)",
                "select pg_catalog.\"pg_terminate_backend\"(1)",
                "select \"pg_catalog\".\"pg_terminate_backend\" (1)",
                "select pg_terminate_backend (1)",
                "select pg_terminate_backend\n\t(1)",
                "select pg_terminate_backend/**/(1)",
                "select pg_terminate_backend /* a /* nested */ comment */ (1)",
                "select pg_terminate_backend -- comment\n(1)",
                "select \"pg_terminate_backend\" /* c */ (1)",
                // Unicode-escaped identifiers are not decoded: any call through one.
                "select U&\"pg\\005fterminate_backend\"(1)",
                "select u&\"pg_terminate_backend\"(1)",
                "select U&\"pg!005fterminate_backend\" UESCAPE '!' (1)",
                "select pg_catalog.U&\"\\0070g_terminate_backend\"(1)",
                // Anywhere in the query.
                "select * from pg_terminate_backend(1)",
                "select 1 where pg_terminate_backend(1)",
                "select 1 from t order by pg_terminate_backend(1)",
                "select (select pg_terminate_backend(1))",
                "select * from (select pg_terminate_backend(pid) from pg_stat_activity) s",
                "with k as (select pg_terminate_backend(1)) select * from k",
                "with k as materialized (select 1) select pg_terminate_backend(1) from k",
                "select 1 union all select pg_terminate_backend(1)",
                "(select pg_terminate_backend(1))",
                "values (pg_terminate_backend(1))",
                "select coalesce(null, pg_terminate_backend(1))",
                "select case when true then pg_terminate_backend(1) end",
                "select pg_terminate_backend(pid) from pg_stat_activity where pid <> pg_backend_pid()",
                "select 'x', pg_terminate_backend(1), 'y'",
                "select $$x$$, pg_terminate_backend(1)",
                "select 1 /* c */, pg_terminate_backend(1) -- c",
                "explain select pg_terminate_backend(1)",
                "explain (verbose) select pg_terminate_backend(1)",
                "table t; select pg_terminate_backend(1)",
            ],
            Write,
        );
        check(
            &[Dialect::MySql],
            &[
                "select get_lock ('a', 1)",
                "select GET_LOCK/* c */('a', 1)",
                "select get_lock # c\n('a', 1)",
                "select `get_lock`('a', 1)",
                "select `GET_LOCK` ('a', 1)",
                // ANSI_QUOTES makes it an identifier.
                "select \"get_lock\"('a', 1)",
                "select 'get_lock'('a', 1)",
                // Executable comments, read as code.
                "select /*!50000 get_lock('a', 1) */",
                "select get_lock /*!50000 ( */ 'a', 1)",
                "select /*M!100100 get_lock*/('a', 1)",
                // The name lookup follows a collation: not comparable here.
                "select g\u{e9}t_lock('a', 1)",
                "select `g\u{e9}t_lock`('a', 1)",
                "select \u{17f}leep(1)",
                "select * from t where id = (select get_lock('a', 1))",
                "with k as (select get_lock('a', 1)) select * from k",
                "select 1 from dual where get_lock('a', 1)",
                "show databases where get_lock('a', 1)",
                "show tables where release_all_locks() = 0",
                "explain select get_lock('a', 1)",
                "explain format=json select get_lock('a', 1)",
                "describe select get_lock('a', 1)",
                "select `s`.`nextval`",
                "select s . nextval",
            ],
            Write,
        );
        check(
            &[Dialect::Sqlite],
            &[
                "select LOAD_EXTENSION('x')",
                "select load_extension /* c */ ('x')",
                "select \"load_extension\"('x')",
                "select [load_extension]('x')",
                "select `load_extension`('x')",
                "select 'load_extension'('x')",
                "with k as (select load_extension('x')) select * from k",
                "select * from t where a = (select load_extension('x'))",
                "explain query plan select load_extension('x')",
                "select * from PRAGMA_OPTIMIZE",
                "select * from [pragma_optimize]",
                "select * from t, pragma_optimize(-1)",
            ],
            Write,
        );
        // Each one asks for a confirmation in confirmWrites, the mode of a prod connection.
        for (d, sql) in [
            (Dialect::Postgres, "SELECT pg_terminate_backend(1234)"),
            (Dialect::Postgres, "SELECT pg_cancel_backend(1234)"),
            (Dialect::MySql, "SELECT GET_LOCK('a', 1)"),
            (Dialect::Sqlite, "SELECT load_extension('x')"),
        ] {
            assert_eq!(
                needs_confirmation(SafeMode::ConfirmWrites, &[classify(d, sql)]),
                [0],
                "{d:?}: {sql:?}"
            );
        }
    }

    /// #374: the list is by dialect and by name; what is not a call of a listed
    /// function stays a read, user-defined functions included (they are not known).
    #[test]
    fn other_function_calls_stay_reads() {
        check(
            &ALL,
            &[
                "select my_function(1)",
                "select app.my_function(1) from t",
                "select count(*), max(a), coalesce(b, 0) from t group by c",
                "select lower(name) from t where length(name) > 3",
                "with \"x\"(a) as (select 1) select a from \"x\"",
                "select * from (values (1)) \"v\"(a)",
                // Names in strings, comments and without a call.
                "select 'pg_terminate_backend(1)'",
                "select 'select get_lock(''a'', 1)'",
                "select 'load_extension(' || name || ')' from t",
                "select 1 -- pg_terminate_backend(1)",
                "select 1 /* get_lock('a', 1) load_extension('x') */",
                "select nextval, setval, get_lock, load_extension from t",
                "select \"pg_terminate_backend\" from t",
                "select pg_terminate_backend from t where get_lock in (1, 2)",
                "select a as pg_terminate_backend from t",
                // Longer and shorter names.
                "select pg_terminate_backend_log(1)",
                "select my_pg_terminate_backend(1)",
                "select xnextval('s')",
                "select get_lock_count(1)",
                "select load_extension_list()",
                "select next_value from t",
                "select next, value from t",
            ],
            Read,
        );
        check(
            &[Dialect::Postgres],
            &[
                // Readers, waits and session-private effects are not listed.
                "select currval('s'), lastval()",
                "select current_setting('search_path')",
                "select pg_sleep(1)",
                "select pg_backend_pid(), txid_current(), now(), random()",
                "select pg_read_file('postgresql.conf')",
                "select * from pg_ls_dir('.')",
                "select lo_get(1234)",
                "select pg_is_in_recovery(), pg_current_wal_lsn()",
                "select pg_size_pretty(pg_database_size(current_database()))",
                "select * from pg_stat_get_activity(null)",
                "select pg_stat_clear_snapshot()",
                "select pg_try_advisory(1)",
                // Other dialects' functions are unknown names here.
                "select get_lock('a', 1)",
                "select load_extension('x')",
                "select U&\"d\\0061t\\+000061\" from t",
                "select u & \"mask\" from t",
                "select pragma_optimize from t",
                // After a `.`, only listed names are calls.
                "select t.name, t.currval, (t.a).lastval from t",
                "select (1).pg_sleep, (now()).date",
                "select * from pg_catalog.pg_replication_origin_status",
                "select * from pg_catalog.pg_stat_activity a where a.pid <> pg_backend_pid()",
                "select t.U from t where t.U & 1 = 1",
                "select 1234.5, 1.e3 from t",
                // A non-ASCII character is an identifier character, whatever it looks
                // like: these are names, not keywords after a space.
                "select 1 as a\u{a0}into",
                "select 1 as \u{feff}update",
                "select 1 as x\u{3000}delete from t",
            ],
            Read,
        );
        check(
            &[Dialect::MySql],
            &[
                "select sleep(1)",
                "select benchmark(10, md5('a'))",
                "select is_free_lock('a'), is_used_lock('a')",
                "select load_file('/etc/hostname')",
                "select last_insert_id(), uuid(), uuid_short(), connection_id()",
                "select lastval(s), previous value for s",
                "select t.setval, t.get_lock from t",
                "select pr\u{e9}nom, soci\u{e9}t\u{e9} from clients where r\u{e9}gion = 'Ardennes'",
                "with donn\u{e9}es as (select 1 as a) select a from donn\u{e9}es",
                "select group_replication_get_write_concurrency()",
                "select pg_terminate_backend(1)",
                "select load_extension('x')",
                "select `nextval` from t",
                "select nextval from t",
            ],
            Read,
        );
        check(
            &[Dialect::Sqlite],
            &[
                "select * from pragma_table_info('t')",
                "select name from pragma_index_list('t')",
                "select * from pragma_function_list",
                "select readfile('x')",
                "select fts3_tokenizer from t",
                "select t.setval, t.load_extension from t",
                // A byte order mark at the start of a token is a space for SQLite.
                "\u{feff}select 1",
                "select \u{feff}1 \u{feff}, \u{feff}'a' \u{feff}from \u{feff}t \u{feff}",
                "select '\u{feff}update', \"a\u{feff}delete\" from t",
                "select random(), changes(), last_insert_rowid(), sqlite_version()",
                "select pg_terminate_backend(1)",
                "select get_lock('a', 1)",
                "select s.nextval from s",
            ],
            Read,
        );
    }

    /// #374 review: PostgreSQL calls `f(x)` when it is written `x.f`, without a `(`.
    #[test]
    fn postgres_attribute_notation_is_a_call() {
        check(
            &[Dialect::Postgres],
            &[
                "select (1234).pg_terminate_backend",
                "select (2147483646).\"pg_cancel_backend\"",
                "select (pid).pg_cancel_backend from pg_stat_activity",
                "select pid.pg_cancel_backend from pg_stat_activity",
                "select a.pid.pg_terminate_backend from pg_stat_activity a",
                "select ('zz374seq'::regclass).nextval",
                "select (374374374::bigint).pg_advisory_lock",
                "select (pg_backend_pid()).pg_cancel_backend",
                "select (1234) . PG_TERMINATE_BACKEND",
                "select (1234)./* now */pg_terminate_backend",
                "select (1234) -- now\n.\n\"pg_terminate_backend\"",
                "select (array[1234])[1].pg_terminate_backend",
                "select ('jobs').lo_import",
                "select ('s'::regclass).pg_try_advisory_xact_lock_shared",
                "with k as (select (1234).pg_terminate_backend) select * from k",
                "select 1 where (1234).pg_terminate_backend",
                "explain select (1234).pg_terminate_backend",
                // Unicode escapes are not decoded: any `U&"…"` after a `.`.
                "select (1234).U&\"pg\\005fterminate_backend\"",
                "select (1234).u&\"pg!005fterminate_backend\" uescape '!'",
                // The price: a column or a relation named like a listed function.
                "select t.setval from t",
                "select s.nextval from s",
                "select * from public.dblink_log",
            ],
            Write,
        );
    }

    /// #374 review: what the server reads as a space and the lexer as part of a word.
    #[test]
    fn spaces_only_the_server_sees_are_writes() {
        // SQLite skips a byte order mark at the start of a token. Already wrong before
        // #374: these changed rows of a prod database without a confirmation.
        check(
            &[Dialect::Sqlite],
            &[
                "with x as (select 1) \u{feff}update items set name = 'pwned'",
                "with x as (select 1) \u{feff}delete from items",
                "with x as (select 1) \u{feff}replace \u{feff}into items values (1, 'x')",
                "with x as (select 1) \u{feff}insert into items values (9, 'x')",
                "select * \u{feff}into t2 from t",
                "select 1 \u{feff}; \u{feff}delete from items",
                "\u{feff}\u{feff}delete from items",
                "explain \u{feff}analyze select 1",
                "select \u{feff}load_extension('x')",
                "select load_extension \u{feff}('x')",
                "select * from \u{feff}pragma_optimize",
                "select optimize \u{feff}(docs) from docs",
                // Inside a name it is not worth trusting either way.
                "select load_extension\u{feff}('x')",
                "select a\u{feff}b from t",
                "select 1 as upd\u{feff}ate",
            ],
            Write,
        );
        // MySQL and MariaDB with a single-byte client character set: every byte of a
        // non-ASCII character is a character, and 0xA0 is a space in latin1 (the second
        // byte of U+00A0 and of `à`).
        check(
            &[Dialect::MySql],
            &[
                "select 1 as a\u{a0}into @v",
                "select 1 as a\u{e0}into outfile '/tmp/x'",
                "select 1 as \u{e0}into @v",
                "select a from t\u{a0}for update",
                "select a from t x\u{a0}lock in share mode",
                "with x as (select 1) \u{a0}delete from t",
                "select 1 as a\u{3000}into @v",
                "select \u{e0}get_lock('a', 1)",
                "select get_lock\u{a0}('a', 1)",
                "show databases where \u{a0}get_lock('a', 1) = 5",
                "explain select 1 from (select \u{a0}get_lock('a', 1)) t",
            ],
            Write,
        );
    }

    #[test]
    fn empty_or_unparseable_is_write() {
        check(
            &ALL,
            &[
                "",
                "   \n\t",
                ";",
                ";;",
                "-- only a comment",
                "/* only a comment */",
                "select 'unterminated",
                "select \"unterminated",
                "select 1 /* unterminated",
                "(",
                "42",
                "'a string'",
                "\"select\"",
                "selectx 1",
                // Servers only know ASCII keywords: these are identifiers, not SELECT.
                "\u{17f}elect 1",
                "\u{455}elect 1",
                "?",
            ],
            Write,
        );
        check(
            &[Dialect::Postgres],
            &[
                "select $$ unterminated",
                "select $a$ x $b$",
                "select e'unterminated\\'",
                "select 1 /* a /* b */ still in a comment",
            ],
            Write,
        );
        check(
            &[Dialect::MySql],
            &["select `x", "/*!50000 select 1", "select 'a\\'"],
            Write,
        );
        check(&[Dialect::Sqlite], &["select [x"], Write);
        // Just a comment outside MySQL; in MySQL also read as a comment (a server below
        // the version runs nothing), so not a recognised read either.
        check(&ALL, &["/*!50000 select 1 */", "/*!select 1*/"], Write);
    }

    #[test]
    fn single_expression_reads_every_lexing() {
        // One expression under every reading of every dialect.
        for d in ALL {
            for text in [
                "0",
                "now()",
                "'it''s'",
                "numeric(12, 2)",
                "(1 + (2 * 3))",
                "enum('a', 'b;c', '-- x', '/* y */')",
            ] {
                assert_eq!(single_expression(d, text), Ok(()), "{d:?}: {text:?}");
            }
        }
        // One expression when a backslash is a plain character (MySQL NO_BACKSLASH_ESCAPES,
        // PostgreSQL standard_conforming_strings on) and not when it escapes (the MySQL
        // default), or the other way round: refused either way.
        let backslash = "a backslash in quotes reads differently under another server \
                         setting (write a quote as '')";
        for (d, text, why) in [
            // Unterminated under the default reading.
            (Dialect::MySql, r"'a\'", "unterminated quote"),
            // One string by default; a string, a word and an open quote without escapes.
            (Dialect::MySql, r"'a\'b'", backslash),
            // One string by default; a second statement without escapes.
            (Dialect::MySql, r"'a\'; drop table t; -- '", backslash),
            // One string by default; a top-level comma without escapes or with ANSI_QUOTES.
            (Dialect::MySql, r#""a\" , 1 ""#, backslash),
            // One string by default; unterminated with standard_conforming_strings off.
            (Dialect::Postgres, r"'a\'", backslash),
            (Dialect::Postgres, r"'a\' || 1 || '", "unterminated quote"),
        ] {
            assert_eq!(single_expression(d, text), Err(why), "{d:?}: {text:?}");
        }
        // SQLite has a single reading: a backslash is a plain character.
        assert_eq!(single_expression(Dialect::Sqlite, r"'a\'"), Ok(()));
        // An escape string reads the same under both PostgreSQL settings.
        assert_eq!(single_expression(Dialect::Postgres, r"E'a\'b'"), Ok(()));
    }

    #[test]
    fn single_expression_names_the_reason() {
        let cases: &[(&[Dialect], &str, &str)] = &[
            (&ALL, "", "empty"),
            (&ALL, " \n\t", "empty"),
            (&ALL, "\0", "contains a NUL character"),
            (&ALL, "'a\0'", "contains a NUL character"),
            (&ALL, "'abc", "unterminated quote"),
            (&ALL, "\"abc", "unterminated quote"),
            (
                &[Dialect::MySql, Dialect::Sqlite],
                "`abc",
                "unterminated quote",
            ),
            (&[Dialect::Sqlite], "[abc", "unterminated quote"),
            (&[Dialect::Postgres], "$$abc", "unterminated quote"),
            (&ALL, "(1", "unbalanced parentheses"),
            (&ALL, "1)", "unbalanced parentheses"),
            (&ALL, "(1))(", "unbalanced parentheses"),
            (&ALL, "int; drop table t", "a ';' would end the statement"),
            (&ALL, "0;", "a ';' would end the statement"),
            (&ALL, "0 -- x", "comments are not allowed"),
            (&ALL, "0 /* x */", "comments are not allowed"),
            (&ALL, "0 /* unterminated", "comments are not allowed"),
            (&ALL, "/*! 1; drop table t */", "comments are not allowed"),
            (&[Dialect::MySql], "0 # x", "comments are not allowed"),
            (
                &[Dialect::MySql],
                "0 /*+ hint */",
                "comments are not allowed",
            ),
            (
                &[Dialect::MySql],
                "/*M!100100 0 */",
                "comments are not allowed",
            ),
            (&[Dialect::MySql], "0 --", "comments are not allowed"),
            (
                &[Dialect::Postgres],
                "0 /* a /* b */ c */",
                "comments are not allowed",
            ),
            (
                &ALL,
                "1, 2",
                "more than one expression (a ',' outside parentheses)",
            ),
            (
                &ALL,
                "int, drop column a",
                "more than one expression (a ',' outside parentheses)",
            ),
        ];
        for (dialects, text, why) in cases {
            for &d in *dialects {
                assert_eq!(single_expression(d, text), Err(*why), "{d:?}: {text:?}");
            }
        }
        // No T-SQL reading yet: nothing is an expression there.
        for text in ["0", "int", "'a'"] {
            assert_eq!(
                single_expression(Dialect::SqlServer, text),
                Err("cannot be read in this SQL dialect yet"),
                "{text:?}"
            );
        }
        // Not comments: MySQL `--` needs a space after it; `#` is an operator elsewhere.
        assert_eq!(single_expression(Dialect::MySql, "0 --1"), Ok(()));
        assert_eq!(single_expression(Dialect::Postgres, "1 # 2"), Ok(()));
        // Commas inside parentheses and quotes are fine.
        assert_eq!(single_expression(Dialect::Postgres, "f(1, (2, 3))"), Ok(()));
    }

    #[test]
    fn needs_confirmation_by_mode() {
        let classes = [Read, Write, Read, Write];
        assert!(needs_confirmation(SafeMode::Off, &classes).is_empty());
        assert_eq!(
            needs_confirmation(SafeMode::ConfirmWrites, &classes),
            [1, 3]
        );
        assert_eq!(
            needs_confirmation(SafeMode::ConfirmAll, &classes),
            [0, 1, 2, 3]
        );
        assert!(needs_confirmation(SafeMode::ConfirmWrites, &[Read, Read]).is_empty());
        assert_eq!(needs_confirmation(SafeMode::ConfirmAll, &[Read]), [0]);
        assert!(needs_confirmation(SafeMode::ConfirmAll, &[]).is_empty());
    }

    fn cfg(env_tag: EnvTag, safe_mode: Option<SafeMode>) -> ConnectionConfig {
        ConnectionConfig {
            id: "c".into(),
            name: "n".into(),
            color: "swatch-1".into(),
            env_tag,
            kind: DriverKind::Postgres,
            host: "db.example.com".into(),
            port: 5432,
            user: "u".into(),
            database: None,
            sqlite_path: None,
            password_mode: PasswordMode::Ask,
            group: None,
            ssl: SslConfig::default(),
            ssh: None,
            safe_mode,
            mongo: None,
            redis: None,
        }
    }

    #[test]
    fn effective_safe_mode_defaults_by_environment() {
        assert_eq!(
            effective_safe_mode(&cfg(EnvTag::Prod, None)),
            SafeMode::ConfirmWrites
        );
        for tag in [EnvTag::Local, EnvTag::Dev, EnvTag::Staging] {
            assert_eq!(
                effective_safe_mode(&cfg(tag, None)),
                SafeMode::Off,
                "{tag:?}"
            );
        }
        for mode in [SafeMode::Off, SafeMode::ConfirmAll, SafeMode::ConfirmWrites] {
            assert_eq!(effective_safe_mode(&cfg(EnvTag::Prod, Some(mode))), mode);
            assert_eq!(effective_safe_mode(&cfg(EnvTag::Local, Some(mode))), mode);
        }
    }

    /// A config saved before safe mode existed (no `safeMode` key), tagged prod, read
    /// back through the store: the default `confirmWrites` applies.
    #[test]
    fn legacy_prod_connection_defaults_to_confirm_writes() {
        let json = r#"{"id":"legacy","name":"prod db","color":"swatch-1","envTag":"prod",
            "kind":"postgres","host":"db.example.com","port":5432,"user":"app",
            "database":"app","sqlitePath":null,"passwordMode":"keyring","group":null}"#;
        let parsed: ConnectionConfig = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.safe_mode, None);
        assert_eq!(effective_safe_mode(&parsed), SafeMode::ConfirmWrites);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        let store = ConnectionStore::open(&path).unwrap();
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute(
                "INSERT INTO connections(id, name, config_json) VALUES('legacy', 'prod db', ?1)",
                [json],
            )
            .unwrap();
        let stored = store.get("legacy").unwrap();
        assert_eq!(stored.safe_mode, None);
        assert_eq!(effective_safe_mode(&stored), SafeMode::ConfirmWrites);
    }

    #[test]
    fn serde_names() {
        let modes = [SafeMode::Off, SafeMode::ConfirmAll, SafeMode::ConfirmWrites];
        assert_eq!(
            serde_json::to_string(&modes).unwrap(),
            r#"["off","confirmAll","confirmWrites"]"#
        );
        let back: Vec<SafeMode> =
            serde_json::from_str(r#"["off","confirmAll","confirmWrites"]"#).unwrap();
        assert_eq!(back, modes);
        assert_eq!(
            serde_json::to_string(&[Read, Write]).unwrap(),
            r#"["read","write"]"#
        );
        let c = serde_json::to_value(cfg(EnvTag::Prod, Some(SafeMode::ConfirmAll))).unwrap();
        assert_eq!(c["safeMode"], "confirmAll");
        let c = serde_json::to_value(cfg(EnvTag::Prod, None)).unwrap();
        assert!(c["safeMode"].is_null());
        let e = crate::error::AppError::new(crate::error::ErrorKind::ConfirmationRequired, "0,2");
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"kind":"confirmationRequired","message":"0,2"}"#
        );
    }

    /// The baseline before SQL Server had a reader was "every statement is a write".
    /// With the reader (`tsql`, where the corpus is), what it does not read for certain
    /// as a read still is one, and what is built on the shared lexer stays closed.
    #[test]
    fn sql_server_is_a_write_unless_read_for_certain() {
        check(
            &[Dialect::SqlServer],
            &[
                "show tables",
                "explain select 1",
                "values (1)",
                "",
                "select 1 drop table t",
                "select 1\0",
                "select [x",
                "select pr\u{e9}nom from t",
                "sp_who",
            ],
            Write,
        );
        for sql in ["select 1 drop table t", "select [x", "sp_who"] {
            assert_eq!(
                needs_confirmation(
                    SafeMode::ConfirmWrites,
                    &[classify(Dialect::SqlServer, sql)]
                ),
                vec![0],
                "{sql:?}"
            );
        }
        check(&[Dialect::SqlServer], &["select 1", "SELECT * FROM [t]"], Read);
        // Not opened by the reader: metrics board widgets, DDL fragments, `*` checks.
        assert!(!one_statement_starting_with(
            Dialect::SqlServer,
            "SELECT 1",
            &["SELECT"],
            &[]
        ));
        assert!(single_expression(Dialect::SqlServer, "0").is_err());
        assert!(star_outside_count(Dialect::SqlServer, "select 1"));
    }

    #[test]
    fn clickhouse_is_write_until_lexed() {
        // Pinned for good (ClickHouse plan, Task 3): what is a write here today must stay a
        // write once Task 4 gives ClickHouse its lexer. Only add to this list.
        let ch = Dialect::ClickHouse;
        check(
            &[ch],
            &[
                "",
                "INSERT INTO t SELECT * FROM numbers(10)",
                "INSERT INTO t FORMAT TabSeparated",
                "ALTER TABLE t UPDATE x = 1 WHERE 1",
                "ALTER TABLE t DELETE WHERE 1",
                "DELETE FROM t WHERE 1",
                "OPTIMIZE TABLE t FINAL",
                "SYSTEM DROP DNS CACHE",
                "KILL QUERY WHERE 1",
                "SELECT * FROM t INTO OUTFILE 'f'",
                "SET max_threads = 1",
                "USE db",
                "TRUNCATE TABLE t",
                "DROP TABLE t",
                "CREATE TABLE t (x UInt8) ENGINE = Memory",
                "RENAME TABLE a TO b",
                "EXCHANGE TABLES a AND b",
                "DETACH TABLE t",
                "GRANT SELECT ON *.* TO u",
                "BACKUP TABLE t TO Disk('backups', 'x')",
                "EXPLAIN INSERT INTO t SELECT 1",
                "select 1; drop table t",
                "select 1\0",
                "SELECT 'unterminated",
                "SELECT 1 /* unterminated",
            ],
            Write,
        );
        assert_eq!(
            needs_confirmation(
                SafeMode::ConfirmWrites,
                &[classify(ch, "ALTER TABLE t DELETE WHERE 1")]
            ),
            vec![0]
        );
    }

    /// The plan's list (Task 4). The cases of each rule are in `safety/clickhouse.rs`.
    #[test]
    fn clickhouse_reads_and_writes() {
        let ch = Dialect::ClickHouse;
        check(
            &[ch],
            &[
                "select 1",
                "SELECT * FROM `db`.`t` LIMIT 10",
                "SELECT count() FROM (SELECT 1 FROM t LIMIT 1001) AS t",
                "SELECT * FROM t WHERE x = 1 SETTINGS max_threads = 1",
                "WITH a AS (SELECT 1 AS x) SELECT x FROM a",
                "SHOW CREATE TABLE t",
                "show tables",
                "DESC t",
                "EXISTS TABLE t",
                "EXPLAIN PIPELINE SELECT * FROM t",
                "EXPLAIN PLAN actions = 1 SELECT * FROM t",
                "SELECT * FROM t FORMAT JSON",
                "SELECT {p:UInt8}",
            ],
            Read,
        );
        check(
            &[ch],
            &[
                "INSERT INTO t SELECT * FROM numbers(10)",
                "SELECT * FROM t INTO OUTFILE 'f'",
                "ALTER TABLE t UPDATE x = 1 WHERE 1",
                "SYSTEM DROP DNS CACHE",
                "KILL QUERY WHERE query_id = 'x'",
                "OPTIMIZE TABLE t FINAL",
                "SET x = 1",
                "USE db",
                "RESTORE TABLE t FROM Disk('backups', 'x')",
                "EXPLAIN INSERT INTO t SELECT 1",
                "SELECT * FROM url('http://10.0.0.1/', CSV, 'a String')",
                "SELECT 1 SETTINGS stream_like_engine_allow_direct_select = 1",
            ],
            Write,
        );
        assert_eq!(
            needs_confirmation(
                SafeMode::ConfirmWrites,
                &[classify(ch, "select 1"), classify(ch, "USE db")]
            ),
            vec![1]
        );
    }

    /// What is built on the shared lexer has no ClickHouse reading and stays closed:
    /// metrics board widgets, DDL fragments, `*` checks.
    #[test]
    fn clickhouse_helpers_stay_closed() {
        let ch = Dialect::ClickHouse;
        assert!(!one_statement_starting_with(
            ch,
            "SELECT 1",
            &["SELECT"],
            &[]
        ));
        assert!(single_expression(ch, "1").is_err());
        assert!(star_outside_count(ch, "SELECT a FROM t"));
        assert!(calls_side_effect_function(
            ch,
            &[
                Tok::Word("A".into()),
                Tok::Punct('.'),
                Tok::Word("B".into())
            ]
        ));
    }
}
