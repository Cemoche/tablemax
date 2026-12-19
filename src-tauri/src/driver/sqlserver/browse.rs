//! Databases, schemas and objects of the browse tree (plan Task 8, `browse.rs`).
//!
//! Every statement is a fixed text over the `sys.` catalog views; a name the user chose is
//! a bound parameter compared as a value (`SCHEMA_ID(@P1)`), never written into SQL. No
//! database name ever appears in this file's SQL: a database switch reconnects with the
//! name in the login record (decision 16), which also works on Azure SQL Database, where
//! `USE` does not.
//!
//! Each read starts with `SET LOCK_TIMEOUT` ([`CATALOG_LOCK_TIMEOUT_MS`]): a catalog row
//! locked by another session's open transaction (a `CREATE TABLE` not committed yet) ends
//! the read with SQL Server's "lock request time out" error instead of an endless wait.
//! The statement runs through `sp_executesql` (`SqlServerSession::rows`), so the setting
//! ends with it and the session keeps its own.
//!
//! What the login may not see is not listed and does not fail the read: `sys.databases`
//! shows a login without `VIEW ANY DATABASE` its own databases and the system ones, and
//! `HAS_DBACCESS` leaves out those it cannot open; `sys.schemas` and `sys.objects` show
//! what the user has a permission on. A database that is not `ONLINE` (offline, restoring,
//! recovering, suspect) or in `SINGLE_USER` mode is left out without being touched.
//!
//! Lists hold at most [`MAX_BROWSE_ROWS`] names (the first by name); the trait's return
//! types have no truncation flag (candidate issue in the PR).

use super::SqlServerSession;
use crate::driver::query::SqlParam;
use crate::driver::{DbObject, ObjectKind};
use crate::error::{AppError, AppResult, ErrorKind};

/// Lock wait bound of a catalog read, in milliseconds.
pub const CATALOG_LOCK_TIMEOUT_MS: u32 = 5000;

/// Names a browse list holds at most.
pub const MAX_BROWSE_ROWS: usize = 100_000;

/// Online databases the login can open, by name. `state = 0` is `ONLINE`; `user_access = 1`
/// is `SINGLE_USER`. `HAS_DBACCESS` is only asked about the others.
pub(crate) const LIST_DATABASES: &str = "SET LOCK_TIMEOUT 5000; \
     SELECT TOP (100001) name FROM sys.databases \
     WHERE CASE WHEN state = 0 AND user_access <> 1 THEN HAS_DBACCESS(name) END = 1 \
     ORDER BY name";

/// Schemas of the current database, without `sys`, `INFORMATION_SCHEMA` and the schemas
/// of the fixed database roles (`db_owner`…, ids 16384 to 16399).
pub(crate) const LIST_SCHEMAS: &str = "SET LOCK_TIMEOUT 5000; \
     SELECT TOP (100001) name FROM sys.schemas \
     WHERE name NOT IN (N'sys', N'INFORMATION_SCHEMA') \
     AND schema_id NOT BETWEEN 16384 AND 16399 \
     ORDER BY name";

/// User tables (`U`) and views (`V`) of the schema named by `@P1`.
pub(crate) const LIST_OBJECTS: &str = "SET LOCK_TIMEOUT 5000; \
     SELECT TOP (100001) o.name, CASE o.type WHEN 'V' THEN 1 ELSE 0 END, \
     SCHEMA_NAME(o.schema_id) FROM sys.objects AS o \
     WHERE o.schema_id = SCHEMA_ID(@P1) AND o.type IN ('U', 'V') AND o.is_ms_shipped = 0 \
     ORDER BY o.name";

/// [`LIST_OBJECTS`] in the user's default schema (`SCHEMA_ID()` without a name).
pub(crate) const LIST_DEFAULT_SCHEMA_OBJECTS: &str = "SET LOCK_TIMEOUT 5000; \
     SELECT TOP (100001) o.name, CASE o.type WHEN 'V' THEN 1 ELSE 0 END, \
     SCHEMA_NAME(o.schema_id) FROM sys.objects AS o \
     WHERE o.schema_id = SCHEMA_ID() AND o.type IN ('U', 'V') AND o.is_ms_shipped = 0 \
     ORDER BY o.name";

fn unexpected() -> AppError {
    AppError::new(
        ErrorKind::Query,
        "SQL Server sent an unexpected value in a catalog row",
    )
}

fn text(row: &tiberius::Row, i: usize) -> AppResult<String> {
    match row.try_get::<&str, _>(i) {
        Ok(Some(s)) => Ok(s.to_string()),
        _ => Err(unexpected()),
    }
}

/// The first column of each row, sorted by name (byte order, like the other drivers).
async fn names(s: &SqlServerSession, sql: &str) -> AppResult<Vec<String>> {
    let rows = s.rows_capped(sql, &[], MAX_BROWSE_ROWS).await?;
    let mut out = rows
        .rows
        .iter()
        .map(|r| text(r, 0))
        .collect::<AppResult<Vec<_>>>()?;
    out.sort();
    Ok(out)
}

/// The databases the session can switch to (by reconnecting).
pub(crate) async fn list_databases(s: &SqlServerSession) -> AppResult<Vec<String>> {
    names(s, LIST_DATABASES).await
}

/// The schemas of the session's database.
pub(crate) async fn list_schemas(s: &SqlServerSession) -> AppResult<Vec<String>> {
    names(s, LIST_SCHEMAS).await
}

/// The tables and views of `schema` (`None`: the user's default schema), by name.
pub(crate) async fn list_objects(
    s: &SqlServerSession,
    schema: Option<&str>,
) -> AppResult<Vec<DbObject>> {
    let rows = match schema {
        Some(name) => {
            s.rows_capped(
                LIST_OBJECTS,
                &[SqlParam::Text(name.to_string())],
                MAX_BROWSE_ROWS,
            )
            .await?
        }
        None => {
            s.rows_capped(LIST_DEFAULT_SCHEMA_OBJECTS, &[], MAX_BROWSE_ROWS)
                .await?
        }
    };
    let mut out = rows
        .rows
        .iter()
        .map(|r| {
            let view = r.try_get::<i32, _>(1).map_err(|_| unexpected())?;
            Ok(DbObject {
                name: text(r, 0)?,
                kind: if view == Some(1) {
                    ObjectKind::View
                } else {
                    ObjectKind::Table
                },
                schema: Some(text(r, 2)?),
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::sqlserver::fake::{self, Script};

    const ALL: [&str; 4] = [
        LIST_DATABASES,
        LIST_SCHEMAS,
        LIST_OBJECTS,
        LIST_DEFAULT_SCHEMA_OBJECTS,
    ];

    #[test]
    fn catalog_reads_are_fixed_and_bounded() {
        let lock = format!("SET LOCK_TIMEOUT {CATALOG_LOCK_TIMEOUT_MS}; ");
        let top = format!("TOP ({})", MAX_BROWSE_ROWS + 1);
        for sql in ALL {
            assert!(sql.starts_with(&lock), "{sql}");
            assert!(sql.contains(&top), "{sql}");
            assert!(sql.contains(" FROM sys."), "{sql}");
            // Compatible with SQL Server 2012 and Azure SQL Database (plan, "Versions").
            for newer in ["STRING_AGG", "TRIM(", "IF EXISTS", "CREATE OR ALTER"] {
                assert!(!sql.contains(newer), "{sql}");
            }
        }
        // Only the schema name is a parameter, and it is compared as a value.
        assert!(LIST_OBJECTS.contains("SCHEMA_ID(@P1)"));
        for sql in [LIST_DATABASES, LIST_SCHEMAS, LIST_DEFAULT_SCHEMA_OBJECTS] {
            assert!(!sql.contains('@'), "{sql}");
        }
        assert!(LIST_DATABASES.contains("state = 0 AND user_access <> 1"));
    }

    #[tokio::test]
    async fn a_schema_name_is_a_bound_value() {
        let (session, server) = fake::session().await;
        let script = Script::run(server, vec![fake::done_answer()]);
        let name = "we]ird'\"\nselect";
        assert!(list_objects(&session, Some(name)).await.unwrap().is_empty());
        let received = script.finish().await;
        let (kind, payload) = &received[0];
        assert_eq!(*kind, 0x03, "sp_executesql");
        let utf16: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let statement: Vec<u8> = LIST_OBJECTS
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let find = |needle: &[u8]| payload.windows(needle.len()).position(|w| w == needle);
        assert!(find(&statement).is_some(), "the statement as written");
        assert!(find(&utf16).unwrap() > find(&statement).unwrap());
    }

    #[tokio::test]
    async fn a_catalog_error_is_a_query_error() {
        let (session, server) = fake::session().await;
        let script = Script::run(
            server,
            vec![fake::error_answer(
                1222,
                1,
                "Lock request time out period exceeded.",
            )],
        );
        let e = list_schemas(&session).await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::Query);
        assert!(e.message.contains("(error 1222"), "{}", e.message);
        assert!(!session.conn_is_lost());
        script.finish().await;
    }
}
