//! ClickHouse metadata read from the `system.*` tables (Tasks 7 and 8 of the ClickHouse
//! plan; spec §6.5): the SQL of each read and how its rows become the driver's types.
//! Every read is parameterized (`{p1:String}`…): a database or table name is never written
//! into the SQL. The session (`session.rs`) sends them as TableMax's own requests
//! (`RequestKind::Internal`) and decodes them whole (`Fidelity::Full`), so a long name is
//! never cut.

use crate::driver::catalog::{Catalog, CatalogColumn, CatalogTable};
use crate::driver::meta::{ColumnInfo, IndexInfo, TableInfo, non_null_default, sort_indexes};
use crate::driver::query::is_binary;
use crate::driver::sql::quote_ident;
use crate::driver::{DbObject, Dialect, ObjectKind, ObjectRef, dml};
use crate::value::CellValue;

use super::types;

/// Every database, system ones included (spec §4 "Parcourir").
pub const DATABASES_SQL: &str = "SELECT name FROM system.databases ORDER BY name";

/// What hides an object from the lists: a temporary table, or the inner table of a
/// materialized view (`.inner.<view>` or `.inner_id.<uuid>`), shown through its view.
const VISIBLE: &str = "is_temporary = 0 AND NOT startsWith(name, '.inner')";

/// The tables and views of database `{p1:String}`, by name.
pub fn objects_sql() -> String {
    format!(
        "SELECT name, engine FROM system.tables \
         WHERE database = {{p1:String}} AND {VISIBLE} ORDER BY name"
    )
}

/// The columns of every visible table and view of database `{p1:String}`, with the
/// object's engine, in one read: by object name, then definition order (`position`).
pub fn catalog_sql() -> String {
    format!(
        "SELECT c.table, t.engine, c.name, c.type FROM system.columns AS c \
         INNER JOIN (SELECT name, engine FROM system.tables \
         WHERE database = {{p1:String}} AND {VISIBLE}) AS t ON t.name = c.table \
         WHERE c.database = {{p1:String}} ORDER BY c.table, c.position"
    )
}

/// The engine's row count of table `{p2:String}` in database `{p1:String}`: `NULL` where
/// the engine does not keep one (views, `Log`, `Distributed`…). No row: no such object.
pub const TOTAL_ROWS_SQL: &str = "SELECT total_rows FROM system.tables \
     WHERE database = {p1:String} AND name = {p2:String}";

/// Row policies the user can see: any of them makes `total_rows` untrustworthy (it ignores
/// them). Reading the list needs a right (`SHOW ROW POLICIES`): a refusal counts as "maybe".
pub const ROW_POLICIES_SQL: &str = "SELECT count() FROM system.row_policies";

/// Active parts of `{p1:String}.{p2:String}` holding lightweight-deleted rows, which
/// `total_rows` may still count until a merge.
pub const LIGHTWEIGHT_DELETED_PARTS_SQL: &str = "SELECT count() FROM system.parts \
     WHERE database = {p1:String} AND table = {p2:String} AND active AND has_lightweight_delete";

/// The current database of a session that did not name one.
pub const CURRENT_DATABASE_SQL: &str = "SELECT currentDatabase()";

/// Table or view, by engine (spec §7 K14): views, materialized, live and window views and
/// dictionaries are views; every storage engine (`MergeTree` family, `Log`, `Memory`,
/// `Distributed`, `Merge`, `Buffer`, stream engines…) is a table.
pub fn object_kind(engine: &str) -> ObjectKind {
    match engine {
        "View" | "MaterializedView" | "LiveView" | "WindowView" | "Dictionary" => {
            ObjectKind::View
        }
        _ => ObjectKind::Table,
    }
}

/// The text of a metadata cell. `None` for a value that is not valid UTF-8 (a name made
/// of other bytes cannot be named again through the app's `String` references).
pub fn text(cell: &CellValue) -> Option<String> {
    match cell {
        CellValue::Text(s) => Some(s.clone()),
        _ => None,
    }
}

/// An unsigned count cell (`UInt64`, maybe `NULL`).
pub fn count(cell: &CellValue) -> Option<u64> {
    match cell {
        CellValue::Int(n) => u64::try_from(*n).ok(),
        CellValue::BigInt(s) => s.parse().ok(),
        _ => None,
    }
}

/// The rows of [`objects_sql`] as objects of database `schema`.
pub fn objects(schema: &str, rows: Vec<Vec<CellValue>>) -> Vec<DbObject> {
    rows.iter()
        .filter_map(|r| match r.as_slice() {
            [name, engine] => Some(DbObject {
                schema: Some(schema.to_string()),
                name: text(name)?,
                kind: object_kind(&text(engine)?),
            }),
            _ => None,
        })
        .collect()
}

/// The rows of [`catalog_sql`] as the catalog of `schema` (rows grouped by object, in
/// the order they came).
pub fn catalog(schema: Option<&str>, rows: Vec<Vec<CellValue>>) -> Catalog {
    let mut tables: Vec<CatalogTable> = Vec::new();
    for r in &rows {
        let [table, engine, column, type_name] = r.as_slice() else {
            continue;
        };
        let (Some(table), Some(engine), Some(column), Some(type_name)) =
            (text(table), text(engine), text(column), text(type_name))
        else {
            continue;
        };
        let col = CatalogColumn {
            name: column,
            type_name,
        };
        match tables.last_mut() {
            Some(last) if last.name == table => last.columns.push(col),
            _ => tables.push(CatalogTable {
                name: table,
                kind: object_kind(&engine),
                columns: vec![col],
            }),
        }
    }
    Catalog {
        schema: schema.map(str::to_string),
        tables,
    }
}

/// The object `{p1:String}.{p2:String}` (Task 8): its engine, sorting key and primary key
/// (expressions as the server formats them; empty where the engine has none). No row: no
/// such object.
pub const TABLE_SQL: &str = "SELECT engine, sorting_key, primary_key FROM system.tables \
     WHERE database = {p1:String} AND name = {p2:String}";

/// The columns of `{p1:String}.{p2:String}` in definition order, with how each gets its
/// value (`default_kind`: empty, `DEFAULT`, `MATERIALIZED`, `ALIAS` or `EPHEMERAL`).
pub const COLUMNS_SQL: &str = "SELECT name, type, default_kind, default_expression, comment \
     FROM system.columns WHERE database = {p1:String} AND table = {p2:String} ORDER BY position";

/// The data skipping indexes of `{p1:String}.{p2:String}`, by name.
pub const SKIP_INDEXES_SQL: &str = "SELECT name, expr, type_full, toString(granularity) \
     FROM system.data_skipping_indices \
     WHERE database = {p1:String} AND table = {p2:String} ORDER BY name";

/// What [`identity_of`] hashes for `{p1:String}.{p2:String}`, in one read: the table's
/// UUID and its column list in `position` order, each column as
/// `hex(name):hex(type):default_kind:hex(default_expression)` (hex: a name holding `:` or
/// `,` cannot pass for another list). No row: no such object.
pub const IDENTITY_SQL: &str = "SELECT toString(uuid), arrayStringConcat(arrayMap(\
     c -> concat(hex(tupleElement(c, 2)), ':', hex(tupleElement(c, 3)), ':', \
     tupleElement(c, 4), ':', hex(tupleElement(c, 5))), \
     arraySort(c -> tupleElement(c, 1), (SELECT groupArray((position, name, type, \
     default_kind, default_expression)) FROM system.columns \
     WHERE database = {p1:String} AND table = {p2:String}))), ',') \
     FROM system.tables WHERE database = {p1:String} AND name = {p2:String}";

/// The table identity (#791) of the row of [`IDENTITY_SQL`]: a SHA-256 of the table's UUID
/// and its column list, bound to no server identity (`dml::bind_server(None, …)`).
///
/// What it sees: a table dropped and created again, or swapped by `EXCHANGE TABLES`, in a
/// database with table UUIDs (`Atomic`, the default, and `Replicated`): a new UUID; a column
/// added, dropped, renamed, retyped, or whose `DEFAULT` / `MATERIALIZED` / `ALIAS` changed.
/// What it misses: in a database without table UUIDs (`Ordinary`, `Memory`, `Lazy`, the
/// `MySQL` / `PostgreSQL` / `SQLite` engines: the UUID reads all zeros) a table created again
/// with the same columns; a change of codec, comment, TTL, settings, skip index or
/// projection (on purpose, like the other engines: they do not change what a row is); and
/// the server: ClickHouse sessions read no server identity, so another server is only
/// told apart by its tables' UUIDs. Nothing commits on it yet (the grid is read only).
pub fn identity_of(row: &[CellValue]) -> Option<String> {
    let [uuid, columns] = row else { return None };
    let (uuid, columns) = (text(uuid)?, text(columns)?);
    Some(dml::bind_server(
        None,
        &dml::server_identity_of(&format!("{uuid}\n{columns}")),
    ))
}

/// Splits a key expression list as `system.tables` writes it (`a, b, toStartOfHour(ts)`)
/// at its top-level commas: commas inside parentheses, brackets, braces and quotes
/// (`'…'`, `` `…` ``, `"…"`, with `\` escapes) do not split. Parts come back trimmed;
/// empty text gives no part.
pub fn split_key(key: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut cur = String::new();
    for ch in key.chars() {
        if let Some(q) = quote {
            cur.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '`' | '"' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(ch);
    }
    parts.push(cur);
    parts
        .into_iter()
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// The identifier `part` names when it is one: a quoted identifier (`` `…` `` or `"…"`,
/// `\` escapes and doubled quotes read) or a bare word; `None` for any other expression.
fn identifier(part: &str) -> Option<String> {
    let mut chars = part.chars();
    let first = chars.next()?;
    if first == '`' || first == '"' {
        let body = part.strip_prefix(first)?.strip_suffix(first)?;
        let mut out = String::new();
        let mut it = body.chars().peekable();
        while let Some(c) = it.next() {
            match c {
                '\\' => out.push(match it.next()? {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    '0' => '\0',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'a' => '\u{7}',
                    'v' => '\u{b}',
                    other => other,
                }),
                c if c == first => {
                    // Only a doubled quote can stand inside.
                    if it.next()? != first {
                        return None;
                    }
                    out.push(first);
                }
                c => out.push(c),
            }
        }
        return Some(out);
    }
    is_bare(part).then(|| part.to_string())
}

/// A word ClickHouse reads as an identifier without quotes: `[A-Za-z_][A-Za-z0-9_]*`.
fn is_bare(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|f| f.is_ascii_alphabetic() || f == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The column of `columns` that the key part `part` names, if it is just a column.
fn key_column(part: &str, columns: &[ColumnInfo]) -> Option<String> {
    let name = identifier(part)?;
    columns.iter().any(|c| c.name == name).then_some(name)
}

/// `TableInfo::order_key`: the leading parts of `sorting_key` that are plain columns,
/// stopping at the first that is not (`(event_date, user_id, toStartOfHour(ts))` →
/// `event_date`, `user_id`; a part written `x DESC` stops too).
pub fn order_key(sorting_key: &str, columns: &[ColumnInfo]) -> Vec<String> {
    split_key(sorting_key)
        .iter()
        .map_while(|p| key_column(p, columns))
        .collect()
}

/// `name` as a ClickHouse identifier, quoted only when it is not a bare word.
fn ident(name: &str) -> String {
    if is_bare(name) {
        name.to_string()
    } else {
        quote_ident(Dialect::ClickHouse, name)
    }
}

/// The rows of [`COLUMNS_SQL`] as columns. `EPHEMERAL` columns are left out: they hold
/// nothing and cannot be selected (the DDL shows them). A row whose name or type is not
/// UTF-8 is skipped.
pub fn columns(rows: &[Vec<CellValue>]) -> Vec<ColumnInfo> {
    rows.iter()
        .filter_map(|r| {
            let [name, type_name, kind, expr, comment] = r.as_slice() else {
                return None;
            };
            let (name, type_name) = (text(name)?, text(type_name)?);
            let kind = text(kind).unwrap_or_default();
            let expr = text(expr).filter(|e| !e.is_empty());
            if kind == "EPHEMERAL" {
                return None;
            }
            Some(ColumnInfo {
                base_type: types::base_type(&type_name),
                nullable: types::is_nullable(&type_name),
                default: if kind == "DEFAULT" {
                    non_null_default(expr)
                } else {
                    None
                },
                auto_increment: false,
                generated: kind == "MATERIALIZED" || kind == "ALIAS",
                binary: is_binary(Dialect::ClickHouse, &type_name),
                comment: text(comment).filter(|c| !c.is_empty()),
                name,
                type_name,
            })
        })
        .collect()
}

/// The primary index of a table whose `primary_key` is `primary_key` (none when empty):
/// its parts as columns (a part that is a column by its name, else the expression), not
/// unique (ClickHouse never enforces it).
pub fn primary_index(primary_key: &str, columns: &[ColumnInfo]) -> Option<IndexInfo> {
    let parts = split_key(primary_key);
    if parts.is_empty() {
        return None;
    }
    Some(IndexInfo {
        name: "primary key".into(),
        columns: parts
            .iter()
            .map(|p| key_column(p, columns).unwrap_or_else(|| p.clone()))
            .collect(),
        unique: false,
        primary: true,
        definition: Some(format!("PRIMARY KEY ({})", parts.join(", "))),
        owner: None,
    })
}

/// The rows of [`SKIP_INDEXES_SQL`] as indexes:
/// `INDEX <name> <expr> TYPE <type> GRANULARITY <g>`.
pub fn skip_indexes(rows: &[Vec<CellValue>]) -> Vec<IndexInfo> {
    rows.iter()
        .filter_map(|r| {
            let [name, expr, type_full, granularity] = r.as_slice() else {
                return None;
            };
            let (name, expr) = (text(name)?, text(expr)?);
            let (type_full, granularity) = (text(type_full)?, text(granularity)?);
            Some(IndexInfo {
                definition: Some(format!(
                    "INDEX {} {expr} TYPE {type_full} GRANULARITY {granularity}",
                    ident(&name)
                )),
                name,
                columns: vec![expr],
                unique: false,
                primary: false,
                owner: None,
            })
        })
        .collect()
}

/// The metadata of `object` (Task 8): `table` is the row of [`TABLE_SQL`], `columns` /
/// `indexes` the rows of [`COLUMNS_SQL`] / [`SKIP_INDEXES_SQL`], `identity` the row of
/// [`IDENTITY_SQL`]. No row key (nothing is unique in ClickHouse): the grid orders a page
/// by `order_key` and edits nothing.
pub fn table_info(
    object: ObjectRef,
    table: &[CellValue],
    column_rows: &[Vec<CellValue>],
    index_rows: &[Vec<CellValue>],
    identity: Option<&[CellValue]>,
) -> TableInfo {
    let field = |i: usize| table.get(i).and_then(text).unwrap_or_default();
    let (engine, sorting_key, primary_key) = (field(0), field(1), field(2));
    let columns = columns(column_rows);
    let mut indexes: Vec<IndexInfo> = primary_index(&primary_key, &columns)
        .into_iter()
        .chain(skip_indexes(index_rows))
        .collect();
    sort_indexes(&mut indexes);
    TableInfo {
        object,
        kind: object_kind(&engine),
        order_key: order_key(&sorting_key, &columns),
        columns,
        primary_key: Vec::new(),
        indexes,
        foreign_keys: Vec::new(),
        row_key: None,
        has_rowid: false,
        identity: identity.and_then(identity_of),
    }
}

/// `SHOW CREATE TABLE` (`SHOW CREATE DICTIONARY` for the `Dictionary` engine) of
/// `db`.`name`, names quoted.
pub fn ddl_sql(engine: &str, db: &str, name: &str) -> String {
    let what = if engine == "Dictionary" {
        "DICTIONARY"
    } else {
        "TABLE"
    };
    format!(
        "SHOW CREATE {what} {}.{}",
        quote_ident(Dialect::ClickHouse, db),
        quote_ident(Dialect::ClickHouse, name)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> CellValue {
        CellValue::Text(s.into())
    }

    #[test]
    fn object_kind_by_engine() {
        for engine in [
            "View",
            "MaterializedView",
            "LiveView",
            "WindowView",
            "Dictionary",
        ] {
            assert_eq!(object_kind(engine), ObjectKind::View, "{engine}");
        }
        for engine in [
            "MergeTree",
            "ReplacingMergeTree",
            "ReplicatedMergeTree",
            "Log",
            "TinyLog",
            "Memory",
            "Distributed",
            "Merge",
            "Buffer",
            "Kafka",
            "Null",
            "",
            // Engine names are case sensitive.
            "view",
        ] {
            assert_eq!(object_kind(engine), ObjectKind::Table, "{engine}");
        }
    }

    #[test]
    fn objects_skip_rows_that_are_not_names() {
        let rows = vec![
            vec![t("events"), t("MergeTree")],
            vec![
                CellValue::Bytes {
                    len: 1,
                    hex_preview: "ff".into(),
                },
                t("Log"),
            ],
            vec![t("v"), t("View")],
        ];
        let got = objects("db", rows);
        assert_eq!(
            got,
            vec![
                DbObject {
                    schema: Some("db".into()),
                    name: "events".into(),
                    kind: ObjectKind::Table,
                },
                DbObject {
                    schema: Some("db".into()),
                    name: "v".into(),
                    kind: ObjectKind::View,
                },
            ]
        );
    }

    #[test]
    fn catalog_groups_columns_in_order() {
        let rows = vec![
            vec![t("a"), t("MergeTree"), t("id"), t("UInt64")],
            vec![t("a"), t("MergeTree"), t("name"), t("String")],
            vec![t("b"), t("Dictionary"), t("k"), t("UInt64")],
        ];
        let c = catalog(Some("db"), rows);
        assert_eq!(c.schema.as_deref(), Some("db"));
        assert_eq!(c.tables.len(), 2);
        assert_eq!(c.tables[0].name, "a");
        assert_eq!(c.tables[0].kind, ObjectKind::Table);
        let names: Vec<_> = c.tables[0].columns.iter().map(|c| &c.name).collect();
        assert_eq!(names, ["id", "name"]);
        assert_eq!(c.tables[1].kind, ObjectKind::View);
    }

    #[test]
    fn counts_read_ints_and_big_ints() {
        assert_eq!(count(&CellValue::Int(7)), Some(7));
        assert_eq!(count(&CellValue::Int(-1)), None);
        assert_eq!(
            count(&CellValue::BigInt("18446744073709551615".into())),
            Some(u64::MAX)
        );
        assert_eq!(count(&CellValue::Null), None);
    }

    /// Names are never written into the SQL: only `{pN:String}` placeholders.
    #[test]
    fn reads_are_parameterized() {
        for sql in [objects_sql(), catalog_sql(), TOTAL_ROWS_SQL.to_string()] {
            assert!(sql.contains("{p1:String}"), "{sql}");
            assert!(sql.contains("system."), "{sql}");
        }
        assert!(TOTAL_ROWS_SQL.contains("{p2:String}"));
        assert!(objects_sql().contains("NOT startsWith(name, '.inner')"));
    }

    fn col(name: &str, ty: &str, kind: &str, expr: &str, comment: &str) -> Vec<CellValue> {
        vec![t(name), t(ty), t(kind), t(expr), t(comment)]
    }

    #[test]
    fn split_key_at_top_level_commas() {
        assert_eq!(
            split_key("event_date, user_id, toStartOfHour(ts)"),
            ["event_date", "user_id", "toStartOfHour(ts)"]
        );
        assert_eq!(
            split_key("tuple(a, b), `x,y`, 'p,q', [1, 2], \"m,n\", `a\\`,b`"),
            ["tuple(a, b)", "`x,y`", "'p,q'", "[1, 2]", "\"m,n\"", "`a\\`,b`"]
        );
        assert_eq!(split_key("id"), ["id"]);
        assert!(split_key("").is_empty());
        assert!(split_key("  ").is_empty());
    }

    #[test]
    fn order_key_is_the_simple_column_prefix() {
        let cols = columns(&[
            col("event_date", "Date", "", "", ""),
            col("user_id", "UInt64", "", "", ""),
            col("ts", "DateTime", "", "", ""),
            col("we`ird\\x", "String", "", "", ""),
        ]);
        assert_eq!(
            order_key("event_date, user_id, toStartOfHour(ts), ts", &cols),
            ["event_date", "user_id"]
        );
        assert_eq!(order_key("`we\\`ird\\\\x`, ts", &cols), ["we`ird\\x", "ts"]);
        // A part that is not a column (expression, unknown name, `DESC`) stops it.
        assert!(order_key("toDate(ts), user_id", &cols).is_empty());
        assert!(order_key("nope, ts", &cols).is_empty());
        assert_eq!(order_key("ts, user_id DESC", &cols), ["ts"]);
        assert!(order_key("", &cols).is_empty());
    }

    #[test]
    fn columns_read_kinds_defaults_and_types() {
        let cols = columns(&[
            col("a", "LowCardinality(Nullable(String))", "", "", "the a"),
            col("b", "UInt8", "DEFAULT", "42", ""),
            col("c", "UInt16", "MATERIALIZED", "b * 2", ""),
            col("d", "String", "ALIAS", "toString(b)", ""),
            col("e", "UInt8", "EPHEMERAL", "", ""),
            col("f", "AggregateFunction(uniq, UInt64)", "", "", ""),
            col("g", "Nullable(String)", "DEFAULT", "NULL", ""),
        ]);
        let names: Vec<_> = cols.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["a", "b", "c", "d", "f", "g"], "EPHEMERAL left out");
        assert!(cols[0].nullable);
        assert_eq!(cols[0].base_type, "String");
        assert_eq!(cols[0].type_name, "LowCardinality(Nullable(String))");
        assert_eq!(cols[0].comment.as_deref(), Some("the a"));
        assert_eq!(cols[1].default.as_deref(), Some("42"));
        assert!(!cols[1].generated && !cols[1].nullable);
        assert!(cols[1].comment.is_none());
        assert!(cols[2].generated && cols[2].default.is_none());
        assert!(cols[3].generated && cols[3].default.is_none());
        assert!(cols[4].binary);
        assert!(cols[5].default.is_none(), "DEFAULT NULL is no default");
        assert!(cols.iter().all(|c| !c.auto_increment));
    }

    #[test]
    fn indexes_primary_first_then_skip_indexes() {
        let info = table_info(
            ObjectRef {
                schema: Some("db".into()),
                name: "t".into(),
            },
            &[t("MergeTree"), t("event_date, user_id, toStartOfHour(ts)"), t("event_date, user_id")],
            &[
                col("event_date", "Date", "", "", ""),
                col("user_id", "UInt64", "", "", ""),
                col("ts", "DateTime", "", "", ""),
            ],
            &[
                vec![t("ix b"), t("user_id"), t("set(100)"), t("2")],
                vec![t("bf"), t("lower(name)"), t("bloom_filter(0.01)"), t("4")],
            ],
            Some(&[t("1f0c4040-5cb3-11e7-907b-a6006ad3dba0"), t("aa:bb::")]),
        );
        assert_eq!(info.kind, ObjectKind::Table);
        assert!(info.primary_key.is_empty() && info.row_key.is_none() && !info.has_rowid);
        assert!(info.foreign_keys.is_empty());
        assert!(!info.editable());
        assert_eq!(info.order_key, ["event_date", "user_id"]);
        let ix: Vec<_> = info.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(ix, ["primary key", "bf", "ix b"]);
        let pk = &info.indexes[0];
        assert!(pk.primary && !pk.unique);
        assert_eq!(pk.columns, ["event_date", "user_id"]);
        assert_eq!(pk.definition.as_deref(), Some("PRIMARY KEY (event_date, user_id)"));
        assert_eq!(
            info.indexes[1].definition.as_deref(),
            Some("INDEX bf lower(name) TYPE bloom_filter(0.01) GRANULARITY 4")
        );
        assert_eq!(info.indexes[1].columns, ["lower(name)"]);
        assert_eq!(
            info.indexes[2].definition.as_deref(),
            Some("INDEX `ix b` user_id TYPE set(100) GRANULARITY 2")
        );
        assert!(info.indexes.iter().all(|i| !i.unique));
        let id = info.identity.expect("an identity");
        assert!(id.starts_with('/'), "no server part: {id}");
    }

    #[test]
    fn no_primary_index_without_a_key() {
        let info = table_info(
            ObjectRef {
                schema: None,
                name: "l".into(),
            },
            &[t("Log"), t(""), t("")],
            &[col("n", "UInt8", "", "", "")],
            &[],
            None,
        );
        assert!(info.indexes.is_empty());
        assert!(info.order_key.is_empty());
        assert!(info.identity.is_none());
        let v = table_info(
            ObjectRef {
                schema: None,
                name: "v".into(),
            },
            &[t("View"), t(""), t("")],
            &[],
            &[],
            None,
        );
        assert_eq!(v.kind, ObjectKind::View);
    }

    #[test]
    fn identity_follows_uuid_and_columns() {
        let a = identity_of(&[t("u1"), t("61:55::")]).unwrap();
        assert_eq!(identity_of(&[t("u1"), t("61:55::")]).unwrap(), a);
        assert_ne!(identity_of(&[t("u2"), t("61:55::")]).unwrap(), a);
        assert_ne!(identity_of(&[t("u1"), t("62:55::")]).unwrap(), a);
        assert_eq!(identity_of(&[t("u1")]), None);
        assert_eq!(identity_of(&[CellValue::Null, t("x")]), None);
        assert!(IDENTITY_SQL.contains("{p1:String}") && IDENTITY_SQL.contains("{p2:String}"));
    }

    #[test]
    fn ddl_by_engine_with_quoted_names() {
        assert_eq!(
            ddl_sql("MergeTree", "db", "t"),
            "SHOW CREATE TABLE `db`.`t`"
        );
        assert_eq!(
            ddl_sql("Dictionary", "d b", "we`ird"),
            "SHOW CREATE DICTIONARY `d b`.`we\\`ird`"
        );
        assert_eq!(ddl_sql("View", "db", "v"), "SHOW CREATE TABLE `db`.`v`");
    }
}
