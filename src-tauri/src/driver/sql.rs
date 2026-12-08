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
}
