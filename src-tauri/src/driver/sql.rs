use super::{Dialect, ObjectRef};

pub fn quote_ident(d: Dialect, ident: &str) -> String {
    match d {
        Dialect::MySql => format!("`{}`", ident.replace('`', "``")),
        Dialect::Postgres | Dialect::Sqlite => format!("\"{}\"", ident.replace('"', "\"\"")),
        Dialect::SqlServer => format!("[{}]", ident.replace(']', "]]")),
    }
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
/// ignored.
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
    };
    let doubled = |b: u8| b == b'\'' || (double_backslash && b == b'\\');
    let extra = text.bytes().filter(|b| doubled(*b)).count();
    reserve_value(out, text.len() + extra + 3);
    match d {
        Dialect::Postgres if double_backslash => out.push('E'),
        Dialect::SqlServer => out.push('N'),
        Dialect::Postgres | Dialect::MySql | Dialect::Sqlite => {}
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
}
