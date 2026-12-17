//! Typed SQL fragments: a column's type and default, the only SQL text the interface sends
//! (spec §4 "Règles communes", D13). A generator writes them into a statement as typed, so
//! each must be one expression under every reading of the safe mode's lexer
//! ([`single_expression`]): it cannot close a quote or a parenthesis of the statement, end
//! it with `;`, hide text in a comment or start another clause after a `,`. Names and
//! comments never come through here: they are quoted (`sql::quote_ident`,
//! `sql::quote_literal`).
//!
//! **Generators MUST write the checked text verbatim**: no `trim()`, no case or Unicode
//! normalization, nothing added inside it. What was checked is then what runs; a trimmed
//! text can read differently (PostgreSQL reads NBSP + `$a$` as one word, but `$a$` alone
//! opens a dollar-quoted string), which is why padding is refused here instead.
//!
//! Beyond one expression, a fragment is refused when it holds what an engine reads in a way
//! the lexer does not model, or what could make the previewed SQL misread: leading or
//! trailing whitespace, control and format characters (bidi overrides, zero-width
//! characters, line breaks), on MySQL / MariaDB anything but ASCII (a client character set
//! such as GBK or SJIS can end a multi-byte character with `\`; the session's is not known
//! here) and `$`, `[`, `]` outside quotes (MySQL 9 dollar-quoted strings, MariaDB
//! `SQL_MODE=MSSQL` bracket names), on SQLite `$`, `@`, `:`, `#`, `?` outside quotes
//! (parameters; `$a(…)` swallows text up to its `)`).
//!
//! Last, what the commit's statement guard refuses inside a fragment is refused here with
//! the guard's own words, by the guard's own function (`commit_refusal`): a preview never
//! shows SQL that the commit then refuses (#606). PostgreSQL: `CASCADE` / `RESTRICT`
//! anywhere, `USING` in a type; MySQL / MariaDB: a column option the plan never writes
//! (`FIRST`, `AFTER`, `REFERENCES`, `CHECK`, `PRIMARY`…).

use crate::driver::Dialect;
use crate::error::{AppError, AppResult, ErrorKind};
use crate::safety::single_expression;

/// The longest type or default accepted, in characters.
pub const MAX_FRAGMENT_CHARS: usize = 256;

/// A column type as typed (`numeric(12, 2)`, `enum('a','b')`, `timestamp with time zone`):
/// see the module documentation. `Invalid` "type: <reason>".
pub fn check_type(d: Dialect, text: &str) -> AppResult<()> {
    check("type", d, text, true)
}

/// A column default as typed, an SQL expression (`0`, `'it''s'`, `now()`): same rules as
/// [`check_type`]. `Invalid` "default: <reason>".
pub fn check_default(d: Dialect, text: &str) -> AppResult<()> {
    check("default", d, text, false)
}

fn check(what: &str, d: Dialect, text: &str, is_type: bool) -> AppResult<()> {
    let refused = refusal(d, text).or_else(|| commit_refusal(d, text, is_type).map(Into::into));
    match refused {
        None => Ok(()),
        Some(reason) => Err(AppError::new(
            ErrorKind::Invalid,
            format!("{what}: {reason}"),
        )),
    }
}

/// Why `text` cannot be written into a statement, if it cannot.
fn refusal(d: Dialect, text: &str) -> Option<String> {
    if text.trim().is_empty() {
        return Some("empty".into());
    }
    if text.chars().count() > MAX_FRAGMENT_CHARS {
        return Some(format!("longer than {MAX_FRAGMENT_CHARS} characters"));
    }
    if text.trim() != text {
        return Some("starts or ends with whitespace".into());
    }
    if let Some(c) = text.chars().find(|&c| is_control_or_format(c)) {
        return Some(control_or_format(c));
    }
    if d == Dialect::MySql && !text.is_ascii() {
        return Some("only ASCII characters are accepted on MySQL / MariaDB".into());
    }
    if let Err(reason) = single_expression(d, text) {
        return Some(reason.into());
    }
    let (chars, reason) = match d {
        Dialect::MySql => (
            &['$', '[', ']'][..],
            "$, [ and ] are only accepted inside quotes on MySQL / MariaDB",
        ),
        Dialect::Sqlite => (
            &['$', '@', ':', '#', '?'][..],
            "$, @, :, # and ? are only accepted inside quotes on SQLite",
        ),
        Dialect::Postgres | Dialect::SqlServer => return None,
        // Not reached (`single_expression` has no ClickHouse reading yet): fail closed.
        Dialect::ClickHouse => return Some("cannot be read in this SQL dialect yet".into()),
    };
    outside_quotes(d, text, chars).then(|| reason.into())
}

/// What the commit's statement guard of `d` would refuse in this fragment, asked of the
/// guard's own rule so the preview (which plans through here) and the commit cannot
/// disagree (#606): PostgreSQL `ddl::postgres::fragment_refusal` (`CASCADE` / `RESTRICT`,
/// `USING` in a type), MySQL / MariaDB `mysql::structure::fragment_refusal` (a column
/// option the plan never writes). SQLite has no such guard.
fn commit_refusal(d: Dialect, text: &str, is_type: bool) -> Option<&'static str> {
    match d {
        Dialect::Postgres => super::postgres::fragment_refusal(text, is_type),
        Dialect::MySql => crate::driver::mysql::structure_fragment_refusal(text),
        _ => None,
    }
}

/// Whether one of `chars` stands outside every string and quoted name under some reading of
/// `text`, which [`single_expression`] accepts: each of them is turned into a `;`, which
/// [`single_expression`] refuses wherever a reading sees code. Quotes do not move, since none
/// of these characters opens, closes or escapes a quote in the lexer's readings of MySQL
/// (`$`, `[`, `]`) or SQLite (`$`, `@`, `:`, `#`, `?`). The lexer is reused, not copied.
fn outside_quotes(d: Dialect, text: &str, chars: &[char]) -> bool {
    if !text.contains(chars) {
        return false;
    }
    let probe: String = text
        .chars()
        .map(|c| if chars.contains(&c) { ';' } else { c })
        .collect();
    single_expression(d, &probe).is_err()
}

/// The reason given for a control or format character.
pub(super) fn control_or_format(c: char) -> String {
    format!(
        "contains the control or format character U+{:04X}",
        c as u32
    )
}

/// Unicode format characters (general category Cf, Unicode 16): invisible, and some reorder
/// the text around them (U+202E), so a preview holding one may not read as what runs.
const FORMAT_CHARS: &[(char, char)] = &[
    ('\u{00AD}', '\u{00AD}'),
    ('\u{0600}', '\u{0605}'),
    ('\u{061C}', '\u{061C}'),
    ('\u{06DD}', '\u{06DD}'),
    ('\u{070F}', '\u{070F}'),
    ('\u{0890}', '\u{0891}'),
    ('\u{08E2}', '\u{08E2}'),
    ('\u{180E}', '\u{180E}'),
    ('\u{200B}', '\u{200F}'),
    ('\u{202A}', '\u{202E}'),
    ('\u{2060}', '\u{2064}'),
    ('\u{2066}', '\u{206F}'),
    ('\u{FEFF}', '\u{FEFF}'),
    ('\u{FFF9}', '\u{FFFB}'),
    ('\u{110BD}', '\u{110BD}'),
    ('\u{110CD}', '\u{110CD}'),
    ('\u{13430}', '\u{1343F}'),
    ('\u{1BCA0}', '\u{1BCA3}'),
    ('\u{1D173}', '\u{1D17A}'),
    ('\u{E0001}', '\u{E0001}'),
    ('\u{E0020}', '\u{E007F}'),
];

/// A control character (Cc: NUL, tab, line feed, VT, CR, NEL…), a line or paragraph
/// separator (U+2028, U+2029) or a format character ([`FORMAT_CHARS`]).
pub(crate) fn is_control_or_format(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{2028}' | '\u{2029}')
        || FORMAT_CHARS
            .iter()
            .any(|&(low, high)| (low..=high).contains(&c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;

    const ALL: [Dialect; 3] = [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite];

    fn message(r: AppResult<()>) -> Result<(), String> {
        r.map_err(|e| {
            assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
            e.message
        })
    }

    #[test]
    fn fragment_accepts_types_and_defaults() {
        for d in ALL {
            for t in [
                "numeric(12, 2)",
                "varchar(255)",
                "enum('a','b;c')",
                "timestamp with time zone",
                "double precision",
                "int unsigned",
                "character varying(20)",
            ] {
                assert_eq!(message(check_type(d, t)), Ok(()), "{d:?}: {t:?}");
            }
            for v in [
                "'it''s'",
                "0",
                "-1.5",
                "now()",
                "(uuid())",
                "CURRENT_TIMESTAMP",
                "''",
                "'a;b -- c /* d */'",
            ] {
                assert_eq!(message(check_default(d, v)), Ok(()), "{d:?}: {v:?}");
            }
        }
        // Array types: PostgreSQL (SQLite reads `[]` as a quoted name; MySQL has none).
        for d in [Dialect::Postgres, Dialect::Sqlite] {
            assert_eq!(message(check_type(d, "int[]")), Ok(()), "{d:?}");
        }
        // A backslash in an escape string reads the same under both PostgreSQL settings.
        assert_eq!(
            message(check_default(Dialect::Postgres, r"E'a\\b'")),
            Ok(())
        );
        assert_eq!(
            message(check_default(Dialect::Postgres, "'a''b'::text")),
            Ok(())
        );
        // MySQL: a doubled quote, or an even run of backslashes, reads the same with and
        // without NO_BACKSLASH_ESCAPES. `'a\'b'` does not (one string with escapes, an
        // unterminated one without): see `single_expression_reads_every_lexing`.
        assert_eq!(message(check_default(Dialect::MySql, "'a''b'")), Ok(()));
        assert_eq!(message(check_default(Dialect::MySql, r"'a\\b'")), Ok(()));
        assert!(check_default(Dialect::MySql, r"'a\'b'").is_err());
        // SQLite: a backslash is a plain character.
        assert_eq!(message(check_default(Dialect::Sqlite, r"'a\'")), Ok(()));
        // A dialect the lexer cannot read yet accepts nothing.
        assert_eq!(
            message(check_type(Dialect::SqlServer, "int")),
            Err("type: cannot be read in this SQL dialect yet".into())
        );
        assert_eq!(
            message(check_type(Dialect::ClickHouse, "UInt64")),
            Err("type: cannot be read in this SQL dialect yet".into())
        );
        assert_eq!(
            message(check_default(Dialect::ClickHouse, "0")),
            Err("default: cannot be read in this SQL dialect yet".into())
        );
    }

    #[test]
    fn fragment_rejects_a_second_statement_or_a_comment() {
        let refused = [
            "int; drop table t",
            "0; drop table t",
            "0 -- x",
            "0 /* x */",
            "/*! 1; drop table t */",
            "'abc",
            "(1",
            "1)",
            "1, 2",
            "int, drop column a",
            "0\0",
            "\0",
            "",
            "   ",
            " 0",
            "0\n",
        ];
        for d in ALL {
            for text in refused {
                for (what, check) in [
                    ("type", check_type as fn(Dialect, &str) -> AppResult<()>),
                    ("default", check_default),
                ] {
                    let err = message(check(d, text)).expect_err(text);
                    assert!(
                        err.starts_with(&format!("{what}: ")),
                        "{d:?}: {text:?}: {err}"
                    );
                }
            }
        }
        for text in ["0 # x", "/*!50000 0 */ ; drop table t", "0 /*+ x */"] {
            assert!(check_default(Dialect::MySql, text).is_err(), "{text:?}");
        }
        // The reason names the fragment.
        assert_eq!(
            message(check_type(Dialect::Postgres, "'abc")),
            Err("type: unterminated quote".into())
        );
        assert_eq!(
            message(check_default(Dialect::MySql, "0 # x")),
            Err("default: comments are not allowed".into())
        );
        assert_eq!(
            message(check_type(Dialect::Sqlite, "int; drop table t")),
            Err("type: a ';' would end the statement".into())
        );
        assert_eq!(
            message(check_default(Dialect::Postgres, "0\0")),
            Err("default: contains the control or format character U+0000".into())
        );
        assert_eq!(
            message(check_type(Dialect::MySql, "  ")),
            Err("type: empty".into())
        );
    }

    #[test]
    fn fragment_length_limit() {
        // Characters, not bytes (MySQL takes ASCII only: see below).
        for d in [Dialect::Postgres, Dialect::Sqlite] {
            let longest = format!("'{}'", "é".repeat(MAX_FRAGMENT_CHARS - 2));
            assert_eq!(message(check_default(d, &longest)), Ok(()), "{d:?}");
        }
        for d in ALL {
            let longest = "a".repeat(MAX_FRAGMENT_CHARS);
            assert_eq!(message(check_type(d, &longest)), Ok(()), "{d:?}");
            let longer = "a".repeat(MAX_FRAGMENT_CHARS + 1);
            assert_eq!(
                message(check_type(d, &longer)),
                Err("type: longer than 256 characters".into())
            );
            assert_eq!(
                message(check_default(d, &format!("'{longer}'"))),
                Err("default: longer than 256 characters".into())
            );
        }
    }

    /// What is checked is what runs: a generator writes the text verbatim, so padding that a
    /// `trim()` would remove is refused rather than read two ways (PostgreSQL reads NBSP +
    /// `$a$` as one word here, a dollar-quoted string once trimmed).
    #[test]
    fn fragment_is_written_as_checked() {
        let padded = "starts or ends with whitespace";
        for d in ALL {
            for text in [
                " 0",
                "0 ",
                "\t0",
                "0\t",
                "\n0",
                "0\n",
                "\u{A0}0",
                "0\u{A0}",
                "\u{3000}0",
                "0\u{3000}",
            ] {
                assert_eq!(
                    message(check_default(d, text)),
                    Err(format!("default: {padded}")),
                    "{d:?}: {text:?}"
                );
                assert_eq!(
                    message(check_type(d, &text.replace('0', "int"))),
                    Err(format!("type: {padded}")),
                    "{d:?}: {text:?}"
                );
            }
        }
        assert_eq!(
            message(check_default(
                Dialect::Postgres,
                "\u{A0}$a$ ' $a$ ; drop table t ; --'"
            )),
            Err(format!("default: {padded}"))
        );
        // Inner spaces are fine.
        assert_eq!(
            message(check_type(Dialect::Postgres, "double  precision")),
            Ok(())
        );
    }

    /// Engine readings the safe mode's lexer does not model are refused outside quotes:
    /// MySQL 9 dollar quotes and MariaDB `SQL_MODE=MSSQL` brackets, SQLite parameters (a
    /// `$a(…)` parameter swallows text up to its `)`).
    #[test]
    fn fragment_refuses_what_the_lexer_does_not_model() {
        let mysql = "$, [ and ] are only accepted inside quotes on MySQL / MariaDB";
        let sqlite = "$, @, :, # and ? are only accepted inside quotes on SQLite";
        for (d, text, why) in [
            (Dialect::MySql, "$a$ ' $a$ ; drop table t ; -- '", mysql),
            (Dialect::MySql, "$$ ' $$ ; drop table t ; -- '", mysql),
            (Dialect::MySql, "[a'] ; drop table t ; -- ']", mysql),
            (Dialect::MySql, "a]", mysql),
            (Dialect::Sqlite, "($a(')) ; drop table t ; --'))", sqlite),
            (Dialect::Sqlite, "?", sqlite),
            (Dialect::Sqlite, "?1", sqlite),
            (Dialect::Sqlite, ":a", sqlite),
            (Dialect::Sqlite, "@a", sqlite),
            (Dialect::Sqlite, "#a", sqlite),
            (Dialect::Sqlite, "$a", sqlite),
        ] {
            assert_eq!(
                message(check_default(d, text)),
                Err(format!("default: {why}")),
                "{d:?}: {text:?}"
            );
        }
        // Inside a string (or a quoted name), they are plain characters.
        for (d, text) in [
            (Dialect::MySql, "('[]')"),
            (Dialect::MySql, "'$5'"),
            (Dialect::MySql, "'$a$'"),
            (Dialect::Sqlite, "'12:00:00'"),
            (Dialect::Sqlite, "'#fff'"),
            (Dialect::Sqlite, "'a@b.c'"),
            (Dialect::Sqlite, "'$5?'"),
            (Dialect::Postgres, "'$5'"),
            (Dialect::Postgres, "$$a; b$$"),
        ] {
            assert_eq!(message(check_default(d, text)), Ok(()), "{d:?}: {text:?}");
        }
    }

    /// What the commit's statement guard refuses inside a typed fragment is refused here,
    /// with its wording, so the preview says it and the commit never meets it (#606):
    /// PostgreSQL `CASCADE` / `RESTRICT` anywhere and `USING` in a type; MySQL / MariaDB a
    /// column option the plan never writes (`FIRST`, `REFERENCES`, `CHECK`…). Inside a
    /// string or a quoted name they are text.
    #[test]
    fn fragment_refuses_what_the_commit_guard_refuses() {
        let pg = Dialect::Postgres;
        for (what, r) in [
            ("type", check_type(pg, "int CASCADE")),
            ("type", check_type(pg, "int restrict")),
            ("default", check_default(pg, "0 CASCADE")),
            ("default", check_default(pg, "(RESTRICT)")),
        ] {
            assert_eq!(message(r), Err(format!("{what}: CASCADE or RESTRICT")));
        }
        for t in [
            "int USING 0",
            "int using (\"name\"::int)",
            "integer USING pg_catalog.length(name)",
        ] {
            assert_eq!(
                message(check_type(pg, t)),
                Err("type: a type change with USING".into()),
                "{t:?}"
            );
        }
        for (what, r) in [
            ("default", check_default(pg, "'CASCADE'")),
            ("default", check_default(pg, "'x USING y'")),
            ("default", check_default(pg, "$$RESTRICT$$")),
            ("type", check_type(pg, "\"cascade\"")),
            ("type", check_type(pg, "\"using\"")),
        ] {
            assert_eq!(message(r), Ok(()), "{what}");
        }
        let option = "a structure commit holds an option the plan never writes";
        let my = Dialect::MySql;
        for (what, r) in [
            ("type", check_type(my, "int FIRST")),
            ("type", check_type(my, "int AFTER `id`")),
            ("type", check_type(my, "int REFERENCES p (id) ON DELETE CASCADE")),
            ("type", check_type(my, "int CHECK (1 > 0)")),
            ("type", check_type(my, "int primary key")),
            ("default", check_default(my, "0 CHECK (1 > 0)")),
            ("default", check_default(my, "0 COLUMN_FORMAT FIXED")),
        ] {
            assert_eq!(message(r), Err(format!("{what}: {option}")));
        }
        for r in [
            check_type(my, "enum('FIRST','CHECK')"),
            check_type(my, "varchar(10) CHARACTER SET utf8mb4"),
            check_default(my, "'REFERENCES'"),
            check_default(my, "(convert('a' using utf8mb4))"),
            check_type(my, "int unsigned"),
        ] {
            assert_eq!(message(r), Ok(()));
        }
    }

    /// MySQL / MariaDB: only ASCII, since a client character set such as GBK or SJIS can
    /// end a multi-byte character with `\` and the validator does not know the session's.
    #[test]
    fn fragment_is_ascii_on_mysql() {
        assert_eq!(
            message(check_default(Dialect::MySql, "'café'")),
            Err("default: only ASCII characters are accepted on MySQL / MariaDB".into())
        );
        assert_eq!(message(check_default(Dialect::MySql, "'cafe'")), Ok(()));
        for d in [Dialect::Postgres, Dialect::Sqlite] {
            assert_eq!(message(check_default(d, "'café'")), Ok(()), "{d:?}");
        }
    }

    /// Control and format characters (bidi overrides, zero-width, BOM, line breaks…) can
    /// make the previewed SQL read differently from what runs: refused anywhere.
    #[test]
    fn fragment_refuses_control_and_format_characters() {
        for d in ALL {
            for (text, code) in [
                ("'a\u{202E}b'", "202E"),
                ("'a\u{FEFF}b'", "FEFF"),
                ("'a\u{200B}b'", "200B"),
                ("'a\u{2066}b'", "2066"),
                ("'a\u{AD}b'", "00AD"),
                ("'a\u{2028}b'", "2028"),
                ("'a\u{0B}b'", "000B"),
                ("'a\rb'", "000D"),
                ("'a\nb'", "000A"),
                ("1 +\t2", "0009"),
                ("'a\u{85}b'", "0085"),
                ("'a\u{E0041}b'", "E0041"),
            ] {
                assert_eq!(
                    message(check_default(d, text)),
                    Err(format!(
                        "default: contains the control or format character U+{code}"
                    )),
                    "{d:?}: {text:?}"
                );
            }
        }
    }
}
