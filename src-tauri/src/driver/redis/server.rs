//! What a Redis server says about itself at connect time (spec R15, R16): its name and
//! version (`HELLO`, else `INFO server`), whether it is a standalone server (cluster and
//! sentinel are refused at this stage), and how many logical databases it has
//! (`CONFIG GET databases`, else `INFO keyspace`, else 16).
//!
//! Every text here comes from the server: names and versions are cut and cleaned before
//! they reach the interface, and counts are bounded ([`MAX_DATABASES`]).

use redis::Value;

use crate::error::{AppError, AppResult, ErrorKind};

/// Databases a server has when it does not say (Redis' default `databases`).
pub const DEFAULT_DATABASES: u32 = 16;

/// Most databases listed for one server, whatever it announces: a server that says it has
/// four billion must not make the app build four billion schema names.
pub const MAX_DATABASES: u32 = 1024;

/// Longest server name or version kept, in characters.
const MAX_LABEL_CHARS: usize = 40;

/// Shown when neither `HELLO` nor `INFO` could be read (both refused by the ACL).
pub const UNKNOWN: &str = "unknown";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    /// `"Redis 7.4.1"`, `"Valkey 8.0.1"`, or [`UNKNOWN`].
    pub version: String,
    /// `standalone`, `cluster`, `sentinel`, or [`UNKNOWN`].
    pub mode: String,
    /// `master`, `replica`, or [`UNKNOWN`] (`INFO server` does not say).
    pub role: String,
}

impl ServerInfo {
    /// What a server that answered neither `HELLO` nor `INFO` is taken to be.
    pub fn unknown() -> Self {
        Self {
            version: UNKNOWN.into(),
            mode: UNKNOWN.into(),
            role: UNKNOWN.into(),
        }
    }
}

/// Printable ASCII only, at most [`MAX_LABEL_CHARS`] characters.
fn clean(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(MAX_LABEL_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

/// `"redis"` → `"Redis"`, `"valkey"` → `"Valkey"`; another name is kept, cleaned.
fn product(name: &str) -> String {
    match name.trim().to_ascii_lowercase().as_str() {
        "" | "redis" => "Redis".into(),
        "valkey" => "Valkey".into(),
        _ => clean(name),
    }
}

fn label(name: &str, version: &str) -> String {
    let version = clean(version);
    if version.is_empty() {
        return UNKNOWN.into();
    }
    format!("{} {version}", product(name))
}

/// The text of a bulk or simple string reply.
pub fn text(v: &Value) -> Option<String> {
    match v {
        Value::BulkString(b) => Some(String::from_utf8_lossy(b).into_owned()),
        Value::SimpleString(s) => Some(s.clone()),
        Value::VerbatimString { text, .. } => Some(text.clone()),
        Value::Okay => Some("OK".into()),
        Value::Int(i) => Some(i.to_string()),
        _ => None,
    }
}

/// The reply of `HELLO` (no argument): a flat array of names and values in RESP2 (a map
/// in RESP3). `None` without a `version`.
pub fn parse_hello(v: &Value) -> Option<ServerInfo> {
    let pairs: Vec<(&Value, &Value)> = match v {
        Value::Array(items) => items.chunks_exact(2).map(|p| (&p[0], &p[1])).collect(),
        Value::Map(items) => items.iter().map(|(k, v)| (k, v)).collect(),
        _ => return None,
    };
    let field = |name: &str| {
        pairs
            .iter()
            .find(|(k, _)| text(k).is_some_and(|k| k.eq_ignore_ascii_case(name)))
            .and_then(|(_, v)| text(v))
    };
    let version = field("version")?;
    let server = field("server").unwrap_or_default();
    Some(ServerInfo {
        version: label(&server, &version),
        mode: field("mode").map_or_else(|| UNKNOWN.into(), |m| clean(&m)),
        role: field("role").map_or_else(|| UNKNOWN.into(), |r| clean(&r)),
    })
}

/// `name:value` lines of an `INFO` reply (`#` section titles and blank lines skipped).
fn info_fields(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once(':'))
}

/// The reply of `INFO server`. Valkey reports both `valkey_version` and the Redis version
/// it is compatible with: its own wins. `None` without a version.
pub fn parse_info_server(text: &str) -> Option<ServerInfo> {
    let mut redis = None;
    let mut valkey = None;
    let mut mode = None;
    for (name, value) in info_fields(text) {
        match name {
            "redis_version" => redis = Some(value),
            "valkey_version" => valkey = Some(value),
            "redis_mode" | "server_mode" if mode.is_none() => mode = Some(clean(value)),
            _ => {}
        }
    }
    let version = match (valkey, redis) {
        (Some(v), _) => label("valkey", v),
        (None, Some(v)) => label("redis", v),
        (None, None) => return None,
    };
    Some(ServerInfo {
        version,
        mode: mode.unwrap_or_else(|| UNKNOWN.into()),
        role: UNKNOWN.into(),
    })
}

/// The reply of `INFO keyspace`: `(index, keys, expires)` per database that has keys
/// (`db3:keys=12,expires=2,avg_ttl=0`). Malformed lines are skipped.
pub fn parse_info_keyspace(text: &str) -> Vec<(u32, u64, u64)> {
    info_fields(text)
        .filter_map(|(name, value)| {
            let db = name.strip_prefix("db")?;
            if db.is_empty() || !db.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let db: u32 = db.parse().ok()?;
            let mut keys = None;
            let mut expires = 0;
            for part in value.split(',') {
                match part.split_once('=') {
                    Some(("keys", n)) => keys = n.parse().ok(),
                    Some(("expires", n)) => expires = n.parse().unwrap_or(0),
                    _ => {}
                }
            }
            Some((db, keys?, expires))
        })
        .collect()
}

/// The value of `CONFIG GET databases` (`["databases", "16"]` in RESP2, a map in RESP3).
pub fn parse_config_databases(v: &Value) -> Option<u32> {
    let value = match v {
        Value::Array(items) if items.len() == 2 => &items[1],
        Value::Map(items) if items.len() == 1 => &items[0].1,
        _ => return None,
    };
    text(value)?.trim().parse().ok()
}

/// Cluster nodes and sentinels are refused at this stage (spec R15): TableMax would
/// follow no redirection and find no key on a sentinel.
pub fn check_mode(info: &ServerInfo) -> AppResult<()> {
    let refuse = |m: &str| Err(AppError::new(ErrorKind::Connection, m));
    match info.mode.to_ascii_lowercase().as_str() {
        "cluster" => refuse(
            "this server runs in Redis Cluster mode, which TableMax does not support yet: \
             connect to a standalone Redis server",
        ),
        "sentinel" => refuse(
            "this server is a Redis Sentinel, which TableMax does not support yet: connect \
             to the Redis server it monitors",
        ),
        _ => Ok(()),
    }
}

/// How many databases the server has: `CONFIG GET databases`; else one more than the
/// highest database of `INFO keyspace`, and at least 16; else 16. Never more than
/// [`MAX_DATABASES`].
pub fn database_count(config_get: Option<u32>, keyspace: &[(u32, u64, u64)]) -> u32 {
    let n = match config_get {
        Some(n) if n > 0 => n,
        _ => keyspace
            .iter()
            .map(|(db, _, _)| db.saturating_add(1))
            .max()
            .map_or(DEFAULT_DATABASES, |n| n.max(DEFAULT_DATABASES)),
    };
    n.min(MAX_DATABASES)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bulk(s: &str) -> Value {
        Value::BulkString(s.as_bytes().to_vec())
    }

    fn hello(pairs: &[(&str, Value)]) -> Value {
        Value::Array(
            pairs
                .iter()
                .flat_map(|(k, v)| [bulk(k), v.clone()])
                .collect(),
        )
    }

    #[test]
    fn hello_and_info_parsing() {
        // Redis 7: HELLO in RESP2.
        let redis7 = hello(&[
            ("server", bulk("redis")),
            ("version", bulk("7.4.1")),
            ("proto", Value::Int(2)),
            ("id", Value::Int(12)),
            ("mode", bulk("standalone")),
            ("role", bulk("master")),
            ("modules", Value::Array(vec![])),
        ]);
        assert_eq!(
            parse_hello(&redis7),
            Some(ServerInfo {
                version: "Redis 7.4.1".into(),
                mode: "standalone".into(),
                role: "master".into(),
            })
        );
        // Valkey 8 names itself.
        let valkey = hello(&[
            ("server", bulk("valkey")),
            ("version", bulk("8.0.1")),
            ("mode", bulk("cluster")),
            ("role", bulk("replica")),
        ]);
        let info = parse_hello(&valkey).unwrap();
        assert_eq!(info.version, "Valkey 8.0.1");
        assert_eq!(
            (info.mode.as_str(), info.role.as_str()),
            ("cluster", "replica")
        );
        // RESP3 map form, and a server name nobody knows (kept, cleaned and cut).
        let map = Value::Map(vec![
            (
                bulk("server"),
                bulk("Key\u{7}DB\nserver-with-a-very-long-name-indeed-yes-it-is"),
            ),
            (bulk("version"), bulk("6.3.4")),
        ]);
        let info = parse_hello(&map).unwrap();
        assert!(
            info.version.starts_with("KeyDBserver-with"),
            "{}",
            info.version
        );
        assert!(info.version.chars().count() <= MAX_LABEL_CHARS + 6);
        assert_eq!((info.mode.as_str(), info.role.as_str()), (UNKNOWN, UNKNOWN));
        // No version, or not an array: nothing.
        assert_eq!(parse_hello(&hello(&[("server", bulk("redis"))])), None);
        assert_eq!(parse_hello(&bulk("OK")), None);
        assert_eq!(parse_hello(&Value::Array(vec![bulk("version")])), None);

        // Redis 5 has no HELLO: INFO server.
        let info5 = "# Server\r\nredis_version:5.0.14\r\nredis_git_sha1:00000000\r\n\
                     redis_mode:standalone\r\nos:Linux\r\n";
        assert_eq!(
            parse_info_server(info5),
            Some(ServerInfo {
                version: "Redis 5.0.14".into(),
                mode: "standalone".into(),
                role: UNKNOWN.into(),
            })
        );
        // Valkey reports a Redis version for compatibility: its own wins.
        let info_valkey = "# Server\r\nredis_version:7.2.4\r\nserver_name:valkey\r\n\
                           valkey_version:8.0.1\r\nredis_mode:standalone\r\n";
        assert_eq!(
            parse_info_server(info_valkey).unwrap().version,
            "Valkey 8.0.1"
        );
        let sentinel = "redis_version:7.2.0\nredis_mode:sentinel\n";
        assert_eq!(parse_info_server(sentinel).unwrap().mode, "sentinel");
        assert_eq!(parse_info_server("# Server\r\nos:Linux\r\n"), None);
        assert_eq!(parse_info_server(""), None);
        // An empty version is not a version.
        assert_eq!(
            parse_info_server("redis_version:\r\n").unwrap().version,
            UNKNOWN
        );
    }

    #[test]
    fn cluster_and_sentinel_are_refused() {
        let with_mode = |mode: &str| ServerInfo {
            version: "Redis 7.4.1".into(),
            mode: mode.into(),
            role: "master".into(),
        };
        for mode in ["cluster", "Cluster"] {
            let e = check_mode(&with_mode(mode)).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Connection);
            assert!(e.message.contains("Redis Cluster"), "{}", e.message);
        }
        let e = check_mode(&with_mode("sentinel")).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(e.message.contains("Sentinel"), "{}", e.message);
        for mode in ["standalone", UNKNOWN, ""] {
            check_mode(&with_mode(mode)).unwrap();
        }
        // A replica is accepted (spec R15).
        check_mode(&ServerInfo {
            role: "replica".into(),
            ..with_mode("standalone")
        })
        .unwrap();
        check_mode(&ServerInfo::unknown()).unwrap();
    }

    #[test]
    fn keyspace_and_database_count() {
        let text = "# Keyspace\r\ndb0:keys=12,expires=2,avg_ttl=0,subexpiry=0\r\n\
                    db3:keys=1,expires=0,avg_ttl=0\r\ndbx:keys=1\r\ndb04:keys=x\r\n\
                    db7:expires=1\r\n";
        // `dbx`, a count that is not a number and a line without `keys` are skipped.
        assert_eq!(parse_info_keyspace(text), vec![(0, 12, 2), (3, 1, 0)]);
        assert_eq!(parse_info_keyspace(""), vec![]);

        // CONFIG GET wins, bounded.
        assert_eq!(database_count(Some(32), &[(40, 1, 0)]), 32);
        assert_eq!(database_count(Some(u32::MAX), &[]), MAX_DATABASES);
        // A refused CONFIG: the highest database seen, at least 16.
        assert_eq!(database_count(None, &[(0, 1, 0), (3, 1, 0)]), 16);
        assert_eq!(database_count(None, &[(0, 1, 0), (40, 1, 0)]), 41);
        assert_eq!(database_count(None, &[(u32::MAX, 1, 0)]), MAX_DATABASES);
        // Nothing known, or a nonsense zero: 16.
        assert_eq!(database_count(None, &[]), 16);
        assert_eq!(database_count(Some(0), &[]), 16);

        let config = Value::Array(vec![bulk("databases"), bulk("64")]);
        assert_eq!(parse_config_databases(&config), Some(64));
        let map = Value::Map(vec![(bulk("databases"), bulk("8"))]);
        assert_eq!(parse_config_databases(&map), Some(8));
        // Renamed or refused CONFIG gives no array; garbage gives nothing.
        assert_eq!(parse_config_databases(&Value::Array(vec![])), None);
        assert_eq!(
            parse_config_databases(&Value::Array(vec![bulk("databases"), bulk("-1")])),
            None
        );
        assert_eq!(parse_config_databases(&bulk("16")), None);
    }
}
