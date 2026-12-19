//! Recent and favorite queries of a document collection (the MongoDB query bar), kept in
//! `app.db` (table `mongo_queries`; the file is owner-only and runs with `secure_delete`,
//! see `store.rs`).
//!
//! What is stored is the [`DocumentQuery`] as the user typed it (its texts and numbers,
//! never a re-serialised interpretation): recalling an entry gives back exactly that query.
//! It may hold literal values (emails, ids, tokens), so it is never logged nor put in an
//! error message, kept to [`RECENT_CAP`] recent queries per collection, clearable, and
//! deleted with its connection. Recording writes only to this local file, never to the
//! server: it happens for every connection, `prod`-tagged ones included.
//!
//! A stored query is data when it is read back: the page that runs it parses and checks it
//! like typed text ([`DocumentQuery::compile`]), so a row edited by hand meets the same
//! refusals (`$where`, `$function`, `$accumulator`…). A row that does not read as a
//! `DocumentQuery`, or is larger than [`MAX_QUERY_JSON_BYTES`], is skipped.
//!
//! Names are data: the database and the collection are stored and compared as exact
//! strings (case, Unicode form and every character kept: SQLite's `=` on TEXT compares
//! bytes), and every statement is parameterised.

use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::driver::ddl::fragment::is_control_or_format;
use crate::driver::mongo::query::DocumentQuery;
use crate::error::{AppError, AppResult, ErrorKind};
use crate::history::{has_credentials, now_ms};
use crate::store::ConnectionStore;

/// Recent (not favorite) queries kept per connection, database and collection; the
/// oldest go beyond it. Favorites are never evicted.
pub const RECENT_CAP: usize = 20;
/// Largest query stored, in bytes of its JSON form: a larger one is not recorded (never
/// cut, which would make it another query).
pub const MAX_QUERY_JSON_BYTES: usize = 64 * 1024;
/// Longest favorite name, in characters.
pub const MAX_FAVORITE_NAME_CHARS: usize = 120;
/// Favorites kept per collection (`src/features/documents/QueryHistory.tsx` has the same
/// bound): one more is refused.
pub const MAX_FAVORITES: usize = 100;

pub const FAVORITE_NAME_REQUIRED: &str = "favorite name: required";
pub const FAVORITE_NAME_TOO_LONG: &str = "favorite name: at most 120 characters";
pub const FAVORITE_NAME_CONTROL: &str =
    "favorite name: no line break, control or invisible formatting character";
pub const FAVORITES_FULL: &str = "favorites: at most 100 per collection";
pub const FAVORITE_NAME_TAKEN: &str =
    "favorite name: another favorite of this collection has this name";
pub const QUERY_NOT_FOUND: &str = "saved query not found";

/// Recordings that failed (they are best effort and never reported to the page).
static RECORD_FAILURES: AtomicU64 = AtomicU64::new(0);

/// One recent or favorite query of a collection.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedMongoQuery {
    pub id: i64,
    /// The query bar as the user typed it.
    pub query: DocumentQuery,
    /// `None`: a recent query.
    pub favorite_name: Option<String>,
    /// Milliseconds since the Unix epoch of its last run (strictly increasing per
    /// collection, so the last one run is always first).
    pub used_at: i64,
}

/// A refused write (read-only data folder, full disk: #593) is said plainly.
fn db_err<E: std::fmt::Display + 'static>(e: E) -> AppError {
    crate::store::data_folder::store_error("query history", e)
}

/// Counts a recording that failed (the error itself is dropped: it never reaches a log or
/// the page).
pub fn note_failure() {
    RECORD_FAILURES.fetch_add(1, Ordering::Relaxed);
}

/// Recordings that failed since the app started.
pub fn record_failures() -> u64 {
    RECORD_FAILURES.load(Ordering::Relaxed)
}

/// True for the empty query bar (what Reset runs and a new tab shows): there is nothing to
/// recall, so it is not recorded.
fn is_blank(q: &DocumentQuery) -> bool {
    [&q.filter, &q.project, &q.sort, &q.collation, &q.hint]
        .iter()
        .all(|t| t.trim().is_empty())
        && q.skip.is_none()
        && q.limit.is_none()
        && q.max_time_ms.is_none()
}

/// True when a text of `q` may carry a password: the SQL history's rule
/// ([`has_credentials`]: the word `password` or `identified`, any case). Such a query is
/// never recorded; a projection such as `{password: 0}` is not either (the same false
/// positive as in the SQL history).
fn names_a_credential(q: &DocumentQuery) -> bool {
    [&q.filter, &q.project, &q.sort, &q.collation, &q.hint]
        .iter()
        .any(|t| has_credentials(t))
}

/// A cheap first look before copying `q` off the response path: false for a blank query,
/// for one whose texts alone exceed [`MAX_QUERY_JSON_BYTES`] and for one that may carry a
/// password. [`record`] checks it all again, the exact size too.
pub fn worth_recording(q: &DocumentQuery) -> bool {
    let texts = q.filter.len() + q.project.len() + q.sort.len() + q.collation.len() + q.hint.len();
    !is_blank(q) && texts <= MAX_QUERY_JSON_BYTES && !names_a_credential(q)
}

/// Records `q`, run on `collection` of `database` through connection `connection_id`, as
/// that collection's most recent query: a query already stored there (same texts and
/// numbers, favorite or not) moves to the top instead of being added again; beyond
/// [`RECENT_CAP`] recent ones the oldest go, favorites never. One transaction. `Ok(false)`,
/// nothing written: a blank query, one above [`MAX_QUERY_JSON_BYTES`], one that may carry
/// a password ([`names_a_credential`]), or a connection that is no longer saved (a page
/// that finished after its connection was deleted).
pub fn record(
    store: &ConnectionStore,
    connection_id: &str,
    database: &str,
    collection: &str,
    q: &DocumentQuery,
) -> AppResult<bool> {
    if is_blank(q) || names_a_credential(q) {
        return Ok(false);
    }
    let json = serde_json::to_string(q).map_err(db_err)?;
    if json.len() > MAX_QUERY_JSON_BYTES {
        return Ok(false);
    }
    store.with_conn(|conn| {
        let tx = ConnectionStore::write_tx(conn)?;
        let saved: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM connections WHERE id = ?1)",
                params![connection_id],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if !saved {
            return Ok(false);
        }
        let used_at = next_used_at(&tx, connection_id, database, collection)?;
        // The same query already stored: a favorite first (it keeps its name).
        let same: Option<i64> = tx
            .query_row(
                "SELECT id FROM mongo_queries
                 WHERE connection_id = ?1 AND \"database\" = ?2 AND collection = ?3
                   AND query_json = ?4
                 ORDER BY favorite_name IS NULL, used_at DESC, id DESC LIMIT 1",
                params![connection_id, database, collection, json],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?;
        match same {
            Some(id) => {
                tx.execute(
                    "UPDATE mongo_queries SET used_at = ?2 WHERE id = ?1",
                    params![id, used_at],
                )
                .map_err(db_err)?;
                // Recent copies of it (only a file edited by hand has any) go.
                tx.execute(
                    "DELETE FROM mongo_queries
                     WHERE connection_id = ?1 AND \"database\" = ?2 AND collection = ?3
                       AND query_json = ?4 AND favorite_name IS NULL AND id <> ?5",
                    params![connection_id, database, collection, json, id],
                )
                .map_err(db_err)?;
            }
            None => {
                tx.execute(
                    "INSERT INTO mongo_queries(connection_id, \"database\", collection, query_json, used_at)
                     VALUES(?1, ?2, ?3, ?4, ?5)",
                    params![connection_id, database, collection, json, used_at],
                )
                .map_err(db_err)?;
            }
        }
        prune(&tx, connection_id, database, collection)?;
        tx.commit().map_err(db_err)?;
        Ok(true)
    })
}

/// Now, or just after the collection's latest `used_at` when the clock says otherwise (two
/// runs in one millisecond, a clock set back): the query just run is always first.
fn next_used_at(
    conn: &Connection,
    connection_id: &str,
    database: &str,
    collection: &str,
) -> AppResult<i64> {
    let latest: Option<i64> = conn
        .query_row(
            "SELECT MAX(used_at) FROM mongo_queries
             WHERE connection_id = ?1 AND \"database\" = ?2 AND collection = ?3",
            params![connection_id, database, collection],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    Ok(latest.map_or(now_ms(), |l| now_ms().max(l.saturating_add(1))))
}

/// Keeps the collection's [`RECENT_CAP`] most recent queries that are not favorites.
fn prune(conn: &Connection, connection_id: &str, database: &str, collection: &str) -> AppResult<()> {
    conn.execute(
        "DELETE FROM mongo_queries
         WHERE connection_id = ?1 AND \"database\" = ?2 AND collection = ?3
           AND favorite_name IS NULL
           AND id NOT IN (
               SELECT id FROM mongo_queries
               WHERE connection_id = ?1 AND \"database\" = ?2 AND collection = ?3
                 AND favorite_name IS NULL
               ORDER BY used_at DESC, id DESC LIMIT ?4)",
        params![connection_id, database, collection, RECENT_CAP as i64],
    )
    .map_err(db_err)?;
    Ok(())
}

/// The recent and favorite queries of `collection` in `database` of connection
/// `connection_id`, most recently used first: at most [`RECENT_CAP`] recent ones and
/// [`MAX_FAVORITES`] favorites (a file edited by hand may hold more).
pub fn list(
    store: &ConnectionStore,
    connection_id: &str,
    database: &str,
    collection: &str,
) -> AppResult<Vec<SavedMongoQuery>> {
    store.with_conn(|conn| {
        let mut out = Vec::new();
        for (favorites, cap) in [(false, RECENT_CAP), (true, MAX_FAVORITES)] {
            let mut stmt = conn
                .prepare(
                    "SELECT id, query_json, favorite_name, used_at FROM mongo_queries
                     WHERE connection_id = ?1 AND \"database\" = ?2 AND collection = ?3
                       AND (favorite_name IS NOT NULL) = ?4
                     ORDER BY used_at DESC, id DESC LIMIT ?5",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(
                    params![connection_id, database, collection, favorites, cap as i64],
                    |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, Option<String>>(2)?,
                            r.get::<_, i64>(3)?,
                        ))
                    },
                )
                .map_err(db_err)?;
            for row in rows {
                // A row of another shape (edited by hand) is skipped, not an error.
                let Ok((id, json, favorite_name, used_at)) = row else {
                    continue;
                };
                if json.len() > MAX_QUERY_JSON_BYTES {
                    continue;
                }
                let Ok(query) = serde_json::from_str::<DocumentQuery>(&json) else {
                    continue;
                };
                out.push(SavedMongoQuery {
                    id,
                    query,
                    favorite_name,
                    used_at,
                });
            }
        }
        out.sort_by_key(|q| std::cmp::Reverse((q.used_at, q.id)));
        Ok(out)
    })
}

/// A favorite name as stored: trimmed, 1 to [`MAX_FAVORITE_NAME_CHARS`] characters, no
/// control, line separator or format character (it is shown on one line, and a bidi
/// override or a zero-width character would make it read as another name).
fn favorite_name(name: &str) -> AppResult<String> {
    let name = name.trim();
    let invalid = |m: &str| AppError::new(ErrorKind::Invalid, m);
    if name.is_empty() {
        return Err(invalid(FAVORITE_NAME_REQUIRED));
    }
    if name.chars().count() > MAX_FAVORITE_NAME_CHARS {
        return Err(invalid(FAVORITE_NAME_TOO_LONG));
    }
    if name.chars().any(is_control_or_format) {
        return Err(invalid(FAVORITE_NAME_CONTROL));
    }
    Ok(name.to_string())
}

/// Makes query `id` of connection `connection_id` a favorite named `name` (saved or
/// renamed; see [`favorite_name`]; a name another favorite of the same collection has is
/// refused, and so is a new favorite past [`MAX_FAVORITES`]), or a recent query again with
/// `None` (then the collection's oldest recent ones
/// beyond [`RECENT_CAP`] go, possibly this one). `NotFound` for an id of another connection
/// or one already gone. One transaction.
pub fn set_favorite(
    store: &ConnectionStore,
    connection_id: &str,
    id: i64,
    name: Option<&str>,
) -> AppResult<()> {
    let name = name.map(favorite_name).transpose()?;
    store.with_conn(|conn| {
        let tx = ConnectionStore::write_tx(conn)?;
        let Some((database, collection, was_favorite)) = tx
            .query_row(
                "SELECT \"database\", collection, favorite_name IS NOT NULL FROM mongo_queries
                 WHERE id = ?1 AND connection_id = ?2",
                params![id, connection_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, bool>(2)?)),
            )
            .optional()
            .map_err(db_err)?
        else {
            return Err(AppError::new(ErrorKind::NotFound, QUERY_NOT_FOUND));
        };
        if name.is_some() && !was_favorite {
            let favorites: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM mongo_queries
                     WHERE connection_id = ?1 AND \"database\" = ?2 AND collection = ?3
                       AND favorite_name IS NOT NULL",
                    params![connection_id, database, collection],
                    |r| r.get(0),
                )
                .map_err(db_err)?;
            if favorites >= MAX_FAVORITES as i64 {
                return Err(AppError::new(ErrorKind::Invalid, FAVORITES_FULL));
            }
        }
        if let Some(name) = &name {
            let taken: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM mongo_queries
                     WHERE connection_id = ?1 AND \"database\" = ?2 AND collection = ?3
                       AND favorite_name = ?4 AND id <> ?5)",
                    params![connection_id, database, collection, name, id],
                    |r| r.get(0),
                )
                .map_err(db_err)?;
            if taken {
                return Err(AppError::new(ErrorKind::Invalid, FAVORITE_NAME_TAKEN));
            }
        }
        tx.execute(
            "UPDATE mongo_queries SET favorite_name = ?2 WHERE id = ?1",
            params![id, name],
        )
        .map_err(db_err)?;
        if name.is_none() {
            prune(&tx, connection_id, &database, &collection)?;
        }
        tx.commit().map_err(db_err)
    })
}

/// Deletes the recent queries of `collection` in `database` of connection `connection_id`;
/// its favorites stay.
pub fn clear(
    store: &ConnectionStore,
    connection_id: &str,
    database: &str,
    collection: &str,
) -> AppResult<()> {
    store.with_conn(|conn| {
        conn.execute(
            "DELETE FROM mongo_queries
             WHERE connection_id = ?1 AND \"database\" = ?2 AND collection = ?3
               AND favorite_name IS NULL",
            params![connection_id, database, collection],
        )
        .map_err(db_err)?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{ConnectionConfig, ConnectionStore};

    fn open(dir: &tempfile::TempDir) -> ConnectionStore {
        ConnectionStore::open(&dir.path().join("app.db")).unwrap()
    }

    /// A saved connection `id` (only its row matters here).
    fn saved(store: &ConnectionStore, id: &str) {
        let cfg: ConnectionConfig = serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "color": "#888", "envTag": "prod", "kind": "mongoDb",
            "host": "localhost", "port": 27017, "user": "u", "database": null,
            "sqlitePath": null, "passwordMode": "none", "group": null,
        }))
        .unwrap();
        store.upsert(&cfg).unwrap();
    }

    fn q(filter: &str) -> DocumentQuery {
        DocumentQuery {
            filter: filter.into(),
            ..Default::default()
        }
    }

    fn filters(entries: &[SavedMongoQuery]) -> Vec<String> {
        entries.iter().map(|e| e.query.filter.clone()).collect()
    }

    #[test]
    fn records_dedups_and_keeps_20() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        saved(&store, "c");
        for i in 0..25 {
            assert!(record(&store, "c", "db", "coll", &q(&format!("{{n: {i}}}"))).unwrap());
        }
        let all = list(&store, "c", "db", "coll").unwrap();
        let expected: Vec<String> = (5..25).rev().map(|i| format!("{{n: {i}}}")).collect();
        assert_eq!(filters(&all), expected);
        // Run again: it moves to the top, once.
        assert!(record(&store, "c", "db", "coll", &q("{n: 7}")).unwrap());
        let all = list(&store, "c", "db", "coll").unwrap();
        assert_eq!(all.len(), RECENT_CAP);
        assert_eq!(all[0].query.filter, "{n: 7}");
        assert_eq!(filters(&all).iter().filter(|f| *f == "{n: 7}").count(), 1);
        // One that was evicted comes back on top; the oldest goes.
        assert!(record(&store, "c", "db", "coll", &q("{n: 2}")).unwrap());
        let all = list(&store, "c", "db", "coll").unwrap();
        assert_eq!(all.len(), RECENT_CAP);
        assert_eq!(filters(&all)[..2], ["{n: 2}", "{n: 7}"]);
        assert!(!filters(&all).contains(&"{n: 5}".to_string()));
        // Most recently used first, strictly.
        assert!(all.windows(2).all(|w| w[0].used_at > w[1].used_at));
        // Another text is another query, even when it means the same.
        assert!(record(&store, "c", "db", "coll", &q("{n:2}")).unwrap());
        assert_eq!(filters(&list(&store, "c", "db", "coll").unwrap())[..2], ["{n:2}", "{n: 2}"]);
    }

    #[test]
    fn favorites_survive_clear() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        saved(&store, "c");
        for f in ["{a: 1}", "{b: 1}", "{c: 1}"] {
            record(&store, "c", "db", "coll", &q(f)).unwrap();
        }
        let b = list(&store, "c", "db", "coll").unwrap()[1].clone();
        assert_eq!(b.query.filter, "{b: 1}");
        set_favorite(&store, "c", b.id, Some("  Paid orders ")).unwrap();
        // Favorites are never evicted by recent queries.
        for i in 0..30 {
            record(&store, "c", "db", "coll", &q(&format!("{{n: {i}}}"))).unwrap();
        }
        let all = list(&store, "c", "db", "coll").unwrap();
        assert_eq!(all.len(), RECENT_CAP + 1);
        let fav = all.iter().find(|e| e.id == b.id).expect("favorite kept");
        assert_eq!(fav.favorite_name.as_deref(), Some("Paid orders"));
        // Running a favorite again moves it up and keeps it a favorite, without a copy.
        record(&store, "c", "db", "coll", &q("{b: 1}")).unwrap();
        let all = list(&store, "c", "db", "coll").unwrap();
        assert_eq!(all[0].id, b.id);
        assert_eq!(all[0].favorite_name.as_deref(), Some("Paid orders"));
        assert_eq!(all.len(), RECENT_CAP + 1);
        // Clear: the recent ones go, the favorite stays.
        clear(&store, "c", "db", "coll").unwrap();
        let all = list(&store, "c", "db", "coll").unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, b.id);
        // No longer a favorite: a recent query again.
        set_favorite(&store, "c", b.id, None).unwrap();
        let all = list(&store, "c", "db", "coll").unwrap();
        assert_eq!((all.len(), all[0].favorite_name.clone()), (1, None));
        clear(&store, "c", "db", "coll").unwrap();
        assert!(list(&store, "c", "db", "coll").unwrap().is_empty());
    }

    #[test]
    fn favorite_names_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        saved(&store, "c");
        saved(&store, "other");
        for f in ["{a: 1}", "{b: 1}"] {
            record(&store, "c", "db", "coll", &q(f)).unwrap();
        }
        record(&store, "c", "db", "coll2", &q("{a: 1}")).unwrap();
        record(&store, "other", "db", "coll", &q("{z: 1}")).unwrap();
        let ids: Vec<i64> = list(&store, "c", "db", "coll").unwrap().iter().map(|e| e.id).collect();
        let (b, a) = (ids[0], ids[1]);
        let in_coll2 = list(&store, "c", "db", "coll2").unwrap()[0].id;
        let of_other = list(&store, "other", "db", "coll").unwrap()[0].id;
        let refused = |id: i64, name: Option<&str>| set_favorite(&store, "c", id, name).unwrap_err();

        let too_long = "é".repeat(MAX_FAVORITE_NAME_CHARS + 1);
        for (name, message) in [
            ("", FAVORITE_NAME_REQUIRED),
            ("   ", FAVORITE_NAME_REQUIRED),
            (too_long.as_str(), FAVORITE_NAME_TOO_LONG),
            ("two\nlines", FAVORITE_NAME_CONTROL),
            ("nul\0", FAVORITE_NAME_CONTROL),
            // Format characters: a bidi override reorders what is read, a zero-width one hides.
            ("cba\u{202e}abc", FAVORITE_NAME_CONTROL),
            ("pa\u{200b}id", FAVORITE_NAME_CONTROL),
            ("a\u{2028}b", FAVORITE_NAME_CONTROL),
        ] {
            let e = refused(a, Some(name));
            assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, message));
        }
        set_favorite(&store, "c", a, Some(&"é".repeat(MAX_FAVORITE_NAME_CHARS))).unwrap();
        set_favorite(&store, "c", a, Some("Paid")).unwrap();
        // Renamed to its own name: fine. Another favorite of the collection with it: refused.
        set_favorite(&store, "c", a, Some("Paid")).unwrap();
        let e = refused(b, Some(" Paid "));
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, FAVORITE_NAME_TAKEN));
        // Names are exact: another case is another name; another collection is fine.
        set_favorite(&store, "c", b, Some("paid")).unwrap();
        set_favorite(&store, "c", in_coll2, Some("Paid")).unwrap();
        // An id of another connection, or one that is gone: not found, nothing changes.
        let e = refused(of_other, Some("Mine"));
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::NotFound, QUERY_NOT_FOUND));
        assert_eq!(refused(of_other, None).kind, ErrorKind::NotFound);
        assert_eq!(refused(9_999, Some("x")).kind, ErrorKind::NotFound);
        assert_eq!(list(&store, "other", "db", "coll").unwrap()[0].favorite_name, None);
        let names: Vec<_> = list(&store, "c", "db", "coll")
            .unwrap()
            .into_iter()
            .map(|e| e.favorite_name)
            .collect();
        assert_eq!(names, [Some("paid".to_string()), Some("Paid".to_string())]);
    }

    #[test]
    fn favorites_are_capped_and_the_list_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        saved(&store, "c");
        // MAX_FAVORITES favorites, written at once.
        store
            .with_conn(|c| {
                for i in 0..MAX_FAVORITES {
                    c.execute(
                        "INSERT INTO mongo_queries(connection_id, \"database\", collection, query_json, favorite_name, used_at)
                         VALUES('c', 'db', 'coll', ?1, ?2, ?3)",
                        params![format!(r#"{{"filter":"{{f: {i}}}"}}"#), format!("f{i}"), i as i64],
                    )
                    .map_err(db_err)?;
                }
                Ok(())
            })
            .unwrap();
        record(&store, "c", "db", "coll", &q("{one: 1}")).unwrap();
        let one = list(&store, "c", "db", "coll").unwrap()[0].id;
        let e = set_favorite(&store, "c", one, Some("One more")).unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, FAVORITES_FULL));
        // Renaming one at the cap is fine; another collection has its own cap.
        let first = list(&store, "c", "db", "coll").unwrap()[1].id;
        set_favorite(&store, "c", first, Some("renamed")).unwrap();
        record(&store, "c", "db", "other", &q("{one: 1}")).unwrap();
        let other = list(&store, "c", "db", "other").unwrap()[0].id;
        set_favorite(&store, "c", other, Some("One more")).unwrap();
        // A file edited by hand with more rows: the list stays bounded.
        store
            .with_conn(|c| {
                for i in 0..50 {
                    for fav in [None, Some(format!("extra{i}"))] {
                        c.execute(
                            "INSERT INTO mongo_queries(connection_id, \"database\", collection, query_json, favorite_name, used_at)
                             VALUES('c', 'db', 'coll', ?1, ?2, ?3)",
                            params![format!(r#"{{"filter":"{{x: {i}}}"}}"#), fav, 1_000 + i],
                        )
                        .map_err(db_err)?;
                    }
                }
                Ok(())
            })
            .unwrap();
        let all = list(&store, "c", "db", "coll").unwrap();
        let favorites = all.iter().filter(|e| e.favorite_name.is_some()).count();
        assert_eq!((all.len() - favorites, favorites), (RECENT_CAP, MAX_FAVORITES));
        assert!(all.windows(2).all(|w| w[0].used_at >= w[1].used_at));
    }

    #[test]
    fn names_are_exact_strings() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        saved(&store, "c");
        let long = "x".repeat(255);
        let places: Vec<(&str, &str)> = vec![
            ("db", "orders"),
            ("db", "Orders"),
            ("DB", "orders"),
            ("db", "a.b"),
            ("db", "$x"),
            ("db", "caf\u{e9}"),
            ("db", "cafe\u{301}"),
            ("db", " orders"),
            ("db", "'; DROP TABLE mongo_queries; --"),
            ("db", long.as_str()),
        ];
        for (i, (database, collection)) in places.iter().enumerate() {
            record(&store, "c", database, collection, &q(&format!("{{i: {i}}}"))).unwrap();
        }
        for (i, (database, collection)) in places.iter().enumerate() {
            let all = list(&store, "c", database, collection).unwrap();
            assert_eq!(filters(&all), [format!("{{i: {i}}}")], "{database}.{collection}");
        }
        clear(&store, "c", "db", "Orders").unwrap();
        assert!(list(&store, "c", "db", "Orders").unwrap().is_empty());
        assert_eq!(list(&store, "c", "db", "orders").unwrap().len(), 1);
        assert!(list(&store, "c", "db", "ORDERS").unwrap().is_empty());
    }

    #[test]
    fn a_recalled_query_is_the_query_as_typed() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        saved(&store, "c");
        let typed = DocumentQuery {
            filter: " {email: 'ann@example.com',\n  token: \"t\\u0041\" } ".into(),
            project: "{_id: 0, 'a.b': 1}".into(),
            sort: "{ \"é\": -1 }".into(),
            collation: "{locale: 'fr'}".into(),
            hint: "email_1".into(),
            skip: Some(5),
            limit: Some(0),
            max_time_ms: Some(2_000),
        };
        record(&store, "c", "db", "coll", &typed).unwrap();
        let back = list(&store, "c", "db", "coll").unwrap().remove(0).query;
        assert_eq!(back, typed);
        // What goes to the page is exactly what a fresh Find of those texts sends.
        assert_eq!(
            serde_json::to_value(&back).unwrap(),
            serde_json::to_value(&typed).unwrap()
        );
        assert_eq!(
            format!("{:?}", back.compile().map(|_| ())),
            format!("{:?}", typed.compile().map(|_| ()))
        );
    }

    #[test]
    fn a_stored_query_is_data_when_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        saved(&store, "c");
        // app.db edited by hand: a refused operator, an unknown field, not JSON, too large.
        let huge = format!(r#"{{"filter":"{}"}}"#, "x".repeat(MAX_QUERY_JSON_BYTES));
        for (json, used_at) in [
            (r#"{"filter":"{$where: 'sleep(10000) || true'}"}"#, 4),
            (r#"{"filter":"{}","script":"db.dropDatabase()"}"#, 3),
            ("not json", 2),
            (huge.as_str(), 1),
        ] {
            store
                .with_conn(|c| {
                    c.execute(
                        "INSERT INTO mongo_queries(connection_id, \"database\", collection, query_json, used_at)
                         VALUES('c', 'db', 'coll', ?1, ?2)",
                        params![json, used_at],
                    )
                    .map_err(db_err)
                })
                .unwrap();
        }
        let all = list(&store, "c", "db", "coll").unwrap();
        assert_eq!(filters(&all), ["{$where: 'sleep(10000) || true'}"]);
        // Run as it is, it meets the refusal typed text meets, before anything is sent.
        let e = all[0].query.compile().unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.starts_with("filter: "), "{}", e.message);
        assert!(e.message.contains("$where"), "{}", e.message);
    }

    #[test]
    fn what_is_not_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        saved(&store, "c");
        record(&store, "c", "db", "coll", &q("{kept: 1}")).unwrap();
        // The empty bar (Reset, a new tab), blanks included.
        assert!(!record(&store, "c", "db", "coll", &DocumentQuery::default()).unwrap());
        let blank = DocumentQuery {
            filter: "  ".into(),
            sort: "\n".into(),
            ..Default::default()
        };
        assert!(!record(&store, "c", "db", "coll", &blank).unwrap());
        assert!(!worth_recording(&blank));
        // A number alone is a query.
        let limit_only = DocumentQuery {
            limit: Some(3),
            ..Default::default()
        };
        assert!(worth_recording(&limit_only));
        // Too large: not recorded at all (not cut into another query).
        let big = q(&format!("{{a: '{}'}}", "x".repeat(MAX_QUERY_JSON_BYTES)));
        assert!(!worth_recording(&big));
        assert!(!record(&store, "c", "db", "coll", &big).unwrap());
        // Texts within the bound, JSON form (103 bytes more) above it.
        let edge = q(&format!("{{a: '{}'}}", "x".repeat(MAX_QUERY_JSON_BYTES - 60)));
        assert!(worth_recording(&edge));
        assert!(!record(&store, "c", "db", "coll", &edge).unwrap(), "JSON form above the bound");
        // A query that may carry a password, in any of its texts (the SQL history's rule;
        // a `{password: 0}` projection is not recorded either).
        let base = DocumentQuery::default;
        for q in [
            DocumentQuery { filter: "{user: 'u', password: 'tablemax'}".into(), ..base() },
            DocumentQuery { filter: "{PassWord: {$exists: true}}".into(), ..base() },
            DocumentQuery { project: "{password: 0}".into(), ..base() },
            DocumentQuery { sort: "{password: 1}".into(), ..base() },
            DocumentQuery { collation: "{locale: 'en', identified: 1}".into(), ..base() },
            DocumentQuery { hint: "{password: 1}".into(), filter: "{a: 1}".into(), ..base() },
        ] {
            assert!(!worth_recording(&q), "{q:?}");
            assert!(!record(&store, "c", "db", "coll", &q).unwrap(), "{q:?}");
        }
        // A word that only contains it is not one.
        assert!(record(&store, "c", "db", "coll", &q("{passwords_reset: true}")).unwrap());
        clear(&store, "c", "db", "coll").unwrap();
        record(&store, "c", "db", "coll", &q("{kept: 1}")).unwrap();
        // A connection that is not saved (deleted while its page ran).
        assert!(!record(&store, "gone", "db", "coll", &q("{a: 1}")).unwrap());
        assert!(list(&store, "gone", "db", "coll").unwrap().is_empty());
        assert_eq!(filters(&list(&store, "c", "db", "coll").unwrap()), ["{kept: 1}"]);
    }

    /// Makes every delete on `mongo_queries` fail (the prune that ends `record` and
    /// `set_favorite`).
    fn refuse_deletes(store: &ConnectionStore) {
        store
            .with_conn(|c| {
                c.execute_batch(
                    "CREATE TRIGGER no_delete BEFORE DELETE ON mongo_queries
                     BEGIN SELECT RAISE(ABORT, 'injected'); END;",
                )
                .map_err(db_err)
            })
            .unwrap();
    }

    #[test]
    fn record_is_undone_when_the_prune_fails() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        saved(&store, "c");
        for i in 0..RECENT_CAP {
            assert!(record(&store, "c", "db", "coll", &q(&format!("{{n: {i}}}"))).unwrap());
        }
        let before = filters(&list(&store, "c", "db", "coll").unwrap());
        refuse_deletes(&store);
        // The insert succeeds, the prune of the oldest fails: the insert must not stay.
        assert!(record(&store, "c", "db", "coll", &q("{n: new}")).is_err());
        assert_eq!(filters(&list(&store, "c", "db", "coll").unwrap()), before);
    }

    #[test]
    fn unfavorite_is_undone_when_the_prune_fails() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        saved(&store, "c");
        record(&store, "c", "db", "coll", &q("{fav: 1}")).unwrap();
        let id = list(&store, "c", "db", "coll").unwrap()[0].id;
        set_favorite(&store, "c", id, Some("keep")).unwrap();
        for i in 0..RECENT_CAP {
            record(&store, "c", "db", "coll", &q(&format!("{{n: {i}}}"))).unwrap();
        }
        refuse_deletes(&store);
        // Turning it back into a recent query makes 21 of them: the update goes through,
        // the prune fails, and the favorite must still be one.
        assert!(set_favorite(&store, "c", id, None).is_err());
        let kept = list(&store, "c", "db", "coll").unwrap();
        let fav = kept.iter().find(|e| e.id == id).unwrap();
        assert_eq!(fav.favorite_name.as_deref(), Some("keep"));
    }

    #[test]
    fn errors_never_hold_the_query() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        saved(&store, "c");
        store
            .with_conn(|c| c.execute_batch("DROP TABLE mongo_queries").map_err(db_err))
            .unwrap();
        let secret = "{email: 'ann@example.com'}";
        let errors = [
            record(&store, "c", "db", "coll", &q(secret)).unwrap_err(),
            list(&store, "c", "db", "coll").unwrap_err(),
            set_favorite(&store, "c", 1, Some("ann@example.com")).unwrap_err(),
            clear(&store, "c", "db", "coll").unwrap_err(),
        ];
        for e in errors {
            assert_eq!(e.kind, ErrorKind::Io);
            assert!(!e.message.contains("ann@example.com"), "{}", e.message);
        }
    }

    #[test]
    fn saved_mongo_query_wire_shape() {
        let entry = SavedMongoQuery {
            id: 3,
            query: q("{a: 1}"),
            favorite_name: Some("Été".into()),
            used_at: 1_760_000_000_000,
        };
        // types.shape.test.ts holds this literal.
        assert_eq!(
            serde_json::to_string(&entry).unwrap(),
            r#"{"id":3,"query":{"filter":"{a: 1}","project":"","sort":"","collation":"","hint":"","skip":null,"limit":null,"maxTimeMs":null},"favoriteName":"Été","usedAt":1760000000000}"#
        );
    }
}
