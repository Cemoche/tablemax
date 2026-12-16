//! Schema graph for ER diagrams: the tables of one schema with their columns, primary and
//! unique keys, and the foreign keys between them (`Session::schema_graph`). Each driver
//! reads its catalog in a fixed number of queries and feeds the rows to a
//! [`GraphBuilder`], which checks and assembles them the same way for every engine.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult, ErrorKind};

/// Most tables a diagram reads: past this, neither the read nor the drawing stays
/// comfortable. Checked by each driver before it reads any column. The diagram tab
/// mirrors it (`MAX_GRAPH_TABLES` in `src/features/diagram/useSchemaGraph.ts`).
pub const MAX_GRAPH_TABLES: usize = 2000;

/// Characters kept of a column type ([`GraphBuilder::column`]): an `enum(…)` can spell
/// thousands of values, a SQLite declared type is any text.
pub const MAX_TYPE_CHARS: usize = 255;

/// What one schema graph read may read, hold and take. Every reader gets them as a
/// parameter (`Session::schema_graph` passes [`GraphLimits::DEFAULT`]; only tests pass
/// others, see `Session::schema_graph_limited`). Past any of them the schema is refused
/// whole ([`too_large`], [`timed_out`]), never cut: the wire type has no way to say that a
/// graph is partial, and a cut graph would draw keys to columns it dropped.
///
/// Each number is the most of its kind the diagram tab can draw
/// (`src/features/diagram/useSchemaGraph.ts`: 200,000 names, column names of keys and of
/// both sides of a foreign key included, and 50,000 relationships), so the backend never
/// refuses a schema the tab would draw, and refuses first, with the precise reason, one it
/// would not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphLimits {
    /// Tables, counted before any column is read.
    pub tables: usize,
    /// Columns of all tables together (a view's are not columns of the graph).
    pub columns: usize,
    /// Columns of primary and unique keys, all tables together.
    pub key_columns: usize,
    /// Foreign keys.
    pub links: usize,
    /// Columns of foreign keys (the tab counts each one twice: both sides).
    pub link_columns: usize,
    /// Bytes of text (names, types, actions, notes) the read holds at once, every copy
    /// counted before it is made ([`GraphRead::charge`]): a server or a file can repeat a
    /// long name in every key and link.
    pub name_bytes: usize,
    /// The whole read: no statement starts past it, and the server stops each statement
    /// at it (or at the session's own limit when that is smaller).
    pub time: Duration,
}

impl GraphLimits {
    pub const DEFAULT: GraphLimits = GraphLimits {
        tables: MAX_GRAPH_TABLES,
        columns: 200_000,
        key_columns: 200_000,
        links: 50_000,
        link_columns: 100_000,
        name_bytes: 32 << 20,
        time: Duration::from_secs(30),
    };

    /// The bound of `cap`.
    pub fn of(&self, cap: GraphCap) -> usize {
        match cap {
            GraphCap::Tables => self.tables,
            GraphCap::Columns => self.columns,
            GraphCap::KeyColumns => self.key_columns,
            GraphCap::Links => self.links,
            GraphCap::LinkColumns => self.link_columns,
            GraphCap::NameBytes => self.name_bytes,
        }
    }

    /// The row limit a statement gets to tell `max` rows from more: `max + 1`.
    pub fn rows_past(max: usize) -> u64 {
        u64::try_from(max).unwrap_or(u64::MAX).saturating_add(1)
    }
}

/// What a read counts against its [`GraphLimits`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphCap {
    Tables,
    Columns,
    KeyColumns,
    Links,
    LinkColumns,
    NameBytes,
}

impl GraphCap {
    pub const ALL: [GraphCap; 6] = [
        GraphCap::Tables,
        GraphCap::Columns,
        GraphCap::KeyColumns,
        GraphCap::Links,
        GraphCap::LinkColumns,
        GraphCap::NameBytes,
    ];

    /// How the refusal names it ([`too_large`]).
    pub fn words(self) -> &'static str {
        match self {
            GraphCap::Tables => "tables",
            GraphCap::Columns => "columns",
            GraphCap::KeyColumns => "key columns",
            GraphCap::Links => "foreign keys",
            GraphCap::LinkColumns => "foreign key columns",
            GraphCap::NameBytes => "bytes of names",
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// A schema past one of its limits (every engine, every cap): `Invalid`, naming the cap
/// and never a name read (a name may be of any length).
pub fn too_large(schema: &str, cap: GraphCap, max: usize) -> AppError {
    AppError::new(
        ErrorKind::Invalid,
        format!(
            "schema {schema} has more than {max} {}; diagrams show up to {max}",
            cap.words()
        ),
    )
}

/// The read went past its time limit, wherever that was noticed (this side's deadline, a
/// server's statement limit, the session's own stricter one): `Query`, not `Cancelled`.
pub fn timed_out(schema: &str) -> AppError {
    AppError::new(
        ErrorKind::Query,
        format!("reading schema {schema} timed out"),
    )
}

/// The server stopped the read without saying why (PostgreSQL: a statement of the read's
/// transaction met an aborted transaction whose error did not reach this side).
pub fn interrupted(schema: &str) -> AppError {
    AppError::new(
        ErrorKind::Query,
        format!("reading schema {schema} was interrupted by the server; try again"),
    )
}

pub fn schema_not_found(schema: &str) -> AppError {
    AppError::new(ErrorKind::NotFound, format!("schema {schema} not found"))
}

/// `schema_graph(None)` on a session that has no default schema (PostgreSQL: none of its
/// `search_path` is usable; MySQL / MariaDB: no database selected).
pub fn no_default_schema() -> AppError {
    AppError::new(ErrorKind::NotFound, "no default schema on this session")
}

/// One read under way: its limits, its deadline, and what it has used of them. A reader
/// creates it when the call starts ([`GraphRead::new`]), checks the time before each
/// statement, counts what it reads, and charges every text it keeps; the
/// [`GraphBuilder`] charges the copies it makes itself.
#[derive(Debug)]
pub struct GraphRead {
    limits: GraphLimits,
    deadline: Instant,
    schema: String,
    /// Used of each cap, by [`GraphCap::index`].
    used: [usize; 6],
}

impl GraphRead {
    /// A read starting now. Its messages name `schema` once [`Self::set_schema`] gave it.
    pub fn new(limits: GraphLimits) -> Self {
        let now = Instant::now();
        Self {
            limits,
            deadline: now.checked_add(limits.time).unwrap_or(now),
            schema: String::new(),
            used: [0; 6],
        }
    }

    pub fn limits(&self) -> &GraphLimits {
        &self.limits
    }

    /// The read starts over (nothing used, no schema yet), with the same deadline.
    pub fn restart(&mut self) {
        self.schema.clear();
        self.used = [0; 6];
    }

    /// The schema the read resolved (the one its refusals name).
    pub fn set_schema(&mut self, schema: &str) {
        self.schema = schema.to_string();
    }

    pub fn schema(&self) -> &str {
        &self.schema
    }

    /// Called before each statement of the read (SQLite: also at each row): [`timed_out`]
    /// once the read's time is over.
    pub fn check_time(&self) -> AppResult<()> {
        if Instant::now() >= self.deadline {
            return Err(timed_out(&self.schema));
        }
        Ok(())
    }

    /// Adds `n` to what the read used of `cap`; past its bound, [`too_large`] and nothing
    /// is added.
    pub fn count(&mut self, cap: GraphCap, n: usize) -> AppResult<()> {
        let max = self.limits.of(cap);
        let used = &mut self.used[cap.index()];
        match used.checked_add(n) {
            Some(total) if total <= max => {
                *used = total;
                Ok(())
            }
            _ => Err(too_large(&self.schema, cap, max)),
        }
    }

    /// The table count a reader's first statement found (stopped at `tables + 1`).
    pub fn count_tables(&mut self, n: u64) -> AppResult<()> {
        self.count(GraphCap::Tables, usize::try_from(n).unwrap_or(usize::MAX))
    }

    /// Charges `bytes` of text BEFORE it is kept or copied: what the read holds never
    /// passes [`GraphLimits::name_bytes`], whatever the server or the file repeats.
    pub fn charge(&mut self, bytes: usize) -> AppResult<()> {
        self.count(GraphCap::NameBytes, bytes)
    }

    /// An owned copy of `text`, charged first.
    pub fn keep(&mut self, text: &str) -> AppResult<String> {
        self.charge(text.len())?;
        Ok(text.to_string())
    }

    /// Bytes of text charged so far.
    pub fn name_bytes(&self) -> usize {
        self.used[GraphCap::NameBytes.index()]
    }

    /// What the read used of `cap` so far.
    pub fn used(&self, cap: GraphCap) -> usize {
        self.used[cap.index()]
    }
}

/// Bytes of `names` together.
pub fn text_bytes(names: &[String]) -> usize {
    names.iter().map(String::len).sum()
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

/// Assembles a [`SchemaGraph`] from the rows a driver reads, in any order between tables,
/// within the budget of its [`GraphRead`]. Text handed over by value (a column, a key's
/// columns, a link, a note) is the caller's: charged by the caller when it was read. The
/// builder charges every copy it makes itself, before making it: its own copy of each
/// table name, the table name it keeps with each key and the key spelled again as the
/// table does, a link name it has to make up, and the primary key copied into a reference
/// written without columns. (Respelling a name in another ASCII case replaces it by one of
/// the same length: nothing more is held.)
pub struct GraphBuilder<'r> {
    read: &'r mut GraphRead,
    schema: String,
    fold_case: bool,
    tables: BTreeMap<String, TableRows>,
    keys: Vec<(String, bool, Vec<String>)>,
    links: Vec<GraphLink>,
    notes: Vec<GraphNote>,
}

impl<'r> GraphBuilder<'r> {
    /// The graph of the schema `read` names. `fold_case`: the engine compares identifiers
    /// without ASCII case (SQLite, MySQL with `lower_case_table_names`), so a reference
    /// written in another case still resolves.
    pub fn new(read: &'r mut GraphRead, fold_case: bool) -> Self {
        Self {
            schema: read.schema().to_string(),
            read,
            fold_case,
            tables: BTreeMap::new(),
            keys: Vec::new(),
            links: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// The read this graph belongs to: its time, its counts, its budget.
    pub fn read(&mut self) -> &mut GraphRead {
        &mut *self.read
    }

    /// The rows of `name`, declared (and its name copied, charged) if new.
    fn rows_of(&mut self, name: &str) -> AppResult<&mut TableRows> {
        if !self.tables.contains_key(name) {
            self.read.charge(name.len())?;
            self.tables.insert(name.to_string(), TableRows::default());
        }
        Ok(self.tables.get_mut(name).expect("declared above"))
    }

    /// Declares a table (again: no effect), with or without columns.
    pub fn table(&mut self, name: &str) -> AppResult<()> {
        self.rows_of(name).map(|_| ())
    }

    /// Adds a column to `table` (declared if needed); call order = definition order. A type
    /// longer than [`MAX_TYPE_CHARS`] characters is cut there and ends with `…`.
    pub fn column(&mut self, table: &str, mut c: GraphColumn) -> AppResult<()> {
        if let Some((at, _)) = c.type_name.char_indices().nth(MAX_TYPE_CHARS) {
            let cut = at + '…'.len_utf8();
            self.read.charge(cut.saturating_sub(c.type_name.len()))?;
            c.type_name = format!("{}…", &c.type_name[..at]);
        }
        self.rows_of(table)?.columns.push(c);
        Ok(())
    }

    /// A primary or unique key of `table`; checked by [`Self::finish`] (a key never
    /// declares its table).
    pub fn key(&mut self, table: &str, primary: bool, columns: Vec<String>) -> AppResult<()> {
        // The table's name kept with the key, and the key spelled again by `finish`.
        self.read.charge(table.len() + text_bytes(&columns))?;
        self.keys.push((table.to_string(), primary, columns));
        Ok(())
    }

    /// A foreign key of a table of the graph. One without a name gets
    /// `<table>_<columns>_fkey`, like `table_info` on SQLite.
    pub fn link(&mut self, mut l: GraphLink) -> AppResult<()> {
        if l.name.is_empty() {
            let len =
                l.table.len() + 1 + text_bytes(&l.columns) + l.columns.len().saturating_sub(1) + 5;
            self.read.charge(len)?;
            l.name = format!("{}_{}_fkey", l.table, l.columns.join("_"));
        }
        self.links.push(l);
        Ok(())
    }

    pub fn note(&mut self, n: GraphNote) {
        self.notes.push(n);
    }

    /// The graph: tables by name; keys naming an unknown column, empty or repeated
    /// (same columns in any order, or the primary key again) left out; links of unknown
    /// tables left out, the others resolved (see [`resolve_link`]) and sorted.
    pub fn finish(self) -> AppResult<SchemaGraph> {
        let GraphBuilder {
            read,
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
        drop(keys);
        let mut out = Vec::with_capacity(links.len());
        for l in links {
            if let Some(l) = resolve_link(read, &schema, fold_case, &tables, l)? {
                out.push(l);
            }
        }
        out.sort_by(|a, b| a.table.cmp(&b.table).then_with(|| a.name.cmp(&b.name)));
        Ok(SchemaGraph {
            schema,
            tables,
            links: out,
            notes,
        })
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
/// `ref_columns` (SQLite `REFERENCES p`) become that table's primary key, a copy charged
/// to `read` first. With `fold_case`, column names are spelled as their table does.
fn resolve_link(
    read: &mut GraphRead,
    schema: &str,
    fold_case: bool,
    tables: &[GraphTable],
    mut l: GraphLink,
) -> AppResult<Option<GraphLink>> {
    let Some(from) = tables
        .binary_search_by(|t| t.name.as_str().cmp(&l.table))
        .ok()
        .map(|i| &tables[i])
    else {
        return Ok(None);
    };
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
            read.charge(text_bytes(&to.primary_key))?;
            l.ref_columns = to.primary_key.clone();
        } else if fold_case {
            respell(to, &mut l.ref_columns);
        }
    }
    Ok(Some(l))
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

    /// A read of schema `schema` under the ordinary limits.
    fn read_of(schema: &str) -> GraphRead {
        let mut r = GraphRead::new(GraphLimits::DEFAULT);
        r.set_schema(schema);
        r
    }

    fn with_tables<'r>(
        read: &'r mut GraphRead,
        fold_case: bool,
        tables: &[(&str, &[&str])],
    ) -> GraphBuilder<'r> {
        let mut b = GraphBuilder::new(read, fold_case);
        for (t, cols) in tables {
            b.table(t).unwrap();
            for c in *cols {
                b.column(t, col(c)).unwrap();
            }
        }
        b
    }

    fn table<'a>(g: &'a SchemaGraph, name: &str) -> &'a GraphTable {
        g.tables.iter().find(|t| t.name == name).unwrap()
    }

    #[test]
    fn builder_keeps_definition_order_and_sorts_tables() {
        let mut r = read_of("public");
        let mut b = GraphBuilder::new(&mut r, false);
        b.table("b").unwrap();
        b.column("b", col("z")).unwrap();
        b.column("b", col("a")).unwrap();
        b.column("é", col("x")).unwrap();
        b.table("B").unwrap();
        b.table("a").unwrap();
        b.column("b", col("m")).unwrap();
        b.table("b").unwrap();
        let g = b.finish().unwrap();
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
        let mut r = read_of("s");
        let mut b = with_tables(&mut r, false, &[("t", &["id", "a", "b"])]);
        // A unique key repeating the primary key, read before it.
        b.key("t", false, v(&["id"])).unwrap();
        b.key("t", true, v(&["id"])).unwrap();
        // A second primary key is ignored.
        b.key("t", true, v(&["a"])).unwrap();
        // A part in an expression has no column name the table knows.
        b.key("t", false, v(&["a", "lower(b)"])).unwrap();
        b.key("t", false, v(&[])).unwrap();
        b.key("t", false, v(&["b", "a"])).unwrap();
        // The same columns in another order.
        b.key("t", false, v(&["a", "b"])).unwrap();
        b.key("t", false, v(&["B"])).unwrap();
        b.key("ghost", true, v(&["id"])).unwrap();
        let g = b.finish().unwrap();
        assert_eq!(g.tables.len(), 1, "a key never declares a table");
        let t = table(&g, "t");
        assert_eq!(t.primary_key, ["id"]);
        assert_eq!(t.unique_keys, [v(&["b", "a"])]);

        // A key naming a column in another case counts only with `fold_case`, as spelt
        // by the table.
        let mut r = read_of("s");
        let mut b = with_tables(&mut r, true, &[("t", &["id", "Code"])]);
        b.key("t", true, v(&["ID"])).unwrap();
        b.key("t", false, v(&["code"])).unwrap();
        let g = b.finish().unwrap();
        assert_eq!(table(&g, "t").primary_key, ["id"]);
        assert_eq!(table(&g, "t").unique_keys, [v(&["Code"])]);
    }

    #[test]
    fn implicit_ref_columns_take_the_primary_key() {
        let mut r = read_of("s");
        let mut b = with_tables(
            &mut r,
            true,
            &[
                ("p", &["a", "b", "c"]),
                ("c", &["x", "y"]),
                ("nopk", &["n"]),
            ],
        );
        b.key("p", true, v(&["b", "a"])).unwrap();
        b.link(link("c", &["x", "y"], "p", &[])).unwrap();
        b.link(link("c", &["y"], "missing", &[])).unwrap();
        b.link(link("c", &["x"], "nopk", &[])).unwrap();
        let g = b.finish().unwrap();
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
            let mut r = read_of("s");
            let mut b = with_tables(
                &mut r,
                fold_case,
                &[("Orders", &["id"]), ("orders", &["id"]), ("c", &["o"])],
            );
            b.link(link("c", &["o"], "orders", &["id"])).unwrap();
            b.link(link("c", &["o"], "Orders", &["id"])).unwrap();
            let g = b.finish().unwrap();
            let mut refs: Vec<&str> = g.links.iter().map(|l| l.ref_table.as_str()).collect();
            refs.sort();
            assert_eq!(refs, ["Orders", "orders"], "fold_case {fold_case}");
        }

        // Only `Orders`: linked to it with `fold_case`, left as written without.
        let only = |fold_case: bool| {
            let mut r = read_of("s");
            let mut b = with_tables(
                &mut r,
                fold_case,
                &[("Orders", &["Id"]), ("c", &["order_id"])],
            );
            let mut l = link("c", &["ORDER_ID"], "orders", &["id"]);
            l.ref_schema = Some("s".into());
            b.link(l).unwrap();
            // In another schema: never folded.
            let mut other = link("c", &["order_id"], "orders", &["id"]);
            other.ref_schema = Some("x".into());
            b.link(other).unwrap();
            b.finish().unwrap()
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
        let mut r = read_of("s");
        let mut b = with_tables(
            &mut r,
            true,
            &[("ORDERS", &["id"]), ("Orders", &["id"]), ("c", &["o"])],
        );
        b.link(link("c", &["o"], "orders", &["id"])).unwrap();
        assert_eq!(b.finish().unwrap().links[0].ref_table, "orders");
    }

    #[test]
    fn links_of_unknown_tables_are_dropped_and_names_filled() {
        let mut r = read_of("s");
        let mut b = with_tables(
            &mut r,
            false,
            &[("a", &["id", "b_id", "c_id"]), ("b", &["id"])],
        );
        b.link(link("ghost", &["x"], "a", &["id"])).unwrap();
        let mut named = link("b", &["id"], "a", &["id"]);
        named.name = "zz".into();
        b.link(named).unwrap();
        b.link(link("a", &["b_id", "c_id"], "b", &["id", "id"]))
            .unwrap();
        let mut first = link("a", &["b_id"], "b", &["id"]);
        first.name = "a_0".into();
        b.link(first).unwrap();
        let g = b.finish().unwrap();
        let keys: Vec<(&str, &str)> = g
            .links
            .iter()
            .map(|l| (l.table.as_str(), l.name.as_str()))
            .collect();
        assert_eq!(keys, [("a", "a_0"), ("a", "a_b_id_c_id_fkey"), ("b", "zz")]);
    }

    /// The one set of numbers every reader gets, and each refusal's exact words.
    #[test]
    fn limits_and_refusals_are_shared() {
        let d = GraphLimits::DEFAULT;
        assert_eq!(
            GraphCap::ALL.map(|c| d.of(c)),
            [2000, 200_000, 200_000, 50_000, 100_000, 32 << 20]
        );
        assert_eq!(d.time, Duration::from_secs(30));
        assert_eq!(GraphLimits::rows_past(2000), 2001);
        assert_eq!(GraphLimits::rows_past(usize::MAX), u64::MAX);
        let words: Vec<String> = GraphCap::ALL
            .iter()
            .map(|&c| too_large("s", c, 7).message)
            .collect();
        assert_eq!(
            words,
            [
                "schema s has more than 7 tables; diagrams show up to 7",
                "schema s has more than 7 columns; diagrams show up to 7",
                "schema s has more than 7 key columns; diagrams show up to 7",
                "schema s has more than 7 foreign keys; diagrams show up to 7",
                "schema s has more than 7 foreign key columns; diagrams show up to 7",
                "schema s has more than 7 bytes of names; diagrams show up to 7",
            ]
        );
        assert!(
            GraphCap::ALL
                .iter()
                .all(|&c| too_large("s", c, 1).kind == ErrorKind::Invalid)
        );
        let e = timed_out("s");
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Query, "reading schema s timed out")
        );
        let e = interrupted("s");
        assert_eq!(e.kind, ErrorKind::Query);
        assert_eq!(
            e.message,
            "reading schema s was interrupted by the server; try again"
        );
        let e = schema_not_found("we\"ird");
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::NotFound, "schema we\"ird not found")
        );
        let e = no_default_schema();
        assert_eq!(e.kind, ErrorKind::NotFound);
    }

    /// At a cap passes, one more is refused and adds nothing; each cap counts on its own.
    #[test]
    fn a_read_counts_each_cap_up_to_its_bound() {
        let limits = GraphLimits {
            tables: 3,
            columns: 4,
            key_columns: 2,
            links: 1,
            link_columns: 2,
            name_bytes: 10,
            ..GraphLimits::DEFAULT
        };
        let mut r = GraphRead::new(limits);
        r.set_schema("s");
        assert!(r.count_tables(3).is_ok());
        let e = GraphRead::new(limits).count_tables(4).unwrap_err();
        assert_eq!(
            e.message,
            "schema  has more than 3 tables; diagrams show up to 3"
        );
        r.count(GraphCap::Columns, 3).unwrap();
        r.count(GraphCap::Columns, 1).unwrap();
        let e = r.count(GraphCap::Columns, 1).unwrap_err();
        assert_eq!(
            e.message,
            "schema s has more than 4 columns; diagrams show up to 4"
        );
        assert_eq!(r.used(GraphCap::Columns), 4);
        r.count(GraphCap::Links, 1).unwrap();
        assert!(r.count(GraphCap::Links, 1).is_err());
        r.count(GraphCap::LinkColumns, 2).unwrap();
        assert!(r.count(GraphCap::KeyColumns, 3).is_err());
        assert_eq!(r.keep("abcdefghij").unwrap(), "abcdefghij");
        assert_eq!(r.name_bytes(), 10);
        let e = r.charge(1).unwrap_err();
        assert_eq!(
            e.message,
            "schema s has more than 10 bytes of names; diagrams show up to 10"
        );
        assert_eq!(r.name_bytes(), 10);
        assert!(r.charge(usize::MAX).is_err());
        assert!(r.charge(0).is_ok());
    }

    #[test]
    fn a_read_stops_at_its_deadline() {
        let mut r = GraphRead::new(GraphLimits {
            time: Duration::ZERO,
            ..GraphLimits::DEFAULT
        });
        r.set_schema("s");
        let e = r.check_time().unwrap_err();
        assert_eq!(e.message, "reading schema s timed out");
        assert!(GraphRead::new(GraphLimits::DEFAULT).check_time().is_ok());
        // A limit too large for the clock is no limit, not a panic.
        let r = GraphRead::new(GraphLimits {
            time: Duration::MAX,
            ..GraphLimits::DEFAULT
        });
        let _ = r.check_time();
    }

    /// A read run again (#686) starts from nothing used, under its first deadline.
    #[test]
    fn a_restarted_read_keeps_its_deadline() {
        let mut r = GraphRead::new(GraphLimits {
            time: Duration::ZERO,
            ..GraphLimits::DEFAULT
        });
        r.set_schema("s");
        r.count(GraphCap::Tables, 2).unwrap();
        r.restart();
        assert_eq!(r.used(GraphCap::Tables), 0);
        assert_eq!(r.schema(), "");
        assert!(r.check_time().is_err());
    }

    /// Every copy the builder makes is charged before it is made: what the graph holds
    /// never passes the budget, and exactly the charge is the budget that suffices.
    #[test]
    fn the_builder_charges_its_own_copies() {
        let build = |limits: GraphLimits| -> (AppResult<SchemaGraph>, usize) {
            let mut r = GraphRead::new(limits);
            r.set_schema("s");
            let g = (|| {
                let mut b = GraphBuilder::new(&mut r, true);
                b.table("parent")?;
                b.column("parent", col("id"))?;
                b.column("child", col("pid"))?;
                b.column(
                    "child",
                    GraphColumn {
                        name: "e".into(),
                        type_name: "x".repeat(MAX_TYPE_CHARS) + "yz",
                        nullable: true,
                    },
                )?;
                b.key("parent", true, v(&["id"]))?;
                b.key("child", false, v(&["pid"]))?;
                // No name, no referenced columns: both made up by the builder.
                b.link(link("child", &["pid"], "PARENT", &[]))?;
                b.finish()
            })();
            (g, r.name_bytes())
        };
        let (g, charged) = build(GraphLimits::DEFAULT);
        let g = g.unwrap();
        let l = &g.links[0];
        assert_eq!(
            (l.name.as_str(), l.ref_table.as_str()),
            ("child_pid_fkey", "parent")
        );
        assert_eq!(l.ref_columns, ["id"]);
        let e = &table(&g, "child").columns[1];
        assert_eq!(e.type_name, "x".repeat(MAX_TYPE_CHARS) + "…");
        // Table names (2), the key copies (2 × (table + column)), the made-up name, the
        // copied key, and the 1 byte the ellipsis adds to the cut type.
        assert_eq!(charged, 6 + 5 + (6 + 2) + (5 + 3) + 14 + 2 + 1);
        let fits = GraphLimits {
            name_bytes: charged,
            ..GraphLimits::DEFAULT
        };
        let (again, same) = build(fits);
        assert_eq!((again.unwrap(), same), (g, charged));
        let short = GraphLimits {
            name_bytes: charged - 1,
            ..GraphLimits::DEFAULT
        };
        let (refused, held) = build(short);
        assert_eq!(refused.unwrap_err().kind, ErrorKind::Invalid);
        assert!(held < charged);
    }

    /// The only path that takes limits other than [`GraphLimits::DEFAULT`]
    /// (`Session::schema_graph_limited`) is compiled for this crate's own tests only: the
    /// feature that opens it is off by default and turned on by the crate's dev-dependency
    /// on itself, which a release build (`cargo build --release`, `tauri build`) never reads.
    #[test]
    fn the_test_hook_never_reaches_a_release_build() {
        let manifest = include_str!("../../Cargo.toml");
        let features = manifest
            .split("\n[")
            .find(|s| s.starts_with("features]"))
            .expect("a [features] table");
        assert!(features.contains("\ntest-hooks = []\n"), "{features}");
        assert!(!features.contains("default"), "{features}");
        let dev = manifest
            .split("\n[")
            .find(|s| s.starts_with("dev-dependencies]"))
            .expect("a [dev-dependencies] table");
        assert!(
            dev.contains("\ntablemax = { path = \".\", features = [\"test-hooks\"] }\n"),
            "{dev}"
        );
        for table in manifest
            .split("\n[")
            .filter(|s| !s.starts_with("dev-dependencies]"))
        {
            assert!(
                !table.contains("\"test-hooks\"") || table.starts_with("features]"),
                "test-hooks enabled outside the dev-dependencies: {table}"
            );
        }
    }

    #[test]
    fn graph_serde_shape() {
        let mut r = read_of("public");
        let mut b = GraphBuilder::new(&mut r, false);
        b.column("t", col("id")).unwrap();
        b.key("t", true, v(&["id"])).unwrap();
        b.table("vt").unwrap();
        let mut l = link("t", &["id"], "t", &["id"]);
        l.name = "t_self".into();
        b.link(l).unwrap();
        let mut out = link("t", &["id"], "p", &["id"]);
        out.name = "t_out".into();
        out.ref_schema = Some("other".into());
        b.link(out).unwrap();
        b.note(GraphNote::ColumnsUnreadable {
            table: "vt".into(),
            message: "no such module: m".into(),
        });
        let g = b.finish().unwrap();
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
