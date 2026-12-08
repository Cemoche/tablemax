//! Typed SQL fragments: a column's type and default, the only SQL text the interface sends
//! (spec §4 "Règles communes", D13). A generator writes them into a statement as typed, so
//! each must be one expression under every reading of the safe mode's lexer
//! ([`single_expression`]): it cannot close a quote or a parenthesis of the statement, end
//! it with `;`, hide text in a comment or start another clause after a `,`. Names and
//! comments never come through here: they are quoted (`sql::quote_ident`,
//! `sql::quote_literal`).

use crate::driver::Dialect;
use crate::error::{AppError, AppResult, ErrorKind};
use crate::safety::single_expression;

/// The longest type or default accepted, in characters.
pub const MAX_FRAGMENT_CHARS: usize = 256;

/// A column type as typed (`numeric(12, 2)`, `enum('a','b')`, `timestamp with time zone`):
/// not empty, at most [`MAX_FRAGMENT_CHARS`] characters, one expression.
/// `Invalid` "type: <reason>".
pub fn check_type(d: Dialect, text: &str) -> AppResult<()> {
    check("type", d, text)
}

/// A column default as typed, an SQL expression (`0`, `'it''s'`, `now()`): same rule as
/// [`check_type`]. `Invalid` "default: <reason>".
pub fn check_default(d: Dialect, text: &str) -> AppResult<()> {
    check("default", d, text)
}

fn check(what: &str, d: Dialect, text: &str) -> AppResult<()> {
    let reason = if text.trim().is_empty() {
        "empty".to_string()
    } else if text.chars().count() > MAX_FRAGMENT_CHARS {
        format!("longer than {MAX_FRAGMENT_CHARS} characters")
    } else {
        match single_expression(d, text) {
            Ok(()) => return Ok(()),
            Err(reason) => reason.to_string(),
        }
    };
    Err(AppError::new(
        ErrorKind::Invalid,
        format!("{what}: {reason}"),
    ))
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
                "int[]",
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
            Err("default: contains a NUL character".into())
        );
        assert_eq!(
            message(check_type(Dialect::MySql, "  ")),
            Err("type: empty".into())
        );
    }

    #[test]
    fn fragment_length_limit() {
        for d in ALL {
            let longest = format!("'{}'", "é".repeat(MAX_FRAGMENT_CHARS - 2));
            assert_eq!(message(check_default(d, &longest)), Ok(()), "{d:?}");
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
}
