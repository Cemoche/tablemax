//! The `CREATE TABLE` of an import into a new table (plan
//! `2026-12-08-tablemax-import-export-01.md`, Task 13; spec decision 11).
//!
//! Names come from the user and the file's header: they are only ever written quoted
//! (`sql::quote_ident`) and checked like the structure editor's (`driver::ddl::check_name`:
//! not empty, no NUL, control or format character, no padding, at most 63 bytes on
//! PostgreSQL — which would cut a longer name silently —, 64 characters on MySQL / MariaDB,
//! 255 on SQLite), and unique without regard to case (`id` is taken by the id column).
//!
//! A type is the only SQL text written as typed, so it is read against a grammar much
//! narrower than the plan's character list (letters, digits, `_`, space, `(`, `)`, `,`,
//! `.`, `[`, `]`): words of the dialect's own type vocabulary ([`type_words`]) separated by
//! single spaces, at most one `(n)` / `(n,m)` after a word; at most [`MAX_TYPE_CHARS`]
//! characters. No array type (`[]`): the value rules do not look inside an array, so
//! `numeric(10,2)[]` would round its elements silently. No PostgreSQL `money`: its scale
//! depends on the server's `lc_monetary`, and it rounds. No constraint, default, collation or clause can
//! be written that way (no `DEFAULT`, `REFERENCES`, `AS`, `SELECT`…), nor a second column (no
//! `,` outside the one argument list). The text is then also checked by the structure
//! editor's type check (`ddl::fragment::check_type`), and written verbatim.

use std::collections::HashSet;

use serde::Deserialize;

use crate::driver::ddl::fragment;
use crate::driver::sql::{qualified, quote_ident};
use crate::driver::{Dialect, ObjectRef};
use crate::error::{AppError, AppResult, ErrorKind};

/// Longest column type accepted, in characters.
pub const MAX_TYPE_CHARS: usize = 100;
/// The name of the id column (`id_column`).
pub const ID_COLUMN: &str = "id";

/// A column of the new table: its name and its type as the user chose it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NewColumn {
    pub name: String,
    pub type_sql: String,
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

/// The words a column type may be made of, per dialect (lower case).
pub fn type_words(d: Dialect) -> &'static [&'static str] {
    match d {
        Dialect::Postgres => &[
            "smallint", "integer", "int", "int2", "int4", "int8", "bigint", "numeric", "decimal",
            "real", "double", "precision", "float", "float4", "float8", "text", "varchar",
            "character", "varying", "char", "boolean", "bool", "date", "timestamp",
            "timestamptz", "time", "timetz", "with", "without", "zone", "interval", "bytea",
            "json", "jsonb", "uuid", "inet", "cidr", "macaddr", "xml", "bit", "varbit",
        ],
        // No TIMESTAMP: with `explicit_defaults_for_timestamp` off (MariaDB before 10.10),
        // its first column takes the current time for a NULL and on every update.
        Dialect::MySql => &[
            "tinyint", "smallint", "mediumint", "int", "integer", "bigint", "unsigned",
            "signed", "decimal", "numeric", "dec", "fixed", "float", "double", "precision",
            "real", "bit", "bool", "boolean", "date", "datetime", "time", "year", "char",
            "varchar", "binary", "varbinary", "tinytext", "text", "mediumtext", "longtext",
            "tinyblob", "blob", "mediumblob", "longblob", "json",
        ],
        Dialect::Sqlite => &[
            "integer", "int", "tinyint", "smallint", "mediumint", "bigint", "unsigned", "big",
            "int2", "int8", "real", "double", "precision", "float", "numeric", "decimal",
            "boolean", "date", "datetime", "timestamp", "text", "varchar", "varying",
            "character", "char", "nchar", "nvarchar", "native", "clob", "blob",
        ],
        Dialect::SqlServer | Dialect::ClickHouse => &[],
    }
}

/// Why `ty` is not a column type this window may write for `d` (see the module docs).
fn type_refusal(d: Dialect, ty: &str) -> Option<String> {
    if ty.is_empty() {
        return Some("the type is empty".into());
    }
    if ty.chars().count() > MAX_TYPE_CHARS {
        return Some(format!("the type is longer than {MAX_TYPE_CHARS} characters"));
    }
    let words = type_words(d);
    let bad = || Some("the type is not one of this database's column types".to_string());
    let b = ty.as_bytes();
    let mut i = 0;
    let mut args_seen = false;
    let mut first = true;
    while i < b.len() {
        if !first {
            // One space between parts, nothing else.
            if b[i] != b' ' {
                return bad();
            }
            i += 1;
        }
        first = false;
        let start = i;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
            i += 1;
        }
        let word = ty[start..i].to_ascii_lowercase();
        if word.is_empty() || !words.contains(&word.as_str()) {
            return bad();
        }
        if i < b.len() && b[i] == b'(' {
            if args_seen {
                return bad();
            }
            args_seen = true;
            i += 1;
            let mut numbers = 0;
            loop {
                let s = i;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                if i == s || i - s > 5 {
                    return bad();
                }
                numbers += 1;
                match b.get(i) {
                    Some(b')') => {
                        i += 1;
                        break;
                    }
                    Some(b',') if numbers == 1 => {
                        i += 1;
                        if b.get(i) == Some(&b' ') {
                            i += 1;
                        }
                    }
                    _ => return bad(),
                }
            }
        }
    }
    if let Err(e) = fragment::check_type(d, ty) {
        return Some(e.message);
    }
    None
}

/// `Invalid` when `ty` is not a column type this window may write for `d`.
pub fn check_type(d: Dialect, ty: &str) -> AppResult<()> {
    match type_refusal(d, ty) {
        None => Ok(()),
        Some(reason) => Err(invalid(reason)),
    }
}

/// The name of a column as a message shows it (cut, controls replaced).
fn shown(name: &str) -> String {
    let mut out: String = name
        .chars()
        .take(64)
        .map(|c| if c.is_control() { '_' } else { c })
        .collect();
    if name.chars().count() > 64 {
        out.push('…');
    }
    out
}

/// The `CREATE TABLE` of the new table `object` (see the module docs for what is refused):
/// one statement, the id column first when `id_column` (PostgreSQL `bigint GENERATED BY
/// DEFAULT AS IDENTITY PRIMARY KEY`, MySQL / MariaDB `BIGINT AUTO_INCREMENT PRIMARY KEY`,
/// SQLite `INTEGER PRIMARY KEY`), then `columns` in order. MySQL / MariaDB: `ENGINE=InnoDB`
/// (an import needs a transactional table).
pub fn create_table(
    d: Dialect,
    object: &ObjectRef,
    columns: &[NewColumn],
    id_column: bool,
) -> AppResult<String> {
    if !matches!(d, Dialect::Postgres | Dialect::MySql | Dialect::Sqlite) {
        return Err(invalid(super::import::NOT_IMPORTABLE));
    }
    // The schema is named by the user's workspace, but PostgreSQL would cut a name over 63
    // bytes too (the table would then go into another schema): same rules as a table name.
    if let Some(schema) = &object.schema {
        crate::driver::ddl::check_name(d, "schema", schema).map_err(invalid)?;
    }
    crate::driver::ddl::check_name(d, "table", &object.name).map_err(invalid)?;
    if columns.is_empty() {
        return Err(invalid(super::import::NO_MAPPING));
    }
    if columns.len() > super::csv_in::MAX_FIELDS {
        return Err(invalid(format!(
            "more than {} columns",
            super::csv_in::MAX_FIELDS
        )));
    }
    let mut seen = HashSet::with_capacity(columns.len() + 1);
    if id_column {
        seen.insert(ID_COLUMN.to_string());
    }
    let mut lines = Vec::with_capacity(columns.len() + 1);
    if id_column {
        let id = match d {
            Dialect::Postgres => "bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY",
            Dialect::MySql => "BIGINT AUTO_INCREMENT PRIMARY KEY",
            _ => "INTEGER PRIMARY KEY",
        };
        lines.push(format!("  {} {id}", quote_ident(d, ID_COLUMN)));
    }
    for c in columns {
        crate::driver::ddl::check_name(d, "column", &c.name).map_err(invalid)?;
        if !seen.insert(c.name.to_lowercase()) {
            return Err(invalid(if id_column && c.name.eq_ignore_ascii_case(ID_COLUMN) {
                format!(
                    "the column {} is the id column's name: rename it or leave the id column out",
                    shown(&c.name)
                )
            } else {
                format!("two columns are named {}", shown(&c.name))
            }));
        }
        if let Some(reason) = type_refusal(d, &c.type_sql) {
            return Err(invalid(format!("column {}: {reason}", shown(&c.name))));
        }
        lines.push(format!("  {} {}", quote_ident(d, &c.name), c.type_sql));
    }
    let engine = if d == Dialect::MySql { " ENGINE=InnoDB" } else { "" };
    Ok(format!(
        "CREATE TABLE {} (\n{}\n){engine}",
        qualified(d, object),
        lines.join(",\n")
    ))
}

/// The `DROP TABLE` of a new table MySQL / MariaDB created before a failed import.
pub fn drop_table(d: Dialect, object: &ObjectRef) -> String {
    format!("DROP TABLE {}", qualified(d, object))
}

/// The type a value is cast to (`ColumnInfo::base_type`): PostgreSQL without the
/// modifiers in parentheses, lower case (`numeric(10,2)` → `numeric`), and like
/// `format_type` writes the types whose bare spelling means a length of 1: `char(10)`,
/// `character(10)` → `bpchar`, `bit(8)` → `"bit"` (`CAST(x AS character)` would cut the
/// value; `bulk::check_target` refuses those spellings); elsewhere as typed.
pub fn base_type(d: Dialect, type_sql: &str) -> String {
    if d != Dialect::Postgres {
        return type_sql.to_string();
    }
    let mut out = String::with_capacity(type_sql.len());
    let mut depth = 0usize;
    for c in type_sql.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c.to_ascii_lowercase()),
            _ => {}
        }
    }
    let base = out.split_whitespace().collect::<Vec<_>>().join(" ");
    match base.as_str() {
        "character" | "char" | "nchar" | "national character" | "national char" => {
            "bpchar".to_string()
        }
        "bit" => "\"bit\"".to_string(),
        _ => base,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(name: &str) -> ObjectRef {
        ObjectRef {
            schema: Some("s".into()),
            name: name.into(),
        }
    }

    fn col(name: &str, ty: &str) -> NewColumn {
        NewColumn {
            name: name.into(),
            type_sql: ty.into(),
        }
    }

    #[test]
    fn create_table_per_dialect() {
        let cols = [col("a", "integer"), col("B c", "numeric(10,2)")];
        assert_eq!(
            create_table(Dialect::Postgres, &obj("t"), &cols, true).unwrap(),
            "CREATE TABLE \"s\".\"t\" (\n  \"id\" bigint GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY,\n  \"a\" integer,\n  \"B c\" numeric(10,2)\n)"
        );
        let my = [col("a", "INT"), col("d", "DECIMAL(10, 2)")];
        assert_eq!(
            create_table(Dialect::MySql, &obj("t"), &my, false).unwrap(),
            "CREATE TABLE `s`.`t` (\n  `a` INT,\n  `d` DECIMAL(10, 2)\n) ENGINE=InnoDB"
        );
        assert_eq!(
            create_table(Dialect::Sqlite, &obj("t"), &[col("a", "TEXT")], true).unwrap(),
            "CREATE TABLE \"s\".\"t\" (\n  \"id\" INTEGER PRIMARY KEY,\n  \"a\" TEXT\n)"
        );
    }

    #[test]
    fn create_table_validates_names_and_types() {
        let (pg, my, lite) = (Dialect::Postgres, Dialect::MySql, Dialect::Sqlite);
        let err = |d, o: &ObjectRef, cols: &[NewColumn], id| {
            create_table(d, o, cols, id).unwrap_err().message
        };
        let a = [col("a", "text")];
        // Hostile names are quoted, never refused for their quotes.
        for name in ["it\"s", "back`tick", "[br]", "select", "a;DROP TABLE x;--", "Ünï cødé"] {
            for d in [pg, my, lite] {
                let sql = create_table(d, &obj(name), &[col(name, "text")], false).unwrap();
                assert!(sql.contains(&quote_ident(d, name)), "{d:?} {sql}");
            }
        }
        for d in [pg, my, lite] {
            assert!(err(d, &obj(""), &a, false).contains("empty"));
            assert!(err(d, &obj("a\0b"), &a, false).contains("NUL"));
            assert!(err(d, &obj(" a"), &a, false).contains("whitespace"));
            assert!(err(d, &obj("a\nb"), &a, false).contains("control"));
            assert!(err(d, &obj("a\u{202E}b"), &a, false).contains("format"));
            assert!(err(d, &obj("t"), &[col("a\0", "text")], false).contains("NUL"));
            assert_eq!(err(d, &obj("t"), &[], false), super::super::import::NO_MAPPING);
            let s = ObjectRef { schema: Some("s\0".into()), name: "t".into() };
            assert!(err(d, &s, &a, false).contains("NUL"));
            let s = ObjectRef { schema: Some("s\n".into()), name: "t".into() };
            assert!(err(d, &s, &a, false).contains("schema"));
        }
        // Length per engine: PostgreSQL would cut a longer name.
        assert!(err(pg, &obj(&"é".repeat(32)), &a, false).contains("63 bytes"));
        assert!(create_table(pg, &obj(&"x".repeat(63)), &a, false).is_ok());
        // A schema PostgreSQL would cut: the table would land in another schema.
        let long = ObjectRef { schema: Some("s".repeat(64)), name: "t".into() };
        assert!(err(pg, &long, &a, false).contains("schema name is longer than 63 bytes"));
        let fine = ObjectRef { schema: Some("s".repeat(63)), name: "t".into() };
        assert!(create_table(pg, &fine, &a, false).is_ok());
        assert!(err(my, &obj(&"x".repeat(65)), &a, false).contains("64"));
        assert!(err(lite, &obj(&"x".repeat(256)), &a, false).contains("255"));
        // Unique without case, `id` reserved by the id column.
        let dup = [col("Name", "text"), col("name", "text")];
        assert!(err(pg, &obj("t"), &dup, false).contains("two columns"));
        assert!(err(my, &obj("t"), &[col("ID", "INT")], true).contains("id column"));
        assert!(create_table(my, &obj("t"), &[col("ID", "INT")], false).is_ok());
        // Types: the dialect's words only, one argument list, nothing else.
        for ok in ["integer", "numeric(10,2)", "numeric(10, 2)", "character varying(20)",
                   "timestamp(3) with time zone", "double precision", "TEXT", "timestamptz(0)"] {
            assert!(check_type(pg, ok).is_ok(), "{ok}");
        }
        for ok in ["INT", "int unsigned", "DECIMAL(65,30)", "DATETIME(6)", "LONGTEXT", "varchar(255)"] {
            assert!(check_type(my, ok).is_ok(), "{ok}");
        }
        for ok in ["INTEGER", "NUMERIC", "TEXT", "VARCHAR(10)", "BLOB", "UNSIGNED BIG INT"] {
            assert!(check_type(lite, ok).is_ok(), "{ok}");
        }
        for bad in [
            "", " text", "text ", "text  x", "text DEFAULT 1", "int PRIMARY KEY",
            "text, b int", "int) AS SELECT 1", "int REFERENCES t(id)", "text COLLATE C",
            "numeric(10,2)(3)", "numeric(1,2,3)", "numeric()", "numeric(a)", "text;",
            "text -- x", "text/*x*/", "int GENERATED ALWAYS AS (1) STORED", "serial",
            "text\u{0}", "\"text\"", "int[] x", "numeric(999999)",
            // Arrays and money would round without the value rules seeing it.
            "int[]", "text[][]", "numeric(10,2)[]", "money",
        ] {
            assert!(check_type(pg, bad).is_err(), "{bad:?}");
        }
        assert!(check_type(my, "TIMESTAMP").is_err(), "MySQL TIMESTAMP");
        assert!(check_type(my, "int[]").is_err());
        assert!(check_type(my, "ENUM('a')").is_err());
        assert!(check_type(lite, "int[]").is_err());
        assert!(check_type(pg, &format!("int{}", " int".repeat(30))).unwrap_err().message.contains("100"));
        let e = err(pg, &obj("t"), &[col("a", "text DEFAULT 1")], false);
        assert!(e.starts_with("column a: "), "{e}");
        assert!(check_type(Dialect::SqlServer, "int").is_err());
    }

    #[test]
    fn pg_base_type_strips_modifiers() {
        let pg = Dialect::Postgres;
        assert_eq!(base_type(pg, "numeric(10,2)"), "numeric");
        assert_eq!(base_type(pg, "Character Varying(20)"), "character varying");
        assert_eq!(base_type(pg, "timestamp(3) with time zone"), "timestamp with time zone");
        assert_eq!(base_type(pg, "char(10)"), "bpchar");
        assert_eq!(base_type(pg, "CHARACTER(3)"), "bpchar");
        assert_eq!(base_type(pg, "bit(8)"), "\"bit\"");
        assert_eq!(base_type(pg, "bit varying(8)"), "bit varying");
        // What bulk accepts as a target's base type.
        for ty in ["char(10)", "character(10)", "bit(8)", "varchar(5)", "numeric(10,2)"] {
            let t = crate::driver::bulk::BulkTarget {
                object: obj("t"),
                columns: vec![crate::driver::bulk::BulkColumn {
                    name: "c".into(),
                    base_type: base_type(pg, ty),
                    binary: false,
                }],
            };
            assert!(crate::driver::bulk::check_target(pg, &t).is_ok(), "{ty}");
        }
        assert_eq!(base_type(Dialect::MySql, "DECIMAL(10,2)"), "DECIMAL(10,2)");
    }

    #[test]
    fn drop_table_is_quoted() {
        assert_eq!(drop_table(Dialect::MySql, &obj("a`b")), "DROP TABLE `s`.`a``b`");
    }
}
