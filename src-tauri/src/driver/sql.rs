use super::{Dialect, ObjectRef};

/// `ident` as a quoted identifier of `d`. ClickHouse: between backticks, `\` and `` ` ``
/// escaped by a backslash (what `SHOW CREATE TABLE` writes by default), NUL as `\0`.
pub fn quote_ident(d: Dialect, ident: &str) -> String {
    match d {
        Dialect::MySql => format!("`{}`", ident.replace('`', "``")),
        Dialect::Postgres | Dialect::Sqlite => format!("\"{}\"", ident.replace('"', "\"\"")),
        Dialect::SqlServer => format!("[{}]", ident.replace(']', "]]")),
        Dialect::ClickHouse => format!("`{}`", clickhouse_escaped(ident, '`')),
    }
}

/// `text` for the inside of a ClickHouse quoted identifier or string literal closed by
/// `quote`: `\` → `\\`, `quote` → `\quote`, NUL → `\0`; every other character as is
/// (newlines, tabs, other quotes, any UTF-8).
///
/// ClickHouse SQL reference, "Syntax" (`docs/reference/syntax.mdx`): "In string literals,
/// you need to escape at least `'` and `\` using escape codes `\'` (or: `''`) and `\\`";
/// `\0` is the null character; a backslash before any other character is that character
/// itself. "The same rules that apply for escaping in quoted identifiers also apply for
/// string literals." Only backslash escapes are written here: a doubled quote is accepted
/// by the parser too, but is not needed. NUL is escaped so the SQL text never holds a raw
/// NUL byte (logs, `system.query_log`, any C-string API on the way).
fn clickhouse_escaped(text: &str, quote: char) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\0' => out.push_str("\\0"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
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
/// are always on there, see `clickhouse_escaped`), so the flag is ignored.
pub fn quote_literal(d: Dialect, text: &str, backslash_escapes: bool) -> String {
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
        Dialect::ClickHouse => format!("'{}'", clickhouse_escaped(text, '\'')),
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
