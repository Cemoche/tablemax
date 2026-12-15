//! The key browser's reads and the key delete (spec R6, R9): logical databases and their
//! key counts, key pages by `SCAN` (never `KEYS`), the header of a key, `UNLINK`.
//!
//! Every call goes through [`RedisSession::pipeline`] (its database selected alone and
//! checked first, bounded at 60 s, cancellable). Keys are exact bytes: they are sent as
//! arguments of their own and come back to the interface in the escaped form of
//! [`key::escape`], never through a lossy UTF-8 conversion.
//!
//! A scan call is bounded three ways: it stops at [`SCAN_WANT`] keys, after
//! [`SCAN_BUDGET`], or after [`SCAN_MAX_STEPS`] `SCAN` rounds, whichever comes first, and
//! returns the cursor to go on from (`"0"` = the scan is over; any other cursor = the page
//! is partial). `SCAN` may return a key twice: a page holds each key once, the interface
//! removes the duplicates across pages.

use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;

use redis::Value;

use super::{RedisSession, command, cut_text, key, server, server_error};
use crate::driver::keyvalue::{DbKeyspace, KeyEntry, KeyInfo, KeyScan, KeyScanPage};
use crate::error::{AppError, AppResult, ErrorKind};

/// `COUNT` of each `SCAN` round (spec R6).
pub const SCAN_COUNT: u32 = 1000;
/// A scan call stops once it holds this many keys (spec R6).
pub const SCAN_WANT: usize = 1000;
/// A scan call stops after this long, even with no key found yet (spec R6): a rare
/// pattern on a big database returns quickly with a cursor to go on from.
pub const SCAN_BUDGET: Duration = Duration::from_millis(250);
/// At most this many `SCAN` rounds per call, whatever the time (a server that answers
/// at once with nothing still gives the hand back).
pub const SCAN_MAX_STEPS: usize = 256;
/// `MEMORY USAGE … SAMPLES`: nested values sampled for a collection, so the command
/// stays cheap on a big key (Redis' own default, made explicit).
pub const MEMORY_SAMPLES: &str = "5";
/// Longest type name accepted for the type filter.
const MAX_TYPE_CHARS: usize = 64;

fn unexpected(what: &str) -> AppError {
    AppError::new(ErrorKind::Query, format!("unexpected reply to {what}"))
}

fn not_found() -> AppError {
    AppError::new(ErrorKind::NotFound, "key not found")
}

/// A `SCAN` cursor: decimal digits of a `u64` (it may exceed 2^53: it stays a string).
fn check_cursor(cursor: &str) -> AppResult<()> {
    let digits = !cursor.is_empty() && cursor.bytes().all(|b| b.is_ascii_digit());
    if digits && cursor.parse::<u64>().is_ok() {
        return Ok(());
    }
    Err(AppError::new(
        ErrorKind::Invalid,
        "a scan cursor is a number: \"0\" to start, else the cursor of the previous page",
    ))
}

/// The type filter of a scan: `None` or `""` = every type; else a type name (printable
/// ASCII, no space), module types included.
fn type_filter(kind: Option<&str>) -> AppResult<Option<&str>> {
    match kind {
        None | Some("") => Ok(None),
        Some(k) if k.len() <= MAX_TYPE_CHARS && k.bytes().all(|b| b.is_ascii_graphic()) => {
            Ok(Some(k))
        }
        Some(_) => Err(AppError::new(ErrorKind::Invalid, "not a Redis type name")),
    }
}

/// Whether the server takes `SCAN … TYPE` (Redis 6 and later, Valkey). Unknown: no, the
/// keys are filtered after `TYPE` instead.
fn scan_takes_type(version: &str) -> bool {
    version
        .rsplit(' ')
        .next()
        .and_then(|v| v.split('.').next())
        .and_then(|major| major.parse::<u32>().ok())
        .is_some_and(|major| major >= 6)
}

/// The bytes of a bulk or simple string reply.
fn bytes_of(v: Value) -> Option<Vec<u8>> {
    match v {
        Value::BulkString(b) => Some(b),
        Value::SimpleString(s) => Some(s.into_bytes()),
        _ => None,
    }
}

/// A `SCAN` reply: `[cursor, [key…]]`.
fn scan_reply(v: Option<Value>) -> AppResult<(String, Vec<Vec<u8>>)> {
    match v {
        Some(Value::ServerError(e)) => Err(server_error(&e)),
        Some(Value::Array(mut parts)) if parts.len() == 2 => {
            let keys = match parts.pop() {
                Some(Value::Array(items)) => items.into_iter().map(bytes_of).collect(),
                _ => None,
            };
            let cursor = parts
                .pop()
                .and_then(bytes_of)
                .and_then(|c| String::from_utf8(c).ok())
                .filter(|c| check_cursor(c).is_ok());
            match (cursor, keys) {
                (Some(cursor), Some(keys)) => Ok((cursor, keys)),
                _ => Err(unexpected("SCAN")),
            }
        }
        _ => Err(unexpected("SCAN")),
    }
}

/// `step(cursor)` (one `SCAN` round: the next cursor and its keys) from `start` until
/// [`SCAN_WANT`] keys, the end of the scan (cursor `"0"`), [`SCAN_BUDGET`] or
/// [`SCAN_MAX_STEPS`]: the keys, each once, in the order found, and the cursor to go on
/// from. Always one round at least.
pub async fn scan_loop<F, Fut>(start: &str, mut step: F) -> AppResult<(Vec<Vec<u8>>, String)>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = AppResult<(String, Vec<Vec<u8>>)>>,
{
    let began = tokio::time::Instant::now();
    let mut cursor = start.to_string();
    let mut keys = Vec::new();
    let mut seen = HashSet::new();
    for _ in 0..SCAN_MAX_STEPS {
        let (next, batch) = step(cursor).await?;
        for k in batch {
            if seen.insert(k.clone()) {
                keys.push(k);
            }
        }
        cursor = next;
        if cursor == "0" || keys.len() >= SCAN_WANT || began.elapsed() >= SCAN_BUDGET {
            break;
        }
    }
    Ok((keys, cursor))
}

/// The length command of a type: bytes of a string, elements of a collection.
fn length_command(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "string" => "STRLEN",
        "hash" => "HLEN",
        "list" => "LLEN",
        "set" => "SCARD",
        "zset" => "ZCARD",
        "stream" => "XLEN",
        _ => return None,
    })
}

/// A non-negative count; anything else (a refusal, a key gone meanwhile) is unknown.
fn count_of(v: Option<&Value>) -> Option<u64> {
    match v {
        Some(Value::Int(n)) => u64::try_from(*n).ok(),
        _ => None,
    }
}

/// The type a `TYPE` reply names; `None` for `none` (no such key).
fn type_of(v: Option<&Value>) -> AppResult<Option<String>> {
    match v {
        Some(Value::ServerError(e)) => Err(server_error(e)),
        Some(v) => match server::text(v) {
            Some(t) if t == "none" => Ok(None),
            Some(t) if !t.is_empty() => Ok(Some(cut_text(&t))),
            _ => Err(unexpected("TYPE")),
        },
        None => Err(unexpected("TYPE")),
    }
}

/// A `PTTL` reply: `Ok(None)` = no such key (`-2`), `Ok(Some(None))` = no expiry (`-1`).
fn ttl_of(v: Option<&Value>) -> AppResult<Option<Option<i64>>> {
    match v {
        Some(Value::Int(-2)) => Ok(None),
        Some(Value::Int(n)) if *n >= 0 => Ok(Some(Some(*n))),
        Some(Value::Int(_)) => Ok(Some(None)),
        Some(Value::ServerError(e)) => Err(server_error(e)),
        _ => Err(unexpected("PTTL")),
    }
}

/// An "unknown command" error (a server without `UNLINK`, or a renamed one).
fn is_unknown_command(v: &Value) -> bool {
    matches!(v, Value::ServerError(e)
        if e.code() == "ERR" && e.details().is_some_and(|d| d.starts_with("unknown command")))
}

impl RedisSession {
    /// One entry per database (`db0`…), empty ones included: `INFO keyspace`, else (refused
    /// or renamed) `DBSIZE` in each database, with `expires` 0 (not known then).
    pub(super) async fn read_keyspace(&self) -> AppResult<Vec<DbKeyspace>> {
        let info = self
            .pipeline(self.db, &[command("INFO", &[b"keyspace"])])
            .await?
            .pop();
        let parsed = match &info {
            Some(Value::ServerError(_)) | None => None,
            Some(v) => server::text(v).map(|t| server::parse_info_keyspace(&t)),
        };
        if let Some(listed) = parsed {
            let top = listed.iter().map(|(db, ..)| db + 1).max().unwrap_or(0);
            return Ok((0..self.databases.max(top))
                .map(|db| {
                    let (keys, expires) = listed
                        .iter()
                        .find(|(d, ..)| *d == db)
                        .map_or((0, 0), |(_, k, e)| (*k, *e));
                    DbKeyspace {
                        schema: key::schema_name(db),
                        keys,
                        expires,
                    }
                })
                .collect());
        }
        let mut out = Vec::with_capacity(self.databases as usize);
        for db in 0..self.databases {
            let keys = match self.pipeline(db, &[command("DBSIZE", &[])]).await?.pop() {
                Some(Value::Int(n)) => u64::try_from(n).unwrap_or(0),
                Some(Value::ServerError(e)) => return Err(server_error(&e)),
                _ => return Err(unexpected("DBSIZE")),
            };
            out.push(DbKeyspace {
                schema: key::schema_name(db),
                keys,
                expires: 0,
            });
        }
        Ok(out)
    }

    /// One bounded scan call (see the module docs), then `TYPE` and `PTTL` of its keys in
    /// one pipeline: a key gone meanwhile (`none`, `-2`) is left out, and so is one whose
    /// type no longer matches the filter.
    pub(super) async fn scan_page(&self, db: u32, scan: &KeyScan) -> AppResult<KeyScanPage> {
        check_cursor(&scan.cursor)?;
        let pattern = key::match_pattern(&scan.search);
        let wanted = type_filter(scan.kind.as_deref())?;
        let on_server = wanted.filter(|_| scan_takes_type(&self.server.version));
        let (keys, cursor) = scan_loop(&scan.cursor, |cursor| {
            let mut c = redis::cmd("SCAN");
            c.arg(cursor.as_bytes());
            if let Some(p) = &pattern {
                c.arg("MATCH").arg(p.as_slice());
            }
            c.arg("COUNT").arg(SCAN_COUNT);
            if let Some(t) = on_server {
                c.arg("TYPE").arg(t);
            }
            async move { scan_reply(self.pipeline(db, &[c]).await?.pop()) }
        })
        .await?;
        if keys.is_empty() {
            return Ok(KeyScanPage {
                keys: Vec::new(),
                cursor,
            });
        }
        let mut cmds = Vec::with_capacity(keys.len() * 2);
        for k in &keys {
            cmds.push(command("TYPE", &[k]));
            cmds.push(command("PTTL", &[k]));
        }
        let replies = self.pipeline(db, &cmds).await?;
        let mut entries = Vec::with_capacity(keys.len());
        for (k, pair) in keys.iter().zip(replies.chunks_exact(2)) {
            let Some(kind) = type_of(pair.first())? else {
                continue;
            };
            if wanted.is_some_and(|w| w != kind) {
                continue;
            }
            let Some(ttl_ms) = ttl_of(pair.get(1))? else {
                continue;
            };
            entries.push(KeyEntry {
                key: key::escape(k),
                kind,
                ttl_ms,
            });
        }
        Ok(KeyScanPage {
            keys: entries,
            cursor,
        })
    }

    /// The header of a key: `TYPE` and `PTTL` (required: `NotFound` when the key does not
    /// exist), then what the server may refuse or not know, each `None` then: the length
    /// by type, `OBJECT ENCODING`, `MEMORY USAGE … SAMPLES 5`.
    pub(super) async fn read_key_info(&self, db: u32, k: &[u8]) -> AppResult<KeyInfo> {
        let first = self
            .pipeline(
                db,
                &[
                    command("TYPE", &[k]),
                    command("PTTL", &[k]),
                    command("OBJECT", &[b"ENCODING", k]),
                    command(
                        "MEMORY",
                        &[b"USAGE", k, b"SAMPLES", MEMORY_SAMPLES.as_bytes()],
                    ),
                ],
            )
            .await?;
        let kind = type_of(first.first())?.ok_or_else(not_found)?;
        let ttl_ms = ttl_of(first.get(1))?.ok_or_else(not_found)?;
        let encoding = match first.get(2) {
            Some(v @ (Value::BulkString(_) | Value::SimpleString(_))) => {
                server::text(v).map(|t| cut_text(&t)).filter(|t| !t.is_empty())
            }
            _ => None,
        };
        let memory_bytes = count_of(first.get(3));
        // With `EXISTS`: a key deleted since `TYPE` has no length (its command says 0).
        let length = match length_command(&kind) {
            Some(name) => {
                let r = self
                    .pipeline(db, &[command(name, &[k]), command("EXISTS", &[k])])
                    .await?;
                match r.get(1) {
                    Some(Value::Int(1)) => count_of(r.first()),
                    _ => None,
                }
            }
            None => None,
        };
        Ok(KeyInfo {
            key: key::escape(k),
            kind,
            ttl_ms,
            length,
            encoding,
            memory_bytes,
        })
    }

    /// `UNLINK key` (`DEL key` on a server that does not know `UNLINK`): `true` when the
    /// key was removed, `false` when there was none. One key, never a pattern.
    pub(super) async fn unlink_key(&self, db: u32, k: &[u8]) -> AppResult<bool> {
        let mut reply = self.pipeline(db, &[command("UNLINK", &[k])]).await?.pop();
        if reply.as_ref().is_some_and(is_unknown_command) {
            reply = self.pipeline(db, &[command("DEL", &[k])]).await?.pop();
        }
        match reply {
            Some(Value::Int(n)) => Ok(n > 0),
            Some(Value::ServerError(e)) => Err(server_error(&e)),
            _ => Err(unexpected("UNLINK")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn arr(items: Vec<Value>) -> Value {
        Value::Array(items)
    }

    fn bulk(b: &[u8]) -> Value {
        Value::BulkString(b.to_vec())
    }

    #[tokio::test(start_paused = true)]
    async fn scan_loop_stops_on_want_budget_or_end() {
        // Nothing found, 50 ms a round: stops at the budget with its cursor.
        let calls = Arc::new(AtomicUsize::new(0));
        let n = calls.clone();
        let start = tokio::time::Instant::now();
        let (keys, cursor) = scan_loop("0", |_| {
            n.fetch_add(1, Ordering::SeqCst);
            async {
                tokio::time::sleep(Duration::from_millis(50)).await;
                Ok(("42".to_string(), Vec::new()))
            }
        })
        .await
        .unwrap();
        assert!(keys.is_empty());
        assert_eq!(cursor, "42");
        assert_eq!(calls.load(Ordering::SeqCst), 5);
        assert!(start.elapsed() >= SCAN_BUDGET && start.elapsed() < SCAN_BUDGET * 2);

        // 600 keys a round: stops after the second round (≤ SCAN_WANT + one round).
        let calls = Arc::new(AtomicUsize::new(0));
        let n = calls.clone();
        let (keys, cursor) = scan_loop("0", |_| {
            let round = n.fetch_add(1, Ordering::SeqCst);
            let batch = (0..600).map(|i| format!("{round}:{i}").into_bytes()).collect();
            async move { Ok((format!("{}", round + 7), batch)) }
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(keys.len(), 1200);
        assert_eq!(cursor, "8");

        // Cursor "0": the end, after one round, duplicates removed.
        let (keys, cursor) = scan_loop("17", |c| {
            assert_eq!(c, "17");
            async { Ok(("0".to_string(), vec![b"a".to_vec(), b"a".to_vec(), b"b".to_vec()])) }
        })
        .await
        .unwrap();
        assert_eq!((keys, cursor.as_str()), (vec![b"a".to_vec(), b"b".to_vec()], "0"));

        // A server that answers at once with nothing: bounded in rounds too.
        let calls = Arc::new(AtomicUsize::new(0));
        let n = calls.clone();
        let (_, cursor) = scan_loop("0", |_| {
            n.fetch_add(1, Ordering::SeqCst);
            async { Ok(("5".to_string(), Vec::new())) }
        })
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), SCAN_MAX_STEPS);
        assert_eq!(cursor, "5");

        // An error ends the call.
        let e = scan_loop("0", |_| async {
            Err::<(String, Vec<Vec<u8>>), _>(AppError::new(ErrorKind::Query, "NOPERM"))
        })
        .await
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Query);
    }

    #[test]
    fn cursors_and_type_filters_are_checked() {
        for ok in ["0", "17", "18446744073709551615"] {
            check_cursor(ok).unwrap();
        }
        for bad in ["", "-1", "1 ", "0x10", "18446744073709551616", "1 MATCH *"] {
            assert_eq!(check_cursor(bad).unwrap_err().kind, ErrorKind::Invalid, "{bad:?}");
        }
        assert_eq!(type_filter(None).unwrap(), None);
        assert_eq!(type_filter(Some("")).unwrap(), None);
        assert_eq!(type_filter(Some("ReJSON-RL")).unwrap(), Some("ReJSON-RL"));
        for bad in ["hash COUNT", "a\nb", &"x".repeat(65)] {
            assert!(type_filter(Some(bad)).is_err(), "{bad:?}");
        }
        assert!(scan_takes_type("Redis 7.4.1"));
        assert!(scan_takes_type("Valkey 8.0.1"));
        assert!(scan_takes_type("Redis 6.0.0"));
        assert!(!scan_takes_type("Redis 5.0.14"));
        assert!(!scan_takes_type(server::UNKNOWN));
    }

    #[test]
    fn scan_replies_are_read_exactly() {
        let key = b"\x00\xff:a\\b".to_vec();
        let reply = arr(vec![bulk(b"123"), arr(vec![bulk(&key), bulk(b"k")])]);
        assert_eq!(
            scan_reply(Some(reply)).unwrap(),
            ("123".to_string(), vec![key, b"k".to_vec()])
        );
        for bad in [
            Value::Nil,
            arr(vec![bulk(b"x1"), arr(vec![])]),
            arr(vec![bulk(b"1"), bulk(b"k")]),
            arr(vec![bulk(b"1"), arr(vec![Value::Int(3)])]),
        ] {
            assert_eq!(scan_reply(Some(bad)).unwrap_err().kind, ErrorKind::Query);
        }
    }

    #[test]
    fn ttl_and_type_replies() {
        assert_eq!(ttl_of(Some(&Value::Int(-2))).unwrap(), None);
        assert_eq!(ttl_of(Some(&Value::Int(-1))).unwrap(), Some(None));
        assert_eq!(ttl_of(Some(&Value::Int(1500))).unwrap(), Some(Some(1500)));
        assert!(ttl_of(Some(&Value::Nil)).is_err());
        let none = Value::SimpleString("none".into());
        assert_eq!(type_of(Some(&none)).unwrap(), None);
        let hash = Value::SimpleString("hash".into());
        assert_eq!(type_of(Some(&hash)).unwrap().as_deref(), Some("hash"));
        assert_eq!(count_of(Some(&Value::Int(-1))), None);
        assert_eq!(count_of(Some(&Value::Int(0))), Some(0));
        assert_eq!(count_of(None), None);
    }
}
