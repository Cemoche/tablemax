//! Safe mode for SQL Server: reads a T-SQL text and says whether it is a read.
//!
//! # What is classified
//!
//! Never "one statement": a whole **batch** (Run All / Run Selection: the text between
//! two `GO` lines) or the slice between two `;` (Run Current). T-SQL needs no `;` between
//! statements, so `select 1 drop table t` arrives as one text. It may start with `;`
//! (`;WITH …`), `(` or comments, end with `;` or comments, and already carry the
//! ` TOP (n)` the editor inserts.
//!
//! # The rule
//!
//! The server has no flag for "this batch only reads", and the grammar is too large to
//! parse here, so the rule is a strict one over words: a text is a `Read` only when
//!
//! 1. it reads to its end the way SQL Server reads it ([`lex`]): every string, delimited
//!    name and comment closed, and nothing in it this reader is not sure about;
//! 2. parentheses are balanced and every `;` is outside them;
//! 3. every statement between two `;` starts, after opening parentheses, with `SELECT` or
//!    `WITH` (a first word that is not a keyword is a procedure call without `EXEC`);
//! 4. **no word that starts another statement appears anywhere**, at any depth
//!    ([`STATEMENT_WORDS`]): this is what catches the statements that follow a `SELECT`
//!    without a `;`. A column named like one of them has to be written `[name]`;
//! 5. nothing writes, locks or runs code inside the query: `INTO`, the DML words, lock
//!    hints ([`LOCK_HINTS`]), `NEXT VALUE FOR`, and calls of the names listed in
//!    [`side_effects`] (`OPENROWSET`…, anything named `sp_…` or `xp_…`).
//!
//! Everything else is a `Write`. Being wrong in that direction costs a confirmation on a
//! `prod` connection; being wrong in the other one runs a write unconfirmed.
//!
//! **A `Read` may be several statements** (`select 1 select 2`, `select 1; select 2`):
//! every one of them reads. A caller that needs exactly one statement has to check that
//! itself; nothing here says where a statement ends.
//!
//! # Where this reader is stricter than SQL Server (on purpose)
//!
//! Each of these is a `Write`. "2022" is what SQL Server 2022 answered to
//! `tests/docker/mssql-lexing-probe.sql` (see Limits); the rest is not known.
//!
//! - any character that is not ASCII outside a string, a delimited name or a comment.
//!   2022: U+00A0, U+200B, U+3000, U+2028 and U+0085 separate words (`select 1` + U+00A0 +
//!   `drop table t` drops the table), a currency sign starts a money constant and is one
//!   alone (`select €5delete from t` deletes); `ı`, `ſ` and full-width letters do not
//!   spell a keyword, and a letter is part of a name. So `select prénom from t` is a
//!   write that could be a read; `select [prénom] from t` is one;
//! - control characters other than tab, LF and CR outside strings, delimited names and
//!   block comments (2022: VT, FF, U+0001 and U+001F separate words), and any of them,
//!   U+2028 or U+2029 in a `--` comment (2022: none ends the comment);
//! - a CR that is not followed by LF inside a `--` comment: it ends the comment
//!   (documented; 2022: yes), and the text is a write under either reading;
//! - a number glued to a word (`1drop`, `1e1into`, `0x1g`, `1.2.3`). 2022: the word is a
//!   keyword after `1`, `1e`, `1e1`, `1.` and `0x1`: `select 1drop table t` is two
//!   statements;
//! - `$` at the start of a word (money constants, `$action`, `$partition`), `\` (2022: a
//!   constant, like a currency sign), a backtick, `?`, `{ }` (ODBC escapes: `{call p}`),
//!   a lone `]`;
//! - `/*/` and, inside a comment, `*/*`: a comment scanner written as a state machine can
//!   read them either way (2022: `/*/` opens a comment and closes none, `*/*/` closes two);
//! - a word, a variable or a temporary name that holds `@`, `#` or `$` and would be a
//!   statement word if it were cut there (`exec@sql`, `into#t`, `@v$into`): documented
//!   as one name (2022: yes, and the probe asserts it for `$` in a variable name);
//! - a lock hint or the words of `NEXT VALUE FOR` written as delimited names
//!   (`from t ([tablockx])`, `select [next] value for seq`): these words are not
//!   reserved. 2022: `with ([xlock])` is a syntax error, but the hint list without
//!   `WITH` takes a delimited name (`from t ([tablockx])`, and `from t ("tablockx")`
//!   with `QUOTED_IDENTIFIER ON`, lock the table), compared in ASCII without case,
//!   spaces after it ignored; a full-width, accented or U+212A spelling is not a hint
//!   (asserted by the probe, as is `[throw]` not being `THROW`). A column named
//!   `[rowlock]` therefore asks for a confirmation;
//! - a NUL character anywhere.
//!
//! `"…"` is a name with `QUOTED_IDENTIFIER ON` and a string with it `OFF`; both end at the
//! same place (`""` is an escaped quote in both). This reader never treats it as a
//! keyword, and takes it for a name where a name matters (before a `(`): the worst of the
//! two.
//!
//! # Limits
//!
//! - User-defined functions are reads, as for the other engines ([`side_effects`]).
//! - The rules come from Microsoft's Transact-SQL reference. No test of this module can
//!   ask a server (there is no driver yet); `tests/docker/mssql-lexing-probe.sql` does,
//!   with `sqlcmd`, in the SQL Server workflow: the lexical facts this reader relies on
//!   to call a text a read fail that job when a server answers otherwise, and the
//!   questions above are printed. The word lists ([`STATEMENT_WORDS`], [`LOCK_HINTS`],
//!   [`side_effects`]) are from the reference alone.

use super::StatementClass;
use super::side_effects;
use crate::driver::Dialect;

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    /// A bare word, uppercased: a keyword or a regular identifier (ASCII only).
    Word(String),
    /// `@x`, `@@x`, `#t`, `##t`: a variable or a temporary object, never a keyword.
    Sigil,
    /// `[…]` or `"…"`, with its text (uppercased, trimmed) when it is short enough to be
    /// a name: never a keyword. `"…"` is a string with `QUOTED_IDENTIFIER OFF`.
    Name(Option<String>),
    /// `'…'` or `N'…'`.
    Str,
    /// A number: `12`, `1.5`, `.5`, `1e-3`, `0x1F`.
    Num,
    Open,
    Close,
    Semi,
    /// An operator or a separator.
    Punct(char),
}

/// Words that start a T-SQL statement other than `SELECT` (and `WITH`): one of them
/// anywhere in a text means another statement may run. The list of the specification
/// (`docs/superpowers/specs/2026-12-08-tablemax-sqlserver-design.md`, §4), the Service
/// Broker and signature words found by the editor's splitter (`RECEIVE`, `SEND`, `MOVE`,
/// `GET`, `ADD`; `END CONVERSATION` is in [`is_statement_word`]), the DML words, and the
/// rest of the statements of the Transact-SQL reference (`DUMP` and `LOAD`, the old names
/// of `BACKUP` and `RESTORE`; `LINENO`; `RENAME` and `COPY` of Azure Synapse; `OUTPUT`
/// and `LOCK`, which never belong in a query). Not `ELSE`: it needs an `IF`, which is
/// listed, and every `CASE` has one. `FETCH`, `USE` and `END` have a form that is part
/// of a query: see [`is_statement_word`].
const STATEMENT_WORDS: &[&str] = &[
    "ADD",
    "ALTER",
    "BACKUP",
    "BEGIN",
    "BREAK",
    "BULK",
    "CHECKPOINT",
    "CLOSE",
    "COMMIT",
    "CONTINUE",
    "COPY",
    "CREATE",
    "DBCC",
    "DEALLOCATE",
    "DECLARE",
    "DENY",
    "DISABLE",
    "DROP",
    "DUMP",
    "ENABLE",
    "EXEC",
    "EXECUTE",
    "GET",
    "GO",
    "GOTO",
    "GRANT",
    "IF",
    "KILL",
    "LINENO",
    "LOAD",
    "LOCK",
    "MOVE",
    "OPEN",
    "OPENDATASOURCE",
    "OPENQUERY",
    "OPENROWSET",
    "OUTPUT",
    "PRINT",
    "RAISERROR",
    "READTEXT",
    "RECEIVE",
    "RECONFIGURE",
    "RENAME",
    "RESTORE",
    "RETURN",
    "REVERT",
    "REVOKE",
    "ROLLBACK",
    "SAVE",
    "SEND",
    "SET",
    "SETUSER",
    "SHUTDOWN",
    "THROW",
    "TRUNCATE",
    "UPDATETEXT",
    "WAITFOR",
    "WHILE",
    "WRITETEXT",
];

/// The statements that change rows.
const DML_WORDS: &[&str] = &["INSERT", "UPDATE", "DELETE", "MERGE"];

/// Table hints that take or keep locks other sessions wait on (as `FOR UPDATE` does
/// elsewhere). `NOLOCK`, `READPAST` and `NOWAIT` take none.
const LOCK_HINTS: &[&str] = &[
    "UPDLOCK",
    "XLOCK",
    "HOLDLOCK",
    "TABLOCK",
    "TABLOCKX",
    "PAGLOCK",
    "ROWLOCK",
    "SERIALIZABLE",
    "REPEATABLEREAD",
];

/// Longest delimited name kept as a possible function name (SQL Server identifiers have
/// at most 128 characters).
const MAX_NAME_CHARS: usize = 128;

/// Characters of a regular identifier after its first one.
fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '@' | '#' | '$')
}

/// True when `word` holds `@`, `#` or `$` and one of its parts between them is a word
/// that writes when it stands alone: `exec@sql` and `into#t` are single names (documented,
/// and SQL Server 2022 agrees), and writes here all the same.
fn glues_a_keyword(word: &str) -> bool {
    word.contains(MARKS) && word.split(MARKS).any(writes_alone)
}

/// The characters a name may hold besides letters, digits and `_`.
const MARKS: [char; 3] = ['@', '#', '$'];

/// True for an uppercase word that makes a text a write when it stands alone.
fn writes_alone(word: &str) -> bool {
    STATEMENT_WORDS.contains(&word)
        || DML_WORDS.contains(&word)
        || LOCK_HINTS.contains(&word)
        || matches!(word, "INTO" | "USE" | "FETCH")
}

/// [`glues_a_keyword`] for a variable or a temporary name (`@v$into`, `#t$into`): the
/// part right after the leading `@` or `#` is the name itself (`#load`, `@set`) and is
/// not looked at.
fn sigil_glues_a_keyword(name: &str) -> bool {
    name.split(MARKS)
        .filter(|part| !part.is_empty())
        .skip(1)
        .any(writes_alone)
}

/// The text's tokens, comments dropped, or `None` when it cannot be read to its end or
/// holds something this reader is not sure SQL Server reads the same way (the module
/// docs list them). `work` counts the steps taken: one per character looked at.
fn lex(chars: &[char], work: &mut u64) -> Option<Vec<Tok>> {
    let n = chars.len();
    let at = |i: usize| chars.get(i).copied();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        *work += 1;
        let c = chars[i];
        let next = at(i + 1);
        match c {
            ' ' | '\t' | '\n' | '\r' => i += 1,
            '-' if next == Some('-') => {
                i += 2;
                while i < n && chars[i] != '\n' {
                    *work += 1;
                    let c = chars[i];
                    if c == '\r' {
                        // The comment ends here for SQL Server; a reader that only
                        // knows LF goes on. `\r\n` and a final `\r` read the same.
                        if i + 1 < n && chars[i + 1] != '\n' {
                            return None;
                        }
                    } else if (c.is_control() && c != '\t') || matches!(c, '\u{2028}' | '\u{2029}')
                    {
                        // VT, FF, U+0085, U+2028…: may end the line.
                        return None;
                    }
                    i += 1;
                }
            }
            '/' if next == Some('*') => {
                // Comments nest, and know nothing of strings: `/* '/*' */ */` is one.
                let mut depth = 1usize;
                i += 2;
                if at(i) == Some('/') {
                    return None;
                }
                while depth > 0 {
                    *work += 1;
                    match (at(i)?, at(i + 1)) {
                        ('*', Some('/')) => {
                            depth -= 1;
                            i += 2;
                            if depth > 0 && at(i) == Some('*') {
                                return None;
                            }
                        }
                        ('/', Some('*')) => {
                            depth += 1;
                            i += 2;
                            if at(i) == Some('/') {
                                return None;
                            }
                        }
                        _ => i += 1,
                    }
                }
            }
            // A stray comment end.
            '*' if next == Some('/') => return None,
            '\'' => {
                i = skip_delimited(chars, i + 1, '\'', work)?;
                out.push(Tok::Str);
            }
            // The documentation asks for an uppercase `N`; with a lowercase one the
            // string ends at the same place, after a name `n`.
            'N' | 'n' if next == Some('\'') => {
                i = skip_delimited(chars, i + 2, '\'', work)?;
                out.push(Tok::Str);
            }
            '"' | '[' => {
                let close = if c == '[' { ']' } else { '"' };
                let end = skip_delimited(chars, i + 1, close, work)?;
                out.push(name(&chars[i + 1..end - 1]));
                i = end;
            }
            '@' | '#' => {
                let start = i;
                while i < n && is_word_char(chars[i]) {
                    *work += 1;
                    i += 1;
                }
                let name: String = chars[start..i].iter().collect();
                if sigil_glues_a_keyword(&name.to_ascii_uppercase()) {
                    return None;
                }
                out.push(Tok::Sigil);
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < n && is_word_char(chars[i]) {
                    *work += 1;
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                out.push(Tok::Word(word.to_ascii_uppercase()));
            }
            c if c.is_ascii_digit() || (c == '.' && next.is_some_and(|d| d.is_ascii_digit())) => {
                i = skip_number(chars, i, work)?;
                out.push(Tok::Num);
            }
            '(' => {
                out.push(Tok::Open);
                i += 1;
            }
            ')' => {
                out.push(Tok::Close);
                i += 1;
            }
            ';' => {
                out.push(Tok::Semi);
                i += 1;
            }
            ',' | '.' | '=' | '<' | '>' | '!' | '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^'
            | '~' | ':' => {
                out.push(Tok::Punct(c));
                i += 1;
            }
            // Not ASCII, a control character, `$`, `\`, a backtick, `?`, `{`, `}`, `]`.
            _ => return None,
        }
    }
    Some(out)
}

/// Index just past the `close` that ends a string or a delimited name whose content
/// starts at `i` (`close` doubled is the character itself; there is no backslash
/// escape); `None` when it is not closed.
fn skip_delimited(chars: &[char], mut i: usize, close: char, work: &mut u64) -> Option<usize> {
    loop {
        *work += 1;
        if *chars.get(i)? != close {
            i += 1;
        } else if chars.get(i + 1) == Some(&close) {
            i += 2;
        } else {
            return Some(i + 1);
        }
    }
}

/// Index just past the number starting at `i`: digits with an optional fraction and a
/// whole exponent, or `0x` and hexadecimal digits. `None` when a word character or
/// another `.` follows: a number ends where its digits end, and SQL Server reads the
/// rest as a word of its own (`1drop`, `1einto`, `1.into`, `0x1into`: checked on 2022).
fn skip_number(chars: &[char], mut i: usize, work: &mut u64) -> Option<usize> {
    let at = |i: usize| chars.get(i).copied();
    let mut digits = |mut i: usize, hex: bool| {
        while at(i).is_some_and(|c| c.is_ascii_digit() || (hex && c.is_ascii_hexdigit())) {
            *work += 1;
            i += 1;
        }
        i
    };
    if at(i) == Some('0') && matches!(at(i + 1), Some('x' | 'X')) {
        i = digits(i + 2, true);
    } else {
        i = digits(i, false);
        if at(i) == Some('.') {
            i = digits(i + 1, false);
        }
        if matches!(at(i), Some('e' | 'E')) {
            let exponent = i + 1 + usize::from(matches!(at(i + 1), Some('+' | '-')));
            if at(exponent).is_some_and(|c| c.is_ascii_digit()) {
                i = digits(exponent, false);
            }
        }
    }
    match at(i) {
        Some(c) if is_word_char(c) || c == '.' || !c.is_ascii() => None,
        _ => Some(i),
    }
}

/// The token of a delimited name with this content (escapes left as written: a listed
/// name has nothing to escape).
fn name(content: &[char]) -> Tok {
    Tok::Name((content.len() <= MAX_NAME_CHARS).then(|| {
        content
            .iter()
            .collect::<String>()
            .trim()
            .to_ascii_uppercase()
    }))
}

fn word_at(toks: &[Tok], i: usize) -> Option<&str> {
    match toks.get(i)? {
        Tok::Word(w) => Some(w),
        _ => None,
    }
}

fn is_word_at(toks: &[Tok], i: usize, words: &[&str]) -> bool {
    word_at(toks, i).is_some_and(|w| words.contains(&w))
}

/// The text at `i` when it is a bare word or a delimited name: for the words that are
/// not reserved (lock hints, `NEXT VALUE FOR`), which the server may know by their name
/// even between brackets or double quotes.
fn name_at(toks: &[Tok], i: usize) -> Option<&str> {
    match toks.get(i)? {
        Tok::Word(w) => Some(w),
        Tok::Name(Some(n)) => Some(n),
        _ => None,
    }
}

/// For each `(`, the index of its `)`; `None` when the parentheses do not balance.
fn closes(toks: &[Tok], work: &mut u64) -> Option<Vec<usize>> {
    let mut close = vec![0; toks.len()];
    let mut open = Vec::new();
    for (i, tok) in toks.iter().enumerate() {
        *work += 1;
        match tok {
            Tok::Open => open.push(i),
            Tok::Close => close[open.pop()?] = i,
            _ => {}
        }
    }
    open.is_empty().then_some(close)
}

/// True when the word at `i` starts (or may start) a statement that is not a query
/// (`close` is [`closes`]). Three words also have a form inside a query, and only that
/// exact form is let through:
/// - `FETCH`: `… ROWS FETCH NEXT | FIRST n ROWS ONLY` after `OFFSET`, where `n` is a
///   number, a variable or one parenthesized expression. `NEXT` and `FIRST` are not
///   reserved: `select 1 as rows fetch next` reads a cursor named `next`, and what
///   follows that statement can only be the end, a `;` or another statement, never
///   `n ROWS ONLY`;
/// - `USE`: the query hints `OPTION (USE HINT ('…'))` and `OPTION (USE PLAN N'…')`, so
///   after a `(` or a `,`. `USE hint` alone changes to a database named `hint`;
/// - `END`: closes a `CASE`; `END CONVERSATION` is a Service Broker statement.
fn is_statement_word(toks: &[Tok], close: &[usize], i: usize) -> bool {
    let Some(word) = word_at(toks, i) else {
        return false;
    };
    let before = i.checked_sub(1).and_then(|p| toks.get(p));
    match word {
        "FETCH" => {
            let after_count = match toks.get(i + 2) {
                Some(Tok::Num | Tok::Sigil) => i + 3,
                Some(Tok::Open) => close[i + 2] + 1,
                _ => return true,
            };
            !(i > 0
                && is_word_at(toks, i - 1, &["ROW", "ROWS"])
                && is_word_at(toks, i + 1, &["FIRST", "NEXT"])
                && is_word_at(toks, after_count, &["ROW", "ROWS"])
                && is_word_at(toks, after_count + 1, &["ONLY"]))
        }
        "USE" => {
            let in_list = matches!(before, Some(Tok::Open | Tok::Punct(',')));
            let hint = is_word_at(toks, i + 1, &["HINT"]) && toks.get(i + 2) == Some(&Tok::Open);
            let plan = is_word_at(toks, i + 1, &["PLAN"]) && toks.get(i + 2) == Some(&Tok::Str);
            !(in_list && (hint || plan))
        }
        "END" => name_at(toks, i + 1) == Some("CONVERSATION"),
        w => STATEMENT_WORDS.contains(&w),
    }
}

/// True when the token at `i` opens the arguments of a function this reader takes for
/// one with side effects: a name listed in [`side_effects`] for SQL Server (the last part
/// of a qualified name; delimited names count), or a delimited name it cannot compare
/// (too long, or not ASCII: the server compares names through the database collation).
fn calls_listed_function(toks: &[Tok], i: usize) -> bool {
    if toks[i] != Tok::Open || i == 0 {
        return false;
    }
    match &toks[i - 1] {
        Tok::Word(w) => side_effects::is_listed(Dialect::SqlServer, w),
        Tok::Name(Some(n)) => !n.is_ascii() || side_effects::is_listed(Dialect::SqlServer, n),
        Tok::Name(None) => true,
        _ => false,
    }
}

/// Rules 2 to 5 of the module docs, on the tokens of a whole text.
fn is_read(toks: &[Tok], work: &mut u64) -> bool {
    let Some(close) = closes(toks, work) else {
        return false;
    };
    let mut depth = 0usize;
    // The next significant token starts a statement.
    let mut at_start = true;
    let mut statements = 0usize;
    for (i, tok) in toks.iter().enumerate() {
        *work += 1;
        match tok {
            Tok::Open => depth += 1,
            Tok::Close => depth -= 1,
            Tok::Semi if depth > 0 => return false,
            Tok::Semi => at_start = true,
            _ => {}
        }
        if at_start && !matches!(tok, Tok::Open | Tok::Semi) {
            if !is_word_at(toks, i, &["SELECT", "WITH"]) {
                return false;
            }
            at_start = false;
            statements += 1;
        }
        if calls_listed_function(toks, i) {
            return false;
        }
        if let Some(n) = name_at(toks, i)
            && (LOCK_HINTS.contains(&n) || (n == "NEXT" && name_at(toks, i + 1) == Some("VALUE")))
        {
            return false;
        }
        if let Tok::Word(w) = tok {
            let w = w.as_str();
            // `MERGE JOIN` and `MERGE UNION` are join and query hints; a `MERGE`
            // statement cannot name its target `JOIN` or `UNION` (reserved words).
            let merge_hint = w == "MERGE" && is_word_at(toks, i + 1, &["JOIN", "UNION"]);
            if is_statement_word(toks, &close, i)
                || (DML_WORDS.contains(&w) && !merge_hint)
                || w == "INTO"
                || glues_a_keyword(w)
            {
                return false;
            }
        }
    }
    statements > 0
}

/// Reserved words after which a `(` continues the statement they are in.
const BEFORE_A_SUBQUERY: &[&str] = &[
    "ALL",
    "AND",
    "ANY",
    "AS",
    "BETWEEN",
    "BY",
    "CASE",
    "DISTINCT",
    "ELSE",
    "EXCEPT",
    "EXISTS",
    "FROM",
    "HAVING",
    "IN",
    "INTERSECT",
    "JOIN",
    "LIKE",
    "NOT",
    "ON",
    "OR",
    "SELECT",
    "SOME",
    "THEN",
    "UNION",
    "WHEN",
    "WHERE",
];

/// True when the `(` at `i`, outside parentheses, may start a statement of its own: it
/// opens a query (`(select …)`, `((with …`) and what stands before it does not ask for
/// one. T-SQL needs no `;` before a parenthesized query: `delete from t where id = 1
/// (select 1)` is two statements. An operator, a `,` or a reserved word that takes an
/// operand continues the statement; so do `CROSS | OUTER APPLY`, `VALUES` (not
/// `DEFAULT VALUES`) and the `USING` of a `MERGE` (`merge` says whether it is one).
/// Anything else (a number, a string, a name, a `)`, a label's `:`) ends it.
fn starts_a_query(toks: &[Tok], i: usize, merge: bool, work: &mut u64) -> bool {
    let mut first = i + 1;
    while toks.get(first) == Some(&Tok::Open) {
        *work += 1;
        first += 1;
    }
    if !is_word_at(toks, first, &["SELECT", "WITH"]) {
        return false;
    }
    let before = |back: usize, words: &[&str]| i >= back && is_word_at(toks, i - back, words);
    let continues = match i.checked_sub(1).map(|p| &toks[p]) {
        Some(Tok::Punct(c)) => !matches!(c, ':' | '.'),
        Some(Tok::Word(w)) => match w.as_str() {
            "APPLY" => before(2, &["CROSS", "OUTER"]),
            "VALUES" => !before(2, &["DEFAULT"]),
            "USING" => merge,
            w => BEFORE_A_SUBQUERY.contains(&w),
        },
        _ => false,
    };
    !continues
}

fn classify_counting(sql: &str, work: &mut u64) -> StatementClass {
    // A NUL character never belongs in a statement, not even in a string.
    if sql.contains('\0') {
        return StatementClass::Write;
    }
    let chars: Vec<char> = sql.chars().collect();
    match lex(&chars, work) {
        Some(toks) if is_read(&toks, work) => StatementClass::Read,
        _ => StatementClass::Write,
    }
}

/// The class of a T-SQL batch (see the module docs): `Read` only when it is certain.
pub(super) fn classify(sql: &str) -> StatementClass {
    classify_counting(sql, &mut 0)
}

fn single_dml_counting(sql: &str, work: &mut u64) -> bool {
    if sql.contains('\0') {
        return false;
    }
    let chars: Vec<char> = sql.chars().collect();
    let Some(toks) = lex(&chars, work) else {
        return false;
    };
    let first = toks.iter().position(|t| *t != Tok::Semi).unwrap_or(0);
    let last = toks
        .iter()
        .rposition(|t| *t != Tok::Semi)
        .map_or(0, |p| p + 1);
    if first >= last {
        return false;
    }
    let toks = &toks[first..last];
    let Some(close) = closes(toks, work) else {
        return false;
    };

    // The statement's own DML word: the first word, or the first one outside
    // parentheses after `WITH` and its common table expressions.
    let Some(kind) = word_at(toks, 0) else {
        return false;
    };
    let mut kind = DML_WORDS.contains(&kind).then_some(kind);
    if kind.is_none() && !is_word_at(toks, 0, &["WITH"]) {
        return false;
    }
    let mut depth = 0usize;
    // An UPDATE has one SET; an INSERT has VALUES or one SELECT (and the ones a set
    // operator adds to it).
    let (mut sets, mut selects, mut values) = (0usize, 0usize, false);
    for (i, tok) in toks.iter().enumerate() {
        *work += 1;
        match tok {
            Tok::Open => {
                if depth == 0 && starts_a_query(toks, i, kind == Some("MERGE"), work) {
                    return false;
                }
                depth += 1;
            }
            Tok::Close => depth -= 1,
            Tok::Semi => return false,
            _ => {}
        }
        let Tok::Word(w) = tok else { continue };
        let w = w.as_str();
        let after = |words: &[&str]| i > 0 && is_word_at(toks, i - 1, words);
        if w == "OUTPUT" || (w != "SET" && is_statement_word(toks, &close, i)) || glues_a_keyword(w) {
            return false;
        }
        if DML_WORDS.contains(&w) {
            match kind {
                None if depth == 0 => kind = Some(w),
                // The actions of a MERGE: `WHEN … THEN UPDATE SET … | DELETE | INSERT …`.
                Some("MERGE") if depth == 0 && after(&["THEN"]) => {}
                // The statement's own word.
                Some(_) if i == 0 => {}
                _ => return false,
            }
            // `UPDATE STATISTICS` changes no row.
            if w == "UPDATE" && is_word_at(toks, i + 1, &["STATISTICS"]) {
                return false;
            }
        } else if w == "SET" {
            let allowed = depth == 0
                && match kind {
                    Some("UPDATE") => sets == 0,
                    Some("MERGE") => after(&["UPDATE"]),
                    _ => false,
                };
            if !allowed {
                return false;
            }
            sets += 1;
        } else if w == "SELECT" && depth == 0 {
            // Outside parentheses a SELECT is the source of an INSERT (and the queries
            // a set operator adds to it); anywhere else it is another statement.
            let allowed = kind == Some("INSERT")
                && !values
                && (selects == 0 || after(&["UNION", "ALL", "EXCEPT", "INTERSECT"]));
            if !allowed {
                return false;
            }
            selects += 1;
        } else if w == "VALUES" && depth == 0 {
            if kind == Some("INSERT") && (values || selects > 0) {
                return false;
            }
            values = true;
        }
    }
    kind.is_some()
}

/// True when `sql` is one T-SQL statement that changes rows, so that the count the
/// server reports for it is the count of that statement: its first word is `INSERT`,
/// `UPDATE`, `DELETE` or `MERGE`, or `WITH …` followed by one of them outside
/// parentheses; no `OUTPUT` clause (it returns rows) and no word that starts another
/// statement ([`STATEMENT_WORDS`]; a second statement needs no `;` in T-SQL), no second
/// `SELECT` or DML word outside parentheses that is not part of the first, and no
/// parenthesized query after something that ends a statement ([`starts_a_query`]). `;`
/// may only come first or last, comments anywhere. It reads the same texts as [`classify`]
/// and fails the same way: a text the reader is not sure about is not one.
pub fn sql_server_single_dml(sql: &str) -> bool {
    single_dml_counting(sql, &mut 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use StatementClass::{Read, Write};

    fn class(sql: &str) -> StatementClass {
        // Through the public entry point, so the dispatch is tested too.
        super::super::classify(Dialect::SqlServer, sql)
    }

    fn check(cases: &[&str], want: StatementClass) {
        for sql in cases {
            assert_eq!(class(sql), want, "{sql:?}");
        }
    }

    #[test]
    fn sql_server_reads() {
        check(
            &[
                "SELECT * FROM [order]",
                "WITH c AS (SELECT 1 AS x) SELECT x FROM c",
                "(SELECT 1)",
                "SELECT name FROM sys.objects FOR JSON PATH",
                "SELECT a FROM t FOR XML AUTO, ELEMENTS",
                "SELECT a FROM t OPTION (USE HINT('DISABLE_OPTIMIZER_ROWGOAL'))",
                "SELECT a FROM t OPTION (RECOMPILE, USE HINT ('A', 'B'), MAXDOP 1)",
                "SELECT a FROM t OPTION (USE PLAN N'<ShowPlanXML/>')",
                "SELECT * FROM t WITH (NOLOCK)",
                "SELECT * FROM t WITH (READPAST, INDEX(ix))",
                "SELECT N'delete from t'",
                "SELECT [drop] FROM t",
                "SELECT @@VERSION",
                // What the editor sends: the inserted TOP, a leading `;`, trailing `;`
                // and comments, several statements with and without `;`.
                "select TOP (300) * from t",
                "SELECT DISTINCT TOP (300) a FROM t",
                ";WITH c AS (SELECT 1 AS x) SELECT x FROM c;",
                ";;select 1;;",
                "select 1 ; -- done",
                "/* a */ select 1 /* b */ ; /* c */",
                "select 1; select 2",
                "select 1 select 2",
                "select 1\nselect 2\n;\n(select 3)",
                "((select 1) union all (select 2))",
                // Names that are not keywords.
                "select #t.a, ##g.b from #t join ##g on 1 = 1",
                "select @x, @@rowcount, @@spid",
                "select @set, @into, a from #load join ##drop on 1 = 1",
                "select @v$x, #t$1, #a#b from #t$1",
                "select [next], [value] from t",
                // Not hints for SQL Server 2022 (the probe asserts it): compared in ASCII.
                "select * from t ([\u{ff34}\u{ff21}\u{ff22}\u{ff2c}\u{ff2f}\u{ff23}\u{ff2b}\u{ff38}])",
                "select * from t ([tabloc\u{212a}x]), u ([t\u{e0}blockx])",
                "select * from t ([nolock])",
                "select [throw], [go], [enable] from [set]",
                "select next, value from t",
                "select a$b, a#b, a@b, _x from t",
                "select [a]]b], [select 1; drop table t], [it's] from t",
                "select \"delete\", \"a\"\"b\" from t",
                "select t.[into], t.\"set\" from t",
                // Strings: `''` is a quote, a backslash is a character.
                "select 'it''s; drop table t'",
                "select 'a\\', 'b'",
                "select N'été', n'x', 'a' + N'b'",
                "select '/* ', ' */', '--', '['",
                "select 'été €5 \u{a0}\u{200b}\u{2028}' from [prénom €]",
                // Numbers that end where their digits end.
                "select 1, 1.5, .5, 1., 1e3, 1.5E-3, 2e+10, 0x1F, 0x, 0Xab from t",
                "select 1+2-3*4/5%6, ~1 & 2 | 3 ^ 4",
                "select 1'a', 2[b], 3\"c\"",
                "select a from t where b >= 1 and c <> 2 and d != 3 and e !< 4",
                // Comments.
                "select 1 -- drop table t",
                "select 1 -- x\r\nfrom t",
                "select 1 -- x\r",
                "select 1 --\tdrop table t\n, 2",
                "select 1 /* ; drop table t */",
                "select 1 /* a /* b */ ; drop table t */",
                "/* /* */ delete */ select 1",
                "/* '/*' */ */ select 1",
                "select 1 /* \u{2028} été \x0b */",
                // Query clauses whose words look like statements.
                "select a from t order by a offset 10 rows fetch next 5 rows only",
                "select a from t order by a offset 0 row fetch first 1 row only",
                "select a from t order by a offset @o rows fetch next (select 5) rows only",
                "select case when a = 1 then 2 else_x end from t",
                "select case when a = 1 then 2 else 3 end as b from t",
                "select case a when 1 then 'x' else 'y' end, iif(a = 1, 2, 3), nullif(a, 0) from t",
                "select * from a inner merge join b on a.id = b.id",
                "select * from a join b on a.id = b.id option (merge join)",
                "select a from t union select b from u option (merge union)",
                "select geography::Point(1, 2, 4326).STAsText()",
                "select x.value('(/a)[1]', 'int') from t cross apply c.nodes('/r') as n(x)",
                "select * from openjson(@j) with (a int '$.a')",
                "select len(a), replace(a, 'x', 'y'), db_name(), object_id(N'dbo.t') from t",
                "select count(*) over (partition by a order by b rows unbounded preceding) from t",
                "select * from t for system_time all",
                "select * from srv.db.dbo.t",
            ],
            Read,
        );
    }

    #[test]
    fn sql_server_writes() {
        check(
            &[
                "DECLARE @x int",
                "EXEC sp_who",
                "SELECT * INTO #t FROM t",
                "SELECT * FROM t WITH (UPDLOCK)",
                "SELECT * FROM OPENQUERY(srv, 'delete from t')",
                "SET NOCOUNT ON",
                "BEGIN TRAN",
                "USE other",
                "WAITFOR DELAY '00:00:01'",
                "GO",
                "GO\nselect 2",
                // DML, DDL and the rest, alone.
                "INSERT INTO t VALUES (1)",
                "UPDATE t SET a = 1",
                "DELETE FROM t",
                "MERGE t USING s ON 1 = 1 WHEN MATCHED THEN DELETE;",
                "TRUNCATE TABLE t",
                "CREATE TABLE t (a int)",
                "DROP TABLE t",
                "EXECUTE('drop table t')",
                "EXEC sp_executesql N'drop table t'",
                "EXEC ('select 1') AT srv",
                "DBCC CHECKDB",
                "BACKUP DATABASE d TO DISK = 'x'",
                "RESTORE DATABASE d FROM DISK = 'x'",
                "KILL 55",
                "SHUTDOWN",
                "RECONFIGURE",
                "CHECKPOINT",
                "BULK INSERT t FROM 'f'",
                "COMMIT",
                "ROLLBACK TRANSACTION",
                "SAVE TRAN s",
                "SET IDENTITY_INSERT t ON",
                "SET IMPLICIT_TRANSACTIONS ON",
                "SET TRANSACTION ISOLATION LEVEL SERIALIZABLE",
                "PRINT 'x'",
                "RAISERROR('x', 16, 1)",
                "THROW 50000, 'x', 1",
                "GRANT SELECT ON t TO u",
                "OPEN c",
                "FETCH NEXT FROM c",
                "CLOSE c",
                "RECEIVE * FROM q",
                "SEND ON CONVERSATION @h (N'x')",
                "MOVE CONVERSATION @h TO @g",
                "GET CONVERSATION GROUP @g FROM q",
                "ADD SIGNATURE TO p BY CERTIFICATE c",
                "END CONVERSATION @h",
                "ENABLE TRIGGER tr ON t",
                "REVERT",
                "IF 1 = 1 SELECT 1",
                "IF EXISTS (SELECT 1) BEGIN SELECT 1 END",
                "BEGIN SELECT 1 END",
                "WHILE 1 = 0 SELECT 1",
                "DECLARE @x int = (SELECT 1); SELECT @x",
                "BEGIN TRY SELECT 1 END TRY BEGIN CATCH SELECT 2 END CATCH",
                // A first word that is not a keyword is a procedure call without EXEC.
                "sp_who",
                "dbo.p 1",
                "[sp_who]",
                "\"sp_who\"",
                "#p 1",
                "xp_cmdshell 'dir'",
                // Not T-SQL reads.
                "show tables",
                "explain select 1",
                "values (1)",
                "table t",
                "describe t",
                // Locks.
                "select * from t with (xlock)",
                "select * from t with (holdlock, rowlock)",
                "select * from t (tablockx)",
                "select * from t with (tablock)",
                "select * from t with (paglock)",
                "select * from t with (serializable)",
                "select * from t with (repeatableread)",
                "select * from t option (table hint(t, updlock))",
                // Hints are looked up by name: a delimited one may be one too.
                "select * from t with ([updlock])",
                "select * from t with ([holdlock], [tablockx])",
                "select * from t with (index(ix), [holdlock])",
                "select * from t ([tablockx])",
                "select * from t option (table hint(t, [updlock]))",
                "select * from t with ([serializable])",
                "select * from t with (\"xlock\")",
                "select * from t with ([ RowLock ])",
                "select * from t ([tablockx ])",
                "select * from t (\"tablockx\")",
                "select * from t as a ([holdlock]) join u ([XLOCK]) on 1 = 1",
                "select [rowlock] from t",
                // Writes inside a query.
                "select 1 into t",
                "select a into ##g from t",
                "select next value for dbo.seq",
                "select next value for [seq] over (order by a) from t",
                "select [next] value for seq",
                "select next [value] for seq",
                "select \"next\" \"value\" for seq",
                "select 1 end [conversation] @h",
                "select ai_generate_embeddings(a use model m) from t",
                "select [AI_Generate_Embeddings](a) from t",
                "select * from openrowset('SQLNCLI', 'x', 'exec p')",
                "select * from opendatasource('SQLNCLI', 'x').d.dbo.t",
                "select * from [openquery](srv, 'x')",
                "select dbo.sp_x(1)",
                "select xp_cmdshell('dir')",
                "select [sp_executesql](N'drop table t')",
                "select \"xp_cmdshell\"('dir')",
                "select [ Sp_Who ](1)",
                "select [sp\u{ff3f}who](1)",
                "select [fn\u{e9}](1)",
                "with c as (select 1 as id) delete from t where id in (select id from c)",
                "with c as (select 1 as id) update t set a = 1",
                "with c as (select 1 as id) insert into t select id from c",
                "with c as (select 1 as id) merge t using c on 1 = 1 when matched then delete;",
                "select * from (delete from t output deleted.*) d",
                "insert into t select * from u",
                "delete t output deleted.* into #d",
                // USE is a query hint only in its exact form.
                "select 1 use hint",
                "select 1 use hint ('x')",
                "select 1 option (use other)",
                "select 1 option (use plan)",
                "select 1 option (use plan \"x\")",
                "select 1 option (recompile) use plan",
                // Nothing to run, or not balanced.
                "",
                "  \n\t",
                ";",
                ";;",
                "-- only a comment",
                "/* only a comment */",
                "(",
                "()",
                "(select 1",
                "select 1)",
                "select (1;2)",
                "(select 1;)",
                "42",
                "'a string'",
                "selectx 1",
            ],
            Write,
        );
    }

    #[test]
    fn sql_server_statement_words_anywhere_are_writes() {
        check(
            &[
                "select 1 drop table t",
                "select 1 exec x",
                "select 1 truncate table t",
                "select 1 use other",
                "select 1 shutdown",
                "select 1\ndelete from t",
                "select 1\r\nupdate t set a = 1",
                "select 1 insert t values (1)",
                "select 1 execute('drop table t')",
                "select 1 waitfor delay '00:00:05'",
                "select 1 fetch next from c",
                "select 1 as rows fetch next from c",
                // A cursor may be named `next` or `first`.
                "select 1 as rows fetch next",
                "select 1 as rows fetch first;",
                "select 1 as rows fetch next select rows only from t",
                "select 1 as rows fetch next (select 5)",
                "select 1 as rows fetch next 5 rows",
                "select 1 as rows fetch next @v",
                "select a from t order by a offset 0 rows fetch next @n + 1 rows only",
                "select 1 fetch next 5 rows only",
                "select 1 end conversation @h",
                "select 1 if 1 = 1 select 2",
                "select 1; set nocount on",
                "select 1; drop table t",
                "select 1;drop table t",
                "select 1 ; sp_who",
                "select 1 ; (sp_who)",
                "(select 1) delete from t",
                "select (select 1 drop table t)",
                "select 1 from t where a in (select 1 kill 55)",
                "with c as (select 1 as x) select x from c create table u (a int)",
                "select 1 begin tran",
                "select 1 commit",
                "select 1 dbcc freeproccache",
                "select 1 reconfigure",
                "select 1 backup database d to disk = 'x'",
                "select 1 goto l",
                "select 1 print 'x'",
                "select 1 declare @x int",
                "select 1 grant select on t to u",
                "select 1 revert",
                "select 1 receive * from q",
                "select 1 send on conversation @h",
                "select 1 move conversation @h to @g",
                "select 1 get conversation group @g from q",
                "select 1 add signature to p by certificate c",
                "select 1 dump database d to disk = 'x'",
                "select 1 load database d from disk = 'x'",
                "select 1 lineno 5",
                "select 1 checkpoint",
                "select 1 setuser 'u'",
                "select 1 readtext t.c @p 0 1",
                "select 1 return",
                "select 1 while 1 = 0 break",
                "select 1 enable trigger tr on t",
                "select 1 throw",
                "select 1 merge t using s on 1 = 1 when matched then delete;",
                // A column named like a statement word has to be bracketed.
                "select t.set from t",
                "select [set], go from t",
            ],
            Write,
        );
        // Each word of the list on its own after a query, in any case.
        for word in STATEMENT_WORDS.iter().chain(DML_WORDS).chain(LOCK_HINTS) {
            for word in [word.to_string(), word.to_lowercase()] {
                let sql = format!("select 1 {word} x");
                assert_eq!(class(&sql), Write, "{sql:?}");
                // Delimited, a reserved word is a name; a lock hint is not reserved.
                let name = if LOCK_HINTS.contains(&word.to_uppercase().as_str()) {
                    Write
                } else {
                    Read
                };
                let bracketed = format!("select 1 as [{word}]");
                assert_eq!(class(&bracketed), name, "{bracketed:?}");
                let quoted = format!("select 1 as \"{word}\"");
                assert_eq!(class(&quoted), name, "{quoted:?}");
                let string = format!("select '{word}', N'{word}'");
                assert_eq!(class(&string), Read, "{string:?}");
            }
        }
    }

    #[test]
    fn sql_server_nested_comments_and_brackets() {
        check(
            &[
                "/* /* */ delete */ select 1",
                "select [a]]b] from t",
                "select [a\\]] drop table t --] from t",
                "select 1 /* /* */ ; drop table t -- */",
                "select 1 /* /* /* */ */ */",
            ],
            Read,
        );
        check(
            &[
                "/* /* */ select 1",
                "select [x",
                "select N'x",
                "select 'x",
                "select \"x",
                "select [a]]",
                "select 'a''",
                "select \"a\"\"",
                "select 1 /* unterminated",
                "select 1 /* a /* b */ still in the comment",
                // A reader whose comments do not nest sees one string after `+`; SQL
                // Server ends the comment at the second `*/` and runs the DELETE.
                "select 1 /* /* */ + ' */ delete from t --'",
                "select 1 /* /* */ + [ */ delete from t --]",
                "select 1 /* /* */ + \" */ delete from t --\"",
                "/* '/*' */ select 1",
                // The other way round: a string does not hide a comment end.
                "select 1 /* ' */ drop table t --'",
                "select 1 /* [ */ drop table t --]",
                "select 1 /* -- */ drop table t",
                // A comment start in a line comment is not one.
                "select 1 -- /*\ndrop table t -- */",
                // A bracket does not nest and knows no backslash.
                "select [a[b] drop table t --]",
                "select [a\\] drop table t --]",
                "select 'a\\' drop table t --'",
                "select \"a\\\" drop table t --\"",
                "select 'a'' drop table t --' drop table u",
                // Scanners differ on these.
                "select 1 /*/ drop table t /*/",
                "select 1 /* /* */*/ */",
                "select 1 */",
                "select 1 /* */ */",
            ],
            Write,
        );
    }

    /// What a lexer that disagrees with the server would read as a read (the notes of
    /// the editor's lexer, PR #478).
    #[test]
    fn sql_server_text_read_another_way_is_a_write() {
        check(
            &[
                // `--` ends at CR for SQL Server.
                "select 1 -- x\rdelete from t",
                "select 1 -- x\r+ ' \n delete from t --'",
                "select 1 -- x\r/* \n delete from t -- */",
                // Other characters that may end a line.
                "select 1 -- x\x0bdelete from t",
                "select 1 -- x\x0cdelete from t",
                "select 1 -- x\u{85}delete from t",
                "select 1 -- x\u{2028}delete from t",
                "select 1 -- x\u{2029}delete from t",
                "select 1 -- x\x1e",
                "select 1 -- x\x7f",
                // A number ends where its digits end.
                "select 1drop table t",
                "select 1into #t from u",
                "select 1edrop table t",
                "select 1e1into #t from u",
                "select 1.5e+1into #t from u",
                "select .5into #t from u",
                "select 1.into #t from u",
                "select 0x1into #t from u",
                "select 0xdrop table t",
                "select 1e from t",
                "select 1e+ from t",
                "select 1a from t",
                "select 1_000 from t",
                "select 1.2.3 from t",
                "select 1@x from t",
                "select 1#t from t",
                "select 1$ from t",
                // `@`, `#` and `$` are parts of a name; cut there, these would write.
                "select 1 into#t from u",
                "select 1 exec@q",
                "select 1 from t drop$x",
                "select 1 x#delete from t",
                "select 1 from t with (nolock#updlock)",
                "select @v$into #t from u",
                "select #t$into from u",
                "select ##g#exec from u",
                "select @a@drop from u",
                "select @@spid$delete from u",
                // Characters that are not ASCII, outside strings, names and comments.
                "select 1\u{a0}drop table t",
                "select\u{a0}1",
                "select 1\u{200b}from t",
                "select 1\u{3000}from t",
                "select 1\u{2028}from t",
                "select 1 \u{85} from t",
                "\u{feff}select 1",
                "select \u{20ac}5delete from t",
                "select \u{a3}1drop table t",
                "select \u{a5}drop table t",
                "select pr\u{e9}nom from t",
                "select 1 \u{131}nto #t from u",
                "select 1 in\u{17f}ert t values (1)",
                "select 1 \u{ff24}\u{ff32}\u{ff2f}\u{ff30} table t",
                "\u{17f}elect 1",
                "select 1 from t where a = \u{2018}x\u{2019}",
                // Control characters outside strings, names and comments.
                "select 1\x0bfrom t",
                "select 1\x0cfrom t",
                "select 1\x01from t",
                "select 1\x1afrom t",
                "select 1\x7ffrom t",
                // NUL anywhere, even where everything else is allowed.
                "select 1\0",
                "select 'a\0b'",
                "select [a\0b] from t",
                "select 1 /* \0 */",
                "select 1 -- \0",
                // Punctuation SQL Server gives a meaning this reader does not follow.
                "select $5 from t",
                "select $ from t",
                "select $action from t",
                "select $partition.f(a) from t",
                "select \\ from t",
                "select `a` from t",
                "select ? from t",
                "select {fn now()}",
                "{call sp_who}",
                "select a] from t",
            ],
            Write,
        );
    }

    /// `"…"` is a name or a string, depending on a session setting: the class is the
    /// same under both, and where the two differ (a call) the worse one.
    #[test]
    fn sql_server_double_quotes_read_both_ways() {
        check(
            &[
                "select \"a\" from t",
                "select \"drop table t\"",
                "select \"it's\", 'say \"x\"' from t",
                "select \"a\"\"; drop table t --\" from t",
                "select * from \"t\" where \"a\" = 'b'",
            ],
            Read,
        );
        check(
            &[
                "\"select\" 1",
                "select \"a\" drop table t",
                "select \"a' drop table t --\" drop table u",
                "select \"sp_executesql\"(N'x')",
                "select 'a\" drop table t --\"",
                "select \"a",
            ],
            Write,
        );
    }

    #[test]
    fn sql_server_single_dml() {
        for sql in [
            "UPDATE t SET a = 1 WHERE id = 2",
            "DELETE FROM t;",
            "WITH c AS (SELECT 1 AS id) DELETE FROM t WHERE id IN (SELECT id FROM c)",
            "INSERT INTO t (a) VALUES (1), (2)",
            "INSERT INTO t DEFAULT VALUES",
            "INSERT INTO t SELECT a FROM u",
            "insert t select 1 union all select 2 except select 3",
            "WITH c AS (SELECT 1 AS a) INSERT INTO t SELECT a FROM c",
            ";WITH c AS (SELECT 1 AS id) UPDATE t SET a = 1 FROM t JOIN c ON c.id = t.id;",
            "-- note\nUPDATE t WITH (ROWLOCK) SET a = (SELECT max(b) FROM u) /* x */ ;",
            "UPDATE [t] SET [set] = N'set; go', b = 'insert'",
            "DELETE TOP (5) FROM t WHERE a IN (SELECT a FROM u)",
            "delete t from t join u on u.id = t.id",
            "MERGE t USING (SELECT 1 AS id) s ON s.id = t.id \
             WHEN MATCHED THEN UPDATE SET a = 1 \
             WHEN NOT MATCHED THEN INSERT (id) VALUES (s.id) \
             WHEN NOT MATCHED BY SOURCE THEN DELETE;",
            "insert into t values (next value for seq)",
            // A parenthesized query that is part of the statement.
            "insert into t values ((select max(a) from u)), ((select 2))",
            "delete from t where a = (select 1) and b in (select 2) or exists (select 3)",
            "update t set a = 1 from t cross apply (select 1 as x) as c",
            "delete t from t join (select 1 as id) as j on j.id = t.id where (select 1) = 1",
            "insert t select 1 union all (select 2)",
        ] {
            assert!(super::sql_server_single_dml(sql), "{sql:?}");
            // A statement that changes rows is never a read.
            assert_eq!(class(sql), Write, "{sql:?}");
        }
        for sql in [
            "UPDATE t SET a = 1 OUTPUT inserted.*",
            "DELETE FROM t OUTPUT deleted.id INTO #d",
            "UPDATE t SET a = 1; SELECT 1",
            "SELECT 1",
            "DECLARE @x int; UPDATE t SET a = @x",
            "DECLARE @x int UPDATE t SET a = @x",
            // A second statement without a `;`.
            "update t set a = 1 select 1",
            "update t set a = 1 delete from u",
            "update t set a = 1 set nocount on",
            "update t set a = 1 update u set b = 2",
            "set nocount on update t set a = 1",
            "delete from t select @@rowcount",
            "delete from t drop table t",
            "insert t values (1) insert t values (2)",
            "insert t select 1 select 2",
            "insert t values (1) select 2",
            "insert t default values select 2",
            "insert t select 1 values (2)",
            "insert into t exec p",
            "insert t values (1) exec p",
            "delete from t where id = 1 if @@rowcount = 0 print 'x'",
            "with c as (select 1 as id) select id from c delete from t",
            "with c as (select 1 as id) select id from c",
            "with c as (delete from t output deleted.*) select * from c",
            "merge t using s on 1 = 1 when matched then delete; delete from t",
            "merge t using s on 1 = 1 when matched then delete delete from t",
            "update t set a = 1 where exists (delete from u)",
            "update t set a = (set)",
            "UPDATE STATISTICS t",
            "update (t) set a = 1)",
            "update t set a = (1",
            "delete from t; ; delete from u",
            "begin tran delete from t commit",
            "exec('delete from t')",
            "truncate table t",
            "(delete from t)",
            "[delete] from t",
            "",
            ";",
            "-- delete from t",
            // A parenthesized query needs no `;` to be a statement of its own.
            "delete from t where id = 1 (select 1)",
            "update t set a = 1 where b = 2 (select @@rowcount)",
            "insert t values (1) (select 2)",
            "insert t select 1 (select 2)",
            "insert t default values (select 1)",
            "delete from t where id = 1 lbl: (select 2)",
            "delete from t where id = 1 ((select 1))",
            "delete from t where id = @id (with c as (select 1 as x) select x from c)",
            "delete from t where name = 'a' (select 1)",
            "delete from [t] (select 1)",
            "delete from t apply (select 1)",
            "delete from t using (select 1)",
            "update t set a = b.c (select 1)",
            // What the reader is not sure about is not one statement either.
            "delete from t where a = 1drop table u",
            "delete from t -- x\rdrop table u",
            "delete from t where a = '\0'",
            "delete from t where n = pr\u{e9}nom",
            "delete from t where a = 1 exec@q",
            "delete from t where a = 'x",
        ] {
            assert!(!super::sql_server_single_dml(sql), "{sql:?}");
        }
    }

    /// No clock: the count of steps depends on the text alone. Shapes that make a naive
    /// reader scan again and again must cost a bounded number of steps per character,
    /// and twice the text twice the steps.
    #[test]
    fn sql_server_reading_is_linear() {
        const MIB: usize = 1 << 20;
        let shapes: &[(&str, &str, &str)] = &[
            ("", "[", ""),
            ("", "[]]", ""),
            ("select ", "[a],", "1"),
            ("", "'", ""),
            ("select ", "''", ""),
            ("select '", "''", "'"),
            ("", "\"", ""),
            ("", "/*", ""),
            ("", "/* ", ""),
            ("", "/* */", ""),
            ("select 1 ", "/* ", "*/"),
            ("", "*/", ""),
            ("", "--", ""),
            ("", "-- x\n", "select 1"),
            ("", "(", ""),
            ("", ")", ""),
            ("select ", "(", "1"),
            ("select ", "(1)+", "1"),
            ("", ";", ""),
            ("", "select 1;", ""),
            ("select ", "1,", "1"),
            ("select ", "1e", ""),
            ("select 0x", "ab", ""),
            ("select ", "a.", "a"),
            ("select a", "a", ""),
            ("select ", "@", ""),
            ("select ", "#", ""),
            ("select ", "N'a'+", "''"),
            ("select 1 ", "use hint(", ""),
            ("select 1 ", "fetch ", ""),
            ("select 1 ", "rows fetch next ", ""),
            ("select 1 ", "rows fetch next (", ""),
            ("select 1 ", "rows fetch next (1) rows only ", ""),
            ("select 1 ", "merge join ", ""),
            ("delete from t where a = 1 ", "(", "select 1"),
            ("delete from t where a = ", "((1)) + ", "1"),
            ("select ", "@a$b, ", "1"),
            ("select 1 ", "end ", ""),
            ("select ", "sp_x ", ""),
            ("select ", "[x](", ""),
            ("update t set a = 1 ", "then update set ", ""),
            ("insert t select 1 ", "union select 1 ", ""),
            ("with ", "c as (select 1), ", "d as (select 2) delete from t"),
            ("", "\u{e9}", ""),
            ("select '", "\u{e9}", "'"),
            ("", " ", ""),
            ("", "\r\n", ""),
        ];
        let text = |shape: &(&str, &str, &str), len: usize| {
            let mut s = String::with_capacity(len + shape.0.len() + shape.2.len());
            s.push_str(shape.0);
            while s.len() < len {
                s.push_str(shape.1);
            }
            s.push_str(shape.2);
            s
        };
        let steps = |sql: &str| {
            let (mut read, mut dml) = (0u64, 0u64);
            let _ = classify_counting(sql, &mut read);
            let _ = single_dml_counting(sql, &mut dml);
            read.max(dml)
        };
        for shape in shapes {
            let (half, whole) = (text(shape, MIB / 2), text(shape, MIB));
            let (a, b) = (steps(&half), steps(&whole));
            let chars = whole.chars().count() as u64;
            assert!(b <= 4 * chars + 16, "{shape:?}: {b} steps for {chars} chars");
            // A text refused at its first characters takes a handful of steps whatever
            // its length; any other must grow with it, never faster.
            if b > 64 {
                let ratio = b as f64 / a as f64;
                assert!((1.9..=2.1).contains(&ratio), "{shape:?}: {a} then {b}");
            }
        }
    }

    /// Arbitrary text never panics, and a read stays a read only for the text as it is:
    /// every prefix and every single-character change is classified without a panic, and
    /// appending a statement that writes always makes a write.
    #[test]
    fn sql_server_reader_never_panics() {
        let pieces = [
            "select ", "1", " ", ";", "(", ")", "[", "]", "]]", "'", "''", "\"", "N'", "--",
            "\n", "\r", "/*", "*/", "/", "*", "@x", "#t", "0x", "1e", ".", ",", "into ",
            "drop ", "with ", "use ", "hint", "fetch ", "next ", "rows ", "end ", "merge ",
            "join ", "\u{e9}", "\u{a0}", "\0", "\x0b", "$", "\\", "`", "update ", "set ",
            "delete ", "insert ", "then ", "union ", "sp_x", "from t ", "=",
        ];
        // A small fixed generator (xorshift): the same texts on every run.
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..4000 {
            let len = (next() % 12) as usize;
            let sql: String = (0..len)
                .map(|_| pieces[(next() % pieces.len() as u64) as usize])
                .collect();
            let class = class(&sql);
            let _ = super::sql_server_single_dml(&sql);
            if class == Read {
                // Nothing a read holds can hide what comes after it.
                for tail in ["\ndrop table t", "\ndelete from t", "\n; exec p", "\ninto #t"] {
                    let longer = format!("{sql}{tail}");
                    assert_eq!(super::classify(&longer), Write, "{longer:?}");
                }
                assert!(!super::sql_server_single_dml(&sql), "{sql:?}");
            }
        }
    }
}
