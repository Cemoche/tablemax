//! ClickHouse metadata read from the `system.*` tables (Tasks 7 and 8 of the ClickHouse
//! plan; spec §6.5): the SQL of each read and how its rows become the driver's types.
//! Every read is parameterized (`{p1:String}`…): a database or table name is never written
//! into the SQL. The session (`session.rs`) sends them as TableMax's own requests
//! (`RequestKind::Internal`) and decodes them whole (`Fidelity::Full`), so a long name is
//! never cut.

use crate::driver::catalog::{Catalog, CatalogColumn, CatalogTable};
use crate::driver::{DbObject, ObjectKind};
use crate::value::CellValue;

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
}
