use super::{Dialect, ObjectRef};

/// `ident` as a quoted identifier of `d`. ClickHouse: between backticks, `\` and `` ` ``
/// escaped by a backslash (what `SHOW CREATE TABLE` writes by default), NUL as `\0`.
pub fn quote_ident(d: Dialect, ident: &str) -> String {
    match d {
        Dialect::MySql => format!("`{}`", ident.replace('`', "``")),
        Dialect::Postgres | Dialect::Sqlite => format!("\"{}\"", ident.replace('"', "\"\"")),
        Dialect::SqlServer => format!("[{}]", ident.replace(']', "]]")),
        Dialect::ClickHouse => {
            let mut out = String::new();
            push_clickhouse_quoted(&mut out, ident, '`');
            out
        }
    }
}

/// Appends `text` as a ClickHouse quoted identifier or string literal closed by `quote`
/// (`` ` `` or `'`): `\` → `\\`, `quote` → `\quote`, NUL → `\0`; every other character as
/// is (newlines, tabs, other quotes, any UTF-8). Copied once, like [`push_literal`].
///
/// ClickHouse SQL reference, "Syntax" (`docs/reference/syntax.mdx`): "In string literals,
/// you need to escape at least `'` and `\` using escape codes `\'` (or: `''`) and `\\`";
/// `\0` is the null character; a backslash before any other character is that character
/// itself. "The same rules that apply for escaping in quoted identifiers also apply for
/// string literals." Only backslash escapes are written here: a doubled quote is accepted
/// by the parser too, but is not needed. NUL is escaped so the SQL text never holds a raw
/// NUL byte (logs, `system.query_log`, any C-string API on the way).
fn push_clickhouse_quoted(out: &mut String, text: &str, quote: char) {
    let special = |b: u8| b == b'\\' || b == b'\0' || b == quote as u8;
    let extra = text.bytes().filter(|b| special(*b)).count();
    reserve_value(out, text.len() + extra + 2);
    out.push(quote);
    // Every special character is ASCII: cutting the text at its bytes keeps every piece
    // valid UTF-8.
    let mut rest = text;
    while let Some(i) = rest.bytes().position(special) {
        out.push_str(&rest[..i]);
        out.push('\\');
        out.push(match rest.as_bytes()[i] {
            b'\0' => '0',
            b => b as char,
        });
        rest = &rest[i + 1..];
    }
    out.push_str(rest);
    out.push(quote);
}

/// `text` as a SQL string literal. PostgreSQL: `'…'` with `'` doubled, or `E'…'` with `\`
/// doubled too when the text has a backslash, so it reads the same whatever
/// `standard_conforming_strings` is. MySQL / MariaDB: `'` doubled, and `\` doubled when
/// `backslash_escapes` (the session's sql_mode lacks `NO_BACKSLASH_ESCAPES`). SQLite: `'`
/// doubled. `backslash_escapes` only matters on MySQL, and `false` is allowed only when the
/// session's sql_mode (with `NO_BACKSLASH_ESCAPES`) was read on the very connection that runs
/// the statement: on a stock server, a text quoted with `false` can close the literal early
/// (`x\'` becomes `'x\''`, then the rest of the text is SQL). When unsure, pass `true`.
/// SQL Server: `N'…'` with `'` doubled; `\` is an ordinary character in T-SQL, so the flag is
/// ignored. ClickHouse: `'…'` with `\` → `\\`, `'` → `\'` and NUL → `\0` (backslash escapes
/// are always on there, see `push_clickhouse_quoted`), so the flag is ignored.
pub fn quote_literal(d: Dialect, text: &str, backslash_escapes: bool) -> String {
    let mut out = String::new();
    push_literal(&mut out, d, text, backslash_escapes);
    out
}

/// Appends [`quote_literal`]'s literal to `out`: the one place the rules are written.
/// `text` is copied once, straight into `out`, whatever its size (a file export writes
/// whole values, and a value can be very large).
pub fn push_literal(out: &mut String, d: Dialect, text: &str, backslash_escapes: bool) {
    let double_backslash = match d {
        Dialect::MySql => backslash_escapes,
        Dialect::Postgres => text.contains('\\'),
        Dialect::Sqlite | Dialect::SqlServer => false,
        // Backslash escapes rather than doubled quotes: a writer of its own.
        Dialect::ClickHouse => return push_clickhouse_quoted(out, text, '\''),
    };
    let doubled = |b: u8| b == b'\'' || (double_backslash && b == b'\\');
    let extra = text.bytes().filter(|b| doubled(*b)).count();
    reserve_value(out, text.len() + extra + 3);
    match d {
        Dialect::Postgres if double_backslash => out.push('E'),
        Dialect::SqlServer => out.push('N'),
        Dialect::Postgres | Dialect::MySql | Dialect::Sqlite => {}
        // Written by `push_clickhouse_quoted` (returned above).
        Dialect::ClickHouse => {}
    }
    out.push('\'');
    // `'` and `\` are ASCII: cutting the text at their bytes keeps every piece valid UTF-8.
    let mut rest = text;
    while let Some(i) = rest.bytes().position(doubled) {
        out.push_str(&rest[..=i]);
        out.push_str(&rest[i..=i]);
        rest = &rest[i + 1..];
    }
    out.push_str(rest);
    out.push('\'');
}

/// Makes room in `out` for a value of `needed` bytes about to be appended, so the value
/// is copied once: `out` never grows half way through it. A large value gets its exact
/// room plus an eighth of the whole, not the usual doubling: the few bytes written after
/// it (the rest of its row) then fit, and a buffer holding a 1 GB value is not regrown to
/// 2 GB and copied again for a closing quote.
pub(crate) fn reserve_value(out: &mut String, needed: usize) {
    const LARGE: usize = 64 * 1024;
    if out.capacity() - out.len() >= needed {
        return;
    }
    if needed < LARGE {
        out.reserve(needed);
    } else {
        out.reserve_exact(needed + (out.len() + needed) / 8);
    }
}

pub fn qualified(d: Dialect, obj: &ObjectRef) -> String {
    match &obj.schema {
        Some(s) => format!("{}.{}", quote_ident(d, s), quote_ident(d, &obj.name)),
        None => quote_ident(d, &obj.name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quote_ident_escapes_per_dialect() {
        assert_eq!(
            quote_ident(Dialect::Postgres, r#"My "Table""#),
            r#""My ""Table""""#
        );
        assert_eq!(quote_ident(Dialect::Sqlite, "order"), r#""order""#);
        assert_eq!(quote_ident(Dialect::MySql, "we`ird"), "`we``ird`");
    }

    #[test]
    fn quote_ident_brackets_for_sql_server() {
        assert_eq!(quote_ident(Dialect::SqlServer, "we]ird"), "[we]]ird]");
        assert_eq!(quote_ident(Dialect::SqlServer, "a[b\"c`"), "[a[b\"c`]");
        let obj = ObjectRef {
            schema: Some("s".into()),
            name: "t".into(),
        };
        assert_eq!(qualified(Dialect::SqlServer, &obj), "[s].[t]");
        let bare = ObjectRef {
            schema: None,
            name: "t]".into(),
        };
        assert_eq!(qualified(Dialect::SqlServer, &bare), "[t]]]");
        assert_eq!(
            serde_json::to_value(Dialect::SqlServer).unwrap(),
            serde_json::json!("sqlServer")
        );
    }

    /// `quote_literal` as it was written before `push_literal` (whole-string replaces).
    fn quote_literal_by_replace(d: Dialect, text: &str, backslash_escapes: bool) -> String {
        match d {
            Dialect::MySql if backslash_escapes => {
                format!("'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
            }
            Dialect::Postgres if text.contains('\\') => {
                format!("E'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
            }
            Dialect::MySql | Dialect::Postgres | Dialect::Sqlite => {
                format!("'{}'", text.replace('\'', "''"))
            }
            Dialect::SqlServer => format!("N'{}'", text.replace('\'', "''")),
            // Not from before `push_literal` (ClickHouse came after): the same rules, written
            // as replaces, to check the streaming writer against.
            Dialect::ClickHouse => format!(
                "'{}'",
                text.replace('\\', "\\\\")
                    .replace('\0', "\\0")
                    .replace('\'', "\\'")
            ),
        }
    }

    #[test]
    fn push_literal_writes_the_same_literal_in_place() {
        let texts = [
            "",
            "plain",
            "it's",
            "'",
            "''",
            r"\",
            r"\\",
            r"\'",
            r"'\",
            r"a\b'c\\d''e",
            r"ends with \",
            "é'漢\\😀'",
            "line\nbreak\r\n'\t",
            "nul\0'",
            "'; DROP TABLE t; --",
        ];
        for d in [
            Dialect::Postgres,
            Dialect::MySql,
            Dialect::Sqlite,
            Dialect::SqlServer,
            Dialect::ClickHouse,
        ] {
            for escapes in [true, false] {
                for text in texts {
                    let want = quote_literal_by_replace(d, text, escapes);
                    assert_eq!(quote_literal(d, text, escapes), want, "{d:?} {text:?}");
                    // Appended after what `out` already holds, which is left as it is.
                    let mut out = String::from("x = ");
                    push_literal(&mut out, d, text, escapes);
                    assert_eq!(out, format!("x = {want}"), "{d:?} {text:?}");
                }
            }
        }
    }

    /// Every string of up to 4 characters over a quote, a backslash, a letter, NUL and a
    /// two-byte character: the literal is the one the replace form wrote, in every
    /// dialect and mode.
    #[test]
    fn push_literal_matches_the_replace_form_on_every_short_string() {
        let alphabet = ['\'', '\\', 'a', '\0', 'é'];
        let mut texts = vec![String::new()];
        let mut longest = vec![String::new()];
        for _ in 0..4 {
            longest = longest
                .iter()
                .flat_map(|t| alphabet.iter().map(move |c| format!("{t}{c}")))
                .collect();
            texts.extend(longest.iter().cloned());
        }
        assert_eq!(texts.len(), 1 + 5 + 25 + 125 + 625);
        for d in [
            Dialect::Postgres,
            Dialect::MySql,
            Dialect::Sqlite,
            Dialect::SqlServer,
            Dialect::ClickHouse,
        ] {
            for escapes in [true, false] {
                for text in &texts {
                    assert_eq!(
                        quote_literal(d, text, escapes),
                        quote_literal_by_replace(d, text, escapes),
                        "{d:?} {escapes} {text:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn quote_literal_per_dialect_and_mode() {
        // PostgreSQL: E'' with `\` doubled only when the text has one; the flag is ignored.
        for escapes in [true, false] {
            assert_eq!(quote_literal(Dialect::Postgres, "it's", escapes), "'it''s'");
            assert_eq!(
                quote_literal(Dialect::Postgres, r"a\b", escapes),
                r"E'a\\b'"
            );
            assert_eq!(quote_literal(Dialect::Postgres, "", escapes), "''");
            assert_eq!(
                quote_literal(Dialect::Postgres, r"it's \ ok", escapes),
                r"E'it''s \\ ok'"
            );
        }
        // MySQL / MariaDB: `\` is an escape unless the session has NO_BACKSLASH_ESCAPES.
        assert_eq!(quote_literal(Dialect::MySql, "it's", true), "'it''s'");
        assert_eq!(quote_literal(Dialect::MySql, r"a\b", true), r"'a\\b'");
        assert_eq!(quote_literal(Dialect::MySql, "", true), "''");
        assert_eq!(quote_literal(Dialect::MySql, r"\'", true), r"'\\'''");
        assert_eq!(quote_literal(Dialect::MySql, "it's", false), "'it''s'");
        assert_eq!(quote_literal(Dialect::MySql, r"a\b", false), r"'a\b'");
        assert_eq!(quote_literal(Dialect::MySql, "", false), "''");
        assert_eq!(quote_literal(Dialect::MySql, r"\'", false), r"'\'''");
        // SQLite: `\` is an ordinary character; the flag is ignored.
        for escapes in [true, false] {
            assert_eq!(quote_literal(Dialect::Sqlite, "it's", escapes), "'it''s'");
            assert_eq!(quote_literal(Dialect::Sqlite, r"a\b", escapes), r"'a\b'");
            assert_eq!(quote_literal(Dialect::Sqlite, "", escapes), "''");
        }
        // SQL Server: N'' with `'` doubled; `\` is an ordinary character; the flag is ignored.
        for escapes in [true, false] {
            assert_eq!(
                quote_literal(Dialect::SqlServer, "it's", escapes),
                "N'it''s'"
            );
            assert_eq!(
                quote_literal(Dialect::SqlServer, r"a\b", escapes),
                r"N'a\b'"
            );
            assert_eq!(quote_literal(Dialect::SqlServer, r"\'", escapes), r"N'\'''");
            assert_eq!(quote_literal(Dialect::SqlServer, "", escapes), "N''");
        }
    }

    #[test]
    fn quote_ident_clickhouse() {
        let ch = Dialect::ClickHouse;
        assert_eq!(quote_ident(ch, "we`ird\\x"), "`we\\`ird\\\\x`");
        assert_eq!(quote_ident(ch, "order"), "`order`");
        assert_eq!(quote_ident(ch, "a\"b'c"), "`a\"b'c`");
        assert_eq!(quote_ident(ch, "nul\0"), "`nul\\0`");
        assert_eq!(quote_ident(ch, ""), "``");
        let obj = ObjectRef {
            schema: Some("db".into()),
            name: "t`".into(),
        };
        assert_eq!(qualified(ch, &obj), "`db`.`t\\``");
        assert_eq!(
            serde_json::to_value(ch).unwrap(),
            serde_json::json!("clickHouse")
        );
    }

    #[test]
    fn quote_literal_clickhouse() {
        // Backslash escapes always: the flag is ignored.
        for escapes in [true, false] {
            let q = |t: &str| quote_literal(Dialect::ClickHouse, t, escapes);
            assert_eq!(q("it's"), r"'it\'s'");
            assert_eq!(q(r"a\b"), r"'a\\b'");
            assert_eq!(q(r"\'"), r"'\\\''");
            assert_eq!(q("a`b\"c"), "'a`b\"c'");
            assert_eq!(q("nul\0"), r"'nul\0'");
            assert_eq!(q("line\nbreak"), "'line\nbreak'");
            assert_eq!(q(""), "''");
        }
    }

    /// Reads a ClickHouse quoted name or string literal the way the ClickHouse SQL
    /// reference ("Syntax", String) describes it: `\` followed by one of the listed escapes
    /// is that character (`\0` NUL, `\n`, `\\`, `\'`, `` \` ``, `\"`…), `\N` is nothing, a
    /// backslash before any other character stays; a doubled quote is one quote; the first
    /// lone quote ends it. `None` when the text is not one quoted token.
    fn read_clickhouse_quoted(s: &str, quote: char) -> Option<String> {
        let mut it = s.chars().peekable();
        if it.next()? != quote {
            return None;
        }
        let mut out = String::new();
        loop {
            match it.next()? {
                c if c == quote => {
                    if it.peek() == Some(&quote) {
                        it.next();
                        out.push(quote);
                        continue;
                    }
                    return it.next().is_none().then_some(out);
                }
                '\\' => match it.next()? {
                    'a' => out.push('\x07'),
                    'b' => out.push('\x08'),
                    'e' => out.push('\x1b'),
                    'f' => out.push('\x0c'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'v' => out.push('\x0b'),
                    '0' => out.push('\0'),
                    'N' => {}
                    // `\xHH` is never written by `quote_*`: refused so a test would see it.
                    'x' => return None,
                    c @ ('\\' | '\'' | '"' | '`' | '/' | '=') => out.push(c),
                    c if (c as u32) <= 31 => out.push(c),
                    c => {
                        out.push('\\');
                        out.push(c);
                    }
                },
                c => out.push(c),
            }
        }
    }

    #[test]
    fn clickhouse_quoting_round_trips() {
        let cases = [
            "",
            "plain",
            "it's",
            "''",
            r"a\b",
            r"\'",
            "\\",
            "'",
            "`",
            "``",
            "we`ird",
            "\"double\"",
            "nul\0in\0side\0",
            "line\nbreak\r\ttab",
            "\u{1}\u{1f}\u{7f}",
            r"\N",
            r"\x41",
            r"\0",
            r"50%\_",
            "trailing\\",
            "🦀💥 𝄞 four-byte UTF-8",
            "\u{202e}rtl",
        ];
        for text in cases {
            let lit = quote_literal(Dialect::ClickHouse, text, true);
            assert_eq!(
                read_clickhouse_quoted(&lit, '\'').as_deref(),
                Some(text),
                "literal {lit:?}"
            );
            assert!(!lit.contains('\0'), "{lit:?}");
            let ident = quote_ident(Dialect::ClickHouse, text);
            assert_eq!(
                read_clickhouse_quoted(&ident, '`').as_deref(),
                Some(text),
                "identifier {ident:?}"
            );
            assert!(!ident.contains('\0'), "{ident:?}");
        }
    }
}
