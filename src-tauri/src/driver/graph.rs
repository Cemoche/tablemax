//! Schema graph for ER diagrams: the tables of one schema with their columns, primary and
//! unique keys, and the foreign keys between them (`Session::schema_graph`). Each driver
//! reads its catalog in a fixed number of queries and feeds the rows to a
//! [`GraphBuilder`], which checks and assembles them the same way for every engine.

use std::cell::Cell;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult, ErrorKind};

/// Most tables a diagram reads: past this, neither the read nor the drawing stays
/// comfortable. Checked by each driver before it reads any column.
pub const MAX_GRAPH_TABLES: usize = 2000;

thread_local! {
    static MAX_OVERRIDE: Cell<Option<usize>> = const { Cell::new(None) };
}

/// The table cap: [`MAX_GRAPH_TABLES`], unless this thread set another value
/// ([`set_max_graph_tables_for_this_thread`]).
pub fn max_graph_tables() -> usize {
    MAX_OVERRIDE.with(Cell::get).unwrap_or(MAX_GRAPH_TABLES)
}

/// Replaces the cap on the calling thread only (`None` restores it), so a test can hit it
/// with a few tables. `#[tokio::test]` runs on one thread, where the drivers check it.
#[doc(hidden)]
pub fn set_max_graph_tables_for_this_thread(n: Option<usize>) {
    MAX_OVERRIDE.with(|c| c.set(n));
}

/// Refuses a schema of `n` tables above the cap ([`max_graph_tables`]).
pub fn check_table_count(schema: &str, n: u64) -> AppResult<()> {
    let max = max_graph_tables();
    if n > max as u64 {
        return Err(AppError::new(
            ErrorKind::Invalid,
            format!("schema {schema} has {n} tables; diagrams show up to {max}"),
        ));
    }
    Ok(())
}

pub fn schema_not_found(schema: &str) -> AppError {
    AppError::new(ErrorKind::NotFound, format!("schema {schema} not found"))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphColumn {
    pub name: String,
    pub type_name: String,
    pub nullable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphTable {
    pub name: String,
    /// In definition order.
    pub columns: Vec<GraphColumn>,
    /// Empty when the table has none.
    pub primary_key: Vec<String>,
    /// Other unique keys (never the primary key again, no two on the same columns).
    pub unique_keys: Vec<Vec<String>>,
}

/// A foreign key of `table` (a table of the graph).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphLink {
    pub name: String,
    pub table: String,
    pub columns: Vec<String>,
    /// `None` when the referenced table is in the graph's schema ([`GraphBuilder::finish`]
    /// normalizes it), else the other schema: that table is not in the graph.
    pub ref_schema: Option<String>,
    /// May name a table absent from the graph (a dangling SQLite reference).
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    /// `NO ACTION`, `RESTRICT`, `CASCADE`, `SET NULL` or `SET DEFAULT`, as the server reports
    /// (MySQL / MariaDB: as `ForeignKeyInfo` reads them, `RESTRICT` as `NO ACTION`).
    pub on_update: String,
    pub on_delete: String,
}

/// Something the reader could not fully read, shown to the user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum GraphNote {
    /// The table is in the graph without columns (SQLite: missing virtual table module).
    ColumnsUnreadable { table: String, message: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaGraph {
    /// The schema read, resolved (`public`, the current database, `main`).
    pub schema: String,
    /// Sorted by name (byte order, like `catalog`).
    pub tables: Vec<GraphTable>,
    /// Sorted by table, then name.
    pub links: Vec<GraphLink>,
    pub notes: Vec<GraphNote>,
}

#[derive(Default)]
struct TableRows {
    columns: Vec<GraphColumn>,
}

/// Assembles a [`SchemaGraph`] from the rows a driver reads, in any order between tables.
pub struct GraphBuilder {
    schema: String,
    fold_case: bool,
    tables: BTreeMap<String, TableRows>,
    keys: Vec<(String, bool, Vec<String>)>,
    links: Vec<GraphLink>,
    notes: Vec<GraphNote>,
}

impl GraphBuilder {
    /// `fold_case`: the engine compares identifiers without ASCII case (SQLite, MySQL with
    /// `lower_case_table_names`), so a reference written in another case still resolves.
    pub fn new(schema: impl Into<String>, fold_case: bool) -> Self {
        Self {
            schema: schema.into(),
            fold_case,
            tables: BTreeMap::new(),
            keys: Vec::new(),
            links: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// Declares a table (again: no effect), with or without columns.
    pub fn table(&mut self, name: &str) {
        self.tables.entry(name.to_string()).or_default();
    }

    /// Adds a column to `table` (declared if needed); call order = definition order.
    pub fn column(&mut self, table: &str, c: GraphColumn) {
        self.tables
            .entry(table.to_string())
            .or_default()
            .columns
            .push(c);
    }

    /// A primary or unique key of `table`; checked by [`Self::finish`] (a key never
    /// declares its table).
    pub fn key(&mut self, table: &str, primary: bool, columns: Vec<String>) {
        self.keys.push((table.to_string(), primary, columns));
    }

    pub fn link(&mut self, l: GraphLink) {
        self.links.push(l);
    }

    pub fn note(&mut self, n: GraphNote) {
        self.notes.push(n);
    }

    /// The graph: tables by name; keys naming an unknown column, empty or repeated
    /// (same columns in any order, or the primary key again) left out; links of unknown
    /// tables left out, the others resolved (see [`resolve_link`]) and sorted.
    pub fn finish(self) -> SchemaGraph {
        let GraphBuilder {
            schema,
            fold_case,
            tables,
            keys,
            links,
            notes,
        } = self;
        let mut tables: Vec<GraphTable> = tables
            .into_iter()
            .map(|(name, rows)| GraphTable {
                name,
                columns: rows.columns,
                primary_key: Vec::new(),
                unique_keys: Vec::new(),
            })
            .collect();
        // Primary keys first, so a unique key repeating one is told apart whatever the
        // order the driver read them in.
        for primary in [true, false] {
            for (table, _, columns) in keys.iter().filter(|k| k.1 == primary) {
                let Some(t) = find_exact(&mut tables, table) else {
                    continue;
                };
                let Some(columns) = known_columns(t, columns, fold_case) else {
                    continue;
                };
                if primary {
                    if t.primary_key.is_empty() {
                        t.primary_key = columns;
                    }
                } else if !same_set(&t.primary_key, &columns)
                    && !t.unique_keys.iter().any(|u| same_set(u, &columns))
                {
                    t.unique_keys.push(columns);
                }
            }
        }
        let mut out = Vec::with_capacity(links.len());
        for l in links {
            if let Some(l) = resolve_link(&schema, fold_case, &tables, l) {
                out.push(l);
            }
        }
        out.sort_by(|a, b| a.table.cmp(&b.table).then_with(|| a.name.cmp(&b.name)));
        SchemaGraph {
            schema,
            tables,
            links: out,
            notes,
        }
    }
}

fn find_exact<'a>(tables: &'a mut [GraphTable], name: &str) -> Option<&'a mut GraphTable> {
    tables
        .binary_search_by(|t| t.name.as_str().cmp(name))
        .ok()
        .map(|i| &mut tables[i])
}

/// The table named `name`, else with `fold_case` the only one named so in another ASCII
/// case (none when several are).
fn find_table<'a>(tables: &'a [GraphTable], name: &str, fold_case: bool) -> Option<&'a GraphTable> {
    if let Ok(i) = tables.binary_search_by(|t| t.name.as_str().cmp(name)) {
        return Some(&tables[i]);
    }
    if !fold_case {
        return None;
    }
    let mut hits = tables.iter().filter(|t| t.name.eq_ignore_ascii_case(name));
    match (hits.next(), hits.next()) {
        (Some(t), None) => Some(t),
        _ => None,
    }
}

/// `name` as the table spells it: exact, else with `fold_case` the only column named so
/// in another ASCII case.
fn column_of(t: &GraphTable, name: &str, fold_case: bool) -> Option<String> {
    if t.columns.iter().any(|c| c.name == name) {
        return Some(name.to_string());
    }
    if !fold_case {
        return None;
    }
    let mut hits = t
        .columns
        .iter()
        .filter(|c| c.name.eq_ignore_ascii_case(name));
    match (hits.next(), hits.next()) {
        (Some(c), None) => Some(c.name.clone()),
        _ => None,
    }
}

/// `columns` spelled as the table does; `None` when empty or one is unknown (an
/// expression part, a column the catalog did not list).
fn known_columns(t: &GraphTable, columns: &[String], fold_case: bool) -> Option<Vec<String>> {
    if columns.is_empty() {
        return None;
    }
    columns.iter().map(|c| column_of(t, c, fold_case)).collect()
}

fn same_set(a: &[String], b: &[String]) -> bool {
    let mut a: Vec<&String> = a.iter().collect();
    let mut b: Vec<&String> = b.iter().collect();
    a.sort();
    a.dedup();
    b.sort();
    b.dedup();
    a == b
}

/// A link of a table of the graph, resolved: `None` if its table is unknown. A reference
/// to the graph's own schema gets `ref_schema: None`; its table is found by exact name,
/// else in another case with `fold_case` (and renamed as the graph spells it); empty
/// `ref_columns` (SQLite `REFERENCES p`) become that table's primary key. With
/// `fold_case`, column names are spelled as their table does. An empty name becomes
/// `<table>_<columns>_fkey`, like `table_info` on SQLite.
fn resolve_link(
    schema: &str,
    fold_case: bool,
    tables: &[GraphTable],
    mut l: GraphLink,
) -> Option<GraphLink> {
    let from = tables
        .binary_search_by(|t| t.name.as_str().cmp(&l.table))
        .ok()
        .map(|i| &tables[i])?;
    if l.name.is_empty() {
        l.name = format!("{}_{}_fkey", l.table, l.columns.join("_"));
    }
    if fold_case {
        respell(from, &mut l.columns);
    }
    if l.ref_schema.as_deref() == Some(schema) {
        l.ref_schema = None;
    }
    if l.ref_schema.is_none()
        && let Some(to) = find_table(tables, &l.ref_table, fold_case)
    {
        l.ref_table = to.name.clone();
        if l.ref_columns.is_empty() {
            l.ref_columns = to.primary_key.clone();
        } else if fold_case {
            respell(to, &mut l.ref_columns);
        }
    }
    Some(l)
}

/// Respells each known column as `t` does; unknown ones stay as they are.
fn respell(t: &GraphTable, columns: &mut [String]) {
    for c in columns {
        if let Some(name) = column_of(t, c, true) {
            *c = name;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str) -> GraphColumn {
        GraphColumn {
            name: name.into(),
            type_name: "int".into(),
            nullable: false,
        }
    }

    fn v(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn link(table: &str, columns: &[&str], ref_table: &str, ref_columns: &[&str]) -> GraphLink {
        GraphLink {
            name: String::new(),
            table: table.into(),
            columns: v(columns),
            ref_schema: None,
            ref_table: ref_table.into(),
            ref_columns: v(ref_columns),
            on_update: "NO ACTION".into(),
            on_delete: "CASCADE".into(),
        }
    }

    fn with_tables(fold_case: bool, tables: &[(&str, &[&str])]) -> GraphBuilder {
        let mut b = GraphBuilder::new("s", fold_case);
        for (t, cols) in tables {
            b.table(t);
            for c in *cols {
                b.column(t, col(c));
            }
        }
        b
    }

    fn table<'a>(g: &'a SchemaGraph, name: &str) -> &'a GraphTable {
        g.tables.iter().find(|t| t.name == name).unwrap()
    }

    #[test]
    fn builder_keeps_definition_order_and_sorts_tables() {
        let mut b = GraphBuilder::new("public", false);
        b.table("b");
        b.column("b", col("z"));
        b.column("b", col("a"));
        b.column("é", col("x"));
        b.table("B");
        b.table("a");
        b.column("b", col("m"));
        b.table("b");
        let g = b.finish();
        assert_eq!(g.schema, "public");
        let names: Vec<&str> = g.tables.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["B", "a", "b", "é"]);
        let cols: Vec<&str> = table(&g, "b")
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(cols, ["z", "a", "m"]);
        assert!(table(&g, "a").columns.is_empty());
        assert!(g.links.is_empty() && g.notes.is_empty());
    }

    #[test]
    fn keys_with_unknown_columns_are_dropped() {
        let mut b = with_tables(false, &[("t", &["id", "a", "b"])]);
        // A unique key repeating the primary key, read before it.
        b.key("t", false, v(&["id"]));
        b.key("t", true, v(&["id"]));
        // A second primary key is ignored.
        b.key("t", true, v(&["a"]));
        // A part in an expression has no column name the table knows.
        b.key("t", false, v(&["a", "lower(b)"]));
        b.key("t", false, v(&[]));
        b.key("t", false, v(&["b", "a"]));
        // The same columns in another order.
        b.key("t", false, v(&["a", "b"]));
        b.key("t", false, v(&["B"]));
        b.key("ghost", true, v(&["id"]));
        let g = b.finish();
        assert_eq!(g.tables.len(), 1, "a key never declares a table");
        let t = table(&g, "t");
        assert_eq!(t.primary_key, ["id"]);
        assert_eq!(t.unique_keys, [v(&["b", "a"])]);

        // A key naming a column in another case counts only with `fold_case`, as spelt
        // by the table.
        let mut b = with_tables(true, &[("t", &["id", "Code"])]);
        b.key("t", true, v(&["ID"]));
        b.key("t", false, v(&["code"]));
        let g = b.finish();
        assert_eq!(table(&g, "t").primary_key, ["id"]);
        assert_eq!(table(&g, "t").unique_keys, [v(&["Code"])]);
    }

    #[test]
    fn implicit_ref_columns_take_the_primary_key() {
        let mut b = with_tables(
            true,
            &[
                ("p", &["a", "b", "c"]),
                ("c", &["x", "y"]),
                ("nopk", &["n"]),
            ],
        );
        b.key("p", true, v(&["b", "a"]));
        b.link(link("c", &["x", "y"], "p", &[]));
        b.link(link("c", &["y"], "missing", &[]));
        b.link(link("c", &["x"], "nopk", &[]));
        let g = b.finish();
        let to_p = g.links.iter().find(|l| l.ref_table == "p").unwrap();
        assert_eq!(to_p.ref_columns, ["b", "a"]);
        assert_eq!(to_p.columns, ["x", "y"]);
        let to_missing = g.links.iter().find(|l| l.ref_table == "missing").unwrap();
        assert!(to_missing.ref_columns.is_empty());
        assert!(to_missing.ref_schema.is_none());
        let to_nopk = g.links.iter().find(|l| l.ref_table == "nopk").unwrap();
        assert!(to_nopk.ref_columns.is_empty());
    }

    #[test]
    fn refs_resolve_ignoring_case_only_when_exact_is_missing() {
        // Both spellings exist: the exact name wins, with or without `fold_case`.
        for fold_case in [false, true] {
            let mut b = with_tables(
                fold_case,
                &[("Orders", &["id"]), ("orders", &["id"]), ("c", &["o"])],
            );
            b.link(link("c", &["o"], "orders", &["id"]));
            b.link(link("c", &["o"], "Orders", &["id"]));
            let g = b.finish();
            let mut refs: Vec<&str> = g.links.iter().map(|l| l.ref_table.as_str()).collect();
            refs.sort();
            assert_eq!(refs, ["Orders", "orders"], "fold_case {fold_case}");
        }

        // Only `Orders`: linked to it with `fold_case`, left as written without.
        let only = |fold_case: bool| {
            let mut b = with_tables(fold_case, &[("Orders", &["Id"]), ("c", &["order_id"])]);
            let mut l = link("c", &["ORDER_ID"], "orders", &["id"]);
            l.ref_schema = Some("s".into());
            b.link(l);
            // In another schema: never folded.
            let mut other = link("c", &["order_id"], "orders", &["id"]);
            other.ref_schema = Some("x".into());
            b.link(other);
            b.finish()
        };
        let g = only(true);
        let mine = g.links.iter().find(|l| l.ref_schema.is_none()).unwrap();
        assert_eq!(mine.ref_table, "Orders");
        assert_eq!(mine.ref_columns, ["Id"]);
        assert_eq!(mine.columns, ["order_id"]);
        let other = g.links.iter().find(|l| l.ref_schema.is_some()).unwrap();
        assert_eq!(other.ref_schema.as_deref(), Some("x"));
        assert_eq!(other.ref_table, "orders");
        assert_eq!(other.ref_columns, ["id"]);

        let g = only(false);
        let mine = g.links.iter().find(|l| l.ref_schema.is_none()).unwrap();
        assert_eq!(mine.ref_table, "orders");
        assert_eq!(mine.ref_columns, ["id"]);
        assert_eq!(mine.columns, ["ORDER_ID"]);

        // Two tables in other cases: ambiguous, left as written.
        let mut b = with_tables(
            true,
            &[("ORDERS", &["id"]), ("Orders", &["id"]), ("c", &["o"])],
        );
        b.link(link("c", &["o"], "orders", &["id"]));
        assert_eq!(b.finish().links[0].ref_table, "orders");
    }

    #[test]
    fn links_of_unknown_tables_are_dropped_and_names_filled() {
        let mut b = with_tables(false, &[("a", &["id", "b_id", "c_id"]), ("b", &["id"])]);
        b.link(link("ghost", &["x"], "a", &["id"]));
        let mut named = link("b", &["id"], "a", &["id"]);
        named.name = "zz".into();
        b.link(named);
        b.link(link("a", &["b_id", "c_id"], "b", &["id", "id"]));
        let mut first = link("a", &["b_id"], "b", &["id"]);
        first.name = "a_0".into();
        b.link(first);
        let g = b.finish();
        let keys: Vec<(&str, &str)> = g
            .links
            .iter()
            .map(|l| (l.table.as_str(), l.name.as_str()))
            .collect();
        assert_eq!(keys, [("a", "a_0"), ("a", "a_b_id_c_id_fkey"), ("b", "zz")]);
    }

    #[test]
    fn table_count_cap() {
        assert_eq!(max_graph_tables(), MAX_GRAPH_TABLES);
        assert!(check_table_count("s", 2000).is_ok());
        let err = check_table_count("s", 2001).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(
            err.message,
            "schema s has 2001 tables; diagrams show up to 2000"
        );

        set_max_graph_tables_for_this_thread(Some(3));
        assert!(check_table_count("s", 3).is_ok());
        let err = check_table_count("s", 4).unwrap_err();
        assert_eq!(err.message, "schema s has 4 tables; diagrams show up to 3");
        // Another thread keeps the constant.
        assert_eq!(
            std::thread::spawn(max_graph_tables).join().unwrap(),
            MAX_GRAPH_TABLES
        );
        set_max_graph_tables_for_this_thread(None);
        assert!(check_table_count("s", 4).is_ok());

        let err = schema_not_found("we\"ird");
        assert_eq!(err.kind, ErrorKind::NotFound);
        assert_eq!(err.message, "schema we\"ird not found");
    }

    #[test]
    fn graph_serde_shape() {
        let mut b = GraphBuilder::new("public", false);
        b.column("t", col("id"));
        b.key("t", true, v(&["id"]));
        b.table("vt");
        let mut l = link("t", &["id"], "t", &["id"]);
        l.name = "t_self".into();
        b.link(l);
        let mut out = link("t", &["id"], "p", &["id"]);
        out.name = "t_out".into();
        out.ref_schema = Some("other".into());
        b.link(out);
        b.note(GraphNote::ColumnsUnreadable {
            table: "vt".into(),
            message: "no such module: m".into(),
        });
        let g = b.finish();
        assert_eq!(
            serde_json::to_value(&g).unwrap(),
            serde_json::json!({
                "schema": "public",
                "tables": [
                    {"name": "t", "columns": [{"name": "id", "typeName": "int", "nullable": false}],
                     "primaryKey": ["id"], "uniqueKeys": []},
                    {"name": "vt", "columns": [], "primaryKey": [], "uniqueKeys": []}
                ],
                "links": [
                    {"name": "t_out", "table": "t", "columns": ["id"], "refSchema": "other",
                     "refTable": "p", "refColumns": ["id"], "onUpdate": "NO ACTION",
                     "onDelete": "CASCADE"},
                    {"name": "t_self", "table": "t", "columns": ["id"], "refSchema": null,
                     "refTable": "t", "refColumns": ["id"], "onUpdate": "NO ACTION",
                     "onDelete": "CASCADE"}
                ],
                "notes": [{"kind": "columnsUnreadable", "table": "vt", "message": "no such module: m"}]
            })
        );
    }
}
