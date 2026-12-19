//! SQLite driver. One `rusqlite::Connection` behind a std mutex; every call runs in
//! `spawn_blocking`. Cancellation goes through SQLite's `InterruptHandle`, which is
//! independent of the mutex so it works while `execute` holds the connection.
//!
//! After `close()`, every session call returns `ErrorKind::ConnectionLost`.
//!
//! `apply` runs `BEGIN IMMEDIATE` … `COMMIT` inside one `with_conn` call: the mutex keeps
//! every other call out of the transaction. An interrupt cancels the running statement
//! (SQLite may then roll the transaction back itself; the explicit ROLLBACK is best effort).
//! A transaction still open after it closes the connection: the session is then lost.

use std::borrow::Cow;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, InterruptHandle, OpenFlags, OptionalExtension, ToSql};

use super::cancel::StatementCancel;
use super::catalog::{Catalog, CatalogColumn, DbRoutine, group_rows};
use super::dml::{self, ApplyOutcome};
use super::graph::{
    self, GraphBuilder, GraphCap, GraphColumn, GraphLimits, GraphLink, GraphNote, GraphRead,
    SchemaGraph, schema_not_found, text_bytes,
};
use super::meta::{
    ColumnInfo, FkNeed, ForeignKeyInfo, IndexInfo, TableInfo, derive_row_key, mark_fk_owners,
    non_null_default, object_not_found, sort_indexes,
};
use super::query::{SqlParam, Statement, is_binary};
use super::sql::{qualified, quote_ident};
use super::{
    Canceller, ColumnMeta, DbObject, Dialect, ObjectKind, ObjectRef, ResultSet, RowCount, Session,
    SessionBase, StatementOutcome,
};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::value::{CellValue, MAX_RESULT_ROWS, bytes_value, float_value, int_value, text_cell};

struct SqliteSession {
    conn: Arc<Mutex<Option<Connection>>>,
    interrupt: Arc<InterruptHandle>,
    version: String,
    /// The file opened (the path as given), whose identity a guarded commit reads again.
    file: PathBuf,
    /// `Session::server_identity`: the [`file_identity`] of `file` once SQLite opened it
    /// (#790).
    server: Option<String>,
    /// Whether `ddl_context` and `apply_ddl` answer (`structure`): the driver kind's
    /// `structure_editing_ready`, or a test session ([`connect_sqlite_editing_structure`]).
    structure_editing: bool,
}

struct SqliteCanceller(Arc<InterruptHandle>);

#[async_trait]
impl Canceller for SqliteCanceller {
    async fn cancel(&self) -> AppResult<()> {
        self.0.interrupt();
        Ok(())
    }
}

fn map_err(e: rusqlite::Error) -> AppError {
    if let rusqlite::Error::SqliteFailure(f, _) = &e
        && f.code == rusqlite::ErrorCode::OperationInterrupted
    {
        return AppError::new(ErrorKind::Cancelled, "query cancelled");
    }
    // The extended result code (`SQLITE_READONLY_…`): its low byte is the primary code.
    let code = match &e {
        rusqlite::Error::SqliteFailure(f, _) => u16::try_from(f.extended_code).ok(),
        _ => None,
    };
    let error = AppError::new(ErrorKind::Query, e.to_string());
    match code {
        Some(code) => error.with_code(code),
        None => error,
    }
}

pub async fn connect_sqlite(path: &Path) -> AppResult<Arc<dyn Session>> {
    let structure_editing = super::structure_editing_ready(super::DriverKind::Sqlite);
    open_sqlite(path, OpenFlags::SQLITE_OPEN_READ_WRITE, structure_editing).await
}

/// Tests only: [`connect_sqlite`] with structure editing on, whatever
/// `structure_editing_ready` says, so the integration tests reach `ddl_context` and
/// `apply_ddl` before the SQLite arm is turned on (by its own pull request, with the
/// interface). An explicit constructor, not a switch: nothing in the app calls it, every
/// session the manager opens goes through [`connect_sqlite`].
#[doc(hidden)]
pub async fn connect_sqlite_editing_structure(path: &Path) -> AppResult<Arc<dyn Session>> {
    open_sqlite(path, OpenFlags::SQLITE_OPEN_READ_WRITE, true).await
}

/// [`connect_sqlite`], the file opened read-only (`SQLITE_OPEN_READONLY`): nothing sent on
/// this session can write it, whatever its pragmas say (metrics board sessions).
pub async fn connect_sqlite_read_only(path: &Path) -> AppResult<Arc<dyn Session>> {
    open_sqlite(path, OpenFlags::SQLITE_OPEN_READ_ONLY, false).await
}

async fn open_sqlite(
    path: &Path,
    mode: OpenFlags,
    structure_editing: bool,
) -> AppResult<Arc<dyn Session>> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let flags = mode | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        // The bundled SQLite is built with SQLITE_USE_URI, so a user path starting with
        // `file:` would be read as a URI. A `./` prefix makes it a plain relative path.
        let open_path = if path.to_string_lossy().starts_with("file:") {
            Path::new(".").join(&path)
        } else {
            path.clone()
        };
        let conn = Connection::open_with_flags(&open_path, flags).map_err(|e| {
            let missing = matches!(
                &e,
                rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::CannotOpen
            ) && !path.exists();
            if missing {
                AppError::new(
                    ErrorKind::NotFound,
                    format!("database file not found: {}", path.display()),
                )
            } else {
                AppError::new(
                    ErrorKind::Connection,
                    e.to_string().replace(
                        &open_path.display().to_string(),
                        &path.display().to_string(),
                    ),
                )
            }
        })?;
        // Opening is lazy; touch the file so a non-database file fails here.
        conn.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))
            .map_err(|e| AppError::new(ErrorKind::Connection, e.to_string()))?;
        let interrupt = Arc::new(conn.get_interrupt_handle());
        // The file SQLite just opened (the query above read it): what a commit compares
        // the file at the same path with (#790).
        let server = file_identity(&open_path);
        let session: Arc<dyn Session> = Arc::new(SqliteSession {
            conn: Arc::new(Mutex::new(Some(conn))),
            interrupt,
            version: rusqlite::version().to_string(),
            file: open_path,
            server,
            structure_editing,
        });
        Ok(session)
    })
    .await
    .map_err(AppError::from)?
}

impl SqliteSession {
    /// `query` / `query_full`; `full` keeps text whole.
    async fn query_with(&self, stmt: &Statement, full: bool) -> AppResult<ResultSet> {
        let stmt = stmt.clone();
        self.with_conn(move |c| {
            let mut prepared = c.prepare(&stmt.sql).map_err(map_err)?;
            read_rows(
                &mut prepared,
                rusqlite::params_from_iter(stmt.params.iter()),
                full,
            )
        })
        .await
    }

    async fn with_conn<T, F>(&self, f: F) -> AppResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> AppResult<T> + Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| AppError::new(ErrorKind::ConnectionLost, "connection poisoned"))?;
            match guard.as_ref() {
                Some(c) => f(c),
                None => Err(AppError::new(ErrorKind::ConnectionLost, "session closed")),
            }
        })
        .await
        .map_err(AppError::from)?
    }
}

/// Columns of one catalog object, in definition order. A problem of the object itself (a
/// view whose base table was dropped, a virtual table whose module is not loaded, a
/// column name that is not UTF-8) lists it without columns instead of failing the whole
/// catalog; a database error other than SQLITE_ERROR (cancelled, busy, I/O, corrupt, out
/// of memory) fails the catalog, so a partial one is never cached as complete.
fn object_columns(c: &Connection, schema: &str, name: &str) -> AppResult<Vec<CatalogColumn>> {
    let read = || -> rusqlite::Result<Vec<CatalogColumn>> {
        let mut st = c.prepare("SELECT name, type FROM pragma_table_info(?1, ?2) ORDER BY cid")?;
        st.query_map([name, schema], |r| {
            Ok(CatalogColumn {
                name: r.get(0)?,
                type_name: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            })
        })?
        .collect()
    };
    match read() {
        Ok(cols) => Ok(cols),
        Err(rusqlite::Error::SqliteFailure(f, msg))
            if f.extended_code & 0xff != rusqlite::ffi::SQLITE_ERROR =>
        {
            Err(map_err(rusqlite::Error::SqliteFailure(f, msg)))
        }
        Err(_) => Ok(Vec::new()),
    }
}

/// `full` keeps text whole.
fn cell(v: ValueRef<'_>, full: bool) -> CellValue {
    match v {
        ValueRef::Null => CellValue::Null,
        ValueRef::Integer(i) => int_value(i),
        ValueRef::Real(f) => float_value(f),
        ValueRef::Text(t) => text_cell(String::from_utf8_lossy(t).into_owned(), full),
        ValueRef::Blob(b) => bytes_value(b),
    }
}

impl ToSql for SqlParam {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        match self {
            SqlParam::Text(s) => s.to_sql(),
            SqlParam::Bytes(b) => b.to_sql(),
        }
    }
}

fn read_rows(
    stmt: &mut rusqlite::Statement<'_>,
    params: impl rusqlite::Params,
    full: bool,
) -> AppResult<ResultSet> {
    let columns: Vec<ColumnMeta> = stmt
        .columns()
        .map(|c| ColumnMeta {
            name: c.name().to_string(),
            type_name: c.decl_type().unwrap_or("").to_string(),
        })
        .collect();
    let n = columns.len();
    let mut rows = Vec::new();
    let mut truncated = false;
    let mut q = stmt.query(params).map_err(map_err)?;
    while let Some(row) = q.next().map_err(map_err)? {
        if rows.len() == MAX_RESULT_ROWS {
            // One row past the cap: stop stepping, the statement is reset on drop.
            truncated = true;
            break;
        }
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(cell(row.get_ref(i).map_err(map_err)?, full));
        }
        rows.push(out);
    }
    Ok(ResultSet {
        columns,
        rows,
        truncated,
    })
}

/// The identity of the database file at `path` (`Session::server_identity`, #790): its
/// device and inode (Unix) or its volume serial number and file index (Windows), and its
/// creation time where the file system keeps one (Linux `statx`, macOS, Windows). Another
/// file put at the same path (moved, copied or restored over a deleted one) has another
/// inode / file index, or, when the file system hands the same inode number out again,
/// another creation time. Not seen: a file overwritten in place (same inode, same creation
/// time), and on Linux file systems without a creation time an inode number reused at once;
/// ReFS file ids wider than 64 bits are cut to the 64 the call returns. A network file
/// system can refuse wrongly (an NFS remount gives another device; CIFS mounted with
/// `noserverino` makes inode numbers up). `None` when it cannot be read (an in-memory
/// database, a file gone): such sessions are only compared with sessions that read none.
///
/// On Unix it is read by PATH (`stat`), never through a descriptor: closing any descriptor
/// of a file releases every POSIX lock the process holds on it, SQLite's own included
/// ("How To Corrupt An SQLite Database File" §2.2), which would let another program write
/// in the middle of a commit. Windows locks are not released by closing another handle.
fn file_identity(path: &Path) -> Option<String> {
    let what = path_identity(path)?;
    Some(dml::server_identity_of(&format!("sqlite:file:{what}")))
}

#[cfg(unix)]
fn path_identity(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    let created = m
        .created()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().to_string())
        .unwrap_or_default();
    Some(format!("{}:{}:{created}", m.dev(), m.ino()))
}

#[cfg(windows)]
fn path_identity(path: &Path) -> Option<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let file = std::fs::File::open(path).ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is the open `file`'s, and `info` a valid out-parameter.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    if ok == 0 {
        return None;
    }
    let created = (u64::from(info.ftCreationTime.dwHighDateTime) << 32)
        | u64::from(info.ftCreationTime.dwLowDateTime);
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Some(format!("{}:{index}:{created}", info.dwVolumeSerialNumber))
}

#[cfg(not(any(unix, windows)))]
fn path_identity(_: &Path) -> Option<String> {
    None
}

/// The transaction of `apply` (see the module docs); `probes` as in `apply_probed`.
///
/// With a `guard` (`Session::apply_guarded`), once `BEGIN IMMEDIATE` holds the database's
/// write lock, the [`file_identity`] of `file` (the path the session opened) is read again
/// and must be the server the guard was read on (#790): a file replaced at that path, even
/// while this session stays open on the old one, refuses the commit. Then the table's
/// identity ([`identity`]) is read: no other connection can change its schema until the
/// transaction ends, so nothing is left between the check and the changes.
fn apply_tx(
    c: &Connection,
    stmts: &[Statement],
    expect_one: &[bool],
    probes: &[Option<Statement>],
    guard: Option<(&dml::TableGuard, &Path)>,
) -> AppResult<ApplyOutcome> {
    let rollback = || {
        let _ = c.execute_batch("ROLLBACK");
    };
    c.execute_batch("BEGIN IMMEDIATE").map_err(map_err)?;
    if let Some((guard, file)) = guard {
        let schema = guard.object.schema.as_deref().unwrap_or("main");
        let server = file_identity(file);
        let checked = identity(c, schema).and_then(|found| {
            dml::check_identity(Dialect::Sqlite, guard, server.as_deref(), Some(&found))
        });
        if let Err(e) = checked {
            rollback();
            return dml::lost_before_sending(e);
        }
    }
    let mut affected = Vec::with_capacity(stmts.len());
    for (i, stmt) in stmts.iter().enumerate() {
        let result = c
            .prepare(&stmt.sql)
            .and_then(|mut p| p.execute(rusqlite::params_from_iter(stmt.params.iter())))
            .map(|n| n as u64)
            .map_err(map_err);
        let probe = probes.get(i).and_then(Option::as_ref);
        let recorded = match probe.filter(|_| dml::untouched(expect_one[i], &result)) {
            Some(p) => {
                let found = c
                    .prepare(&p.sql)
                    .and_then(|mut q| q.exists(rusqlite::params_from_iter(p.params.iter())))
                    .map_err(map_err);
                dml::record_probed(i, expect_one[i], result, found, &mut affected)
            }
            None => dml::record(i, expect_one[i], result, &mut affected),
        };
        if let Err(halt) = recorded {
            rollback();
            return halt.into_result();
        }
    }
    match c.execute_batch("COMMIT") {
        Ok(()) => Ok(dml::applied(affected)),
        Err(e) => {
            rollback();
            dml::commit_failed(affected, map_err(e))
        }
    }
}

/// Kind and `CREATE` statement of a table or view; `NotFound` when the schema or the
/// object does not exist.
fn object_of(c: &Connection, schema: &str, name: &str) -> AppResult<(ObjectKind, String)> {
    let known: bool = c
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_database_list WHERE name = ?1)",
            [schema],
            |r| r.get(0),
        )
        .map_err(map_err)?;
    if !known {
        return Err(object_not_found(schema, name));
    }
    let sql = format!(
        "SELECT type, sql FROM {}.sqlite_schema WHERE name = ?1 AND type IN ('table', 'view')",
        quote_ident(Dialect::Sqlite, schema)
    );
    let found = c
        .query_row(&sql, [name], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })
        .optional()
        .map_err(map_err)?;
    let (ty, create) = found.ok_or_else(|| object_not_found(schema, name))?;
    let kind = if ty == "view" {
        ObjectKind::View
    } else {
        ObjectKind::Table
    };
    Ok((kind, create.unwrap_or_default()))
}

/// Primary key columns in key order.
fn primary_key_of(c: &Connection, schema: &str, table: &str) -> AppResult<Vec<String>> {
    let mut stmt = c
        .prepare("SELECT name FROM pragma_table_info(?1, ?2) WHERE pk > 0 ORDER BY pk")
        .map_err(map_err)?;
    stmt.query_map([table, schema], |r| r.get(0))
        .map_err(map_err)?
        .collect::<Result<_, _>>()
        .map_err(map_err)
}

fn table_info_of(c: &Connection, schema: &str, name: &str) -> AppResult<TableInfo> {
    let (kind, _) = object_of(c, schema, name)?;
    // Before the rest: a schema change between this and the reads below makes the metadata
    // newer than the identity, never older (a commit is then refused, never let through).
    let identity = identity(c, schema)?;
    let without_rowid: bool = c
        .query_row(
            "SELECT wr FROM pragma_table_list WHERE schema = ?1 AND name = ?2",
            [schema, name],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_err)?
        .unwrap_or(false);
    let has_rowid = kind == ObjectKind::Table && !without_rowid;

    // name, declared type, notnull, default, pk position, hidden (2/3 = generated).
    type XInfo = (String, String, bool, Option<String>, i64, i64);
    let mut stmt = c
        .prepare(
            "SELECT name, type, \"notnull\", dflt_value, pk, hidden \
             FROM pragma_table_xinfo(?1, ?2) WHERE hidden <> 1 ORDER BY cid",
        )
        .map_err(map_err)?;
    let raw: Vec<XInfo> = stmt
        .query_map([name, schema], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .map_err(map_err)?
        .collect::<Result<_, _>>()
        .map_err(map_err)?;
    let mut pk: Vec<(i64, String)> = raw
        .iter()
        .filter(|x| x.4 > 0)
        .map(|x| (x.4, x.0.clone()))
        .collect();
    pk.sort();
    let primary_key: Vec<String> = pk.into_iter().map(|(_, n)| n).collect();
    // `INTEGER PRIMARY KEY` on a rowid table is an alias of the rowid: never NULL,
    // assigned automatically.
    let rowid_alias = |x: &XInfo| {
        has_rowid && primary_key.len() == 1 && x.4 == 1 && x.1.eq_ignore_ascii_case("INTEGER")
    };
    let columns: Vec<ColumnInfo> = raw
        .iter()
        .map(|x| {
            let alias = rowid_alias(x);
            // WITHOUT ROWID tables enforce NOT NULL on their primary key.
            let not_null = x.2 || alias || (without_rowid && x.4 > 0);
            ColumnInfo {
                name: x.0.clone(),
                type_name: x.1.clone(),
                base_type: x.1.clone(),
                nullable: !not_null,
                default: non_null_default(x.3.clone()),
                auto_increment: alias,
                generated: x.5 == 2 || x.5 == 3,
                binary: is_binary(Dialect::Sqlite, &x.1),
                comment: None,
            }
        })
        .collect();

    let q = quote_ident(Dialect::Sqlite, schema);
    let mut stmt = c
        .prepare("SELECT name, \"unique\", origin, partial FROM pragma_index_list(?1, ?2)")
        .map_err(map_err)?;
    let listed: Vec<(String, bool, String, bool)> = stmt
        .query_map([name, schema], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .map_err(map_err)?
        .collect::<Result<_, _>>()
        .map_err(map_err)?;
    let mut indexes = Vec::new();
    let mut partial = Vec::new();
    for (idx, unique, origin, is_partial) in listed {
        let mut stmt = c
            .prepare("SELECT cid, name FROM pragma_index_info(?1, ?2) ORDER BY seqno")
            .map_err(map_err)?;
        let columns: Vec<String> = stmt
            .query_map([idx.as_str(), schema], |r| {
                let cid: i64 = r.get(0)?;
                let name: Option<String> = r.get(1)?;
                Ok(name.unwrap_or_else(|| {
                    if cid == -1 {
                        "rowid".into()
                    } else {
                        "(expression)".into()
                    }
                }))
            })
            .map_err(map_err)?
            .collect::<Result<_, _>>()
            .map_err(map_err)?;
        let definition: Option<String> = c
            .query_row(
                &format!("SELECT sql FROM {q}.sqlite_schema WHERE type = 'index' AND name = ?1"),
                [idx.as_str()],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_err)?
            .flatten();
        if is_partial {
            partial.push(idx.clone());
        }
        indexes.push(IndexInfo {
            name: idx,
            columns,
            unique,
            primary: origin == "pk",
            definition,
            owner: None,
        });
    }
    // A rowid alias primary key has no index of its own: list it like the others.
    if !primary_key.is_empty() && !indexes.iter().any(|i| i.primary) {
        indexes.push(IndexInfo {
            name: "PRIMARY".into(),
            columns: primary_key.clone(),
            unique: true,
            primary: true,
            definition: None,
            owner: None,
        });
    }
    if kind == ObjectKind::Table {
        let needs = parent_key_needs(c, schema, name)?;
        mark_fk_owners(&mut indexes, needs, |i, need| {
            parent_key_index(i, &need.columns, &partial)
        });
    }
    sort_indexes(&mut indexes);
    let row_key = derive_row_key(
        &primary_key,
        indexes.iter().filter(|i| !partial.contains(&i.name)),
        &columns,
    );

    // id, seq, table, from, to (NULL = the parent's primary key), on_update, on_delete.
    type FkRow = (i64, String, String, Option<String>, String, String);
    let mut stmt = c
        .prepare(
            "SELECT id, \"table\", \"from\", \"to\", on_update, on_delete \
             FROM pragma_foreign_key_list(?1, ?2) ORDER BY id, seq",
        )
        .map_err(map_err)?;
    let fk_rows: Vec<FkRow> = stmt
        .query_map([name, schema], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .map_err(map_err)?
        .collect::<Result<_, _>>()
        .map_err(map_err)?;
    let mut foreign_keys: Vec<ForeignKeyInfo> = Vec::new();
    let mut implicit: Vec<bool> = Vec::new();
    let mut last_id = None;
    for (id, table, from, to, on_update, on_delete) in fk_rows {
        if last_id != Some(id) {
            last_id = Some(id);
            implicit.push(false);
            foreign_keys.push(ForeignKeyInfo {
                name: String::new(),
                columns: Vec::new(),
                ref_schema: Some(schema.to_string()),
                ref_table: table,
                ref_columns: Vec::new(),
                on_update,
                on_delete,
            });
        }
        let (fk, imp) = (
            foreign_keys.last_mut().expect("pushed above"),
            implicit.last_mut().expect("pushed above"),
        );
        fk.columns.push(from);
        match to {
            Some(to) => fk.ref_columns.push(to),
            None => *imp = true,
        }
    }
    for (fk, imp) in foreign_keys.iter_mut().zip(implicit) {
        if imp {
            fk.ref_columns = primary_key_of(c, schema, &fk.ref_table)?;
        }
        // SQLite keeps no name for a foreign key: `<table>_<columns>_fkey`, like PostgreSQL.
        fk.name = format!("{name}_{}_fkey", fk.columns.join("_"));
    }

    Ok(TableInfo {
        object: ObjectRef {
            schema: Some(schema.to_string()),
            name: name.to_string(),
        },
        kind,
        columns,
        primary_key,
        indexes,
        foreign_keys,
        row_key,
        has_rowid,
        order_key: Vec::new(),
        identity: Some(identity),
    })
}

/// The identity of a table of `schema` (`TableInfo::identity`, #791): the schema cookie of
/// that database (`PRAGMA schema_version`). SQLite keeps nothing that tells a table from one
/// created again under the same name: `sqlite_schema` holds its name, its `CREATE` text and
/// its root page, and a table dropped and created again with the same text usually gets
/// the same root page back (from the free list), while `VACUUM` renumbers root pages of
/// tables that did not change. The cookie moves with every schema change of the database
/// file (`VACUUM` included), so it is exact for a re-created table and strict for the
/// rest: any `CREATE`, `DROP`, `ALTER` or `VACUUM` in that database between the read and
/// the commit refuses the commit, whichever table it touched.
fn identity(c: &Connection, schema: &str) -> AppResult<String> {
    let sql = format!(
        "PRAGMA {}.schema_version",
        quote_ident(Dialect::Sqlite, schema)
    );
    c.query_row(&sql, [], |r| r.get::<_, i64>(0))
        .map(|v| v.to_string())
        .map_err(map_err)
}

/// The foreign keys of schema `schema` (this table's own included: a self-reference) whose
/// parent is table `name`, with the parent key columns they name (issue #668). SQLite wants
/// that key to be the parent's primary key or to have a UNIQUE index, and finds out only when
/// a row is written ("foreign key mismatch", <https://www.sqlite.org/foreignkeys.html> §3):
/// `DROP INDEX` of that index succeeds and breaks every later write of both tables while
/// `foreign_keys` is on. One statement over the schema's tables, the names bound; a key
/// that names no parent column (the parent's primary key, never an index we drop) is left
/// out. Keys are named like `table_info_of` names them (`<table>_<columns>_fkey`).
fn parent_key_needs(c: &Connection, schema: &str, name: &str) -> AppResult<Vec<FkNeed>> {
    let q = quote_ident(Dialect::Sqlite, schema);
    let mut stmt = c
        .prepare(&format!(
            "SELECT m.name, f.id, f.\"from\", f.\"to\" FROM {q}.sqlite_schema m \
             JOIN pragma_foreign_key_list(m.name, ?1) f \
             WHERE m.type = 'table' AND f.\"table\" = ?2 COLLATE NOCASE \
             ORDER BY m.name, f.id, f.seq LIMIT 100000"
        ))
        .map_err(map_err)?;
    type Row = (String, i64, String, Option<String>);
    let rows: Vec<Row> = stmt
        .query_map([schema, name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(map_err)?
        .collect::<Result<_, _>>()
        .map_err(map_err)?;
    // (child, id), its referencing columns and the parent columns (None: a primary key).
    type Key = (String, i64, Vec<String>, Option<Vec<String>>);
    let mut keys: Vec<Key> = Vec::new();
    for (child, id, from, to) in rows {
        if keys.last().is_none_or(|k| k.0 != child || k.1 != id) {
            keys.push((child, id, Vec::new(), Some(Vec::new())));
        }
        let key = keys.last_mut().expect("pushed above");
        key.2.push(from);
        match (to, key.3.as_mut()) {
            (Some(to), Some(cols)) => cols.push(to),
            _ => key.3 = None,
        }
    }
    Ok(keys
        .into_iter()
        .filter_map(|(child, _, from, to)| {
            let to = to?;
            let constraint = format!("{child}_{}_fkey", from.join("_"));
            let table = (!child.eq_ignore_ascii_case(name)).then(|| ObjectRef {
                schema: Some(schema.to_string()),
                name: child,
            });
            Some(FkNeed {
                constraint,
                table,
                columns: to,
                referenced: true,
            })
        })
        .collect())
}

/// Index `i` can be the parent key of a foreign key on `cols` (SQLite's rule: a UNIQUE,
/// non-partial index on exactly those columns, in any order). Its collation is not
/// compared: an index whose collation SQLite would not take counts as able, so that the
/// view never refuses a drop SQLite would not mind (see [`mark_fk_owners`]).
fn parent_key_index(i: &IndexInfo, cols: &[String], partial: &[String]) -> bool {
    i.unique
        && !partial.contains(&i.name)
        && i.columns.len() == cols.len()
        && cols
            .iter()
            .all(|c| i.columns.iter().any(|ic| ic.eq_ignore_ascii_case(c)))
}

/// The table/view statement, then its indexes and triggers, each ending with `;`.
fn table_ddl_of(c: &Connection, schema: &str, name: &str) -> AppResult<String> {
    let (_, create) = object_of(c, schema, name)?;
    let sql = format!(
        "SELECT sql FROM {}.sqlite_schema WHERE tbl_name = ?1 \
         AND type IN ('index', 'trigger') AND sql IS NOT NULL ORDER BY type, name",
        quote_ident(Dialect::Sqlite, schema)
    );
    let mut stmt = c.prepare(&sql).map_err(map_err)?;
    let extra: Vec<String> = stmt
        .query_map([name], |r| r.get(0))
        .map_err(map_err)?
        .collect::<Result<_, _>>()
        .map_err(map_err)?;
    Ok(std::iter::once(create)
        .chain(extra)
        .map(|s| format!("{};", s.trim_end().trim_end_matches(';')))
        .collect::<Vec<_>>()
        .join("\n\n"))
}

// ---- Schema graph (ER diagrams) ----
//
// SQLite has no grouped catalog: the graph is read with the table-valued pragma functions
// in ordinary SELECTs, each joined to `pragma_table_list`, so the number of statements
// does not grow with the number of tables. The schema and every name are bound values
// (the pragma functions take them as arguments); nothing read here is put back into SQL
// text, and the `sql` column of `sqlite_schema` (the CREATE statements) is never read.
//
// What counts as a table: what the sidebar lists, minus the views: ordinary tables,
// virtual tables, and the shadow tables of virtual tables (`pragma_table_list` types
// `table`, `virtual`, `shadow`).

/// One row: whether the schema exists, and how many tables it has, counted up to `?2`
/// (the table cap + 1) and no further.
const GRAPH_COUNT_SQL: &str = "SELECT \
     (SELECT count(*) FROM pragma_database_list AS d WHERE d.name = ?1), \
     (SELECT count(*) FROM (SELECT 1 FROM pragma_table_list AS t \
       WHERE t.schema = ?1 AND t.type <> 'view' AND substr(t.name, 1, 7) <> 'sqlite_' \
       LIMIT ?2))";

/// The tables: name, type, WITHOUT ROWID.
const GRAPH_TABLES_SQL: &str = "SELECT t.name, t.type, t.wr \
     FROM pragma_table_list AS t \
     WHERE t.schema = ?1 AND t.type <> 'view' AND substr(t.name, 1, 7) <> 'sqlite_' \
     LIMIT ?2";

/// Columns of every ordinary table (reading them cannot fail for one table only).
/// `hidden`: 1 = hidden column of a virtual table (left out, as in `table_info`),
/// 2 and 3 = generated columns (kept).
const GRAPH_COLUMNS_SQL: &str = "SELECT t.name, x.cid, x.name, x.type, x.\"notnull\", x.pk \
     FROM pragma_table_list AS t, pragma_table_xinfo(t.name, t.schema) AS x \
     WHERE t.schema = ?1 AND t.type IN ('table', 'shadow') \
       AND substr(t.name, 1, 7) <> 'sqlite_' AND x.hidden <> 1 \
     LIMIT ?2";

/// Columns of one virtual table (`?1`, in schema `?2`): its module may be missing, which
/// fails the statement, so each is read on its own (see [`GraphReader::virtual_columns`]).
const GRAPH_VIRTUAL_COLUMNS_SQL: &str = "SELECT x.cid, x.name, x.type, x.\"notnull\", x.pk \
     FROM pragma_table_xinfo(?1, ?2) AS x WHERE x.hidden <> 1 LIMIT ?3";

/// One row per part of every unique, non-partial index that is not the primary key's.
/// A part without a name is the rowid or an expression.
const GRAPH_KEYS_SQL: &str = "SELECT t.name, il.seq, ii.seqno, ii.name \
     FROM pragma_table_list AS t, pragma_index_list(t.name, t.schema) AS il, \
          pragma_index_info(il.name, t.schema) AS ii \
     WHERE t.schema = ?1 AND t.type IN ('table', 'shadow') \
       AND substr(t.name, 1, 7) <> 'sqlite_' \
       AND il.\"unique\" = 1 AND il.partial = 0 AND il.origin <> 'pk' \
     LIMIT ?2";

/// One row per column of every foreign key. `to` is NULL for `REFERENCES parent` written
/// without columns (the parent's primary key).
const GRAPH_LINKS_SQL: &str = "SELECT t.name, f.id, f.seq, f.\"table\", f.\"from\", f.\"to\", \
            f.on_update, f.on_delete \
     FROM pragma_table_list AS t, pragma_foreign_key_list(t.name, t.schema) AS f \
     WHERE t.schema = ?1 AND t.type IN ('table', 'shadow') \
       AND substr(t.name, 1, 7) <> 'sqlite_' \
     LIMIT ?2";

/// Every statement of the graph read (the tests check that each is a read).
#[cfg(test)]
const GRAPH_SQL: [&str; 6] = [
    GRAPH_COUNT_SQL,
    GRAPH_TABLES_SQL,
    GRAPH_COLUMNS_SQL,
    GRAPH_VIRTUAL_COLUMNS_SQL,
    GRAPH_KEYS_SQL,
    GRAPH_LINKS_SQL,
];

/// Longest SQLite message kept in a note (it quotes text of the file, like a module name).
const GRAPH_NOTE_CHARS: usize = 200;

/// A column row as `pragma_table_xinfo` gives it.
#[derive(Debug)]
struct GraphRawColumn {
    cid: i64,
    name: String,
    type_name: String,
    not_null: bool,
    /// Position in the primary key, 0 when not part of it.
    pk: i64,
}

struct GraphRawTable {
    /// Shared with the index of the tables by name: one allocation.
    name: Arc<str>,
    is_virtual: bool,
    without_rowid: bool,
    columns: Vec<GraphRawColumn>,
}

/// Text of a catalog value. Bytes that are not UTF-8 (a file written by another tool)
/// are replaced instead of failing the read; NULL is "".
fn graph_text(v: ValueRef<'_>) -> Cow<'_, str> {
    match v {
        ValueRef::Text(t) => String::from_utf8_lossy(t),
        _ => Cow::Borrowed(""),
    }
}

/// The state of one graph read on a connection: the read's limits, deadline and budget
/// ([`GraphRead`]: the same for every engine). SQLite has no statement timeout and the
/// session no limit of its own that could be stricter: the read checks its deadline
/// before each statement and at each row. Nothing more is needed inside a statement: none
/// of them reads table data, a step only walks the schema SQLite already holds in memory,
/// and the wait on a file locked by another program is the connection's busy timeout. A
/// statement that would still hang is stopped by the interrupt (`canceller()`), as for
/// every other read of this driver.
struct GraphReader<'a> {
    c: &'a Connection,
    schema: String,
    read: GraphRead,
}

/// The parts of a unique index while its rows are read: (position, column; `None` = the
/// rowid or an expression).
type GraphRawKey = Vec<(i64, Option<String>)>;

/// A foreign key while its rows are read.
struct GraphRawLink {
    ref_table: String,
    on_update: String,
    on_delete: String,
    /// (seq, from, to; `to` is `None` for a reference written without columns).
    parts: Vec<(i64, String, Option<String>)>,
}

impl<'a> GraphReader<'a> {
    fn new(c: &'a Connection, read: GraphRead) -> Self {
        Self {
            c,
            schema: read.schema().to_string(),
            read,
        }
    }

    /// An owned copy of a name the graph keeps, charged first.
    fn keep(&mut self, v: ValueRef<'_>) -> AppResult<String> {
        self.read.keep(&graph_text(v))
    }

    /// Runs `sql` and gives each row to `each`, which may keep text and counts what it
    /// reads. The statement asks for one row more than `cap` allows; a row past it is
    /// refused as one too many of `cap` (none should come: `each` counts first).
    fn rows<P: rusqlite::Params>(
        &mut self,
        sql: &str,
        params: P,
        cap: GraphCap,
        mut each: impl FnMut(&mut Self, &rusqlite::Row<'_>) -> AppResult<()>,
    ) -> AppResult<()> {
        self.read.check_time()?;
        let c = self.c;
        let mut stmt = c.prepare(sql).map_err(map_err)?;
        let mut rows = stmt.query(params).map_err(map_err)?;
        let max = self.read.limits().of(cap);
        let mut n = 0usize;
        while let Some(row) = rows.next().map_err(map_err)? {
            n += 1;
            if n > max {
                return Err(graph::too_large(&self.schema, cap, max));
            }
            self.read.check_time()?;
            each(self, row)?;
        }
        Ok(())
    }

    /// `None`: no such schema. Else its number of tables, up to the cap + 1.
    fn count(&mut self) -> AppResult<Option<u64>> {
        self.read.check_time()?;
        let limit = row_limit(self.read.limits().tables);
        let (known, tables): (i64, i64) = self
            .c
            .query_row(
                GRAPH_COUNT_SQL,
                rusqlite::params![self.schema, limit],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(map_err)?;
        Ok((known > 0).then_some(tables.max(0) as u64))
    }

    /// A column of a `pragma_table_xinfo` row from `at`, counted and its text charged.
    fn column(&mut self, row: &rusqlite::Row<'_>, at: usize) -> AppResult<GraphRawColumn> {
        self.read.count(GraphCap::Columns, 1)?;
        Ok(GraphRawColumn {
            cid: row.get(at).map_err(map_err)?,
            name: self.keep(row.get_ref(at + 1).map_err(map_err)?)?,
            type_name: self.keep(row.get_ref(at + 2).map_err(map_err)?)?,
            not_null: row.get(at + 3).map_err(map_err)?,
            pk: row.get(at + 4).map_err(map_err)?,
        })
    }

    /// Columns of the virtual table `name`. `Err(message)`: the table cannot be read (its
    /// module is not loaded): it stays in the graph without columns. A database error
    /// other than SQLITE_ERROR (interrupted, busy, I/O, corrupt, out of memory) fails
    /// the read, like `object_columns` for the catalog.
    fn virtual_columns(&mut self, name: &str) -> AppResult<Result<Vec<GraphRawColumn>, String>> {
        self.read.check_time()?;
        let (c, schema) = (self.c, self.schema.clone());
        let left = self.read.limits().columns - self.read.used(GraphCap::Columns);
        let limit = row_limit(left);
        // Outer error: SQLite's; inner: this read's own (a limit).
        let read = (|| -> rusqlite::Result<AppResult<Vec<GraphRawColumn>>> {
            let mut stmt = c.prepare(GRAPH_VIRTUAL_COLUMNS_SQL)?;
            let mut rows = stmt.query(rusqlite::params![name, schema, limit])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                match self.column(row, 0) {
                    Ok(column) => out.push(column),
                    Err(e) => return Ok(Err(e)),
                }
            }
            Ok(Ok(out))
        })();
        match read {
            Ok(Err(e)) => Err(e),
            Ok(Ok(columns)) => Ok(Ok(columns)),
            Err(rusqlite::Error::SqliteFailure(f, msg))
                if f.extended_code & 0xff != rusqlite::ffi::SQLITE_ERROR =>
            {
                Err(map_err(rusqlite::Error::SqliteFailure(f, msg)))
            }
            Err(e) => Ok(Err(e.to_string().chars().take(GRAPH_NOTE_CHARS).collect())),
        }
    }

    /// The whole graph, after [`Self::count`] passed the table limit. Counts as every
    /// engine does: columns, then key columns (primary and unique), then foreign keys and
    /// their columns.
    fn graph(&mut self) -> AppResult<SchemaGraph> {
        let schema = self.schema.clone();
        let limits = *self.read.limits();

        let mut tables: Vec<GraphRawTable> = Vec::new();
        self.rows(
            GRAPH_TABLES_SQL,
            rusqlite::params![schema, row_limit(limits.tables)],
            GraphCap::Tables,
            |r, row| {
                let name = r.keep(row.get_ref(0).map_err(map_err)?)?;
                let is_virtual = graph_text(row.get_ref(1).map_err(map_err)?) == "virtual";
                tables.push(GraphRawTable {
                    name: name.into(),
                    is_virtual,
                    without_rowid: row.get(2).map_err(map_err)?,
                    columns: Vec::new(),
                });
                Ok(())
            },
        )?;
        // Rows of the grouped statements name their table: its place in `tables`. A row of
        // a table that is not there (created since by another connection) is left out.
        let by_name: HashMap<Arc<str>, usize> = tables
            .iter()
            .enumerate()
            .map(|(i, t)| (t.name.clone(), i))
            .collect();
        let at = |row: &rusqlite::Row<'_>| -> AppResult<Option<usize>> {
            let name = graph_text(row.get_ref(0).map_err(map_err)?);
            Ok(by_name.get(&*name).copied())
        };

        self.rows(
            GRAPH_COLUMNS_SQL,
            rusqlite::params![schema, row_limit(limits.columns)],
            GraphCap::Columns,
            |r, row| {
                match at(row)? {
                    Some(i) => tables[i].columns.push(r.column(row, 1)?),
                    None => r.read.count(GraphCap::Columns, 1)?,
                }
                Ok(())
            },
        )?;
        let mut notes = Vec::new();
        for t in tables.iter_mut().filter(|t| t.is_virtual) {
            match self.virtual_columns(&t.name)? {
                Ok(read) => t.columns = read,
                Err(message) => {
                    self.read.charge(t.name.len() + message.len())?;
                    notes.push(GraphNote::ColumnsUnreadable {
                        table: t.name.to_string(),
                        message,
                    });
                }
            }
        }
        // The primary keys are key columns too (here they come with the columns).
        let pk_columns = tables
            .iter()
            .flat_map(|t| &t.columns)
            .filter(|c| c.pk > 0)
            .count();
        self.read.count(GraphCap::KeyColumns, pk_columns)?;

        // (table, index of the table's list).
        let mut keys: BTreeMap<(usize, i64), GraphRawKey> = BTreeMap::new();
        self.rows(
            GRAPH_KEYS_SQL,
            rusqlite::params![schema, row_limit(limits.key_columns)],
            GraphCap::KeyColumns,
            |r, row| {
                r.read.count(GraphCap::KeyColumns, 1)?;
                let Some(i) = at(row)? else { return Ok(()) };
                let index: i64 = row.get(1).map_err(map_err)?;
                let seqno: i64 = row.get(2).map_err(map_err)?;
                let column = match row.get_ref(3).map_err(map_err)? {
                    ValueRef::Null => None,
                    v => Some(r.keep(v)?),
                };
                keys.entry((i, index)).or_default().push((seqno, column));
                Ok(())
            },
        )?;

        // (table, foreign key id).
        let mut links: BTreeMap<(usize, i64), GraphRawLink> = BTreeMap::new();
        self.rows(
            GRAPH_LINKS_SQL,
            rusqlite::params![schema, row_limit(limits.link_columns)],
            GraphCap::LinkColumns,
            |r, row| {
                let id: i64 = row.get(1).map_err(map_err)?;
                let key = at(row)?.map(|i| (i, id));
                if key.is_none_or(|k| !links.contains_key(&k)) {
                    r.read.count(GraphCap::Links, 1)?;
                }
                r.read.count(GraphCap::LinkColumns, 1)?;
                let Some(key) = key else { return Ok(()) };
                let seq: i64 = row.get(2).map_err(map_err)?;
                let from = r.keep(row.get_ref(4).map_err(map_err)?)?;
                let to = match row.get_ref(5).map_err(map_err)? {
                    ValueRef::Null => None,
                    v => Some(r.keep(v)?),
                };
                let link = match links.entry(key) {
                    Entry::Occupied(e) => e.into_mut(),
                    Entry::Vacant(e) => e.insert(GraphRawLink {
                        ref_table: r.keep(row.get_ref(3).map_err(map_err)?)?,
                        on_update: r.keep(row.get_ref(6).map_err(map_err)?)?,
                        on_delete: r.keep(row.get_ref(7).map_err(map_err)?)?,
                        parts: Vec::new(),
                    }),
                };
                link.parts.push((seq, from, to));
                Ok(())
            },
        )?;
        self.read.check_time()?;

        // From here on names are only copied: each copy is charged before it is made, by
        // this reader for its own and by the builder for the builder's.
        // Identifiers compare without ASCII case in SQLite: a reference written in
        // another case than its table resolves.
        let mut b = GraphBuilder::new(&mut self.read, true);
        for ((i, _), mut parts) in keys {
            parts.sort_by_key(|p| p.0);
            if let Some(columns) = parts.into_iter().map(|p| p.1).collect::<Option<Vec<_>>>() {
                b.key(&tables[i].name, false, columns)?;
            }
        }
        for ((i, _), mut l) in links {
            l.parts.sort_by_key(|p| p.0);
            let implicit = l.parts.iter().any(|p| p.2.is_none());
            let table = &tables[i].name;
            let (mut columns, mut ref_columns) = (Vec::with_capacity(l.parts.len()), Vec::new());
            for (_, from, to) in l.parts {
                columns.push(from);
                if let (false, Some(to)) = (implicit, to) {
                    ref_columns.push(to);
                }
            }
            // SQLite keeps no name for a foreign key: `<table>_<columns>_fkey`, as in
            // `table_info`. Each link holds its table's name twice (`table` and this
            // name), which a long name with many foreign keys multiplies.
            let name_len =
                table.len() + 1 + text_bytes(&columns) + columns.len().saturating_sub(1) + 5;
            b.read().charge(table.len() + name_len)?;
            let name = format!("{table}_{}_fkey", columns.join("_"));
            debug_assert_eq!(name.len(), name_len);
            // `REFERENCES parent` without columns: left empty, the builder copies the
            // parent's primary key (unknown when the parent does not exist).
            b.link(GraphLink {
                name,
                table: table.to_string(),
                columns,
                // A foreign key never leaves its database file.
                ref_schema: None,
                ref_table: l.ref_table,
                ref_columns,
                on_update: l.on_update,
                on_delete: l.on_delete,
            })?;
        }
        for mut t in tables {
            t.columns.sort_by_key(|c| c.cid);
            let mut pk: Vec<(i64, &str)> = t
                .columns
                .iter()
                .filter(|c| c.pk > 0)
                .map(|c| (c.pk, c.name.as_str()))
                .collect();
            pk.sort();
            // This reader's copy of the key's columns (the builder charges its own).
            b.read().charge(pk.iter().map(|(_, n)| n.len()).sum())?;
            let primary_key: Vec<String> = pk.into_iter().map(|(_, n)| n.to_string()).collect();
            b.table(&t.name)?;
            // As in `table_info`: `INTEGER PRIMARY KEY` on a rowid table is the rowid
            // (never NULL), and WITHOUT ROWID tables enforce NOT NULL on their key.
            let rowid_alias = !t.is_virtual && !t.without_rowid && primary_key.len() == 1;
            // Moved, not copied: charged when read.
            for c in t.columns {
                let alias = rowid_alias && c.pk == 1 && c.type_name.eq_ignore_ascii_case("INTEGER");
                let not_null = c.not_null || alias || (t.without_rowid && c.pk > 0);
                b.column(
                    &t.name,
                    GraphColumn {
                        name: c.name,
                        type_name: c.type_name,
                        nullable: !not_null,
                    },
                )?;
            }
            if !primary_key.is_empty() {
                b.key(&t.name, true, primary_key)?;
            }
        }
        for n in notes {
            b.note(n);
        }
        b.finish()
    }
}

/// The row limit a statement gets to tell `max` rows from more.
fn row_limit(max: usize) -> i64 {
    i64::try_from(GraphLimits::rows_past(max)).unwrap_or(i64::MAX)
}

#[async_trait]
impl SessionBase for SqliteSession {
    fn server_version(&self) -> String {
        self.version.clone()
    }

    /// A local file: no network, nothing to encrypt.
    fn tls_state(&self) -> super::tls::TlsState {
        super::tls::TlsState::NotApplicable
    }

    async fn list_schemas(&self) -> AppResult<Vec<String>> {
        self.with_conn(|c| {
            let mut stmt = c.prepare("PRAGMA database_list").map_err(map_err)?;
            let names = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .map_err(map_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_err)?;
            Ok(names.into_iter().filter(|n| n != "temp").collect())
        })
        .await
    }

    async fn list_objects(&self, schema: Option<&str>) -> AppResult<Vec<DbObject>> {
        let schema = schema.unwrap_or("main").to_string();
        self.with_conn(move |c| {
            let sql = format!(
                "SELECT name, type FROM {}.sqlite_schema \
                 WHERE type IN ('table','view') AND substr(name,1,7) <> 'sqlite_' \
                 ORDER BY name",
                quote_ident(Dialect::Sqlite, &schema)
            );
            let mut stmt = c.prepare(&sql).map_err(map_err)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(map_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_err)?;
            Ok(rows
                .into_iter()
                .map(|(name, ty)| DbObject {
                    schema: Some(schema.clone()),
                    name,
                    kind: if ty == "view" {
                        ObjectKind::View
                    } else {
                        ObjectKind::Table
                    },
                })
                .collect())
        })
        .await
    }

    async fn count_rows(&self, obj: &ObjectRef, _exact_threshold: u64) -> AppResult<RowCount> {
        let sql = format!("SELECT COUNT(*) FROM {}", qualified(Dialect::Sqlite, obj));
        self.with_conn(move |c| {
            let n: i64 = c.query_row(&sql, [], |r| r.get(0)).map_err(map_err)?;
            Ok(RowCount::Exact(n.max(0) as u64))
        })
        .await
    }

    fn is_lost(&self) -> bool {
        // Busy = a call is running on a connection that is still there.
        match self.conn.try_lock() {
            Ok(guard) => guard.is_none(),
            Err(std::sync::TryLockError::WouldBlock) => false,
            Err(std::sync::TryLockError::Poisoned(_)) => true,
        }
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        Arc::new(SqliteCanceller(self.interrupt.clone()))
    }

    async fn close(&self) -> AppResult<()> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = conn
                .lock()
                .map_err(|_| AppError::new(ErrorKind::ConnectionLost, "connection poisoned"))?;
            if let Some(c) = guard.take() {
                c.close().map_err(|(_, e)| map_err(e))?;
            }
            Ok(())
        })
        .await
        .map_err(AppError::from)?
    }

    async fn catalog(&self, schema: Option<&str>) -> AppResult<Catalog> {
        let schema = schema.unwrap_or("main").to_string();
        // One blocking call; columns are read per object (see `object_columns`).
        self.with_conn(move |c| {
            let sql = format!(
                "SELECT name, type FROM {}.sqlite_schema \
                 WHERE type IN ('table','view') AND substr(name,1,7) <> 'sqlite_' \
                 ORDER BY name",
                super::sql::quote_ident(Dialect::Sqlite, &schema)
            );
            let mut stmt = c.prepare(&sql).map_err(map_err)?;
            let objects = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(map_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_err)?;
            let mut rows = Vec::new();
            for (name, ty) in objects {
                let kind = if ty == "view" {
                    ObjectKind::View
                } else {
                    ObjectKind::Table
                };
                let cols = object_columns(c, &schema, &name)?;
                if cols.is_empty() {
                    rows.push((name, kind, None));
                } else {
                    rows.extend(cols.into_iter().map(|col| (name.clone(), kind, Some(col))));
                }
            }
            Ok(group_rows(Some(schema.clone()), rows))
        })
        .await
    }

    async fn list_databases(&self) -> AppResult<Vec<String>> {
        self.list_schemas().await
    }
}

mod structure;

impl SqliteSession {
    /// `Session::apply_ddl` ([`structure::apply`]) on one hold of the connection; a
    /// transaction or a setting that could not be put back closes the connection (the
    /// session is then lost).
    async fn run_ddl(
        &self,
        ctx: &super::ddl::DdlContext,
        plan: &super::ddl::DdlPlan,
        cancel: &StatementCancel,
    ) -> AppResult<super::ddl::StructureOutcome> {
        let (ctx, plan, cancel) = (ctx.clone(), plan.clone(), cancel.clone());
        let file = self.file.clone();
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut held = conn
                .lock()
                .map_err(|_| AppError::new(ErrorKind::ConnectionLost, "connection poisoned"))?;
            let Some(c) = held.as_ref() else {
                return Err(AppError::new(ErrorKind::ConnectionLost, "session closed"));
            };
            // The file identity is read again under the write lock, inside (#790).
            let (out, close) = structure::apply(c, &ctx, &plan, &file, &cancel);
            if close {
                drop(held.take());
            }
            out
        })
        .await
        // A panic inside the commit: whether COMMIT ran is unknown (see `apply_checked`).
        .map_err(|_| AppError::new(ErrorKind::Connection, dml::COMMIT_INTERRUPTED))?
    }

    /// `Session::apply_probed`, and with a `guard` `Session::apply_guarded` ([`apply_tx`]).
    async fn apply_checked(
        &self,
        stmts: &[Statement],
        expect_one: &[bool],
        probes: &[Option<Statement>],
        guard: Option<&dml::TableGuard>,
    ) -> AppResult<ApplyOutcome> {
        dml::check_apply_args(stmts, expect_one)?;
        let (stmts, expect_one, probes) = (stmts.to_vec(), expect_one.to_vec(), probes.to_vec());
        let guard = guard.cloned();
        let file = self.file.clone();
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut held = conn
                .lock()
                .map_err(|_| AppError::new(ErrorKind::ConnectionLost, "connection poisoned"))?;
            let Some(c) = held.as_ref() else {
                return Err(AppError::new(ErrorKind::ConnectionLost, "session closed"));
            };
            let out = apply_tx(c, &stmts, &expect_one, &probes, guard.as_ref().map(|g| (g, file.as_path())));
            // Still inside the transaction (the ROLLBACK failed): close the connection,
            // which rolls it back, rather than leave it open on the session.
            if !c.is_autocommit() {
                drop(held.take());
            }
            out
        })
        .await
        // The task panicked (or was stopped) somewhere in the transaction: whether the
        // COMMIT ran is unknown, the commit-failure model's `Connection` /
        // `COMMIT_INTERRUPTED`, never "failed, nothing written". The connection's lock is
        // poisoned by the panic: every later call on this session is `ConnectionLost`, and
        // dropping the session rolls back a transaction still open.
        .map_err(|_| AppError::new(ErrorKind::Connection, dml::COMMIT_INTERRUPTED))?
    }
}

#[async_trait]
impl Session for SqliteSession {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    async fn query(&self, stmt: &Statement) -> AppResult<ResultSet> {
        self.query_with(stmt, false).await
    }

    async fn query_full(&self, stmt: &Statement) -> AppResult<ResultSet> {
        self.query_with(stmt, true).await
    }

    /// Armed under the connection's mutex: an interrupt with no statement running is a
    /// no-op, so it can only stop this one.
    async fn query_cancellable(
        &self,
        stmt: &Statement,
        cancel: &StatementCancel,
    ) -> AppResult<ResultSet> {
        let stmt = stmt.clone();
        let (cancel, canceller) = (cancel.clone(), self.canceller());
        self.with_conn(move |c| {
            cancel.arm(canceller)?;
            let out = c.prepare(&stmt.sql).map_err(map_err).and_then(|mut prepared| {
                read_rows(
                    &mut prepared,
                    rusqlite::params_from_iter(stmt.params.iter()),
                    false,
                )
            });
            cancel.disarm_blocking();
            out
        })
        .await
    }

    async fn apply(&self, stmts: &[Statement], expect_one: &[bool]) -> AppResult<ApplyOutcome> {
        self.apply_probed(stmts, expect_one, &[]).await
    }

    async fn apply_probed(
        &self,
        stmts: &[Statement],
        expect_one: &[bool],
        probes: &[Option<Statement>],
    ) -> AppResult<ApplyOutcome> {
        self.apply_checked(stmts, expect_one, probes, None).await
    }

    async fn apply_guarded(
        &self,
        stmts: &[Statement],
        expect_one: &[bool],
        probes: &[Option<Statement>],
        guard: &dml::TableGuard,
    ) -> AppResult<ApplyOutcome> {
        self.apply_checked(stmts, expect_one, probes, Some(guard))
            .await
    }

    async fn table_info(&self, obj: &ObjectRef) -> AppResult<TableInfo> {
        let schema = obj.schema.clone().unwrap_or_else(|| "main".into());
        let name = obj.name.clone();
        let mut info = self
            .with_conn(move |c| table_info_of(c, &schema, &name))
            .await?;
        info.identity = info
            .identity
            .map(|table| dml::bind_server(self.server.as_deref(), &table));
        Ok(info)
    }

    fn server_identity(&self) -> Option<&str> {
        self.server.as_deref()
    }

    async fn ddl_context(&self, obj: &ObjectRef) -> AppResult<super::ddl::DdlContext> {
        if !self.structure_editing {
            return Err(super::ddl::not_available());
        }
        let schema = obj.schema.clone().unwrap_or_else(|| "main".into());
        let name = obj.name.clone();
        let server = self.server.clone();
        self.with_conn(move |c| structure::context_of(c, &schema, &name, server.as_deref()))
            .await
    }

    async fn apply_ddl_cancellable(
        &self,
        ctx: &super::ddl::DdlContext,
        plan: &super::ddl::DdlPlan,
        cancel: &StatementCancel,
    ) -> AppResult<super::ddl::StructureOutcome> {
        if !self.structure_editing {
            return Err(super::ddl::not_available());
        }
        self.run_ddl(ctx, plan, cancel).await
    }

    async fn table_identity(&self, obj: &ObjectRef) -> AppResult<Option<String>> {
        let schema = obj.schema.clone().unwrap_or_else(|| "main".into());
        let name = obj.name.clone();
        let table = self
            .with_conn(move |c| {
                object_of(c, &schema, &name)?;
                identity(c, &schema)
            })
            .await?;
        Ok(Some(dml::bind_server(self.server.as_deref(), &table)))
    }

    async fn table_ddl(&self, obj: &ObjectRef) -> AppResult<String> {
        let schema = obj.schema.clone().unwrap_or_else(|| "main".into());
        let name = obj.name.clone();
        self.with_conn(move |c| table_ddl_of(c, &schema, &name))
            .await
    }

    async fn execute(&self, sql: &str) -> AppResult<StatementOutcome> {
        let sql = sql.to_string();
        self.with_conn(move |c| {
            let start = Instant::now();
            let mut stmt = c.prepare(&sql).map_err(map_err)?;
            if stmt.column_count() > 0 {
                let rs = read_rows(&mut stmt, [], false)?;
                Ok(StatementOutcome {
                    result: Some(rs),
                    rows_affected: None,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                })
            } else {
                // `changes()` keeps the last DML count across DDL, so trust it only when
                // `total_changes()` moved. It excludes trigger and cascade rows, like
                // the other engines (the total would count them).
                let before = c.total_changes();
                stmt.execute([]).map_err(map_err)?;
                let n = if c.total_changes() == before {
                    0
                } else {
                    c.changes()
                };
                Ok(StatementOutcome {
                    result: None,
                    rows_affected: Some(n),
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                })
            }
        })
        .await
    }

    async fn list_routines(&self, _schema: Option<&str>) -> AppResult<Vec<DbRoutine>> {
        Ok(Vec::new())
    }

    async fn stream_rows(&self, stmt: &Statement, out: super::RowSender) -> AppResult<u64> {
        self.stream_with(stmt, out).await
    }

    /// Two blocking calls: the schema and its number of tables, then everything else. An
    /// interrupt (`canceller()`) ends the statement in flight as `Cancelled`.
    async fn schema_graph(&self, schema: Option<&str>) -> AppResult<SchemaGraph> {
        let mut read = GraphRead::new(GraphLimits::DEFAULT);
        self.read_schema_graph(schema, &mut read).await
    }

    #[cfg(any(test, feature = "test-hooks"))]
    async fn schema_graph_limited(
        &self,
        schema: Option<&str>,
        limits: GraphLimits,
    ) -> (AppResult<SchemaGraph>, usize) {
        let mut read = GraphRead::new(limits);
        let graph = self.read_schema_graph(schema, &mut read).await;
        (graph, read.name_bytes())
    }

    async fn insert_batches(
        &self,
        prelude: &[String],
        target: &super::bulk::BulkTarget,
        rx: super::bulk::BulkReceiver,
        cancelled: &(dyn Fn() -> bool + Send + Sync),
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> AppResult<super::bulk::BulkOutcome> {
        self.bulk_with(prelude, target, rx, cancelled, progress)
            .await
    }
}

impl SqliteSession {
    /// `Session::schema_graph` under `read` (`None` reads `main`). The read goes to each
    /// blocking call and back, so what it used is known whatever the outcome.
    async fn read_schema_graph(
        &self,
        schema: Option<&str>,
        read: &mut GraphRead,
    ) -> AppResult<SchemaGraph> {
        let schema = schema.unwrap_or("main");
        read.set_schema(schema);
        let mut taken = std::mem::replace(read, GraphRead::new(*read.limits()));
        let (count, back) = self
            .with_conn(move |c| {
                let mut r = GraphReader::new(c, taken);
                Ok((r.count(), r.read))
            })
            .await?;
        *read = back;
        let tables = count?.ok_or_else(|| schema_not_found(schema))?;
        read.count_tables(tables)?;
        taken = std::mem::replace(read, GraphRead::new(*read.limits()));
        let (graph, back) = self
            .with_conn(move |c| {
                let mut r = GraphReader::new(c, taken);
                Ok((r.graph(), r.read))
            })
            .await?;
        *read = back;
        graph
    }
}

/// `Session::stream_rows`: reads only (the safe-mode classifier, then SQLite's own
/// `sqlite3_stmt_readonly` and a result with columns, all before the first step). One
/// `with_conn` call (the connection stays locked for the whole stream) steps the statement and hands each full batch to the reader with
/// `blocking_send`, which waits while the channel is full. The interrupt handle stops a
/// running stream (the next step fails); a reader that goes away stops it at the next
/// batch, and dropping the statement resets it.
mod stream {
    use rusqlite::Connection;
    use rusqlite::types::ValueRef;

    use super::{SqliteSession, cell, map_err};
    use crate::driver::query::Statement;
    use crate::driver::{
        ColumnMeta, Dialect, RowBatch, RowBuffer, RowSender, not_a_read, refuse_unless_read,
        stream_cancelled,
    };
    use crate::error::{AppError, AppResult, ErrorKind};
    use crate::value::{CellValue, bytes_whole};

    /// A value for a file: text whole and every byte of a blob. Text that is not valid
    /// UTF-8 (SQLite stores whatever bytes it was given) is refused, naming the column and
    /// never the value: every format would otherwise write U+FFFD for it, a silent change
    /// of the data (an SQL file could not replay it as text either).
    fn whole_cell(v: ValueRef<'_>, column: &str) -> AppResult<CellValue> {
        match v {
            ValueRef::Blob(b) => Ok(bytes_whole(b)),
            ValueRef::Text(t) if std::str::from_utf8(t).is_err() => Err(AppError::new(
                ErrorKind::Invalid,
                format!(
                    "column {column} holds text that is not valid UTF-8: the export would \
                     change it, so it was stopped"
                ),
            )),
            v => Ok(cell(v, true)),
        }
    }

    fn stream_on(c: &Connection, stmt: &Statement, out: &RowSender) -> AppResult<u64> {
        // rusqlite refuses anything after the first statement before running it.
        let mut prepared = c.prepare(&stmt.sql).map_err(|e| match e {
            rusqlite::Error::MultipleStatement => {
                AppError::new(ErrorKind::Invalid, "execute accepts exactly one statement")
            }
            e => map_err(e),
        })?;
        // Reads only: SQLite's own verdict on the prepared statement, and rows to send.
        if !prepared.readonly() || prepared.column_count() == 0 {
            return Err(not_a_read());
        }
        let columns: Vec<ColumnMeta> = prepared
            .columns()
            .map(|c| ColumnMeta {
                name: c.name().to_string(),
                type_name: c.decl_type().unwrap_or("").to_string(),
            })
            .collect();
        let n = columns.len();
        let send = |batch: RowBatch| out.blocking_send(batch).map_err(|_| stream_cancelled());
        send(RowBatch::Columns(columns.clone()))?;
        let mut buf = RowBuffer::default();
        let mut rows = prepared
            .query(rusqlite::params_from_iter(stmt.params.iter()))
            .map_err(map_err)?;
        while let Some(row) = rows.next().map_err(map_err)? {
            let mut cells = Vec::with_capacity(n);
            for (i, column) in columns.iter().enumerate() {
                let value = row.get_ref(i).map_err(map_err)?;
                cells.push(whole_cell(value, &column.name)?);
            }
            if let Some(batch) = buf.push(cells) {
                send(batch)?;
            }
        }
        if let Some(batch) = buf.rest() {
            send(batch)?;
        }
        Ok(buf.count())
    }

    impl SqliteSession {
        pub(super) async fn stream_with(&self, stmt: &Statement, out: RowSender) -> AppResult<u64> {
            refuse_unless_read(Dialect::Sqlite, &stmt.sql)?;
            let stmt = stmt.clone();
            self.with_conn(move |c| stream_on(c, &stmt, &out)).await
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn run(sql: &str) -> AppResult<u64> {
            let c = Connection::open_in_memory().unwrap();
            c.execute_batch(
                "CREATE TABLE t (id INTEGER, body TEXT);\
                 INSERT INTO t VALUES (1, 'ok'), (2, CAST(X'C328' AS TEXT)), (3, 'after');",
            )
            .unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::channel(16);
            let stmt = Statement {
                sql: sql.into(),
                params: vec![],
            };
            let n = stream_on(&c, &stmt, &RowSender::from(tx));
            while rx.try_recv().is_ok() {}
            n
        }

        #[test]
        fn text_that_is_not_utf8_stops_the_export() {
            // Control: the same table without the bad row streams whole.
            assert_eq!(run("SELECT * FROM t WHERE id <> 2").unwrap(), 2);
            let e = run("SELECT * FROM t").unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert!(e.message.contains("column body"), "{}", e.message);
            assert!(e.message.contains("UTF-8"), "{}", e.message);
        }
    }
}

/// `Session::insert_batches` (see `driver::bulk`). One blocking thread keeps the connection
/// locked from `BEGIN IMMEDIATE` to the end, as `apply` does, and runs the statements the
/// async side sends it one at a time (the rows arrive on the async side, and no SQLite call
/// may run there). Every statement is prepared by rusqlite, which refuses anything after
/// the first one; the `INSERT`s are kept prepared (`prepare_cached`) and their values
/// bound. The parameter limit is the library's own (`MAX_VARIABLE_NUMBER` in its compile
/// options). The interrupt handle stops a running statement.
///
/// When the async side is done, or gone (its task was aborted), the thread rolls back a
/// transaction still open; one that cannot be rolled back closes the connection.
mod bulk {
    use async_trait::async_trait;
    use rusqlite::Connection;
    use tokio::sync::{mpsc, oneshot};

    use super::{SqliteSession, map_err};
    use crate::driver::Dialect;
    use crate::driver::bulk::{
        BulkLimits, BulkOutcome, BulkReceiver, BulkTarget, MAX_BATCH_PARAMS, TxExec, run_bulk,
    };
    use crate::driver::query::Statement;
    use crate::error::{AppError, AppResult, ErrorKind};

    /// SQLite's parameter limit when its compile options do not say (the historical one).
    const DEFAULT_MAX_VARIABLES: usize = 999;

    /// What the blocking thread is asked to run, with where the answer goes.
    enum Cmd {
        Batch(String, oneshot::Sender<AppResult<()>>),
        Run(Statement, oneshot::Sender<AppResult<u64>>),
        Limits(oneshot::Sender<AppResult<BulkLimits>>),
        /// After a failed `COMMIT`: whether it is certain that nothing was committed.
        CommitRefused(oneshot::Sender<bool>),
        /// Close the connection: its transaction could not be rolled back.
        Abandon,
    }

    fn closed() -> AppError {
        AppError::new(ErrorKind::ConnectionLost, "session closed")
    }

    /// The async side: each call is a command for the thread that holds the connection.
    struct SqliteExec {
        cmds: mpsc::Sender<Cmd>,
    }

    impl SqliteExec {
        async fn ask<T: Send>(
            &self,
            cmd: impl FnOnce(oneshot::Sender<AppResult<T>>) -> Cmd + Send,
        ) -> AppResult<T> {
            let (reply, answer) = oneshot::channel();
            self.cmds.send(cmd(reply)).await.map_err(|_| closed())?;
            answer.await.map_err(|_| closed())?
        }
    }

    #[async_trait]
    impl TxExec for SqliteExec {
        async fn batch(&mut self, sql: &str) -> AppResult<()> {
            let sql = sql.to_string();
            self.ask(|reply| Cmd::Batch(sql, reply)).await
        }

        async fn run(&mut self, stmt: &Statement) -> AppResult<u64> {
            let stmt = stmt.clone();
            self.ask(|reply| Cmd::Run(stmt, reply)).await
        }

        async fn limits(&mut self, _target: &BulkTarget) -> AppResult<BulkLimits> {
            self.ask(Cmd::Limits).await
        }

        async fn commit_refused(&mut self) -> bool {
            let (reply, answer) = oneshot::channel();
            if self.cmds.send(Cmd::CommitRefused(reply)).await.is_err() {
                return false;
            }
            answer.await.unwrap_or(false)
        }

        async fn abandon(&mut self) {
            let _ = self.cmds.send(Cmd::Abandon).await;
        }
    }

    /// Exactly one statement, its rows (if any) read and dropped.
    fn one_statement(c: &Connection, sql: &str) -> AppResult<()> {
        let mut stmt = c.prepare(sql).map_err(|e| match e {
            rusqlite::Error::MultipleStatement => {
                AppError::new(ErrorKind::Invalid, "execute accepts exactly one statement")
            }
            e => map_err(e),
        })?;
        let mut rows = stmt.query([]).map_err(map_err)?;
        while rows.next().map_err(map_err)?.is_some() {}
        Ok(())
    }

    fn insert(c: &Connection, stmt: &Statement) -> AppResult<u64> {
        let mut prepared = c.prepare_cached(&stmt.sql).map_err(map_err)?;
        prepared
            .execute(rusqlite::params_from_iter(stmt.params.iter()))
            .map(|n| n as u64)
            .map_err(map_err)
    }

    /// The parameters one statement can bind, from the library's compile options.
    fn limits(c: &Connection) -> AppResult<BulkLimits> {
        let mut stmt = c
            .prepare("SELECT compile_options FROM pragma_compile_options")
            .map_err(map_err)?;
        let options: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .map_err(map_err)?
            .collect::<Result<_, _>>()
            .map_err(map_err)?;
        let max_variables = options
            .iter()
            .find_map(|o| o.strip_prefix("MAX_VARIABLE_NUMBER="))
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(DEFAULT_MAX_VARIABLES);
        Ok(BulkLimits {
            max_params: MAX_BATCH_PARAMS.min(max_variables),
            ..BulkLimits::default()
        })
    }

    /// Runs the commands until the async side is done or gone, then leaves no transaction.
    /// Returns whether the connection must be closed (asked for, or still in a transaction).
    fn serve(c: &Connection, mut cmds: mpsc::Receiver<Cmd>) -> bool {
        // A `COMMIT` returned an error and nothing ran since.
        let mut commit_failed = false;
        while let Some(cmd) = cmds.blocking_recv() {
            match cmd {
                Cmd::Batch(sql, reply) => {
                    let mut out = one_statement(c, &sql);
                    commit_failed = sql == "COMMIT" && out.is_err();
                    // An interrupt can make SQLite roll back by itself: nothing is left
                    // for the ROLLBACK to end.
                    if out.is_err() && sql == "ROLLBACK" && c.is_autocommit() {
                        out = Ok(());
                    }
                    let _ = reply.send(out);
                }
                Cmd::Run(stmt, reply) => {
                    commit_failed = false;
                    let _ = reply.send(insert(c, &stmt));
                }
                Cmd::Limits(reply) => {
                    let _ = reply.send(limits(c));
                }
                // SQLite's commit is atomic: a `COMMIT` that returned an error committed
                // nothing. The transaction is then either still open (`!is_autocommit()`,
                // the ROLLBACK that follows ends it) or was rolled back by SQLite itself
                // (`is_autocommit()`, which the ROLLBACK above tolerates). Never an
                // unknown outcome.
                Cmd::CommitRefused(reply) => {
                    let _ = reply.send(commit_failed);
                }
                Cmd::Abandon => return true,
            }
        }
        if !c.is_autocommit() {
            let _ = c.execute_batch("ROLLBACK");
        }
        !c.is_autocommit()
    }

    impl SqliteSession {
        pub(super) async fn bulk_with(
            &self,
            prelude: &[String],
            target: &BulkTarget,
            mut rx: BulkReceiver,
            cancelled: &(dyn Fn() -> bool + Send + Sync),
            progress: &(dyn Fn(u64) + Send + Sync),
        ) -> AppResult<BulkOutcome> {
            let (cmds, served) = mpsc::channel(1);
            let conn = self.conn.clone();
            let worker = tokio::task::spawn_blocking(move || {
                let mut guard = conn
                    .lock()
                    .map_err(|_| AppError::new(ErrorKind::ConnectionLost, "connection poisoned"))?;
                let Some(c) = guard.as_ref() else {
                    return Err(closed());
                };
                // Still inside the transaction (the ROLLBACK failed): close the connection,
                // which rolls it back, rather than leave it open on the session.
                if serve(c, served) {
                    drop(guard.take());
                }
                Ok(())
            });
            let mut exec = SqliteExec { cmds };
            let out = run_bulk(
                &mut exec,
                Dialect::Sqlite,
                prelude,
                target,
                &mut rx,
                &|| cancelled(),
                &|rows| progress(rows),
            )
            .await;
            // The thread ends once the commands are closed, with no transaction left.
            drop(exec);
            let served = worker
                .await
                .map_err(AppError::from)?;
            match (out, served) {
                // The connection was closed or poisoned: nothing ran.
                (Err(_), Err(e)) => Err(e),
                (out, _) => out,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The probe of [`reading_the_file_identity_keeps_the_write_lock`], run in ANOTHER
    /// process (POSIX locks are per process: a connection of the same process is kept out
    /// by SQLite's own bookkeeping, never by the file lock): prints whether it could write
    /// the database named by `TABLEMAX_LOCK_PROBE`. Does nothing without it.
    #[test]
    #[ignore = "run by reading_the_file_identity_keeps_the_write_lock in a child process"]
    fn lock_probe() {
        let Some(path) = std::env::var_os("TABLEMAX_LOCK_PROBE") else {
            return;
        };
        let c = Connection::open(path).unwrap();
        c.busy_timeout(std::time::Duration::ZERO).unwrap();
        let wrote = c.execute_batch("INSERT INTO t VALUES (2)").is_ok();
        println!("LOCK-PROBE:{}", if wrote { "WROTE" } else { "BLOCKED" });
    }

    /// Whether another process can write `path` now ([`lock_probe`]).
    fn another_process_writes(path: &Path) -> bool {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "driver::sqlite::tests::lock_probe", "--ignored", "--nocapture"])
            .env("TABLEMAX_LOCK_PROBE", path)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("LOCK-PROBE:"), "the probe did not run: {text}");
        text.contains("LOCK-PROBE:WROTE")
    }

    /// #790: reading a file's identity never releases this process's locks on it. On Unix,
    /// closing any descriptor of a file drops every POSIX lock the process holds on it
    /// (SQLite's own included, "How To Corrupt An SQLite Database File" §2.2): the write
    /// lock `BEGIN IMMEDIATE` holds (rollback journal, the default) must still keep another
    /// process out after the identity was read, at open and inside the commit.
    #[test]
    fn reading_the_file_identity_keeps_the_write_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lock.db");
        let a = Connection::open(&path).unwrap();
        a.execute_batch("PRAGMA journal_mode = DELETE; CREATE TABLE t (v int);")
            .unwrap();
        a.execute_batch("BEGIN IMMEDIATE; INSERT INTO t VALUES (1);").unwrap();
        assert!(!another_process_writes(&path), "the write lock is not held to begin with");
        let first = file_identity(&path);
        assert!(first.is_some());
        assert_eq!(file_identity(&path), first);
        assert!(!another_process_writes(&path), "reading the identity released the write lock");
        a.execute_batch("COMMIT").unwrap();
        assert!(another_process_writes(&path), "the probe cannot write at all");
    }

    fn names(cols: Vec<CatalogColumn>) -> Vec<String> {
        cols.into_iter().map(|c| c.name).collect()
    }

    #[test]
    fn object_columns_fails_only_on_a_database_error() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE a (id INTEGER, v TEXT);
             CREATE VIEW dangling AS SELECT id FROM a;
             DROP TABLE a;
             CREATE TABLE b (k INTEGER, j TEXT);",
        )
        .unwrap();
        assert_eq!(names(object_columns(&c, "main", "b").unwrap()), ["k", "j"]);
        // A view whose base table is gone: listed without columns.
        assert!(object_columns(&c, "main", "dangling").unwrap().is_empty());
        // An interrupt (a cancel) is not swallowed: while a statement runs, the next
        // one is interrupted too.
        let mut running = c.prepare("SELECT 1 UNION ALL SELECT 2").unwrap();
        let mut rows = running.query([]).unwrap();
        rows.next().unwrap();
        c.get_interrupt_handle().interrupt();
        let e = object_columns(&c, "main", "b").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message);
    }

    /// A column name that is not valid UTF-8 (a file written by another tool) lists its
    /// table without columns: the other objects keep theirs.
    #[tokio::test]
    async fn a_column_name_that_is_not_utf8_lists_its_table_without_columns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE bad (x INTEGER);
                 CREATE TABLE good (k INTEGER);
                 PRAGMA writable_schema = ON;
                 UPDATE sqlite_schema
                    SET sql = 'CREATE TABLE bad (\"' || CAST(X'FF' AS TEXT) || '\" INTEGER)'
                  WHERE name = 'bad';",
            )
            .unwrap();
        }
        let c = Connection::open(&path).unwrap();
        assert!(object_columns(&c, "main", "bad").unwrap().is_empty());
        let s = connect_sqlite(&path).await.unwrap();
        let cat = s.catalog(None).await.unwrap();
        let got: Vec<(&str, usize)> = cat
            .tables
            .iter()
            .map(|t| (t.name.as_str(), t.columns.len()))
            .collect();
        assert_eq!(got, [("bad", 0), ("good", 1)]);
    }

    // ---- schema graph ----

    /// A read of `main` under `limits`, starting now.
    fn read_of(limits: GraphLimits) -> GraphRead {
        let mut read = GraphRead::new(limits);
        read.set_schema("main");
        read
    }

    fn graph_of(c: &Connection, limits: GraphLimits) -> AppResult<SchemaGraph> {
        let mut r = GraphReader::new(c, read_of(limits));
        r.count()?;
        r.graph()
    }

    fn graph_db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE p (id INTEGER PRIMARY KEY, a INT, b INT, UNIQUE (a, b));
             CREATE TABLE q (id INTEGER PRIMARY KEY, x INT, y INT,
                             FOREIGN KEY (x, y) REFERENCES p (a, b));
             CREATE VIRTUAL TABLE ft USING fts5(title, body);",
        )
        .unwrap();
        c
    }

    /// The table-valued pragma functions joined here need SQLite 3.37 (`pragma_table_list`);
    /// the crate bundles its SQLite, so this fails at build time of a change, not at a user's.
    #[test]
    fn bundled_sqlite_has_pragma_table_list() {
        assert!(
            rusqlite::version_number() >= 3_037_000,
            "{}",
            rusqlite::version()
        );
    }

    #[test]
    fn graph_statements_are_reads_with_bound_names() {
        use crate::safety::{StatementClass, classify};
        for sql in GRAPH_SQL {
            assert_eq!(
                classify(Dialect::Sqlite, sql),
                StatementClass::Read,
                "{sql}"
            );
            assert!(sql.starts_with("SELECT "), "{sql}");
            assert!(!sql.replace("count(*)", "").contains('*'), "{sql}");
            assert!(sql.contains("?1"), "{sql}");
            // The CREATE statements are never read, and no name is ever spliced: the
            // statements are constants.
            let lower = sql.to_ascii_lowercase();
            for word in ["sqlite_schema", "sqlite_master", "sql,", " sql ", ".sql"] {
                assert!(!lower.contains(word), "{word} in {sql}");
            }
            // Every statement that returns rows is limited by a bound value.
            assert!(sql == GRAPH_COUNT_SQL || sql.contains(" LIMIT ?"), "{sql}");
        }
    }

    #[test]
    fn graph_limits_refuse_instead_of_truncating() {
        let c = graph_db();
        let all = GraphLimits::DEFAULT;
        let mut r = GraphReader::new(&c, read_of(all));
        r.count().unwrap();
        let g = r.graph().unwrap();
        // p, q, the virtual table and its five shadow tables.
        assert_eq!(g.tables.len(), 8);
        assert_eq!((g.links.len(), g.notes.len()), (1, 0));
        let of_ft = g.tables.iter().find(|t| t.name == "ft").unwrap();
        assert_eq!(of_ft.columns.len(), 2);
        // What the schema holds, as the read counted it: every column (the virtual
        // table's too), every key column (primary keys and `UNIQUE (a, b)`), one foreign
        // key of two columns.
        let columns: usize = g.tables.iter().map(|t| t.columns.len()).sum();
        let pk: usize = g.tables.iter().map(|t| t.primary_key.len()).sum();
        let used = |cap| r.read.used(cap);
        assert_eq!(used(GraphCap::Columns), columns);
        assert_eq!(used(GraphCap::KeyColumns), pk + 2);
        assert_eq!((used(GraphCap::Links), used(GraphCap::LinkColumns)), (1, 2));
        // Exactly that passes; one less of any is refused, never cut.
        let mut exact = all;
        for cap in [
            GraphCap::Columns,
            GraphCap::KeyColumns,
            GraphCap::Links,
            GraphCap::LinkColumns,
        ] {
            match cap {
                GraphCap::Columns => exact.columns = used(cap),
                GraphCap::KeyColumns => exact.key_columns = used(cap),
                GraphCap::Links => exact.links = used(cap),
                _ => exact.link_columns = used(cap),
            }
        }
        exact.tables = 8;
        exact.name_bytes = r.read.name_bytes();
        assert_eq!(graph_of(&c, exact).unwrap(), g);
        let refused = |limits: GraphLimits, what: &str| {
            let e = graph_of(&c, limits).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
            assert!(e.message.contains(what), "{what}: {}", e.message);
        };
        // One short: the ordinary tables (one grouped statement) fit, the virtual
        // table's columns, read after them, count too.
        let short = columns - 1;
        refused(
            GraphLimits {
                columns: short,
                ..exact
            },
            &format!("more than {short} columns;"),
        );
        refused(
            GraphLimits {
                columns: 5,
                ..exact
            },
            "more than 5 columns;",
        );
        let short = exact.key_columns - 1;
        refused(
            GraphLimits {
                key_columns: short,
                ..exact
            },
            &format!("more than {short} key columns;"),
        );
        // Fewer than the primary keys alone: refused before the unique keys are read.
        refused(
            GraphLimits {
                key_columns: 1,
                ..exact
            },
            "more than 1 key columns;",
        );
        refused(
            GraphLimits { links: 0, ..exact },
            "more than 0 foreign keys;",
        );
        refused(
            GraphLimits {
                link_columns: 1,
                ..exact
            },
            "more than 1 foreign key columns;",
        );
        refused(GraphLimits { tables: 7, ..exact }, "more than 7 tables;");
        refused(
            GraphLimits {
                name_bytes: exact.name_bytes - 1,
                ..exact
            },
            "bytes of names;",
        );
    }

    /// The graph of `c` under `limits`, and the bytes of text the read charged.
    fn charged_graph(c: &Connection, limits: GraphLimits) -> (AppResult<SchemaGraph>, usize) {
        let mut r = GraphReader::new(c, read_of(limits));
        let g = r.count().and_then(|_| r.graph());
        (g, r.read.name_bytes())
    }

    /// Bytes of every name and type a graph holds.
    fn graph_bytes(g: &SchemaGraph) -> usize {
        let sum = |names: &[String]| names.iter().map(String::len).sum::<usize>();
        let tables: usize = g
            .tables
            .iter()
            .map(|t| {
                let columns: usize = t
                    .columns
                    .iter()
                    .map(|c| c.name.len() + c.type_name.len())
                    .sum();
                let unique: usize = t.unique_keys.iter().flatten().map(String::len).sum();
                t.name.len() + columns + sum(&t.primary_key) + unique
            })
            .sum();
        let links: usize = g
            .links
            .iter()
            .map(|l| {
                l.name.len()
                    + l.table.len()
                    + l.ref_table.len()
                    + sum(&l.columns)
                    + sum(&l.ref_columns)
                    + l.on_update.len()
                    + l.on_delete.len()
            })
            .sum();
        // As the frontend receives them: every string of a note, whatever its kind.
        let notes = serde_json::to_value(&g.notes).unwrap();
        let notes: usize = notes
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|n| n.as_object().unwrap().iter())
            .filter(|(field, _)| field.as_str() != "kind")
            .filter_map(|(_, v)| v.as_str())
            .map(str::len)
            .sum();
        tables + links + notes
    }

    /// One table named by `name_len` bytes with `fks` foreign keys to `p`, half of them
    /// written without the parent's columns: a few bytes of schema per link, each of
    /// which repeats the table's name twice in the graph. And a virtual table whose
    /// module is missing (a note). In a file, opened again: the schema is read from it.
    fn repeated_name_db(name_len: usize, fks: usize) -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("repeated.db");
        let name = "n".repeat(name_len);
        let columns: Vec<String> = (0..fks)
            .map(|i| match i % 2 {
                0 => format!("c{i} INT REFERENCES p (id)"),
                _ => format!("c{i} INT REFERENCES P"),
            })
            .collect();
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!(
                "CREATE TABLE p (id INTEGER PRIMARY KEY, label TEXT);
                 CREATE TABLE \"{name}\" ({}, UNIQUE (c1, c0));
                 PRAGMA writable_schema = ON;
                 INSERT INTO sqlite_schema (type, name, tbl_name, rootpage, sql) VALUES
                   ('table', 'vt', 'vt', 0, 'CREATE VIRTUAL TABLE vt USING nosuchmodule()');",
                columns.join(", ")
            ))
            .unwrap();
        (dir, Connection::open(&path).unwrap())
    }

    /// Every byte of a name the graph holds was charged before it was allocated, the
    /// repeated ones included: the charge is at least what the graph holds, and it is the
    /// charge that the limit refuses.
    #[test]
    fn graph_charges_every_copy_of_a_name() {
        let all = GraphLimits::DEFAULT;
        let (_dir, repeated) = repeated_name_db(4096, 100);
        for c in [&graph_db(), &repeated] {
            let (g, charged) = charged_graph(c, all);
            let g = g.unwrap();
            assert!(
                charged >= graph_bytes(&g),
                "{charged} charged for {} bytes",
                graph_bytes(&g)
            );
            // Exactly the charge passes, one byte less is refused.
            let fits = GraphLimits {
                name_bytes: charged,
                ..all
            };
            let (again, same) = charged_graph(c, fits);
            assert_eq!((again.unwrap(), same), (g, charged));
            let short = GraphLimits {
                name_bytes: charged - 1,
                ..all
            };
            let (refused, held) = charged_graph(c, short);
            let e = refused.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
            assert!(e.message.contains("bytes of names"), "{}", e.message);
            // The error names the limit, never a name of the file.
            assert!(e.message.len() < 200, "{}", e.message.len());
            assert!(held < charged);
        }
        // The links of the long name: table and name, twice the name's length each.
        let (g, charged) = charged_graph(&repeated, all);
        let g = g.unwrap();
        assert_eq!(g.links.len(), 100);
        assert_eq!(g.notes.len(), 1);
        assert!(graph_bytes(&g) > 100 * 2 * 4096);
        assert!(charged > 100 * 2 * 4096);
        // A reference written without columns got the parent's key, in the charge too.
        assert!(g.links.iter().all(|l| l.ref_columns == ["id"]));
    }

    /// About 100 kB of schema whose graph would hold 131 MB: a 64 KiB table name with
    /// 1,000 foreign keys. Refused under the ordinary limits, after charging less than
    /// the limit: the copies are never made.
    #[test]
    fn graph_refuses_a_name_repeated_by_a_thousand_links() {
        let (_dir, c) = repeated_name_db(64 << 10, 1000);
        let all = GraphLimits::DEFAULT;
        let (refused, held) = charged_graph(&c, all);
        let e = refused.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        assert_eq!(
            e.message,
            "schema main has more than 33554432 bytes of names; diagrams show up to 33554432"
        );
        assert!(held <= all.name_bytes, "{held}");
        // What it would take: more than the limit, less than the sum of what is charged.
        let room = GraphLimits {
            name_bytes: 1 << 30,
            ..all
        };
        let (g, charged) = charged_graph(&c, room);
        let wanted = graph_bytes(&g.unwrap());
        assert!(wanted > 2 * 1000 * (64 << 10), "{wanted}");
        assert!(
            charged >= wanted && wanted > all.name_bytes,
            "{charged} {wanted}"
        );
    }

    #[test]
    fn graph_read_stops_at_its_deadline() {
        let c = graph_db();
        let limits = GraphLimits {
            time: std::time::Duration::ZERO,
            ..GraphLimits::DEFAULT
        };
        let e = GraphReader::new(&c, read_of(limits)).count().unwrap_err();
        assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
        assert_eq!(e.message, "reading schema main timed out");
        let e = GraphReader::new(&c, read_of(limits)).graph().unwrap_err();
        assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
        // Nothing is left open on the connection.
        assert!(c.is_autocommit());
        assert!(graph_of(&c, GraphLimits::DEFAULT).is_ok());
        // Checked before each statement, not only at a row: a schema without a single
        // table, whose statements return no row, stops as well.
        let empty = Connection::open_in_memory().unwrap();
        let e = GraphReader::new(&empty, read_of(limits))
            .graph()
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
    }

    #[test]
    fn graph_read_is_interrupted_and_leaves_nothing_open() {
        let c = graph_db();
        let all = GraphLimits::DEFAULT;
        {
            // While a statement runs, an interrupt also ends the ones started after it.
            let mut running = c.prepare("SELECT 1 UNION ALL SELECT 2").unwrap();
            let mut rows = running.query([]).unwrap();
            rows.next().unwrap();
            c.get_interrupt_handle().interrupt();
            let mut r = GraphReader::new(&c, read_of(all));
            let e = r.count().unwrap_err();
            assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message);
            let e = r.graph().unwrap_err();
            assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message);
            // Not swallowed as "this virtual table cannot be read" either.
            let e = r.virtual_columns("ft").unwrap_err();
            assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message);
        }
        assert!(c.is_autocommit());
        assert_eq!(graph_of(&c, all).unwrap().tables.len(), 8);
    }
}
