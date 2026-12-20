//! Per-connection query history, kept in `app.db`. The SQL text is stored as executed
//! (it may contain values the user typed), so it is capped per connection, can be
//! cleared (app.db runs with `secure_delete`, so cleared rows are overwritten), and is
//! deleted with its connection. Statements that may carry a password are not recorded.

use rusqlite::params;
use serde::Serialize;

use crate::error::{AppError, AppResult};
use crate::store::ConnectionStore;

/// Entries kept per connection; the oldest are deleted beyond it.
pub const HISTORY_CAP: usize = 1000;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub id: i64,
    pub connection_id: String,
    pub sql: String,
    /// Milliseconds since the Unix epoch.
    pub executed_at: i64,
    pub elapsed_ms: Option<u64>,
    /// Rows returned, or rows touched by a write.
    pub rows: Option<u64>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewHistoryEntry {
    pub connection_id: String,
    pub sql: String,
    pub executed_at: i64,
    pub elapsed_ms: Option<u64>,
    pub rows: Option<u64>,
    pub error: Option<String>,
}

/// A refused write (read-only data folder, full disk: #593) is said plainly.
fn db_err<E: std::fmt::Display + 'static>(e: E) -> AppError {
    crate::store::data_folder::store_error("history", e)
}

/// Milliseconds since the Unix epoch, now.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// True when `sql` may carry a password: it holds the word IDENTIFIED or PASSWORD (any
/// case, as a whole word: `CREATE/ALTER USER … IDENTIFIED BY`, `SET PASSWORD`,
/// PostgreSQL `… PASSWORD '…'`), or calls (a whole word followed by `(`, any case) one of
/// ClickHouse's table functions that take credentials as arguments
/// ([`CREDENTIAL_TABLE_FUNCTIONS`], [`CREDENTIAL_TABLE_FUNCTION_FAMILIES`]). Such
/// statements are never recorded. Fail-safe: the same text inside a string or a comment
/// counts too.
pub fn has_credentials(sql: &str) -> bool {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut rest = sql;
    while let Some(start) = rest.find(is_word) {
        let tail = &rest[start..];
        let len = tail.find(|c: char| !is_word(c)).unwrap_or(tail.len());
        let (word, after) = tail.split_at(len);
        if word.eq_ignore_ascii_case("identified") || word.eq_ignore_ascii_case("password") {
            return true;
        }
        if after.trim_start().starts_with('(') && takes_credentials(word) {
            return true;
        }
        rest = after;
    }
    false
}

/// ClickHouse table functions whose arguments may hold a password, a key or a connection
/// string (compared without case), with their `…Cluster` forms.
pub const CREDENTIAL_TABLE_FUNCTIONS: &[&str] = &[
    "remote",
    "remoteSecure",
    "mysql",
    "postgresql",
    "mongodb",
    "redis",
    "s3",
    "s3Cluster",
    "gcs",
    "azureBlobStorage",
    "azureBlobStorageCluster",
    "url",
    "urlCluster",
    "hdfs",
    "hdfsCluster",
    "odbc",
    "jdbc",
];

/// Prefixes of ClickHouse table function families that take credentials (`icebergS3`,
/// `deltaLakeCluster`, `hudiCluster`…), compared without case.
pub const CREDENTIAL_TABLE_FUNCTION_FAMILIES: &[&str] = &["iceberg", "deltaLake", "hudi"];

fn takes_credentials(word: &str) -> bool {
    let lower = word.to_ascii_lowercase();
    CREDENTIAL_TABLE_FUNCTIONS
        .iter()
        .any(|f| f.eq_ignore_ascii_case(word))
        || CREDENTIAL_TABLE_FUNCTION_FAMILIES
            .iter()
            .any(|p| lower.starts_with(&p.to_ascii_lowercase()))
}

pub fn record(store: &ConnectionStore, e: NewHistoryEntry) -> AppResult<()> {
    record_many(store, vec![e], false)
}

/// Inserts `entries` in order, then prunes each touched connection once, all in ONE
/// transaction. With `only_existing`, entries of a connection that is no longer saved
/// are skipped (a batch finishing after its connection was deleted must not leave
/// orphaned rows behind). Entries whose SQL may carry a password ([`has_credentials`])
/// are dropped.
pub fn record_many(
    store: &ConnectionStore,
    entries: Vec<NewHistoryEntry>,
    only_existing: bool,
) -> AppResult<()> {
    let entries: Vec<NewHistoryEntry> = entries
        .into_iter()
        .filter(|e| !has_credentials(&e.sql))
        .collect();
    if entries.is_empty() {
        return Ok(());
    }
    store.with_conn(|conn| {
        let tx = ConnectionStore::write_tx(conn)?;
        let mut touched: Vec<&str> = Vec::new();
        for e in &entries {
            if only_existing {
                let exists: bool = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM connections WHERE id = ?1)",
                        params![e.connection_id],
                        |r| r.get(0),
                    )
                    .map_err(db_err)?;
                if !exists {
                    continue;
                }
            }
            tx.execute(
                "INSERT INTO query_history(connection_id, sql, executed_at, elapsed_ms, rows, error)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    e.connection_id,
                    e.sql,
                    e.executed_at,
                    e.elapsed_ms.map(|v| v as i64),
                    e.rows.map(|v| v as i64),
                    e.error
                ],
            )
            .map_err(db_err)?;
            if !touched.contains(&e.connection_id.as_str()) {
                touched.push(&e.connection_id);
            }
        }
        for id in touched {
            tx.execute(
                "DELETE FROM query_history WHERE connection_id = ?1 AND id NOT IN (
                     SELECT id FROM query_history WHERE connection_id = ?1
                     ORDER BY executed_at DESC, id DESC LIMIT ?2)",
                params![id, HISTORY_CAP as i64],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)
    })
}

/// Most recent first, at most `limit` entries (none for 0). `search` is a
/// case-insensitive substring of the SQL text.
pub fn list(
    store: &ConnectionStore,
    connection_id: &str,
    search: Option<&str>,
    limit: u32,
) -> AppResult<Vec<HistoryEntry>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let needle = search.filter(|s| !s.is_empty()).map(str::to_lowercase);
    store.with_conn(|conn| {
        // At most HISTORY_CAP rows per connection: filtering in Rust keeps the match
        // Unicode-aware and free of LIKE wildcards.
        let sql_limit: i64 = if needle.is_some() {
            -1
        } else {
            i64::from(limit)
        };
        let mut stmt = conn
            .prepare(
                "SELECT id, connection_id, sql, executed_at, elapsed_ms, rows, error
                 FROM query_history WHERE connection_id = ?1
                 ORDER BY executed_at DESC, id DESC LIMIT ?2",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![connection_id, sql_limit], |r| {
                Ok(HistoryEntry {
                    id: r.get(0)?,
                    connection_id: r.get(1)?,
                    sql: r.get(2)?,
                    executed_at: r.get(3)?,
                    elapsed_ms: r.get::<_, Option<i64>>(4)?.map(|v| v as u64),
                    rows: r.get::<_, Option<i64>>(5)?.map(|v| v as u64),
                    error: r.get(6)?,
                })
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            let entry = row.map_err(db_err)?;
            if needle
                .as_ref()
                .is_some_and(|n| !entry.sql.to_lowercase().contains(n))
            {
                continue;
            }
            out.push(entry);
            if out.len() >= limit as usize {
                break;
            }
        }
        Ok(out)
    })
}

/// Deletes one entry of `connection_id` (an id of another connection, or one already gone,
/// changes nothing).
pub fn delete(store: &ConnectionStore, connection_id: &str, id: i64) -> AppResult<()> {
    store.with_conn(|conn| {
        conn.execute(
            "DELETE FROM query_history WHERE connection_id = ?1 AND id = ?2",
            params![connection_id, id],
        )
        .map_err(db_err)?;
        Ok(())
    })
}

pub fn clear(store: &ConnectionStore, connection_id: &str) -> AppResult<()> {
    store.with_conn(|conn| {
        conn.execute(
            "DELETE FROM query_history WHERE connection_id = ?1",
            params![connection_id],
        )
        .map_err(db_err)?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(sql: &str) -> NewHistoryEntry {
        NewHistoryEntry {
            connection_id: "c".into(),
            sql: sql.into(),
            executed_at: 1,
            elapsed_ms: None,
            rows: None,
            error: None,
        }
    }

    fn rows(store: &ConnectionStore) -> i64 {
        store
            .with_conn(|c| {
                c.query_row("SELECT COUNT(*) FROM query_history", [], |r| r.get(0))
                    .map_err(db_err)
            })
            .unwrap()
    }

    #[test]
    fn a_failing_entry_undoes_the_ones_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
        store
            .with_conn(|c| {
                c.execute_batch(
                    "CREATE TRIGGER no_boom BEFORE INSERT ON query_history WHEN NEW.sql = 'boom'
                     BEGIN SELECT RAISE(ABORT, 'injected'); END;",
                )
                .map_err(db_err)
            })
            .unwrap();
        let err = record_many(&store, vec![entry("select 1"), entry("boom")], false);
        assert!(err.is_err());
        assert_eq!(rows(&store), 0, "the first insert was rolled back");
        record_many(&store, vec![entry("select 1"), entry("select 2")], false).unwrap();
        assert_eq!(rows(&store), 2);
    }

    /// ClickHouse table functions take credentials as plain arguments: a call to one is
    /// never recorded; the same word as a column or a table name is.
    #[test]
    fn has_credentials_clickhouse_table_functions() {
        for sql in [
            "SELECT * FROM s3('https://bucket.example.com/f.csv', 'KEY', 'SECRET')",
            "SELECT * FROM S3 ('https://bucket.example.com/f.csv', 'KEY', 'SECRET')",
            "SELECT * FROM s3Cluster('c', 'https://h.example.com/f', 'KEY', 'SECRET')",
            "SELECT * FROM remote('h:9000', db.t, 'user', 'pw')",
            "SELECT * FROM remoteSecure('h:9440', db.t, 'user', 'pw')",
            "SELECT * FROM mysql('h:3306', 'db', 't', 'user', 'pw')",
            "SELECT * FROM postgresql('h:5432', 'db', 't', 'user', 'pw')",
            "SELECT * FROM mongodb('h:27017', 'db', 'c', 'user', 'pw', 'x String')",
            "SELECT * FROM redis('h:6379', 'k', 'k String, v String', 0, 'pw')",
            "SELECT * FROM gcs('https://storage.example.com/b/f', 'KEY', 'SECRET')",
            "SELECT * FROM azureBlobStorage('conn', 'c', 'f')",
            "SELECT * FROM url('https://h.example.com/f.csv', CSV)",
            "SELECT * FROM hdfs('hdfs://h:9000/f', 'TSV', 'a String')",
            "SELECT * FROM odbc('dsn', 'db', 't')",
            "SELECT * FROM jdbc('datasource', 'db', 't')",
            "SELECT * FROM iceberg('https://h.example.com/t', 'KEY', 'SECRET')",
            "SELECT * FROM icebergS3('https://h.example.com/t', 'KEY', 'SECRET')",
            "SELECT * FROM deltaLake('https://h.example.com/t', 'KEY', 'SECRET')",
            "SELECT * FROM hudi('https://h.example.com/t', 'KEY', 'SECRET')",
            "INSERT INTO FUNCTION s3('https://h.example.com/f', 'KEY', 'SECRET') SELECT 1",
            "SELECT * FROM x JOIN\n\tREMOTE\n(\n'h', db.t, 'u', 'p') USING id",
        ] {
            assert!(has_credentials(sql), "{sql}");
        }
        for sql in [
            "SELECT url FROM t",
            "SELECT url, s3 FROM t WHERE mysql = 1",
            "SELECT * FROM remote_hosts",
            "SELECT my_url(1)",
            "SELECT s3_key FROM t",
            "SELECT `url` FROM t",
            "SELECT 1",
        ] {
            assert!(!has_credentials(sql), "{sql}");
        }
    }
}
