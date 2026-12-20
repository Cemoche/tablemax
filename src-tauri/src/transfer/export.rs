//! File export (plan `2026-12-08-tablemax-import-export-01.md`, Task 7): a table or view, a
//! filtered grid, the page the grid shows, or selected rows read again by key, written as
//! CSV, JSON or SQL `INSERT`s ([`formats`]) to the file the user chose in the native save
//! dialog ([`super::dialog`]).
//!
//! What is read is built here from structured input, never from SQL text: the statements
//! of `query::build_export` and `query::build_rows_by_keys` (identifiers quoted by the
//! dialect, every value bound). The grid's "Raw SQL" filter is the one piece of user SQL,
//! exactly as on the grid, and `Session::stream_rows` refuses any statement the safe-mode
//! classifier does not call a plain read before running it.
//!
//! [`check`] refuses all it can before the dialog opens: an unsupported connection, an
//! unknown table or column, a filter the grid would refuse, keys that cannot find their
//! rows, options the writers cannot honour (a delimiter the import could not read back, an
//! INSERT naming a column twice, a name the dialect cannot quote). [`start_export`] then
//! registers a job ([`super::jobs`]), creates the part file ([`FileSink`]) and opens the
//! job's own connection (`SessionManager::open_job_session`, never the browse connection).
//! The job's task reads in one read-only transaction, a snapshot (PostgreSQL `REPEATABLE
//! READ, READ ONLY`; MySQL / MariaDB `WITH CONSISTENT SNAPSHOT, READ ONLY`; SQLite a
//! deferred transaction under `query_only`): no lock beyond a plain `SELECT`'s. Rows come
//! through `stream_rows` into the writers and leave in chunks of about `CHUNK_BYTES`;
//! every channel on the way is bounded, so a slow disk slows the read on the server
//! instead of filling memory. The job always ends its transaction (`ROLLBACK`) and closes
//! its connection, whatever happened.
//!
//! The file is committed (moved to the chosen name) only once every row was written. Any
//! error of a writer, of the stream or of the file, and any cancel (`transfer_cancel`,
//! workspace close or reconnect, app exit), abandons it (`FileSink::abort`): no file
//! appears under the chosen name and the part file is removed. The task sends exactly one
//! final event, even when it panics or is dropped ([`FinalEvent`]).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use tokio::sync::mpsc;

use super::dialog::SaveKind;
use super::file::{CHUNK_BYTES, FileSink};
use super::formats::{
    self, CsvEncoder, CsvOptions, InsertWriter, JsonArrayWriter, LineBreak, MAX_ROWS_PER_STATEMENT,
};
use super::jobs::{Job, JobGuard, JobKind, TOO_MANY_JOBS, Throttle};
use super::{EventSink, MAX_JOBS_PER_WORKSPACE, TransferEvent, TransferStart};
use crate::driver::dml::RowKey;
use crate::driver::meta::TableInfo;
use crate::driver::readonly::MYSQL_ROLLBACK;
use crate::driver::sql::{qualified, quote_ident};
use crate::driver::query::{self, Filter, FilterCombine, Statement};
use crate::driver::{
    AnySession, ByteBudget, Canceller, Dialect, Held, ObjectKind, ObjectRef, PageRequest, RowBatch,
    RowSender, STREAM_IN_FLIGHT_BYTES, STREAM_QUEUE, Session, SortDir, StatementOutcome,
};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::manager::{CANCEL_RESEND_INTERVAL, CLOSE_TIMEOUT, SessionManager};
use crate::safety::{self, StatementClass};
use crate::value::CellValue;

/// Longest text a CSV export may write for NULL.
pub const MAX_NULL_TEXT_CHARS: usize = 64;
/// Longest error message an export reports: a database error may quote a value.
const MAX_MESSAGE_CHARS: usize = 1000;
/// How often a job waiting on its stream or on its file looks at its cancel flag.
pub(super) const CANCEL_POLL: Duration = CANCEL_RESEND_INTERVAL;
/// What a failed job whose task panicked or was dropped reports.
pub const STOPPED_UNEXPECTEDLY: &str = "the export stopped unexpectedly";
/// SQL with DROP TABLE or CREATE TABLE of a view: replayed, its INSERTs would write into the
/// view's base tables.
pub const VIEW_STRUCTURE: &str =
    "DROP TABLE and CREATE TABLE cannot be written for a view: export its rows only, into a table you name";
/// SQL INSERTs of a view's rows with no table named: replayed, they would write into the
/// view's base tables.
pub const VIEW_TARGET: &str =
    "the INSERTs of a view's rows need the name of the table they go into";
/// CREATE TABLE of a PostgreSQL table whose column takes its default from a sequence
/// (`serial`, `nextval`): the file would name a sequence it does not create.
pub const SEQUENCE_DDL: &str =
    "CREATE TABLE cannot be written for this table: a column takes its default from a sequence (serial), which the file would not create; export the rows only";
/// SQL with DROP TABLE but no CREATE TABLE: replayed, it drops the table and every INSERT
/// after it fails.
pub const DROP_WITHOUT_CREATE: &str =
    "DROP TABLE is written only with CREATE TABLE: without it the file would drop the table its rows go into";
/// SQL export whose every chosen column is generated: nothing to insert.
pub const ONLY_GENERATED: &str =
    "every chosen column is generated by the database: an INSERT has nothing to write";

/// The export of a result whose statement is not a read: it would be run again.
pub const RESULT_NOT_A_READ: &str =
    "only a read statement can be exported: it is run again";
/// The export of a result whose statement is not one the tab's last run ran.
pub const RESULT_NOT_RAN: &str =
    "this statement is not one the tab ran last: run it again, then export its result";
/// The export of a result on MySQL / MariaDB while the tab's transaction is open: stopping
/// the stream would close the connection and roll that transaction back unseen.
/// Also with autocommit off (any statement opens one) and when the server does not say.
pub const RESULT_IN_TRANSACTION: &str =
    "commit or roll back this tab's transaction first (with autocommit off, turn it back on)";
/// SQL INSERTs of a query result with no table named.
pub const RESULT_TABLE_NEEDED: &str = "a table name is needed for SQL INSERT";
/// SQL with DROP TABLE or CREATE TABLE of a query result: it has no table definition.
pub const RESULT_STRUCTURE: &str =
    "DROP TABLE and CREATE TABLE cannot be written for a query result: export its rows only";

// ---------------------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------------------

/// An export as the export window asks for it (`export_start`). No path: the file is
/// chosen in the save dialog Rust opens. Unknown fields are refused, at every level.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportRequest {
    pub source: ExportSource,
    pub format: ExportFormat,
}

/// What is exported. `columns`: the exported columns by name, in the file's order; empty =
/// every column, in definition order.
#[derive(Debug, Clone, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ExportSource {
    /// Every row of a table or view, through the grid's filters (joined by `combine`) and
    /// in the grid's order (`sort`, then the row key).
    Table {
        #[serde(deserialize_with = "strict::object")]
        object: ObjectRef,
        columns: Vec<String>,
        #[serde(default, deserialize_with = "strict::filters")]
        filters: Vec<Filter>,
        #[serde(default)]
        combine: FilterCombine,
        #[serde(default)]
        sort: Option<(String, SortDir)>,
    },
    /// Exactly the page the grid shows (filters, order, limit, offset).
    Page {
        #[serde(deserialize_with = "strict::page")]
        request: PageRequest,
        columns: Vec<String>,
    },
    /// The selected rows, read again by their row key (at most `query::MAX_EXPORT_KEYS`).
    Rows {
        #[serde(deserialize_with = "strict::object")]
        object: ObjectRef,
        columns: Vec<String>,
        keys: Vec<RowKey>,
    },
    /// The whole result of a statement a SQL tab ran, run again on the tab's own session
    /// (`session_id`), in its batch slot. `sql`: the statement as the tab wrote it (without
    /// the automatic LIMIT); it must be one the session's last batch ran ([`ran_by_tab`])
    /// and a read ([`RESULT_NOT_A_READ`]). `columns`: the exported columns by position in
    /// the result, in the file's order; empty = every column.
    SqlResult {
        session_id: String,
        sql: String,
        columns: Vec<usize>,
    },
}

/// How the rows are written ([`formats`]).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ExportFormat {
    /// `delimiter`: [`formats::check_delimiter`]; `null_text`: at most
    /// [`MAX_NULL_TEXT_CHARS`] characters.
    Csv {
        delimiter: char,
        header: bool,
        null_text: String,
        line_break: LineBreak,
        bom: bool,
    },
    Json {},
    /// `table`: the table the `INSERT`s name, when not the exported one;
    /// `rows_per_statement`: 1 to [`MAX_ROWS_PER_STATEMENT`]; `create_table`: the exported
    /// object's own DDL first (so not with another `table`).
    Sql {
        #[serde(default, deserialize_with = "strict::opt_object")]
        table: Option<ObjectRef>,
        rows_per_statement: u32,
        drop_table: bool,
        create_table: bool,
    },
}

/// The shared grid types a request holds, read with unknown fields refused (they accept
/// them elsewhere, for older frontends).
pub(super) mod strict {
    use serde::{Deserialize, Deserializer};

    use crate::driver::query::{Filter, FilterCombine, FilterOp};
    use crate::driver::{ObjectRef, PageRequest, SortDir};

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Object {
        #[serde(default)]
        schema: Option<String>,
        name: String,
    }

    impl From<Object> for ObjectRef {
        fn from(o: Object) -> Self {
            ObjectRef {
                schema: o.schema,
                name: o.name,
            }
        }
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct StrictFilter {
        #[serde(default)]
        column: Option<String>,
        op: FilterOp,
        values: Vec<String>,
    }

    impl From<StrictFilter> for Filter {
        fn from(f: StrictFilter) -> Self {
            Filter {
                column: f.column,
                op: f.op,
                values: f.values,
            }
        }
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Page {
        object: Object,
        limit: u32,
        offset: u64,
        #[serde(default)]
        sort: Option<(String, SortDir)>,
        #[serde(default)]
        filters: Vec<StrictFilter>,
        #[serde(default)]
        combine: FilterCombine,
    }

    pub fn object<'de, D: Deserializer<'de>>(d: D) -> Result<ObjectRef, D::Error> {
        Object::deserialize(d).map(Into::into)
    }

    pub fn opt_object<'de, D: Deserializer<'de>>(d: D) -> Result<Option<ObjectRef>, D::Error> {
        Ok(Option::<Object>::deserialize(d)?.map(Into::into))
    }

    pub fn filters<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Filter>, D::Error> {
        Ok(Vec::<StrictFilter>::deserialize(d)?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub fn page<'de, D: Deserializer<'de>>(d: D) -> Result<PageRequest, D::Error> {
        let p = Page::deserialize(d)?;
        Ok(PageRequest {
            object: p.object.into(),
            limit: p.limit,
            offset: p.offset,
            sort: p.sort,
            filters: p.filters.into_iter().map(Into::into).collect(),
            combine: p.combine,
        })
    }
}

// ---------------------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------------------

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

pub(super) fn cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "export cancelled")
}

/// The dialect of a connection the export can read (`Session::stream_rows`): PostgreSQL,
/// MySQL / MariaDB, SQLite, ClickHouse. Anything else is `Invalid`, before any dialog or
/// file.
fn exportable(browse: &AnySession) -> AppResult<Dialect> {
    match browse {
        AnySession::Sql(s) => exportable_dialect(s.dialect()),
        AnySession::Documents(_) | AnySession::KeyValue(_) => Err(invalid(
            "export is not supported yet by this connection",
        )),
    }
}

/// [`exportable`] for a SQL session's dialect.
fn exportable_dialect(d: Dialect) -> AppResult<Dialect> {
    match d {
        Dialect::Postgres | Dialect::MySql | Dialect::Sqlite | Dialect::ClickHouse => Ok(d),
        Dialect::SqlServer => Err(invalid("export is not supported yet on SQL Server")),
    }
}

/// The export of a SQL tab's result runs the tab's statement again on the job's own
/// connection: not yet on ClickHouse (its tab runs in a server session the job's connection
/// does not share).
const RESULT_CLICKHOUSE: &str = "exporting a query result is not supported yet on ClickHouse";

/// A name the dialect can quote as an identifier: not empty, no NUL (no engine has one in
/// a name, and it would end the statement for some tools), and on MySQL / MariaDB no
/// character outside the Basic Multilingual Plane (their identifiers cannot hold one).
fn quotable(d: Dialect, what: &str, name: &str) -> AppResult<()> {
    if name.is_empty() {
        return Err(invalid(format!("the {what} name is empty")));
    }
    if name.contains('\0') {
        return Err(invalid(format!(
            "the {what} name holds a NUL character, which no SQL name can hold"
        )));
    }
    if d == Dialect::MySql && name.chars().any(|c| c > '\u{FFFF}') {
        return Err(invalid(format!(
            "the {what} name holds a character MySQL and MariaDB cannot have in a name"
        )));
    }
    Ok(())
}

/// The first name of `names` that the dialect reads as an earlier one (an `INSERT` naming
/// a column twice is refused by every engine): exact on PostgreSQL, without case
/// elsewhere (MySQL, MariaDB and SQLite compare column names without it).
fn repeated_name(d: Dialect, names: &[String]) -> Option<&str> {
    let mut seen = HashSet::new();
    names
        .iter()
        .find(|n| {
            let key = match d {
                Dialect::Postgres | Dialect::ClickHouse => n.to_string(),
                Dialect::MySql | Dialect::Sqlite | Dialect::SqlServer => n.to_lowercase(),
            };
            !seen.insert(key)
        })
        .map(String::as_str)
}

/// How the export reads its rows.
#[derive(Debug, Clone)]
enum Read {
    /// One statement: the whole filtered grid, or one page of it.
    Grid {
        filters: Vec<Filter>,
        combine: FilterCombine,
        sort: Option<(String, SortDir)>,
        page: Option<(u32, u64)>,
    },
    /// The selected rows, by key, each once.
    Keys(Vec<RowKey>),
}

/// A checked request: what [`check`] validated and the job runs.
#[derive(Debug, Clone)]
struct Plan {
    dialect: Dialect,
    object: ObjectRef,
    columns: Vec<String>,
    read: Read,
    format: ExportFormat,
}

/// `keys` without the ones given twice (in the row key's order, whatever their pairs'
/// order): each selected row is read once and counted once.
fn distinct_keys(info: &TableInfo, keys: &[RowKey]) -> Vec<RowKey> {
    let cols = info.row_key.clone().unwrap_or_default();
    let mut seen = HashSet::new();
    keys.iter()
        .filter(|key| {
            let ordered: Vec<Option<&CellValue>> = cols
                .iter()
                .map(|c| key.0.iter().find(|(n, _)| n == c).map(|(_, v)| v))
                .collect();
            let id = serde_json::to_string(&ordered).unwrap_or_else(|_| format!("{key:?}"));
            seen.insert(id)
        })
        .cloned()
        .collect()
}

impl Plan {
    fn new(dialect: Dialect, req: &ExportRequest, info: &TableInfo) -> AppResult<Plan> {
        let (object, columns, read) = match &req.source {
            ExportSource::Table {
                object,
                columns,
                filters,
                combine,
                sort,
            } => (
                object.clone(),
                columns.clone(),
                Read::Grid {
                    filters: filters.clone(),
                    combine: *combine,
                    sort: sort.clone(),
                    page: None,
                },
            ),
            ExportSource::Page { request, columns } => (
                request.object.clone(),
                columns.clone(),
                Read::Grid {
                    filters: request.filters.clone(),
                    combine: request.combine,
                    sort: request.sort.clone(),
                    page: Some((request.limit, request.offset)),
                },
            ),
            ExportSource::Rows {
                object,
                columns,
                keys,
            } => (
                object.clone(),
                columns.clone(),
                Read::Keys(distinct_keys(info, keys)),
            ),
            ExportSource::SqlResult { .. } => {
                return Err(invalid("a query result has no table to export"));
            }
        };
        let plan = Plan {
            dialect,
            object,
            columns,
            read,
            format: req.format.clone(),
        };
        // Everything the job builds, built once here: refused before the dialog.
        plan.check(info)?;
        Ok(plan)
    }

    /// The exported column names, in the file's order: the chosen ones (all of them, in
    /// definition order, when none is chosen); for SQL `INSERT`s, without the columns the
    /// database generates (computed columns refuse a value: the replay would fail).
    fn names(&self, info: &TableInfo) -> Vec<String> {
        let chosen: Vec<String> = if self.columns.is_empty() {
            info.columns.iter().map(|c| c.name.clone()).collect()
        } else {
            self.columns.clone()
        };
        match self.format {
            ExportFormat::Sql { .. } => chosen
                .into_iter()
                .filter(|name| !info.column(name).is_some_and(|c| c.generated))
                .collect(),
            ExportFormat::Csv { .. } | ExportFormat::Json {} => chosen,
        }
    }

    /// The table the `INSERT`s, `DROP TABLE` and `CREATE TABLE` name: the one the request
    /// names when it is not the exported object, else the exported object. That one is
    /// written as the DDL names it, so the three statements always name the same table:
    /// schema-qualified on PostgreSQL (its DDL is), bare on MySQL / MariaDB (`SHOW CREATE
    /// TABLE` is; a replay in another database never touches the source, as with
    /// mysqldump) and on SQLite (its stored DDL is); qualified on ClickHouse (its `SHOW
    /// CREATE` is).
    fn sql_target(&self) -> ObjectRef {
        let named = match &self.format {
            ExportFormat::Sql { table: Some(t), .. } if *t != self.object => Some(t.clone()),
            _ => None,
        };
        named.unwrap_or_else(|| ObjectRef {
            schema: match self.dialect {
                Dialect::Postgres | Dialect::ClickHouse => self.object.schema.clone(),
                _ => None,
            },
            name: self.object.name.clone(),
        })
    }

    /// How the rows' `TIMESTAMP` values are read: a SQL file says they are UTC (MySQL /
    /// MariaDB, `formats::MYSQL_HEADER`); CSV and JSON show what the grid shows. The
    /// session stays in the server's time zone either way: filters and keys come from the
    /// grid, which reads in that zone.
    fn timestamps(&self) -> query::Timestamps {
        match self.format {
            ExportFormat::Sql { .. } => query::Timestamps::Utc,
            ExportFormat::Csv { .. } | ExportFormat::Json {} => query::Timestamps::AsShown,
        }
    }

    /// The statements that read the rows, with the number of keys each looks for (`Rows`).
    fn statements(&self, info: &TableInfo) -> AppResult<Vec<(Statement, Option<u64>)>> {
        let d = self.dialect;
        let columns = self.names(info);
        if columns.is_empty() {
            return Err(invalid(ONLY_GENERATED));
        }
        match &self.read {
            Read::Grid {
                filters,
                combine,
                sort,
                page,
            } => Ok(vec![(
                query::build_export_as(
                    d,
                    info,
                    &query::ExportQuery {
                        columns: &columns,
                        filters,
                        combine: *combine,
                        sort: sort.as_ref(),
                        page: *page,
                        timestamps: self.timestamps(),
                    },
                )?,
                None,
            )]),
            Read::Keys(keys) => {
                if keys.is_empty() || keys.len() > query::MAX_EXPORT_KEYS {
                    // The builder says why.
                    query::build_rows_by_keys(d, info, &columns, keys)?;
                }
                query::key_chunks(keys)
                    .into_iter()
                    .map(|chunk| {
                        let stmt = query::build_rows_by_keys_as(
                            d,
                            info,
                            &columns,
                            chunk,
                            self.timestamps(),
                        )?;
                        Ok((stmt, Some(chunk.len() as u64)))
                    })
                    .collect()
            }
        }
    }

    /// Everything about the request the writers would refuse, or could not write right,
    /// checked against the table's metadata `info`.
    fn check(&self, info: &TableInfo) -> AppResult<()> {
        let d = self.dialect;
        self.statements(info)?;
        let names = self.names(info);
        if let Some(schema) = &self.object.schema {
            quotable(d, "schema", schema)?;
        }
        quotable(d, "table", &self.object.name)?;
        for name in &names {
            quotable(d, "column", name)?;
        }
        match &self.format {
            ExportFormat::Csv {
                delimiter,
                null_text,
                ..
            } => {
                formats::check_delimiter(*delimiter)?;
                if null_text.chars().count() > MAX_NULL_TEXT_CHARS {
                    return Err(invalid(format!(
                        "the text written for NULL is {MAX_NULL_TEXT_CHARS} characters at most"
                    )));
                }
            }
            ExportFormat::Json {} => {}
            ExportFormat::Sql {
                table,
                rows_per_statement,
                drop_table,
                create_table,
            } => {
                if *drop_table && !*create_table {
                    return Err(invalid(DROP_WITHOUT_CREATE));
                }
                if info.kind == ObjectKind::View {
                    if *drop_table || *create_table {
                        return Err(invalid(VIEW_STRUCTURE));
                    }
                    if table.as_ref().is_none_or(|t| *t == self.object) {
                        return Err(invalid(VIEW_TARGET));
                    }
                }
                if *create_table
                    && d == Dialect::Postgres
                    && info.columns.iter().any(|c| {
                        c.default
                            .as_deref()
                            .is_some_and(|v| v.to_ascii_lowercase().contains("nextval("))
                    })
                {
                    return Err(invalid(SEQUENCE_DDL));
                }
                if !(1..=MAX_ROWS_PER_STATEMENT).contains(rows_per_statement) {
                    return Err(invalid(format!(
                        "rows per INSERT must be between 1 and {MAX_ROWS_PER_STATEMENT}"
                    )));
                }
                if let Some(target) = table {
                    if let Some(schema) = &target.schema {
                        crate::driver::ddl::check_name(d, "schema", schema).map_err(invalid)?;
                        quotable(d, "schema", schema)?;
                    }
                    crate::driver::ddl::check_name(d, "table", &target.name).map_err(invalid)?;
                    quotable(d, "table", &target.name)?;
                    if *create_table && *target != self.object {
                        return Err(invalid(
                            "CREATE TABLE writes the exported table's own definition: it cannot go with another table name",
                        ));
                    }
                }
                if let Some(name) = repeated_name(d, &names) {
                    return Err(invalid(format!(
                        "column {name} is named twice: an INSERT cannot name a column twice"
                    )));
                }
            }
        }
        Ok(())
    }
}

/// [`check`]: the request checked against the browse connection's table metadata.
async fn plan(mgr: &SessionManager, workspace_id: &str, req: &ExportRequest) -> AppResult<Plan> {
    let dialect = exportable(&mgr.browse_any(workspace_id).await?)?;
    if mgr.transfers().running(workspace_id) >= MAX_JOBS_PER_WORKSPACE {
        return Err(invalid(TOO_MANY_JOBS));
    }
    let object = source_object(req).ok_or_else(|| invalid("a query result has no table"))?;
    let info = mgr.table_info(workspace_id, object).await?;
    Plan::new(dialect, req, &info)
}

/// Refuses, before the save dialog opens and before anything is written, every request the
/// export would refuse: a connection it cannot read (SQL Server, MongoDB, Redis…), a full
/// job list, an unknown table, column, filter or sort, keys that cannot find their rows,
/// format options the writers cannot honour, names the dialect cannot quote.
/// `confirmed` is for the export of a SQL result (Task 11): a table export is a read and is
/// never confirmed.
///
/// The result of a SQL tab ([`ExportSource::SqlResult`]) is checked by [`check_result`]
/// instead: a read the tab ran, safe mode applied (`confirmed`).
pub async fn check(
    mgr: &SessionManager,
    workspace_id: &str,
    req: &ExportRequest,
    confirmed: bool,
) -> AppResult<()> {
    if let ExportSource::SqlResult { session_id, sql, .. } = &req.source {
        let (owner, dialect, ran) = mgr.sql_session_ran(session_id)?;
        let plan = ResultPlan::new(workspace_id, &owner, dialect, &ran, sql, req)?;
        plan.check_safe_mode(mgr, confirmed).await?;
        if mgr.transfers().running(workspace_id) >= MAX_JOBS_PER_WORKSPACE {
            return Err(invalid(TOO_MANY_JOBS));
        }
        if dialect == Dialect::MySql {
            // Refused before the dialog inside the tab's transaction (checked again at the start).
            let claim = mgr.claim_sql_session(session_id).await?;
            probe_tab(&claim).await?;
        }
        return Ok(());
    }
    plan(mgr, workspace_id, req).await.map(|_| ())
}

/// The name the save dialog proposes (the exported object's) and the file kind (a tab
/// delimiter makes a TSV file).
pub fn suggested(req: &ExportRequest) -> (String, SaveKind) {
    let stem = source_object(req).map_or(RESULT_FILE_STEM, |o| o.name.as_str());
    let kind = match &req.format {
        ExportFormat::Csv { delimiter: '\t', .. } => SaveKind::Tsv,
        ExportFormat::Csv { .. } => SaveKind::Csv,
        ExportFormat::Json {} => SaveKind::Json,
        ExportFormat::Sql { .. } => SaveKind::Sql,
    };
    (stem.to_string(), kind)
}

/// The name the save dialog proposes for a query result.
const RESULT_FILE_STEM: &str = "result";

// ---------------------------------------------------------------------------------------
// The result of a SQL tab
// ---------------------------------------------------------------------------------------

/// Whether `sql` (the statement as the tab wrote it) is one of `ran` (the texts the tab's
/// session last ran, as sent, each followed by nothing but reads: `execute_batch`): the
/// same text, or the same text with the automatic limit the editor adds
/// (`src/features/editor/autoLimit.ts`) where it adds it: ` LIMIT <n>` after the last
/// token of code (before trailing comments and a final `;`), or `LIMIT <n> ` before a
/// top-level `OFFSET` that ends the statement. Anything else, however close (a LIMIT in a
/// CTE or a subquery among them), is refused: the export never runs a statement the tab
/// did not run.
pub fn ran_by_tab(ran: &[String], sql: &str) -> bool {
    ran.iter().any(|sent| sent == sql || with_auto_limit(sent, sql))
}

/// `sent` is `written` with the editor's automatic limit inserted where it inserts it.
fn with_auto_limit(sent: &str, written: &str) -> bool {
    let (s, w) = (sent.as_bytes(), written.as_bytes());
    let Some(extra) = s.len().checked_sub(w.len()) else {
        return false;
    };
    if extra == 0 {
        return false;
    }
    let prefix = s.iter().zip(w).take_while(|(a, b)| a == b).count();
    let suffix = s
        .iter()
        .rev()
        .zip(w.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    // The clause starts at `at` in `sent`: `sent[..at] == written[..at]` and the rest of
    // `sent` after the clause is the rest of `written`.
    let lowest = w.len().saturating_sub(suffix);
    (lowest..=prefix.min(w.len())).any(|at| {
        if !(sent.is_char_boundary(at) && sent.is_char_boundary(at + extra) && written.is_char_boundary(at)) {
            return false;
        }
        let clause = &sent[at..at + extra];
        let rest = &written[at..];
        match clause.strip_prefix(' ') {
            // At the end of the statement: only comments and a final `;` after it.
            Some(c) => limit_value(c) && at_end(rest),
            // Before a top-level OFFSET that ends the statement.
            None => clause
                .strip_suffix(' ')
                .is_some_and(limit_value)
                && offset_to_end(rest),
        }
    })
}

/// `LIMIT <digits>`.
fn limit_value(text: &str) -> bool {
    text.strip_prefix("LIMIT ")
        .is_some_and(|d| !d.is_empty() && d.len() <= 12 && d.bytes().all(|b| b.is_ascii_digit()))
}

/// The length of the comment `text` starts with (`--` or `#` to the end of the line,
/// `/* … */`), if it starts with one.
fn comment_len(text: &str) -> Option<usize> {
    if text.starts_with("--") || text.starts_with('#') {
        return Some(text.find('\n').map_or(text.len(), |i| i + 1));
    }
    if let Some(body) = text.strip_prefix("/*") {
        return Some(body.find("*/").map_or(text.len(), |i| i + 4));
    }
    None
}

/// Nothing but whitespace, comments and at most one `;`.
fn at_end(mut rest: &str) -> bool {
    let mut semicolon = false;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return true;
        }
        if let Some(n) = comment_len(rest) {
            rest = &rest[n..];
        } else if !semicolon && rest.starts_with(';') {
            semicolon = true;
            rest = &rest[1..];
        } else {
            return false;
        }
    }
}

/// `OFFSET …` to the end of the statement, outside any parenthesis it did not open
/// (strings, quoted names and comments skipped).
fn offset_to_end(rest: &str) -> bool {
    let Some(head) = rest.get(..6) else {
        return false;
    };
    if !head.eq_ignore_ascii_case("OFFSET") || !rest[6..].starts_with(|c: char| c.is_whitespace()) {
        return false;
    }
    let mut depth = 0usize;
    let mut i = 6;
    while i < rest.len() {
        let tail = &rest[i..];
        if let Some(n) = comment_len(tail) {
            i += n;
            continue;
        }
        let c = tail.chars().next().expect("not at the end");
        match c {
            '\'' | '"' | '`' => match tail[1..].find(c) {
                Some(j) => i += j + 2,
                None => return false,
            },
            '(' => {
                depth += 1;
                i += 1;
            }
            ')' => match depth.checked_sub(1) {
                Some(d) => {
                    depth = d;
                    i += 1;
                }
                None => return false,
            },
            ';' => return depth == 0 && at_end(tail),
            _ => i += c.len_utf8(),
        }
    }
    depth == 0
}

/// The columns chosen for a query result and how they are written, applied once the
/// statement sent its columns.
#[derive(Debug, Clone)]
struct ResultShape {
    dialect: Dialect,
    columns: Vec<usize>,
    format: ExportFormat,
}

impl ResultShape {
    /// The exported names in the file's order, and the positions to take from each row
    /// (`None`: every column, in order). A position past the result is `Invalid`; so is,
    /// for SQL `INSERT`s, a name the dialect cannot quote or a name given twice.
    fn names(&self, columns: &[crate::driver::ColumnMeta]) -> AppResult<(Vec<String>, Option<Vec<usize>>)> {
        let (names, projection) = if self.columns.is_empty() {
            (columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>(), None)
        } else {
            let names = self
                .columns
                .iter()
                .map(|&i| {
                    columns.get(i).map(|c| c.name.clone()).ok_or_else(|| {
                        invalid(format!(
                            "column {} is not in the result: it has {} columns",
                            i + 1,
                            columns.len()
                        ))
                    })
                })
                .collect::<AppResult<Vec<_>>>()?;
            (names, Some(self.columns.clone()))
        };
        if names.is_empty() {
            return Err(invalid("the statement returns no column"));
        }
        if let ExportFormat::Sql { .. } = self.format {
            for name in &names {
                quotable(self.dialect, "column", name)?;
            }
            if let Some(name) = repeated_name(self.dialect, &names) {
                return Err(invalid(format!(
                    "column {name} is named twice: an INSERT cannot name a column twice"
                )));
            }
        }
        Ok((names, projection))
    }

    /// The writer for `names` and what the file starts with (no DDL: a result has none).
    fn writer(&self, names: &[String]) -> AppResult<(Writer, String)> {
        Ok(match &self.format {
            ExportFormat::Csv {
                delimiter,
                header,
                null_text,
                line_break,
                bom,
            } => {
                let encoder = CsvEncoder::new(CsvOptions {
                    delimiter: *delimiter,
                    header: *header,
                    null_text: null_text.clone(),
                    line_break: *line_break,
                    bom: *bom,
                });
                let mut start = encoder.start();
                start.push_str(&encoder.header(names));
                (Writer::Csv(encoder), start)
            }
            ExportFormat::Json {} => (Writer::Json(JsonArrayWriter::new()), JsonArrayWriter::start()),
            ExportFormat::Sql {
                table,
                rows_per_statement,
                ..
            } => {
                let table = table.as_ref().ok_or_else(|| invalid(RESULT_TABLE_NEEDED))?;
                let mut writer = InsertWriter::new(self.dialect, table, names, *rows_per_statement)?;
                let start = writer.prelude(false, None);
                (
                    Writer::Sql {
                        writer,
                        setvals: String::new(),
                    },
                    start,
                )
            }
        })
    }
}

/// A checked export of a query result: what [`check`] and [`start_result`] validated.
#[derive(Debug, Clone)]
struct ResultPlan {
    workspace_id: String,
    sql: String,
    shape: ResultShape,
}

impl ResultPlan {
    /// Checks a [`ExportSource::SqlResult`] request against the tab's session (`owner`: its
    /// workspace, `ran`: what its last batch ran): the session is the workspace's, the
    /// connection can stream, the statement is one the tab ran ([`ran_by_tab`]) and a read
    /// for the safe-mode classifier (`safety::classify`, which also refuses several
    /// statements and the functions with side effects), and the format can be written
    /// without a table (SQL `INSERT`s name one, no DDL).
    fn new(
        workspace_id: &str,
        owner: &str,
        dialect: Dialect,
        ran: &[String],
        sql: &str,
        req: &ExportRequest,
    ) -> AppResult<ResultPlan> {
        let ExportSource::SqlResult {
            session_id,
            columns,
            ..
        } = &req.source
        else {
            return Err(invalid("not a query result"));
        };
        if owner != workspace_id {
            return Err(AppError::new(
                ErrorKind::NotFound,
                format!("SQL session {session_id} not found"),
            ));
        }
        let dialect = exportable_dialect(dialect)?;
        if dialect == Dialect::ClickHouse {
            return Err(invalid(RESULT_CLICKHOUSE));
        }
        if safety::classify(dialect, sql) != StatementClass::Read {
            return Err(invalid(RESULT_NOT_A_READ));
        }
        if !ran_by_tab(ran, sql) {
            return Err(invalid(RESULT_NOT_RAN));
        }
        let mut seen = HashSet::new();
        if let Some(i) = columns.iter().find(|&&i| !seen.insert(i)) {
            return Err(invalid(format!("column {} is chosen twice", i + 1)));
        }
        match &req.format {
            ExportFormat::Csv {
                delimiter,
                null_text,
                ..
            } => {
                formats::check_delimiter(*delimiter)?;
                if null_text.chars().count() > MAX_NULL_TEXT_CHARS {
                    return Err(invalid(format!(
                        "the text written for NULL is {MAX_NULL_TEXT_CHARS} characters at most"
                    )));
                }
            }
            ExportFormat::Json {} => {}
            ExportFormat::Sql {
                table,
                rows_per_statement,
                drop_table,
                create_table,
            } => {
                if *drop_table || *create_table {
                    return Err(invalid(RESULT_STRUCTURE));
                }
                let Some(target) = table else {
                    return Err(invalid(RESULT_TABLE_NEEDED));
                };
                if !(1..=MAX_ROWS_PER_STATEMENT).contains(rows_per_statement) {
                    return Err(invalid(format!(
                        "rows per INSERT must be between 1 and {MAX_ROWS_PER_STATEMENT}"
                    )));
                }
                if let Some(schema) = &target.schema {
                    crate::driver::ddl::check_name(dialect, "schema", schema).map_err(invalid)?;
                    quotable(dialect, "schema", schema)?;
                }
                crate::driver::ddl::check_name(dialect, "table", &target.name).map_err(invalid)?;
                quotable(dialect, "table", &target.name)?;
            }
        }
        Ok(ResultPlan {
            workspace_id: workspace_id.to_string(),
            sql: sql.to_string(),
            shape: ResultShape {
                dialect,
                columns: columns.clone(),
                format: req.format.clone(),
            },
        })
    }

    /// Safe mode, as for a batch of this one read (`execute_batch`): under a mode that
    /// confirms every statement and without `confirmed`, `ConfirmationRequired` (`"0"`).
    async fn check_safe_mode(&self, mgr: &SessionManager, confirmed: bool) -> AppResult<()> {
        if confirmed {
            return Ok(());
        }
        let mode = mgr.workspace_safe_mode(&self.workspace_id).await?;
        if safety::needs_confirmation(mode, &[StatementClass::Read]).is_empty() {
            Ok(())
        } else {
            Err(AppError::new(ErrorKind::ConfirmationRequired, "0"))
        }
    }
}

/// Whether the tab's session is in a transaction, read on the server: PostgreSQL compares
/// `now()` (its transaction's start) with `statement_timestamp()` (this statement's): equal
/// only in a transaction of its own, and an aborted transaction refuses the read (counted as
/// open); MySQL / MariaDB: the status flags of an OK packet (`Session::transaction_open`;
/// autocommit off counts as open, and a server that does not say too). `None` on SQLite,
/// where the job's own `BEGIN` tells. Run under the claim: nothing else runs meanwhile.
async fn tab_in_transaction(s: &dyn Session) -> AppResult<Option<bool>> {
    let first = |out: StatementOutcome| out.result.and_then(|r| r.rows.into_iter().next()?.into_iter().next());
    match s.dialect() {
        Dialect::Postgres => Ok(Some(match s.execute("SELECT now() = statement_timestamp()").await {
            Ok(out) => first(out) != Some(CellValue::Bool(true)),
            Err(_) => true,
        })),
        Dialect::MySql => Ok(Some(s.transaction_open().await?.unwrap_or(true))),
        _ => Ok(None),
    }
}

/// The transaction state of the claimed tab session ([`tab_in_transaction`]). MySQL /
/// MariaDB refuse the export inside a transaction ([`RESULT_IN_TRANSACTION`]): stopping a
/// stream there closes the connection, which would roll the tab's transaction back unseen.
async fn probe_tab(claim: &crate::manager::SqlClaim) -> AppResult<Option<bool>> {
    let session = claim.session();
    let in_tx = tab_in_transaction(&*session).await?;
    if session.dialect() == Dialect::MySql && in_tx != Some(false) {
        return Err(invalid(RESULT_IN_TRANSACTION));
    }
    Ok(in_tx)
}

/// How the export's read was wrapped on the tab's session ([`begin_tab_read`]).
struct TabRead {
    /// The export opened the transaction: it ends it ([`end_tab_read`]).
    own: bool,
    /// Inside the tab's transaction, the read runs under [`EXPORT_SAVEPOINT`]: rolled back
    /// to and released after it, so a stopped read (a cancelled query aborts a PostgreSQL
    /// transaction) leaves the tab's transaction as it was.
    savepoint: bool,
    /// SQLite: `query_only` before the export, put back after it.
    sqlite_query_only: Option<bool>,
}

/// Outside a transaction of the tab, the read runs in a read-only transaction of its own,
/// as a table export does (PostgreSQL `BEGIN READ ONLY`, MySQL / MariaDB `START
/// TRANSACTION READ ONLY`, SQLite a deferred transaction under `query_only`). Inside the
/// tab's transaction (PostgreSQL, SQLite), it reads there, as the tab does; SQLite keeps
/// `query_only` on for it all the same.
async fn begin_tab_read(s: &dyn Session, in_tx: Option<bool>) -> AppResult<TabRead> {
    let mut read = TabRead {
        own: false,
        savepoint: false,
        sqlite_query_only: None,
    };
    match s.dialect() {
        Dialect::Postgres if in_tx == Some(false) => {
            s.execute("BEGIN READ ONLY").await?;
            read.own = true;
        }
        Dialect::Postgres => {
            s.execute(&format!("SAVEPOINT {EXPORT_SAVEPOINT}")).await?;
            read.savepoint = true;
        }
        Dialect::MySql => {
            s.execute("START TRANSACTION READ ONLY").await?;
            read.own = true;
        }
        Dialect::Sqlite => {
            let out = s.execute("PRAGMA query_only").await?;
            let was = out
                .result
                .and_then(|r| r.rows.into_iter().next()?.into_iter().next())
                .is_some_and(|v| v == CellValue::Int(1));
            s.execute("PRAGMA query_only = ON").await?;
            read.sqlite_query_only = Some(was);
            match s.execute("BEGIN").await {
                Ok(_) => read.own = true,
                // The tab's own transaction: read inside it, under a savepoint.
                Err(e) if e.message.contains("within a transaction") => {
                    if let Err(e) = s.execute(&format!("SAVEPOINT {EXPORT_SAVEPOINT}")).await {
                        end_tab_read(s, read).await;
                        return Err(e);
                    }
                    read.savepoint = true;
                }
                Err(e) => {
                    end_tab_read(s, read).await;
                    return Err(e);
                }
            }
        }
        _ => {}
    }
    Ok(read)
}

/// Ends what [`begin_tab_read`] began: its transaction rolled back (re-sent like a widget's,
/// `readonly::rollback`), SQLite's `query_only` put back. A transaction that cannot be
/// ended closes the session (its tab then reconnects) rather than leave the tab inside a
/// read-only transaction.
async fn end_tab_read(s: &dyn Session, read: TabRead) {
    if read.savepoint {
        for sql in [
            format!("ROLLBACK TO SAVEPOINT {EXPORT_SAVEPOINT}"),
            format!("RELEASE SAVEPOINT {EXPORT_SAVEPOINT}"),
        ] {
            let done = tokio::time::timeout(
                crate::driver::readonly::ROLLBACK_TIMEOUT,
                crate::driver::readonly::rollback(s, &sql),
            )
            .await;
            if !matches!(done, Ok(Ok(()))) {
                // Not confirmed: the tab's transaction may be aborted or under the savepoint.
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, s.close()).await;
                return;
            }
        }
    }
    if read.own {
        let end = match s.dialect() {
            Dialect::MySql => MYSQL_ROLLBACK,
            _ => "ROLLBACK",
        };
        let ended = tokio::time::timeout(
            crate::driver::readonly::ROLLBACK_TIMEOUT,
            crate::driver::readonly::rollback(s, end),
        )
        .await;
        if !matches!(ended, Ok(Ok(()))) {
            let _ = tokio::time::timeout(CLOSE_TIMEOUT, s.close()).await;
            return;
        }
    }
    if read.sqlite_query_only == Some(false) {
        let _ = s.execute("PRAGMA query_only = OFF").await;
    }
}

/// The savepoint an export of a result reads under inside the tab's transaction.
const EXPORT_SAVEPOINT: &str = "tablemax_export";

/// Aborts a task when dropped (also when the export's task panics or is dropped).
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Starts the export of a query result (`req.source` is [`ExportSource::SqlResult`]) to
/// `target`: a job registered, the tab's session claimed (its batch slot: refused while a
/// query runs there), the request checked again against what that session ran and against
/// safe mode (nothing can change them while the claim lives), the tab's transaction state
/// read ([`probe_tab`]), the part file created. Each of these errors is returned and leaves
/// nothing behind. The job's task then runs the statement on the tab's session
/// ([`run_result_job`]). Not written to the history.
async fn start_result(
    mgr: &SessionManager,
    workspace_id: &str,
    req: ExportRequest,
    confirmed: bool,
    target: PathBuf,
    sink: EventSink,
) -> AppResult<TransferStart> {
    let ExportSource::SqlResult { session_id, sql, .. } = &req.source else {
        return Err(invalid("not a query result"));
    };
    let job = mgr.transfers().begin(workspace_id, JobKind::Export)?;
    let claim = mgr.claim_sql_session(session_id).await?;
    let plan = ResultPlan::new(
        workspace_id,
        claim.workspace_id(),
        claim.dialect(),
        &claim.ran(),
        sql,
        &req,
    )?;
    plan.check_safe_mode(mgr, confirmed).await?;
    let in_tx = probe_tab(&claim).await?;
    let file = FileSink::create(target.clone(), &job).await?;
    let session = claim.session();
    job.set_canceller(session.canceller());
    let start = TransferStart {
        job_id: job.id.clone(),
        file_name: target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path: target.to_string_lossy().into_owned(),
    };
    let budget = ByteBudget::new(STREAM_IN_FLIGHT_BYTES);
    tokio::spawn(run_result_job(
        job,
        claim,
        in_tx,
        file,
        plan,
        sink,
        budget,
        mgr.transfers(),
    ));
    Ok(start)
}

/// The task of a query result's export: the statement streamed on the tab's session, in a
/// read-only transaction of its own unless the tab has one open ([`begin_tab_read`]), the
/// file committed or abandoned, the tab's slot freed, then the one final event. `sql_cancel`
/// on the tab cancels the job like `transfer_cancel`. A connection the stopped stream closed
/// (MySQL / MariaDB) leaves the tab's session lost, saying why
/// (`manager::SESSION_CLOSED_BY_EXPORT`).
#[allow(clippy::too_many_arguments)]
async fn run_result_job(
    job: JobGuard,
    claim: crate::manager::SqlClaim,
    in_tx: Option<bool>,
    file: FileSink,
    plan: ResultPlan,
    sink: EventSink,
    budget: Arc<ByteBudget>,
    transfers: Arc<super::jobs::Transfers>,
) {
    let rows = Arc::new(AtomicU64::new(0));
    let last = FinalEvent::new(job, sink.clone(), rows.clone());
    let job = last.job();
    let claim = Arc::new(claim);
    // `sql_cancel` on the tab raises the claim's flag: it cancels the job. The watch holds
    // the claim weakly and stops with the task, so it never keeps the tab's slot.
    let _watch = {
        let (weak, transfers, job_id) = (Arc::downgrade(&claim), transfers.clone(), job.id.clone());
        AbortOnDrop(tokio::spawn(async move {
            loop {
                tokio::time::sleep(CANCEL_POLL / 4).await;
                let Some(claim) = weak.upgrade() else { return };
                if claim.cancel_requested() {
                    drop(claim);
                    let _ = transfers.cancel(&job_id).await;
                    return;
                }
            }
        }))
    };
    let session = claim.session();
    let mut run = Run {
        job,
        file: &file,
        sink: &sink,
        names: Vec::new(),
        dialect: plan.shape.dialect,
        writer: None,
        result: Some(plan.shape.clone()),
        projection: None,
        chunk: String::with_capacity(CHUNK_BYTES),
        rows: rows.clone(),
        bytes: 0,
        throttle: Throttle::new(),
        budget,
        held: None,
    };
    let stmt = Statement {
        sql: plan.sql.clone(),
        params: Vec::new(),
    };
    let mut read = None;
    let outcome = async {
        if job.is_cancelled() || claim.cancel_requested() {
            return Err(cancelled());
        }
        read = Some(begin_tab_read(&*session, in_tx).await?);
        if job.is_cancelled() || claim.cancel_requested() {
            return Err(cancelled());
        }
        claim.set_in_statement(true);
        let streamed = run.stream(&*session, &stmt).await;
        claim.set_in_statement(false);
        streamed?;
        if run.writer.is_none() {
            return Err(invalid("the statement returns no column"));
        }
        if let Some(writer) = run.writer.as_mut() {
            writer.end(&mut run.chunk);
        }
        run.flush().await
    }
    .await;
    drop(run);
    // From here a cancel only raises the flag: a re-sent driver cancel must not interrupt
    // the ROLLBACK.
    job.set_canceller(Arc::new(Idle));
    claim.set_in_statement(false);
    if let Some(read) = read
        && !session.is_lost()
    {
        end_tab_read(&*session, read).await;
    }
    if session.is_lost() {
        claim.mark_closed();
    }
    let stopped = job.is_cancelled() || claim.cancel_requested();
    // The tab may run again as soon as the final event is out.
    drop(claim);
    let done = rows.load(SeqCst);
    let event = match outcome {
        Ok(()) if !stopped => match file.commit().await {
            Ok(bytes) => TransferEvent::Finished {
                rows: done,
                bytes,
                notes: Vec::new(),
                log: Vec::new(),
            },
            Err(e) => failed(done, e),
        },
        Err(e) if e.kind != ErrorKind::Cancelled && !stopped => {
            abandon(file).await;
            failed(done, e)
        }
        _ => {
            abandon(file).await;
            TransferEvent::Cancelled { rows: done }
        }
    };
    last.send(event);
}

// ---------------------------------------------------------------------------------------
// The job
// ---------------------------------------------------------------------------------------

/// Starts the export of `req` to `target` (chosen in the save dialog, which confirmed
/// replacing a file already there): a job registered (`Invalid` past
/// [`MAX_JOBS_PER_WORKSPACE`]), the part file created next to `target`, the job's own
/// connection opened on `database` (the workspace's switched-to database when the export
/// was asked for, `SessionManager::workspace_database` read before the dialog: a switch
/// meanwhile does not change what is exported), then the request checked again against
/// the table on that connection. Each of these errors is returned and leaves nothing
/// behind. The rest runs in the job's task, which reports on `sink`. A query result
/// ([`ExportSource::SqlResult`]) goes to [`start_result`] (`database` unused: it runs on
/// the tab's session; `confirmed`: safe mode, as for [`check`]).
pub async fn start_export(
    mgr: &SessionManager,
    workspace_id: &str,
    req: ExportRequest,
    database: Option<String>,
    confirmed: bool,
    target: PathBuf,
    sink: EventSink,
) -> AppResult<TransferStart> {
    if let ExportSource::SqlResult { .. } = &req.source {
        return start_result(mgr, workspace_id, req, confirmed, target, sink).await;
    }
    let job = mgr.transfers().begin(workspace_id, JobKind::Export)?;
    // Right after the dialog: a file that exists now is the one it confirmed replacing.
    let file = FileSink::create(target.clone(), &job).await?;
    let session = match mgr.open_job_session_on(workspace_id, database.as_deref()).await {
        Ok(session) => session,
        Err(e) => {
            file.abort().await;
            return Err(e);
        }
    };
    let planned = async {
        let d = exportable_dialect(session.dialect())?;
        let object = source_object(&req).ok_or_else(|| invalid("a query result has no table"))?;
        let info = session.table_info(object).await?;
        Plan::new(d, &req, &info)
    };
    match planned.await {
        Ok(plan) => Ok(launch(job, session, file, plan, &target, sink)),
        Err(e) => {
            file.abort().await;
            let close = tokio::spawn(async move { session.close().await });
            let _ = tokio::time::timeout(CLOSE_TIMEOUT, close).await;
            Err(e)
        }
    }
}

/// The table or view a request exports (none for a query result).
fn source_object(req: &ExportRequest) -> Option<&ObjectRef> {
    match &req.source {
        ExportSource::Table { object, .. } | ExportSource::Rows { object, .. } => Some(object),
        ExportSource::Page { request, .. } => Some(&request.object),
        ExportSource::SqlResult { .. } => None,
    }
}

/// Starts the job's task on its own `session`, writing `file`.
fn launch(
    job: JobGuard,
    session: Arc<dyn Session>,
    file: FileSink,
    plan: Plan,
    target: &Path,
    sink: EventSink,
) -> TransferStart {
    let budget = ByteBudget::new(STREAM_IN_FLIGHT_BYTES);
    launch_with(job, session, file, plan, target, sink, budget)
}

/// [`launch`] with the bytes the job may keep in flight (tests give a smaller budget).
fn launch_with(
    job: JobGuard,
    session: Arc<dyn Session>,
    file: FileSink,
    plan: Plan,
    target: &Path,
    sink: EventSink,
    budget: Arc<ByteBudget>,
) -> TransferStart {
    // A cancel requested before this (workspace closed while connecting) raised the flag:
    // the task checks it first.
    job.set_canceller(session.canceller());
    let start = TransferStart {
        job_id: job.id.clone(),
        file_name: target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path: target.to_string_lossy().into_owned(),
    };
    tokio::spawn(run_job(job, session, file, plan, sink, budget));
    start
}

/// Holds the job's guard and sends its final event once: [`Self::send`], or `failed`
/// ([`STOPPED_UNEXPECTEDLY`]) when dropped without it (the task panicked, or was dropped
/// at exit), so the frontend never shows a job running forever. Either way the job leaves
/// the registry first.
pub(super) struct FinalEvent {
    job: Option<JobGuard>,
    sink: Option<EventSink>,
    rows: Arc<AtomicU64>,
}

impl FinalEvent {
    /// Holds `job` until [`Self::send`]; `rows` is what a failure reports.
    pub(super) fn new(job: JobGuard, sink: EventSink, rows: Arc<AtomicU64>) -> Self {
        Self {
            job: Some(job),
            sink: Some(sink),
            rows,
        }
    }

    pub(super) fn job(&self) -> &Job {
        self.job.as_ref().map(|guard| &***guard).expect("held until sent")
    }

    pub(super) fn send(mut self, event: TransferEvent) {
        self.job.take();
        if let Some(sink) = self.sink.take() {
            sink(event);
        }
    }
}

impl Drop for FinalEvent {
    fn drop(&mut self) {
        self.job.take();
        if let Some(sink) = self.sink.take() {
            sink(TransferEvent::Failed {
                rows: self.rows.load(SeqCst),
                line: None,
                error: AppError::new(ErrorKind::Io, STOPPED_UNEXPECTEDLY),
                log: Vec::new(),
            });
        }
    }
}

/// A cancel that sends nothing: the job's statements are over.
pub(super) struct Idle;

#[async_trait]
impl Canceller for Idle {
    async fn cancel(&self) -> AppResult<()> {
        Ok(())
    }
}

/// An error message short enough to show: a database error may quote a value.
fn bounded(mut e: AppError) -> AppError {
    if e.message.chars().count() > MAX_MESSAGE_CHARS {
        e.message = e.message.chars().take(MAX_MESSAGE_CHARS).collect();
        e.message.push('…');
    }
    e
}

pub(super) fn failed(rows: u64, error: AppError) -> TransferEvent {
    TransferEvent::Failed {
        rows,
        line: None,
        error: bounded(error),
        log: Vec::new(),
    }
}

/// The job's task: the rows read and written, then the transaction ended and the
/// connection closed, then the file committed or abandoned, then the job unregistered,
/// then its one final event.
async fn run_job(
    job: JobGuard,
    session: Arc<dyn Session>,
    file: FileSink,
    plan: Plan,
    sink: EventSink,
    budget: Arc<ByteBudget>,
) {
    let rows = Arc::new(AtomicU64::new(0));
    let last = FinalEvent {
        job: Some(job),
        sink: Some(sink.clone()),
        rows: rows.clone(),
    };
    let job = last.job();
    let outcome = read_and_write(job, &*session, &file, &plan, &sink, &rows, budget).await;
    end_read(job, session).await;
    let done = rows.load(SeqCst);
    let event = match outcome {
        Ok(notes) if !job.is_cancelled() => match file.commit().await {
            Ok(bytes) => TransferEvent::Finished {
                rows: done,
                bytes,
                notes,
                log: Vec::new(),
            },
            Err(e) => failed(done, e),
        },
        Err(e) if e.kind != ErrorKind::Cancelled && !job.is_cancelled() => {
            abandon(file).await;
            failed(done, e)
        }
        _ => {
            abandon(file).await;
            TransferEvent::Cancelled { rows: done }
        }
    };
    last.send(event);
}

/// Removes the part file. Bounded: a writer thread stuck on a hung disk removes it on its
/// own once the disk answers (and app exit removes it too).
pub(super) async fn abandon(file: FileSink) {
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, file.abort()).await;
}

/// Opens the export's read-only snapshot on the job's connection. The session keeps the
/// server's time zone: a SQL file's `TIMESTAMP` values are turned to UTC in the select
/// list only ([`Plan::timestamps`]), while filters and keys compare as the grid does.
/// Each statement starts only while the job is not cancelled ([`not_cancelled`]).
async fn begin_read(job: &Job, s: &dyn Session) -> AppResult<()> {
    let statements: &[&str] = match s.dialect() {
        Dialect::Postgres => &["BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY"],
        Dialect::MySql => &[
            // The snapshot needs REPEATABLE READ, whatever the default. For the session (the
            // job's own connection): a "next transaction" setting would be used up by the
            // driver's own read of the session state between the two statements.
            "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
            "START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY",
        ],
        // The first read takes the snapshot (WAL) or the shared lock, both held until the
        // ROLLBACK: no more than one long SELECT holds.
        Dialect::Sqlite => &["PRAGMA query_only = ON", "BEGIN"],
        // No transaction: every request of the job's ClickHouse connection is its own,
        // `stream_rows` sends only what the classifier calls a read, under `readonly = 2`
        // (or the user's own `readonly = 1`).
        Dialect::ClickHouse => &[],
        Dialect::SqlServer => {
            return Err(invalid("export is not supported yet by this connection"));
        }
    };
    if s.dialect() == Dialect::MySql {
        not_cancelled(job)?;
        // A slow disk may hold the read longer than the default 60 s the server waits on a
        // client that does not read: the job's own connection waits longer. Best effort.
        let _ = s.execute("SET SESSION net_write_timeout = 600").await;
    }
    for sql in statements {
        not_cancelled(job)?;
        s.execute(sql).await?;
    }
    Ok(())
}

/// `Cancelled` once the job is. Checked before each statement of the read, so none starts
/// after a cancel: the driver cancel stops only the statement running when it lands, and
/// its re-sends end after `CANCEL_TIMEOUT`, so a statement started later (after a step
/// the cancel could not interrupt) would run with nobody to stop it (#587).
fn not_cancelled(job: &Job) -> AppResult<()> {
    if job.is_cancelled() {
        Err(cancelled())
    } else {
        Ok(())
    }
}

/// Ends the transaction and closes the job's connection, both bounded, whatever happened
/// before: a connection is never left "idle in transaction".
async fn end_read(job: &Job, session: Arc<dyn Session>) {
    // From here a cancel only raises the flag: a re-sent driver cancel must not interrupt
    // the ROLLBACK.
    job.set_canceller(Arc::new(Idle));
    let end = match session.dialect() {
        // A plain ROLLBACK follows the session's `completion_type` (#826).
        Dialect::MySql => Some(MYSQL_ROLLBACK),
        // No transaction was opened (`begin_read`).
        Dialect::ClickHouse => None,
        _ => Some("ROLLBACK"),
    };
    if let Some(end) = end {
        let _ = tokio::time::timeout(CLOSE_TIMEOUT, session.execute(end)).await;
    }
    // Past the bound the close goes on in the background; the connection is not used any
    // more, and closing it ends the transaction on the server in any case.
    let close = tokio::spawn(async move { session.close().await });
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, close).await;
}

fn missing_note(n: u64) -> String {
    if n == 1 {
        "1 selected row no longer exists".into()
    } else {
        format!("{n} selected rows no longer exist")
    }
}

/// Reads every statement of the export in one read-only transaction and writes its rows;
/// returns the notes of the finished export. Any `Err` means the file must be abandoned.
/// No statement starts once the job is cancelled ([`not_cancelled`]); one running when the
/// cancel comes is stopped by the driver cancel, or by the stream when its reader leaves.
async fn read_and_write(
    job: &Job,
    s: &dyn Session,
    file: &FileSink,
    plan: &Plan,
    sink: &EventSink,
    rows: &Arc<AtomicU64>,
    budget: Arc<ByteBudget>,
) -> AppResult<Vec<String>> {
    begin_read(job, s).await?;
    not_cancelled(job)?;
    // The table as the snapshot sees it: a column dropped since the check is an error.
    let info = s.table_info(&plan.object).await?;
    plan.check(&info)?;
    let statements = plan.statements(&info)?;
    let names = plan.names(&info);
    let ddl = match &plan.format {
        ExportFormat::Sql {
            create_table: true,
            ..
        } => {
            not_cancelled(job)?;
            Some(s.table_ddl(&plan.object).await?)
        }
        _ => None,
    };
    let (writer, start) = Writer::new(plan, &info, &names, ddl.as_deref())?;
    let mut run = Run {
        job,
        file,
        sink,
        names,
        dialect: plan.dialect,
        writer: Some(writer),
        result: None,
        projection: None,
        chunk: start,
        rows: rows.clone(),
        bytes: 0,
        throttle: Throttle::new(),
        budget,
        held: None,
    };
    let mut missing = 0;
    for (stmt, keys) in &statements {
        not_cancelled(job)?;
        let found = run.stream(s, stmt).await?;
        if let Some(keys) = keys {
            // A row key matches one row at most: more rows would not be the selected ones.
            if found > *keys {
                return Err(invalid(
                    "the selected rows' key matched more rows than were selected",
                ));
            }
            missing += keys - found;
        }
    }
    if let Some(writer) = run.writer.as_mut() {
        writer.end(&mut run.chunk);
    }
    run.flush().await?;
    Ok(if missing > 0 {
        vec![missing_note(missing)]
    } else {
        Vec::new()
    })
}

/// The writer of the chosen format.
enum Writer {
    Csv(CsvEncoder),
    Json(JsonArrayWriter),
    /// `setvals`: what follows the last row (PostgreSQL identity sequences).
    Sql {
        writer: InsertWriter,
        setvals: String,
    },
}

/// The exported PostgreSQL identity columns (`GENERATED … AS IDENTITY`: an increment
/// without a `nextval` default), in file order. Empty elsewhere.
fn pg_identity_columns(d: Dialect, info: &TableInfo, names: &[String]) -> Vec<String> {
    if d != Dialect::Postgres {
        return Vec::new();
    }
    names
        .iter()
        .filter(|n| {
            info.column(n)
                .is_some_and(|c| c.auto_increment && c.default.is_none() && !c.generated)
        })
        .cloned()
        .collect()
}

/// Sets the identity sequence of `column` past the values the file inserted, so the next
/// row the table generates does not collide: the largest value for an ascending sequence,
/// the smallest for a descending one, kept within the sequence's bounds (`setval` refuses
/// a value outside them, and the replay would stop there: ids of 0 or below an ascending
/// sequence's minimum, for instance). Nothing when the table is empty.
fn pg_identity_setval(table: &ObjectRef, column: &str) -> String {
    let d = Dialect::Postgres;
    let mut table_text = String::new();
    crate::driver::sql::push_literal(&mut table_text, d, &qualified(d, table), true);
    let mut column_text = String::new();
    crate::driver::sql::push_literal(&mut column_text, d, column, true);
    let col = quote_ident(d, column);
    format!(
        "SELECT setval(s.seq, GREATEST(p.seqmin, LEAST(p.seqmax, CASE WHEN p.seqincrement > 0 THEN t.hi ELSE t.lo END))) \
         FROM (SELECT pg_get_serial_sequence({table_text}, {column_text})::regclass AS seq) AS s \
         JOIN pg_catalog.pg_sequence AS p ON p.seqrelid = s.seq \
         CROSS JOIN (SELECT max({col}) AS hi, min({col}) AS lo FROM {}) AS t WHERE t.hi IS NOT NULL;\n",
        qualified(d, table)
    )
}

impl Writer {
    /// The writer and what the file starts with (CSV: byte order mark and column names;
    /// JSON: `[`; SQL: MySQL header, `DROP TABLE`, DDL).
    fn new(
        plan: &Plan,
        info: &TableInfo,
        names: &[String],
        ddl: Option<&str>,
    ) -> AppResult<(Writer, String)> {
        let d = plan.dialect;
        Ok(match &plan.format {
            ExportFormat::Csv {
                delimiter,
                header,
                null_text,
                line_break,
                bom,
            } => {
                let encoder = CsvEncoder::new(CsvOptions {
                    delimiter: *delimiter,
                    header: *header,
                    null_text: null_text.clone(),
                    line_break: *line_break,
                    bom: *bom,
                });
                let mut start = encoder.start();
                start.push_str(&encoder.header(names));
                (Writer::Csv(encoder), start)
            }
            ExportFormat::Json {} => (Writer::Json(JsonArrayWriter::new()), JsonArrayWriter::start()),
            ExportFormat::Sql {
                rows_per_statement,
                drop_table,
                create_table,
                ..
            } => {
                let target = plan.sql_target();
                let identity = pg_identity_columns(d, info, names);
                let mut writer = InsertWriter::new(d, &target, names, *rows_per_statement)?;
                if !identity.is_empty() {
                    // Keeps the identity values a GENERATED ALWAYS column would refuse.
                    writer = writer.overriding_system_value();
                }
                let start = writer.prelude(*drop_table, ddl);
                // The table is created by the file: its identity sequences continue after
                // the rows it gets (pg_dump's setval).
                let setvals = if *create_table {
                    identity.iter().map(|c| pg_identity_setval(&target, c)).collect()
                } else {
                    String::new()
                };
                (Writer::Sql { writer, setvals }, start)
            }
        })
    }

    /// Appends a row; on `Err` `out` is as it was and the export must be abandoned.
    fn row(&mut self, out: &mut String, names: &[String], row: &[CellValue]) -> AppResult<()> {
        match self {
            Writer::Csv(encoder) => {
                if row.len() != names.len() {
                    return Err(invalid(format!(
                        "a row has {} values for {} columns",
                        row.len(),
                        names.len()
                    )));
                }
                encoder.write_row(out, row)
            }
            Writer::Json(writer) => writer.write_object(out, names, row),
            Writer::Sql { writer, .. } => writer.write_row(out, row),
        }
    }

    /// What a complete file ends with.
    fn end(&mut self, out: &mut String) {
        match self {
            Writer::Csv(_) => {}
            Writer::Json(writer) => out.push_str(&writer.end()),
            Writer::Sql { writer, setvals } => {
                writer.write_end(out);
                out.push_str(setvals);
                out.push_str(writer.footer());
            }
        }
    }

    /// The first value of a refused row that this format refuses on its own, if any.
    fn refused_cell(&self, d: Dialect, row: &[CellValue]) -> Option<usize> {
        row.iter().position(|v| match self {
            Writer::Csv(_) => formats::csv_text(v, "").is_err(),
            Writer::Json(_) => formats::json_text(v).is_err(),
            Writer::Sql { .. } => formats::sql_literal(d, v).is_err(),
        })
    }
}

/// Where a writer refused a row: its number in the export (1 = the first row) and, when
/// one value is the cause, its column. Never the value.
fn row_error(e: AppError, row: u64, column: Option<&str>) -> AppError {
    let at = match column {
        Some(column) => format!("row {row}, column {column}"),
        None => format!("row {row}"),
    };
    AppError::new(e.kind, format!("{at}: {}", e.message))
}

/// Writes `chunk` (keeping `held` until it is written), unless the job is cancelled
/// meanwhile (a full disk queue or a slow disk must not hold a cancel).
pub(super) async fn write_unless_cancelled(
    job: &Job,
    file: &FileSink,
    chunk: Vec<u8>,
    held: Option<Held>,
) -> AppResult<()> {
    let write = file.write_holding(chunk, held);
    let mut write = std::pin::pin!(write);
    loop {
        if job.is_cancelled() {
            return Err(cancelled());
        }
        if let Ok(written) = tokio::time::timeout(CANCEL_POLL, &mut write).await {
            return written;
        }
    }
}

/// One running export: the writer, the chunk being filled, the counts.
struct Run<'a> {
    job: &'a Job,
    file: &'a FileSink,
    sink: &'a EventSink,
    /// The exported columns' names, in the file's order (a query result: once its columns
    /// came).
    names: Vec<String>,
    dialect: Dialect,
    /// `None` for a query result until its columns came ([`Self::result`]).
    writer: Option<Writer>,
    /// A query result: the columns chosen and the format, turned into `names`, `writer` and
    /// `projection` when the stream sends its columns.
    result: Option<ResultShape>,
    /// A query result: the positions of the exported columns in each row (`None`: all).
    projection: Option<Vec<usize>>,
    /// Text not handed to the file yet (about [`CHUNK_BYTES`] at most, plus one row).
    chunk: String,
    /// Rows written so far (shared with the final event).
    rows: Arc<AtomicU64>,
    /// Bytes handed to the file so far.
    bytes: u64,
    throttle: Throttle,
    /// The bytes in flight between the read and the file ([`ByteBudget`]).
    budget: Arc<ByteBudget>,
    /// The budget held by the rows whose text is in `chunk`, given back once written.
    held: Option<Held>,
}

impl Run<'_> {
    /// Hands the chunk to the file with the budget its rows hold (waits while the file's
    /// queue is full: back-pressure).
    async fn flush(&mut self) -> AppResult<()> {
        if self.chunk.is_empty() && self.held.is_none() {
            return Ok(());
        }
        let chunk = std::mem::replace(&mut self.chunk, String::with_capacity(CHUNK_BYTES));
        let len = chunk.len() as u64;
        write_unless_cancelled(self.job, self.file, chunk.into_bytes(), self.held.take()).await?;
        self.bytes += len;
        Ok(())
    }

    /// Reads `stmt` through `stream_rows` and writes its rows; returns how many. The read
    /// and the writing run side by side over a channel of `STREAM_QUEUE` batches whose
    /// bytes, until written to the file, take from the job's budget (`budget`): when the
    /// writing stops (an error, a cancel), the channel and the budget close and the read
    /// stops on the server.
    async fn stream(&mut self, s: &dyn Session, stmt: &Statement) -> AppResult<u64> {
        let (tx, rx) = mpsc::channel(STREAM_QUEUE);
        let budget = self.budget.clone();
        let out = RowSender::new(tx, budget.clone());
        let write = async {
            let written = self.write_rows(rx).await;
            if written.is_err() {
                // A producer waiting for bytes would never get them.
                budget.close();
            }
            written
        };
        let (read, written) = tokio::join!(s.stream_rows(stmt, out), write);
        match (read, written) {
            // The writing's error is the cause: the read only saw its channel close.
            (_, Err(e)) => Err(e),
            (Err(e), Ok(_)) => Err(e),
            (Ok(_), Ok(rows)) => Ok(rows),
        }
    }

    /// The next batch, `None` at the end of the stream, `Cancelled` once the job is.
    async fn next(&self, rx: &mut mpsc::Receiver<RowBatch>) -> AppResult<Option<RowBatch>> {
        loop {
            if self.job.is_cancelled() {
                return Err(cancelled());
            }
            if let Ok(batch) = tokio::time::timeout(CANCEL_POLL, rx.recv()).await {
                return Ok(batch);
            }
        }
    }

    async fn write_rows(&mut self, mut rx: mpsc::Receiver<RowBatch>) -> AppResult<u64> {
        let mut written = 0;
        while let Some(batch) = self.next(&mut rx).await? {
            let held = self.budget.held_for(batch.bytes());
            let batch = match batch {
                RowBatch::Columns(columns) if self.result.is_some() => {
                    let shape = self.result.take().expect("checked");
                    let (names, projection) = shape.names(&columns)?;
                    let (writer, start) = shape.writer(&names)?;
                    self.chunk.push_str(&start);
                    self.names = names;
                    self.projection = projection;
                    self.writer = Some(writer);
                    continue;
                }
                RowBatch::Columns(columns) => {
                    if columns.len() != self.names.len() {
                        return Err(invalid(format!(
                            "the table returned {} columns for {} exported",
                            columns.len(),
                            self.names.len()
                        )));
                    }
                    continue;
                }
                RowBatch::Rows(batch) => batch,
            };
            let Some(writer) = self.writer.as_mut() else {
                return Err(invalid("the statement sent rows before its columns"));
            };
            for row in &batch {
                let number = self.rows.load(SeqCst) + 1;
                let projected;
                let row = match &self.projection {
                    Some(at) => {
                        projected = at
                            .iter()
                            .map(|&i| row.get(i).cloned())
                            .collect::<Option<Vec<_>>>()
                            .ok_or_else(|| invalid("a row has fewer values than the result has columns"))?;
                        &projected
                    }
                    None => row,
                };
                if let Err(e) = writer.row(&mut self.chunk, &self.names, row) {
                    let column = writer
                        .refused_cell(self.dialect, row)
                        .and_then(|i| self.names.get(i));
                    return Err(row_error(e, number, column.map(String::as_str)));
                }
                self.rows.store(number, SeqCst);
                written += 1;
                if self.chunk.len() >= CHUNK_BYTES {
                    // The writer is borrowed from `self`: flush through the fields.
                    let chunk = std::mem::replace(&mut self.chunk, String::with_capacity(CHUNK_BYTES));
                    let len = chunk.len() as u64;
                    write_unless_cancelled(self.job, self.file, chunk.into_bytes(), self.held.take())
                        .await?;
                    self.bytes += len;
                }
            }
            drop(batch);
            // The batch's text goes to the file now, holding its bytes until written: the
            // read never waits on bytes this side keeps.
            self.held = Some(held);
            self.flush().await?;
            if self.throttle.due() {
                (self.sink)(TransferEvent::Progress {
                    rows: self.rows.load(SeqCst),
                    bytes: self.bytes,
                    total_bytes: None,
                    step: None,
                });
            }
        }
        Ok(written)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::driver::catalog::{Catalog, DbRoutine};
    use crate::driver::dml::ApplyOutcome;
    use crate::driver::keyvalue::KeyValueSession;
    use crate::driver::meta::ColumnInfo;
    use crate::driver::{
        ColumnMeta, DbObject, DocumentSession, ObjectKind, ResultSet, RowCount, RowSender,
        SessionBase, StatementOutcome,
    };
    use crate::transfer::jobs::Transfers;

    // ---- Requests ----

    /// A request of each source and format, as the frontend sends it (the same JSON as
    /// `types.shape.test.ts`).
    const TABLE_CSV: &str = r#"{"source":{"kind":"table","object":{"schema":"public","name":"items"},"columns":["id","name"],"filters":[{"column":"id","op":"gt","values":["5"]}],"combine":"or","sort":["name","desc"]},"format":{"kind":"csv","delimiter":";","header":true,"nullText":"\\N","lineBreak":"lf","bom":true}}"#;
    const PAGE_JSON: &str = r#"{"source":{"kind":"page","request":{"object":{"schema":null,"name":"items"},"limit":300,"offset":600,"sort":null,"filters":[],"combine":"and"},"columns":[]},"format":{"kind":"json"}}"#;
    const ROWS_SQL: &str = r#"{"source":{"kind":"rows","object":{"schema":"app","name":"items"},"columns":["id"],"keys":[[["id",{"t":"int","v":1}]],[["id",{"t":"int","v":2}]]]},"format":{"kind":"sql","table":null,"rowsPerStatement":100,"dropTable":true,"createTable":true}}"#;

    fn parse(json: &str) -> Result<ExportRequest, serde_json::Error> {
        serde_json::from_str(json)
    }

    #[test]
    fn request_shapes() {
        let r = parse(TABLE_CSV).unwrap();
        let ExportSource::Table {
            object,
            columns,
            filters,
            combine,
            sort,
        } = &r.source
        else {
            panic!("{r:?}")
        };
        assert_eq!(object.schema.as_deref(), Some("public"));
        assert_eq!(columns, &["id", "name"]);
        assert_eq!(filters[0].values, vec!["5"]);
        assert_eq!(*combine, FilterCombine::Or);
        assert_eq!(sort, &Some(("name".to_string(), SortDir::Desc)));
        assert_eq!(
            r.format,
            ExportFormat::Csv {
                delimiter: ';',
                header: true,
                null_text: "\\N".into(),
                line_break: LineBreak::Lf,
                bom: true,
            }
        );
        let r = parse(PAGE_JSON).unwrap();
        let ExportSource::Page { request, columns } = &r.source else {
            panic!("{r:?}")
        };
        assert_eq!((request.limit, request.offset, columns.len()), (300, 600, 0));
        assert_eq!(r.format, ExportFormat::Json {});
        let r = parse(ROWS_SQL).unwrap();
        let ExportSource::Rows { keys, .. } = &r.source else {
            panic!("{r:?}")
        };
        assert_eq!(keys[1].0, vec![("id".to_string(), CellValue::Int(2))]);
        assert_eq!(
            r.format,
            ExportFormat::Sql {
                table: None,
                rows_per_statement: 100,
                drop_table: true,
                create_table: true,
            }
        );
        // Optional parts of a table source may be left out.
        let r = parse(
            r#"{"source":{"kind":"table","object":{"name":"t"},"columns":[]},"format":{"kind":"json"}}"#,
        )
        .unwrap();
        assert!(matches!(r.source, ExportSource::Table { ref filters, sort: None, .. } if filters.is_empty()));
    }

    #[test]
    fn requests_reject_unknown_fields() {
        let with_path = |json: &str, at: &str| -> String {
            let mut v: serde_json::Value = serde_json::from_str(json).unwrap();
            let target = if at.is_empty() {
                &mut v
            } else {
                v.pointer_mut(at).unwrap()
            };
            target
                .as_object_mut()
                .unwrap()
                .insert("path".into(), "/tmp/x".into());
            v.to_string()
        };
        for (json, at) in [
            (TABLE_CSV, ""),
            (TABLE_CSV, "/source"),
            (TABLE_CSV, "/source/object"),
            (TABLE_CSV, "/source/filters/0"),
            (TABLE_CSV, "/format"),
            (PAGE_JSON, "/source/request"),
            (PAGE_JSON, "/source/request/object"),
            (PAGE_JSON, "/format"),
            (ROWS_SQL, "/source"),
            (ROWS_SQL, "/source/object"),
            (ROWS_SQL, "/format"),
        ] {
            assert!(parse(json).is_ok());
            let smuggled = with_path(json, at);
            let e = parse(&smuggled).unwrap_err();
            assert!(e.to_string().contains("unknown field"), "{at}: {e}");
        }
        // A target table with a path next to its name, an unknown kind, a two-character
        // delimiter: refused as well.
        let with_table = ROWS_SQL.replace(
            r#""table":null"#,
            r#""table":{"schema":null,"name":"t","path":"/tmp/x"}"#,
        );
        assert!(parse(&with_table).is_err());
        assert!(parse(&TABLE_CSV.replace(r#""kind":"csv""#, r#""kind":"xlsx""#)).is_err());
        assert!(parse(&TABLE_CSV.replace(r#""delimiter":";""#, r#""delimiter":";;""#)).is_err());
    }

    #[test]
    fn suggested_names() {
        let s = |json: &str| suggested(&parse(json).unwrap());
        assert_eq!(s(TABLE_CSV), ("items".to_string(), SaveKind::Csv));
        assert_eq!(s(PAGE_JSON), ("items".to_string(), SaveKind::Json));
        assert_eq!(s(ROWS_SQL), ("items".to_string(), SaveKind::Sql));
        let tab = TABLE_CSV.replace(r#""delimiter":";""#, r#""delimiter":"\t""#);
        assert_eq!(s(&tab), ("items".to_string(), SaveKind::Tsv));
    }

    // ---- Checks ----

    fn column(name: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            type_name: "text".into(),
            base_type: "text".into(),
            nullable: true,
            default: None,
            auto_increment: false,
            generated: false,
            binary: false,
            comment: None,
        }
    }

    fn info(columns: &[&str]) -> TableInfo {
        TableInfo {
            object: ObjectRef {
                schema: Some("app".into()),
                name: "items".into(),
            },
            kind: ObjectKind::Table,
            columns: columns.iter().map(|c| column(c)).collect(),
            primary_key: vec!["id".into()],
            indexes: vec![],
            foreign_keys: vec![],
            row_key: Some(vec!["id".into()]),
            has_rowid: false,
            identity: None,
            order_key: Vec::new(),
        }
    }

    fn csv() -> ExportFormat {
        ExportFormat::Csv {
            delimiter: ',',
            header: true,
            null_text: String::new(),
            line_break: LineBreak::Crlf,
            bom: false,
        }
    }

    fn sql(table: Option<ObjectRef>, rows_per_statement: u32, create_table: bool) -> ExportFormat {
        ExportFormat::Sql {
            table,
            rows_per_statement,
            drop_table: false,
            create_table,
        }
    }

    fn table_request(columns: &[&str], format: ExportFormat) -> ExportRequest {
        ExportRequest {
            source: ExportSource::Table {
                object: info(&[]).object,
                columns: columns.iter().map(|c| c.to_string()).collect(),
                filters: vec![],
                combine: FilterCombine::And,
                sort: None,
            },
            format,
        }
    }

    fn refused(d: Dialect, info: &TableInfo, req: &ExportRequest) -> String {
        let e = Plan::new(d, req, info).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        e.message
    }

    #[test]
    fn checks_refuse_before_anything_is_written() {
        let t = info(&["id", "name", "Name"]);
        let d = Dialect::Postgres;
        assert!(Plan::new(d, &table_request(&[], csv()), &t).is_ok());
        // Delimiters the import could not read back (CsvEncoder::new takes any).
        for bad in ['"', '\n', '\r', 'a', '7', '\'', 'é'] {
            let format = ExportFormat::Csv {
                delimiter: bad,
                header: true,
                null_text: String::new(),
                line_break: LineBreak::Crlf,
                bom: false,
            };
            assert!(refused(d, &t, &table_request(&[], format)).contains("delimiter"), "{bad:?}");
        }
        let long_null = ExportFormat::Csv {
            delimiter: ';',
            header: false,
            null_text: "n".repeat(MAX_NULL_TEXT_CHARS + 1),
            line_break: LineBreak::Lf,
            bom: false,
        };
        assert!(refused(d, &t, &table_request(&[], long_null)).contains("NULL"));
        // Unknown and repeated columns, whatever the format.
        assert_eq!(refused(d, &t, &table_request(&["nope"], csv())), "unknown column nope");
        assert_eq!(
            refused(d, &t, &table_request(&["id", "id"], ExportFormat::Json {})),
            "column id is exported twice"
        );
        // INSERT: rows per statement, names one engine reads as one.
        for n in [0, MAX_ROWS_PER_STATEMENT + 1] {
            assert!(refused(d, &t, &table_request(&[], sql(None, n, false))).contains("rows per INSERT"));
        }
        assert!(Plan::new(d, &table_request(&[], sql(None, 1000, true)), &t).is_ok());
        for d in [Dialect::MySql, Dialect::Sqlite] {
            assert_eq!(
                refused(d, &t, &table_request(&["name", "Name"], sql(None, 1, false))),
                "column Name is named twice: an INSERT cannot name a column twice"
            );
            // Not a problem for CSV and JSON.
            assert!(Plan::new(d, &table_request(&["name", "Name"], csv()), &t).is_ok());
        }
        // A target table: a name the dialect can quote and keep; no CREATE of another one.
        let target = |name: &str| {
            Some(ObjectRef {
                schema: None,
                name: name.into(),
            })
        };
        assert!(Plan::new(d, &table_request(&[], sql(target("copy"), 1, false)), &t).is_ok());
        assert!(refused(d, &t, &table_request(&[], sql(target("copy"), 1, true))).contains("CREATE TABLE"));
        assert!(Plan::new(d, &table_request(&[], sql(Some(t.object.clone()), 1, true)), &t).is_ok());
        for bad in ["", " x", "a\0b", &"a".repeat(64)] {
            refused(d, &t, &table_request(&[], sql(target(bad), 1, false)));
        }
        assert!(refused(Dialect::MySql, &t, &table_request(&[], sql(target("emoji😀"), 1, false))).contains("cannot have"));
        // Names from the database that the dialect cannot quote.
        let odd = info(&["id", "a\0b"]);
        assert!(refused(d, &odd, &table_request(&[], ExportFormat::Json {})).contains("NUL"));
        let astral = info(&["id", "x😀"]);
        assert!(Plan::new(d, &table_request(&[], csv()), &astral).is_ok());
        assert!(refused(Dialect::MySql, &astral, &table_request(&[], csv())).contains("cannot have"));
        // Selected rows: refused without a usable key, deduplicated otherwise.
        let rows = |keys: Vec<RowKey>| ExportRequest {
            source: ExportSource::Rows {
                object: t.object.clone(),
                columns: vec![],
                keys,
            },
            format: csv(),
        };
        let key = |v: i64| RowKey(vec![("id".into(), CellValue::Int(v))]);
        assert_eq!(refused(d, &t, &rows(vec![])), "no row is selected");
        let mut view = t.clone();
        view.kind = ObjectKind::View;
        assert!(refused(d, &view, &rows(vec![key(1)])).contains("view"));
        let too_many: Vec<RowKey> = (0..=query::MAX_EXPORT_KEYS as i64).map(key).collect();
        assert!(refused(d, &t, &rows(too_many)).contains("at most"));
        let plan = Plan::new(d, &rows(vec![key(2), key(1), key(2)]), &t).unwrap();
        let Read::Keys(keys) = &plan.read else { panic!() };
        assert_eq!(keys, &vec![key(2), key(1)]);
        // SQL Server: not yet.
        assert!(refused(Dialect::SqlServer, &t, &table_request(&[], csv())).contains("SQL Server"));
    }

    // ---- Fake sessions ----

    struct NoCancel;

    #[async_trait]
    impl Canceller for NoCancel {
        async fn cancel(&self) -> AppResult<()> {
            Ok(())
        }
    }

    /// What a fake session does when its rows are streamed.
    #[derive(Clone, Copy, PartialEq)]
    enum Stream {
        /// Sends the rows, then ends.
        Rows,
        /// Sends the rows, then fails with a query error.
        FailAfterRows,
        /// Sends the rows, then waits until cancelled.
        WaitForCancel,
        /// Panics.
        Panic,
    }

    /// A SQL session that logs what runs on it and streams fixed rows.
    struct Fake {
        dialect: Dialect,
        info: TableInfo,
        rows: Vec<Vec<CellValue>>,
        stream: Stream,
        log: Arc<Mutex<Vec<String>>>,
        cancelled: Arc<AtomicBool>,
        gate: Option<Arc<Gate>>,
    }

    /// A step of a [`Fake`] that waits until released: `at` is the start of a statement
    /// (`execute`), or `table_info` / `table_ddl`. The step has run on the server and
    /// holds the job there; a driver cancel meanwhile has nothing to stop.
    struct Gate {
        at: &'static str,
        reached: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    struct FakeCancel(Arc<AtomicBool>);

    #[async_trait]
    impl Canceller for FakeCancel {
        async fn cancel(&self) -> AppResult<()> {
            self.0.store(true, SeqCst);
            Ok(())
        }
    }

    impl Fake {
        fn new(dialect: Dialect, rows: Vec<Vec<CellValue>>, stream: Stream) -> Fake {
            Fake {
                dialect,
                info: info(&["id", "body"]),
                rows,
                stream,
                log: Arc::default(),
                cancelled: Arc::default(),
                gate: None,
            }
        }

        /// The same session, holding the job at step `at` (see [`Gate`]).
        fn gated(mut self, at: &'static str) -> (Fake, Arc<Gate>) {
            let gate = Arc::new(Gate {
                at,
                reached: tokio::sync::Notify::new(),
                release: tokio::sync::Notify::new(),
            });
            self.gate = Some(gate.clone());
            (self, gate)
        }

        async fn step(&self, what: &str) {
            if let Some(gate) = &self.gate
                && what.starts_with(gate.at)
            {
                gate.reached.notify_one();
                gate.release.notified().await;
            }
        }

        fn logged(&self, what: String) {
            self.log.lock().unwrap().push(what);
        }
    }

    #[async_trait]
    impl SessionBase for Fake {
        fn server_version(&self) -> String {
            "fake".into()
        }
        async fn list_schemas(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
        async fn list_objects(&self, _: Option<&str>) -> AppResult<Vec<DbObject>> {
            Ok(vec![])
        }
        async fn count_rows(&self, _: &ObjectRef, _: u64) -> AppResult<RowCount> {
            Ok(RowCount::Exact(0))
        }
        fn canceller(&self) -> Arc<dyn Canceller> {
            Arc::new(FakeCancel(self.cancelled.clone()))
        }
        async fn close(&self) -> AppResult<()> {
            self.logged("close".into());
            Ok(())
        }
        async fn catalog(&self, _: Option<&str>) -> AppResult<Catalog> {
            Ok(Catalog {
                schema: None,
                tables: vec![],
            })
        }
        async fn list_databases(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
    }

    #[async_trait]
    impl Session for Fake {
        fn dialect(&self) -> Dialect {
            self.dialect
        }
        async fn query(&self, _: &Statement) -> AppResult<ResultSet> {
            Err(invalid("fake"))
        }
        async fn query_full(&self, _: &Statement) -> AppResult<ResultSet> {
            Err(invalid("fake"))
        }
        async fn apply(&self, _: &[Statement], _: &[bool]) -> AppResult<ApplyOutcome> {
            Err(invalid("fake"))
        }
        async fn table_info(&self, _: &ObjectRef) -> AppResult<TableInfo> {
            self.step("table_info").await;
            Ok(self.info.clone())
        }
        async fn table_ddl(&self, _: &ObjectRef) -> AppResult<String> {
            self.step("table_ddl").await;
            Ok("CREATE TABLE items (id text, body text)".into())
        }
        async fn execute(&self, sql: &str) -> AppResult<StatementOutcome> {
            self.logged(sql.into());
            self.step(sql).await;
            Ok(StatementOutcome {
                rows_affected: Some(0),
                ..Default::default()
            })
        }
        async fn list_routines(&self, _: Option<&str>) -> AppResult<Vec<DbRoutine>> {
            Ok(vec![])
        }
        async fn stream_rows(&self, stmt: &Statement, out: RowSender) -> AppResult<u64> {
            self.logged(format!("stream {}", stmt.sql));
            if self.stream == Stream::Panic {
                panic!("a driver bug");
            }
            let columns = self
                .info
                .columns
                .iter()
                .map(|c| ColumnMeta {
                    name: c.name.clone(),
                    type_name: c.type_name.clone(),
                })
                .collect();
            let gone = || AppError::new(ErrorKind::Cancelled, "query cancelled");
            out.send(RowBatch::Columns(columns)).await.map_err(|_| gone())?;
            for row in &self.rows {
                out.send(RowBatch::Rows(vec![row.clone()]))
                    .await
                    .map_err(|_| gone())?;
            }
            match self.stream {
                Stream::FailAfterRows => Err(AppError::new(ErrorKind::Query, "the server went away")),
                Stream::WaitForCancel => {
                    while !self.cancelled.load(SeqCst) && !out.is_closed() {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    Err(gone())
                }
                _ => Ok(self.rows.len() as u64),
            }
        }
    }

    struct DocsOnly;

    #[async_trait]
    impl SessionBase for DocsOnly {
        fn server_version(&self) -> String {
            "docs".into()
        }
        async fn list_schemas(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
        async fn list_objects(&self, _: Option<&str>) -> AppResult<Vec<DbObject>> {
            Ok(vec![])
        }
        async fn count_rows(&self, _: &ObjectRef, _: u64) -> AppResult<RowCount> {
            Ok(RowCount::Exact(0))
        }
        fn canceller(&self) -> Arc<dyn Canceller> {
            Arc::new(NoCancel)
        }
        async fn close(&self) -> AppResult<()> {
            Ok(())
        }
        async fn catalog(&self, _: Option<&str>) -> AppResult<Catalog> {
            Ok(Catalog {
                schema: None,
                tables: vec![],
            })
        }
        async fn list_databases(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
    }

    impl DocumentSession for DocsOnly {}
    impl KeyValueSession for DocsOnly {}

    #[test]
    fn export_refuses_documents() {
        for s in [
            AnySession::Documents(Arc::new(DocsOnly)),
            AnySession::KeyValue(Arc::new(DocsOnly)),
        ] {
            let e = exportable(&s).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert!(e.message.contains("not supported"), "{}", e.message);
        }
        for d in [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite] {
            let s = AnySession::Sql(Arc::new(Fake::new(d, vec![], Stream::Rows)));
            assert_eq!(exportable(&s).unwrap(), d);
        }
        let s = AnySession::Sql(Arc::new(Fake::new(Dialect::SqlServer, vec![], Stream::Rows)));
        assert!(exportable(&s).unwrap_err().message.contains("not supported yet"));
    }

    // ---- Jobs on a fake session ----

    fn text(s: &str) -> CellValue {
        CellValue::Text(s.into())
    }

    fn rows(n: usize) -> Vec<Vec<CellValue>> {
        (1..=n)
            .map(|i| vec![text(&i.to_string()), text(&format!("body {i}"))])
            .collect()
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    /// The events of a job, the last one final.
    struct Started {
        events: mpsc::UnboundedReceiver<TransferEvent>,
        start: TransferStart,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl Started {
        /// Every event until the final one; then checks that none follows.
        async fn finish(&mut self) -> Vec<TransferEvent> {
            let mut all = Vec::new();
            loop {
                let e = tokio::time::timeout(Duration::from_secs(10), self.events.recv())
                    .await
                    .expect("the job ended")
                    .expect("a final event");
                let last = !matches!(e, TransferEvent::Progress { .. });
                all.push(e);
                if last {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(self.events.try_recv().is_err(), "one final event only");
            all
        }

        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    async fn start_on(
        t: &Transfers,
        fake: Fake,
        format: ExportFormat,
        target: &Path,
    ) -> Started {
        start_with(t, fake, format, target, ByteBudget::new(STREAM_IN_FLIGHT_BYTES)).await
    }

    /// [`start_on`] with the bytes the job may keep in flight.
    async fn start_with(
        t: &Transfers,
        fake: Fake,
        format: ExportFormat,
        target: &Path,
        budget: Arc<ByteBudget>,
    ) -> Started {
        let req = table_request(&[], format);
        let plan = Plan::new(fake.dialect, &req, &fake.info).unwrap();
        let log = fake.log.clone();
        let job = t.begin("w", JobKind::Export).unwrap();
        let file = FileSink::create(target.to_path_buf(), &job).await.unwrap();
        let (tx, events) = mpsc::unbounded_channel();
        let sink: EventSink = Arc::new(move |e| {
            let _ = tx.send(e);
        });
        let start = launch_with(job, Arc::new(fake), file, plan, target, sink, budget);
        Started { events, start, log }
    }

    /// The statements the job ran: its snapshot, its read, its ROLLBACK, its close.
    fn assert_ended(log: &[String], d: Dialect) {
        let begin: Vec<&str> = match d {
            Dialect::Postgres => vec!["BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY"],
            Dialect::MySql => vec![
                "SET SESSION net_write_timeout = 600",
                "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ",
                "START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY",
            ],
            _ => vec!["PRAGMA query_only = ON", "BEGIN"],
        };
        assert_eq!(&log[..begin.len()], begin.as_slice(), "{log:?}");
        assert!(log[begin.len()].starts_with("stream SELECT "), "{log:?}");
        // MySQL / MariaDB end it whatever the session's `completion_type` (#826).
        let end = if d == Dialect::MySql { MYSQL_ROLLBACK } else { "ROLLBACK" };
        assert_eq!(&log[log.len() - 2..], [end, "close"], "{log:?}");
    }

    /// An event as JSON, to compare (the wire shape).
    fn json(e: &TransferEvent) -> serde_json::Value {
        serde_json::to_value(e).unwrap()
    }

    #[tokio::test]
    async fn finished_export_commits_and_ends_its_transaction() {
        for d in [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite] {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("items.csv");
            let t = Transfers::new();
            let mut job = start_on(&t, Fake::new(d, rows(3), Stream::Rows), csv(), &target).await;
            assert_eq!(job.start.file_name, "items.csv");
            assert_eq!(job.start.path, target.to_string_lossy());
            let events = job.finish().await;
            let want = "id,body\r\n1,body 1\r\n2,body 2\r\n3,body 3\r\n";
            assert_eq!(
                json(events.last().unwrap()),
                serde_json::json!({"event": "finished",
                    "data": {"rows": 3, "bytes": want.len(), "notes": []}}),
                "{d:?}"
            );
            assert_eq!(std::fs::read_to_string(&target).unwrap(), want, "{d:?}");
            assert_eq!(names_in(dir.path()), vec!["items.csv"], "{d:?}");
            assert_ended(&job.log(), d);
            assert_eq!(t.running("w"), 0);
        }
    }

    /// A cut value in the middle of an export: the export fails on that row, names it and
    /// its column (never the value), and nothing is left, not even the rows before it
    /// that already reached the file, nor an INSERT left open.
    #[tokio::test]
    async fn writer_error_abandons_the_file_and_names_the_row() {
        let cut = CellValue::LongText {
            preview: "abc".into(),
            len: 20_000,
        };
        let formats = [
            ("x.csv", csv()),
            ("x.json", ExportFormat::Json {}),
            ("x.sql", sql(None, 4, false)),
        ];
        for (name, format) in formats {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join(name);
            // Enough rows before it for several chunks to reach the file.
            let mut rs = rows(3000);
            for r in &mut rs {
                r[1] = text(&"y".repeat(100));
            }
            rs.insert(2002, vec![text("2003"), cut.clone()]);
            let t = Transfers::new();
            let fake = Fake::new(Dialect::Postgres, rs, Stream::Rows);
            let mut job = start_on(&t, fake, format, &target).await;
            let events = job.finish().await;
            assert_eq!(
                json(events.last().unwrap()),
                serde_json::json!({"event": "failed", "data": {"rows": 2002, "line": null,
                    "error": {"kind": "invalid",
                        "message": "row 2003, column body: a value was cut before export"}}}),
                "{name}"
            );
            assert!(names_in(dir.path()).is_empty(), "{name}: {:?}", names_in(dir.path()));
            assert_ended(&job.log(), Dialect::Postgres);
        }
    }

    /// The stream fails after some rows (the connection broke): the export fails with the
    /// stream's error, nothing is left, and an existing file under the chosen name stays.
    #[tokio::test]
    async fn stream_error_abandons_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("items.json");
        std::fs::write(&target, "an earlier export").unwrap();
        let t = Transfers::new();
        let fake = Fake::new(Dialect::MySql, rows(5000), Stream::FailAfterRows);
        let mut job = start_on(&t, fake, ExportFormat::Json {}, &target).await;
        let events = job.finish().await;
        let last = json(events.last().unwrap());
        assert_eq!(last["event"], "failed");
        assert_eq!(last["data"]["error"]["message"], "the server went away");
        assert_eq!(names_in(dir.path()), vec!["items.json"]);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "an earlier export");
        assert_ended(&job.log(), Dialect::MySql);
    }

    /// A cancel while the rows stream: `cancelled`, the file abandoned (an existing file
    /// under the chosen name kept), the transaction ended, the connection closed.
    #[tokio::test]
    async fn cancel_abandons_the_file_and_ends_the_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("items.csv");
        std::fs::write(&target, "kept").unwrap();
        let t = Transfers::new();
        let fake = Fake::new(Dialect::Sqlite, rows(10), Stream::WaitForCancel);
        let mut job = start_on(&t, fake, csv(), &target).await;
        // Let it stream its rows, then cancel as `transfer_cancel` does.
        tokio::time::sleep(Duration::from_millis(100)).await;
        t.cancel(&job.start.job_id).await.unwrap();
        let events = job.finish().await;
        assert_eq!(
            json(events.last().unwrap()),
            serde_json::json!({"event": "cancelled", "data": {"rows": 10}})
        );
        assert_eq!(names_in(dir.path()), vec!["items.csv"]);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept");
        assert_ended(&job.log(), Dialect::Sqlite);
        assert_eq!(t.running("w"), 0);
    }

    /// Rows wider than the budget: the bytes in flight (from the stream's channel to the
    /// file's writer thread) never exceed the budget plus one row, and every row arrives.
    #[tokio::test]
    async fn in_flight_bytes_stay_within_the_budget() {
        let body = |i: usize| text(&format!("{i}{}", "b".repeat(100_000)));
        let rs: Vec<Vec<CellValue>> = (1..=60).map(|i| vec![text(&i.to_string()), body(i)]).collect();
        let row = crate::driver::stream_budget::row_bytes(&rs[0]);
        let cap = 3 * row + row / 2;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("wide.csv");
        let t = Transfers::new();
        let budget = ByteBudget::new(cap);
        let fake = Fake::new(Dialect::Postgres, rs.clone(), Stream::Rows);
        let mut job = start_with(&t, fake, csv(), &target, budget.clone()).await;
        let events = job.finish().await;
        assert_eq!(json(events.last().unwrap())["event"], "finished", "{events:?}");
        let peak = budget.peak();
        assert!(peak <= cap + row, "peak {peak} over the budget {cap} + one row {row}");
        assert!(peak >= row, "measured: {peak}");
        assert_eq!(budget.held(), 0, "everything given back");
        let written = std::fs::read_to_string(&target).unwrap();
        assert_eq!(written.lines().count(), 61);
        assert!(written.ends_with(&format!("60,60{}\r\n", "b".repeat(100_000))));
    }

    /// A row larger than the whole budget still exports, alone.
    #[tokio::test]
    async fn a_row_larger_than_the_budget_exports_alone() {
        let mut rs = rows(3);
        rs[1][1] = text(&"z".repeat(1 << 20));
        let big = crate::driver::stream_budget::row_bytes(&rs[1]);
        let small = crate::driver::stream_budget::row_bytes(&rs[0]);
        let cap = 64 * 1024;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("big.csv");
        let t = Transfers::new();
        let budget = ByteBudget::new(cap);
        let fake = Fake::new(Dialect::MySql, rs, Stream::Rows);
        let mut job = start_with(&t, fake, csv(), &target, budget.clone()).await;
        let events = job.finish().await;
        assert_eq!(
            json(events.last().unwrap())["data"]["rows"],
            3,
            "{:?}",
            events.last()
        );
        assert_eq!(budget.peak(), big, "the big row alone (small rows: {small})");
        let written = std::fs::read_to_string(&target).unwrap();
        assert!(written.contains(&"z".repeat(1 << 20)));
        assert_eq!(names_in(dir.path()), vec!["big.csv"]);
    }

    /// A cancel while wide rows stream under a small budget: cancelled, the file
    /// abandoned, the transaction ended (a producer waiting for bytes is woken by the
    /// budget's close: `stream_budget::tests::close_wakes_waiting_producers`).
    #[tokio::test]
    async fn cancel_under_a_small_budget_abandons_the_file() {
        let mut rs = rows(20);
        for r in &mut rs {
            r[1] = text(&"w".repeat(50_000));
        }
        let cap = 2 * crate::driver::stream_budget::row_bytes(&rs[0]);
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("items.csv");
        let t = Transfers::new();
        let budget = ByteBudget::new(cap);
        let fake = Fake::new(Dialect::Postgres, rs, Stream::WaitForCancel);
        let mut job = start_with(&t, fake, csv(), &target, budget.clone()).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        t.cancel(&job.start.job_id).await.unwrap();
        let events = job.finish().await;
        assert_eq!(json(events.last().unwrap())["event"], "cancelled");
        assert!(names_in(dir.path()).is_empty(), "{:?}", names_in(dir.path()));
        assert!(budget.peak() <= cap);
        assert_ended(&job.log(), Dialect::Postgres);
    }

    /// A cancel that arrives before the job's task runs (the workspace closed while the
    /// connection opened): nothing is read, nothing is written.
    #[tokio::test]
    async fn cancel_before_the_first_read() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("items.csv");
        let t = Arc::new(Transfers::new());
        let fake = Fake::new(Dialect::Postgres, rows(10), Stream::Rows);
        let req = table_request(&[], csv());
        let plan = Plan::new(Dialect::Postgres, &req, &fake.info).unwrap();
        let log = fake.log.clone();
        let job = t.begin("w", JobKind::Export).unwrap();
        let file = FileSink::create(target.clone(), &job).await.unwrap();
        // A cancel while the job has no connection yet only raises the flag (and waits).
        let cancel = tokio::spawn({
            let (t, id) = (t.clone(), job.id.clone());
            async move { t.cancel(&id).await }
        });
        tokio::task::yield_now().await;
        assert!(job.is_cancelled());
        let (tx, mut events) = mpsc::unbounded_channel();
        let sink: EventSink = Arc::new(move |e| {
            let _ = tx.send(e);
        });
        let _ = launch(job, Arc::new(fake), file, plan, &target, sink);
        let e = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(json(&e), serde_json::json!({"event": "cancelled", "data": {"rows": 0}}));
        cancel.await.unwrap().unwrap();
        assert!(names_in(dir.path()).is_empty());
        assert_eq!(*log.lock().unwrap(), vec!["ROLLBACK", "close"]);
    }

    /// A cancel while the job waits on the server between the statements of its read, where
    /// the driver cancel finds nothing to stop (the step it waits on is not one it can
    /// interrupt, or it ends before the cancel lands): no statement starts after it, but
    /// the `ROLLBACK`. A cancel that lands once every row is read (during the `ROLLBACK`)
    /// abandons the file too. Each ends `cancelled` within the bound, the cancel answers
    /// `Ok`, and neither the file nor its part file is left; the file already there stays.
    /// Before #587, a cancel during the snapshot or the metadata reads let the job go on to
    /// start its SELECT, which nobody stopped once the cancel's re-sends were over.
    #[tokio::test]
    async fn cancel_between_statements_starts_no_other() {
        const MY_TIMEOUT: &str = "SET SESSION net_write_timeout = 600";
        const MY_ISOLATION: &str = "SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ";
        const MY_SNAPSHOT: &str = "START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY";
        const PG_SNAPSHOT: &str = "BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY";
        let cases: [(Dialect, &str, ExportFormat, Vec<&str>); 6] = [
            // Before the snapshot, then while it opens.
            (
                Dialect::MySql,
                MY_TIMEOUT,
                csv(),
                vec![MY_TIMEOUT, MYSQL_ROLLBACK, "close"],
            ),
            (
                Dialect::MySql,
                MY_SNAPSHOT,
                csv(),
                vec![MY_TIMEOUT, MY_ISOLATION, MY_SNAPSHOT, MYSQL_ROLLBACK, "close"],
            ),
            (
                Dialect::Sqlite,
                "BEGIN",
                csv(),
                vec!["PRAGMA query_only = ON", "BEGIN", "ROLLBACK", "close"],
            ),
            // Inside the snapshot, before the read: the table's metadata, its DDL.
            (
                Dialect::Postgres,
                "table_info",
                csv(),
                vec![PG_SNAPSHOT, "ROLLBACK", "close"],
            ),
            (
                Dialect::Postgres,
                "table_ddl",
                sql(None, 1, true),
                vec![PG_SNAPSHOT, "ROLLBACK", "close"],
            ),
            // After the last row.
            (
                Dialect::Postgres,
                "ROLLBACK",
                csv(),
                vec![PG_SNAPSHOT, "stream", "ROLLBACK", "close"],
            ),
        ];
        for (d, at, format, want) in cases {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("items.out");
            std::fs::write(&target, "kept").unwrap();
            let t = Transfers::new();
            let (fake, gate) = Fake::new(d, rows(3), Stream::Rows).gated(at);
            let mut job = start_on(&t, fake, format, &target).await;
            gate.reached.notified().await;
            let id = job.start.job_id.clone();
            let mut cancel = std::pin::pin!(t.cancel(&id));
            // Its first poll raises the flag (and sends the driver cancel), then waits for
            // the job to end.
            tokio::select! {
                biased;
                _ = &mut cancel => panic!("{at}: the job ended while held"),
                _ = std::future::ready(()) => {}
            }
            gate.release.notify_one();
            let (answer, events) = tokio::join!(
                tokio::time::timeout(Duration::from_secs(10), &mut cancel),
                job.finish()
            );
            assert!(answer.expect("the cancel answered").is_ok(), "{at}");
            let last = json(events.last().unwrap());
            assert_eq!(last["event"], "cancelled", "{at}: {last}");
            let log: Vec<String> = job
                .log()
                .iter()
                .map(|l| {
                    if l.starts_with("stream ") {
                        "stream".into()
                    } else {
                        l.clone()
                    }
                })
                .collect();
            assert_eq!(log, want, "{at}");
            assert_eq!(names_in(dir.path()), vec!["items.out"], "{at}");
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "kept", "{at}");
            assert_eq!(t.running("w"), 0, "{at}");
        }
    }

    /// The issue's comment on #488: a job whose task panics still sends exactly one final
    /// event (`failed`), leaves the registry and removes its part file.
    #[tokio::test]
    async fn panicking_job_still_reports_failed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("items.csv");
        let t = Transfers::new();
        let fake = Fake::new(Dialect::Postgres, rows(3), Stream::Panic);
        let mut job = start_on(&t, fake, csv(), &target).await;
        let events = job.finish().await;
        assert_eq!(events.len(), 1);
        assert_eq!(
            json(&events[0]),
            serde_json::json!({"event": "failed", "data": {"rows": 0, "line": null,
                "error": {"kind": "io", "message": STOPPED_UNEXPECTEDLY}}})
        );
        assert_eq!(t.running("w"), 0, "the job left the registry");
        tokio::time::timeout(Duration::from_secs(10), async {
            while !names_in(dir.path()).is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the part file is removed");
    }

    /// Selected rows that no longer exist are counted in a note; the rows that do are the
    /// file. A key that finds more rows than were selected fails the export.
    #[tokio::test]
    async fn missing_rows_are_noted() {
        let dir = tempfile::tempdir().unwrap();
        let t = Transfers::new();
        let key = |v: &str| RowKey(vec![("id".into(), text(v))]);
        for (found, selected, outcome) in [
            (2, 5, serde_json::json!(["3 selected rows no longer exist"])),
            (1, 2, serde_json::json!(["1 selected row no longer exists"])),
            (2, 2, serde_json::json!([])),
            (3, 2, serde_json::Value::Null),
        ] {
            let target = dir.path().join(format!("{found}-{selected}.csv"));
            let fake = Fake::new(Dialect::Postgres, rows(found), Stream::Rows);
            let req = ExportRequest {
                source: ExportSource::Rows {
                    object: fake.info.object.clone(),
                    columns: vec![],
                    keys: (0..selected).map(|i| key(&i.to_string())).collect(),
                },
                format: csv(),
            };
            let plan = Plan::new(Dialect::Postgres, &req, &fake.info).unwrap();
            let job = t.begin("w", JobKind::Export).unwrap();
            let file = FileSink::create(target.clone(), &job).await.unwrap();
            let (tx, mut events) = mpsc::unbounded_channel();
            let sink: EventSink = Arc::new(move |e| {
                let _ = tx.send(e);
            });
            let _ = launch(job, Arc::new(fake), file, plan, &target, sink);
            let mut last = None;
            while let Some(e) = events.recv().await {
                last = Some(json(&e));
            }
            let last = last.unwrap();
            if outcome.is_null() {
                assert_eq!(last["event"], "failed", "{last}");
                assert!(!target.exists());
            } else {
                assert_eq!(last["event"], "finished", "{last}");
                assert_eq!(last["data"]["notes"], outcome);
                assert_eq!(last["data"]["rows"], found);
            }
        }
    }

    /// SQL files replay as they were read: generated columns left out, identity values kept,
    /// views and sequence defaults refused with DROP / CREATE, one table name everywhere.
    #[test]
    fn sql_files_replay_what_they_read() {
        let mut t = info(&["id", "a", "g"]);
        t.columns[0].auto_increment = true;
        t.columns[2].generated = true;
        let sql_req = |columns: &[&str], table: Option<ObjectRef>, drop: bool, create: bool| {
            table_request(
                columns,
                ExportFormat::Sql {
                    table,
                    rows_per_statement: 1,
                    drop_table: drop,
                    create_table: create,
                },
            )
        };
        // Generated columns: out of the INSERTs (and of the statement that reads them), not
        // out of a CSV.
        for d in [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite] {
            let plan = Plan::new(d, &sql_req(&[], None, true, true), &t).unwrap();
            assert_eq!(plan.names(&t), vec!["id", "a"], "{d:?}");
            let (stmt, _) = &plan.statements(&t).unwrap()[0];
            assert!(!stmt.sql.contains(&quote_ident(d, "g")), "{d:?}: {}", stmt.sql);
            let csv_plan = Plan::new(d, &table_request(&[], csv()), &t).unwrap();
            assert_eq!(csv_plan.names(&t), vec!["id", "a", "g"], "{d:?}");
            assert_eq!(
                refused(d, &t, &sql_req(&["g"], None, false, false)),
                ONLY_GENERATED,
                "{d:?}"
            );
        }
        // One table name in DROP, CREATE and INSERT: as the DDL writes it.
        let target = |d| Plan::new(d, &sql_req(&[], None, true, true), &t).unwrap().sql_target();
        assert_eq!(target(Dialect::Postgres), t.object);
        for d in [Dialect::MySql, Dialect::Sqlite] {
            assert_eq!(
                target(d),
                ObjectRef {
                    schema: None,
                    name: "items".into()
                },
                "{d:?}"
            );
        }
        let other = ObjectRef {
            schema: Some("copies".into()),
            name: "items_copy".into(),
        };
        let plan = Plan::new(Dialect::MySql, &sql_req(&[], Some(other.clone()), false, false), &t)
            .unwrap();
        assert_eq!(plan.sql_target(), other, "a table the user named stays as named");
        // PostgreSQL identity: OVERRIDING SYSTEM VALUE, and the sequence set after the rows
        // when the file creates the table.
        let plan = Plan::new(Dialect::Postgres, &sql_req(&[], None, false, true), &t).unwrap();
        let names = plan.names(&t);
        let (mut writer, start) = Writer::new(&plan, &t, &names, Some("CREATE TABLE x ()")).unwrap();
        assert!(start.contains("CREATE TABLE x ();"), "{start}");
        let mut out = start;
        writer
            .row(&mut out, &names, &[CellValue::Int(7), CellValue::Int(1)])
            .unwrap();
        writer.end(&mut out);
        assert!(
            out.contains(r#"INSERT INTO "app"."items" ("id", "a") OVERRIDING SYSTEM VALUE VALUES (7, 1);"#),
            "{out}"
        );
        assert!(
            out.ends_with(
                "SELECT setval(s.seq, GREATEST(p.seqmin, LEAST(p.seqmax, CASE WHEN p.seqincrement > 0 THEN t.hi ELSE t.lo END))) \
                 FROM (SELECT pg_get_serial_sequence('\"app\".\"items\"', 'id')::regclass AS seq) AS s \
                 JOIN pg_catalog.pg_sequence AS p ON p.seqrelid = s.seq \
                 CROSS JOIN (SELECT max(\"id\") AS hi, min(\"id\") AS lo FROM \"app\".\"items\") AS t WHERE t.hi IS NOT NULL;\n"
            ),
            "{out}"
        );
        // A serial column (a nextval default) cannot be created by the file.
        let mut serial = info(&["id", "a"]);
        serial.columns[0].auto_increment = true;
        serial.columns[0].default = Some("nextval('app.items_id_seq'::regclass)".into());
        assert_eq!(
            refused(Dialect::Postgres, &serial, &sql_req(&[], None, true, true)),
            SEQUENCE_DDL
        );
        let rows_only = Plan::new(Dialect::Postgres, &sql_req(&[], None, false, false), &serial).unwrap();
        let names = rows_only.names(&serial);
        let (mut writer, mut out) = Writer::new(&rows_only, &serial, &names, None).unwrap();
        writer
            .row(&mut out, &names, &[CellValue::Int(1), CellValue::Int(2)])
            .unwrap();
        assert!(!out.contains("OVERRIDING") && !out.contains("setval"), "{out}");
        // DROP TABLE comes with CREATE TABLE only.
        for d in [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite] {
            assert_eq!(refused(d, &t, &sql_req(&[], None, true, false)), DROP_WITHOUT_CREATE, "{d:?}");
        }
        // A view: rows only, into a table the user names; CSV and JSON as usual.
        let mut view = info(&["a", "b"]);
        view.kind = ObjectKind::View;
        view.row_key = None;
        for (drop, create) in [(false, true), (true, true)] {
            assert_eq!(
                refused(Dialect::Postgres, &view, &sql_req(&[], Some(other.clone()), drop, create)),
                VIEW_STRUCTURE
            );
        }
        assert_eq!(refused(Dialect::MySql, &view, &sql_req(&[], None, false, false)), VIEW_TARGET);
        assert_eq!(
            refused(Dialect::MySql, &view, &sql_req(&[], Some(view.object.clone()), false, false)),
            VIEW_TARGET
        );
        assert!(Plan::new(Dialect::MySql, &sql_req(&[], Some(other), false, false), &view).is_ok());
        assert!(Plan::new(Dialect::MySql, &table_request(&[], csv()), &view).is_ok());
    }
}

#[cfg(test)]
mod result_tests {
    use super::*;

    const SQL_RESULT: &str = r#"{"source":{"kind":"sqlResult","sessionId":"s1","sql":"SELECT id, name FROM items","columns":[1,0]},"format":{"kind":"sql","table":{"schema":null,"name":"copy"},"rowsPerStatement":50,"dropTable":false,"createTable":false}}"#;

    fn parse(json: &str) -> Result<ExportRequest, serde_json::Error> {
        serde_json::from_str(json)
    }

    #[test]
    fn sql_result_request_shape() {
        let r = parse(SQL_RESULT).unwrap();
        let ExportSource::SqlResult {
            session_id,
            sql,
            columns,
        } = &r.source
        else {
            panic!("{r:?}")
        };
        assert_eq!(
            (session_id.as_str(), sql.as_str(), columns.as_slice()),
            ("s1", "SELECT id, name FROM items", &[1usize, 0][..])
        );
        // A path slipped into the source is refused.
        let e = parse(
            r#"{"source":{"kind":"sqlResult","sessionId":"s","sql":"SELECT 1","columns":[],"path":"/tmp/x"},"format":{"kind":"json"}}"#,
        )
        .unwrap_err();
        assert!(e.to_string().contains("unknown field"), "{e}");
        assert_eq!(suggested(&r), ("result".to_string(), SaveKind::Sql));
    }

    fn ran(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn export_is_bound_to_what_the_tab_ran() {
        let sent = ran(&[
            "SELECT * FROM t LIMIT 300",
            "SELECT * FROM u LIMIT 300 OFFSET 5",
            "SELECT * FROM x LIMIT 300; -- done",
            "SELECT * FROM y LIMIT 300 /* note */",
            "select 1;",
        ]);
        // As sent, or as written before the automatic limit.
        for ok in [
            "SELECT * FROM t LIMIT 300",
            "SELECT * FROM t",
            "SELECT * FROM u OFFSET 5",
            "SELECT * FROM x; -- done",
            "SELECT * FROM y /* note */",
            "select 1;",
        ] {
            assert!(ran_by_tab(&sent, ok), "{ok}");
        }
        // Anything else is refused, however close.
        for refused in [
            "SELECT * FROM t2",
            "SELECT * FROM t LIMIT 30",
            "SELECT * FROM t WHERE 1",
            "SELECT * FROM u",
            "SELECT * FROM t; DELETE FROM t",
            "select 2;",
            "",
            "SELECT 300 * FROM t",
        ] {
            assert!(!ran_by_tab(&sent, refused), "{refused:?}");
        }
        // Only a limit clause may stand between them.
        assert!(!ran_by_tab(&ran(&["SELECT a, b FROM t"]), "SELECT a FROM t"));
        assert!(!ran_by_tab(&ran(&["SELECT * FROM t LIMIT 1; DROP TABLE t"]), "SELECT * FROM t"));
        assert!(!ran_by_tab(&[], "SELECT 1"));
        // Only where the editor puts it: never inside a CTE or a subquery, never before
        // anything but the end or a top-level OFFSET, never TOP (no SQL Server export).
        for (s, w) in [
            (
                "WITH c AS (SELECT * FROM t LIMIT 300) SELECT * FROM c",
                "WITH c AS (SELECT * FROM t) SELECT * FROM c",
            ),
            ("SELECT * FROM (SELECT * FROM t LIMIT 300) x", "SELECT * FROM (SELECT * FROM t) x"),
            (
                "SELECT * FROM (SELECT * FROM t LIMIT 300 OFFSET 5) x",
                "SELECT * FROM (SELECT * FROM t OFFSET 5) x",
            ),
            (
                "SELECT * FROM (SELECT * FROM t LIMIT 300 OFFSET 5 /* ( */) x",
                "SELECT * FROM (SELECT * FROM t OFFSET 5 /* ( */) x",
            ),
            ("SELECT * FROM t LIMIT 300 WHERE 1", "SELECT * FROM t WHERE 1"),
            ("SELECT * FROM w LIMIT 300 FOR UPDATE", "SELECT * FROM w FOR UPDATE"),
            ("SELECT TOP (300) * FROM v", "SELECT * FROM v"),
            ("SELECT * FROM t LIMIT 300; SELECT 2", "SELECT * FROM t; SELECT 2"),
        ] {
            assert!(!ran_by_tab(&ran(&[s]), w), "{w:?}");
        }
        // Multi-byte text around the clause.
        assert!(ran_by_tab(&ran(&["SELECT 'é' AS x LIMIT 10"]), "SELECT 'é' AS x"));
        assert!(ran_by_tab(
            &ran(&["SELECT * FROM t LIMIT 10 OFFSET (SELECT 1) ;"]),
            "SELECT * FROM t OFFSET (SELECT 1) ;"
        ));
    }

    fn request(sql: &str, format: ExportFormat) -> ExportRequest {
        ExportRequest {
            source: ExportSource::SqlResult {
                session_id: "s1".into(),
                sql: sql.into(),
                columns: vec![],
            },
            format,
        }
    }

    fn json() -> ExportFormat {
        ExportFormat::Json {}
    }

    fn sql_format(table: Option<&str>, drop_table: bool, create_table: bool) -> ExportFormat {
        ExportFormat::Sql {
            table: table.map(|name| ObjectRef {
                schema: None,
                name: name.into(),
            }),
            rows_per_statement: 100,
            drop_table,
            create_table,
        }
    }

    fn refusal(d: Dialect, ran_: &[&str], sql: &str, format: ExportFormat) -> String {
        let req = request(sql, format);
        ResultPlan::new("ws", "ws", d, &ran(ran_), sql, &req)
            .unwrap_err()
            .message
    }

    #[test]
    fn export_result_refuses_writes() {
        for d in [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite] {
            // The statement is checked before what the tab ran: a write the tab ran (and
            // the user confirmed then) is still never run again.
            for write in [
                "DELETE FROM t",
                "UPDATE t SET a = 1",
                "INSERT INTO t VALUES (1)",
                "DROP TABLE t",
                "SELECT 1; DELETE FROM t",
                "SELECT * FROM t FOR UPDATE",
                "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
                "CALL p()",
                "",
            ] {
                assert_eq!(
                    refusal(d, &[write], write, json()),
                    RESULT_NOT_A_READ,
                    "{d:?} {write:?}"
                );
            }
        }
        // Functions with side effects, per engine.
        assert_eq!(
            refusal(Dialect::Postgres, &["SELECT nextval('s')"], "SELECT nextval('s')", json()),
            RESULT_NOT_A_READ
        );
        assert_eq!(
            refusal(
                Dialect::Postgres,
                &["SELECT pg_terminate_backend(1)"],
                "SELECT pg_terminate_backend(1)",
                json()
            ),
            RESULT_NOT_A_READ
        );
        assert_eq!(
            refusal(Dialect::MySql, &["SELECT GET_LOCK('a', 1)"], "SELECT GET_LOCK('a', 1)", json()),
            RESULT_NOT_A_READ
        );
        // A MySQL executable comment read as code.
        assert_eq!(
            refusal(
                Dialect::MySql,
                &["SELECT 1 /*!; DELETE FROM t */"],
                "SELECT 1 /*!; DELETE FROM t */",
                json()
            ),
            RESULT_NOT_A_READ
        );
    }

    #[test]
    fn export_result_checks_before_anything() {
        let d = Dialect::Postgres;
        let q = "SELECT * FROM t";
        // Not what the tab ran.
        assert_eq!(refusal(d, &["SELECT * FROM u"], q, json()), RESULT_NOT_RAN);
        // Another workspace's session.
        let req = request(q, json());
        let e = ResultPlan::new("ws", "other", d, &ran(&[q]), q, &req).unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
        // Engines the export cannot stream from.
        for d in [Dialect::SqlServer, Dialect::ClickHouse] {
            let e = ResultPlan::new("ws", "ws", d, &ran(&[q]), q, &req).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{d:?}");
        }
        // SQL INSERTs need a table, and a result has no DDL.
        assert_eq!(refusal(d, &[q], q, sql_format(None, false, false)), RESULT_TABLE_NEEDED);
        assert_eq!(refusal(d, &[q], q, sql_format(Some("c"), false, true)), RESULT_STRUCTURE);
        assert_eq!(refusal(d, &[q], q, sql_format(Some("c"), true, true)), RESULT_STRUCTURE);
        assert!(refusal(d, &[q], q, sql_format(Some(""), false, false)).contains("name"));
        // A column chosen twice.
        let mut req = request(q, json());
        if let ExportSource::SqlResult { columns, .. } = &mut req.source {
            *columns = vec![0, 2, 0];
        }
        let e = ResultPlan::new("ws", "ws", d, &ran(&[q]), q, &req).unwrap_err();
        assert!(e.message.contains("twice"), "{e:?}");
        // Accepted.
        let plan = ResultPlan::new("ws", "ws", d, &ran(&[q]), q, &request(q, sql_format(Some("c"), false, false)))
            .unwrap();
        assert_eq!(plan.sql, q);
    }

    fn meta(names: &[&str]) -> Vec<crate::driver::ColumnMeta> {
        names
            .iter()
            .map(|n| crate::driver::ColumnMeta {
                name: n.to_string(),
                type_name: "text".into(),
            })
            .collect()
    }

    #[test]
    fn result_columns_by_position() {
        let shape = |columns: Vec<usize>, format: ExportFormat| ResultShape {
            dialect: Dialect::Postgres,
            columns,
            format,
        };
        let cols = meta(&["a", "b", "c"]);
        assert_eq!(
            shape(vec![], json()).names(&cols).unwrap(),
            (ran(&["a", "b", "c"]), None)
        );
        assert_eq!(
            shape(vec![2, 0], json()).names(&cols).unwrap(),
            (ran(&["c", "a"]), Some(vec![2, 0]))
        );
        let e = shape(vec![3], json()).names(&cols).unwrap_err();
        assert!(e.message.contains("not in the result"), "{e:?}");
        // A name given twice cannot be an INSERT's column list; CSV and JSON keep it.
        let twice = meta(&["id", "id"]);
        assert!(shape(vec![], json()).names(&twice).is_ok());
        let e = shape(vec![], sql_format(Some("c"), false, false))
            .names(&twice)
            .unwrap_err();
        assert!(e.message.contains("named twice"), "{e:?}");
        assert!(shape(vec![], json()).names(&[]).is_err());
    }
}
