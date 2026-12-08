use super::{Dialect, ObjectRef};

pub fn quote_ident(d: Dialect, ident: &str) -> String {
    match d {
        Dialect::MySql => format!("`{}`", ident.replace('`', "``")),
        Dialect::Postgres | Dialect::Sqlite => format!("\"{}\"", ident.replace('"', "\"\"")),
        Dialect::SqlServer => format!("[{}]", ident.replace(']', "]]")),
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
}
