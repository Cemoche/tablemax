//! The key-value session family (Redis): what the key browser, the key tab and the
//! command console ask of a session, and the types they exchange with the interface.
//!
//! Keys cross the wire in the escaped form of `redis::key` and come back as exact bytes
//! (`key: &[u8]`); a logical database is its index (`db`), the schema `db<n>` on the wire.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::{ResultSet, SessionBase};
use crate::error::{AppError, AppResult, ErrorKind};

/// The keys of one logical database (`INFO keyspace`, else `DBSIZE`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DbKeyspace {
    /// `db<n>`.
    pub schema: String,
    pub keys: u64,
    /// Keys with a TTL.
    pub expires: u64,
}

/// One step of a key scan, as the interface asks it.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KeyScan {
    /// `"0"` to start; the `cursor` of the previous page to go on.
    pub cursor: String,
    /// What the user typed; `""` = every key.
    pub search: String,
    /// A Redis type (`string`, `hash`…) to keep only; `None` = every type.
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KeyEntry {
    /// Escaped form (`redis::key::escape`).
    pub key: String,
    /// Redis type (`TYPE`).
    pub kind: String,
    /// Time to live in milliseconds; `None` = no expiry.
    pub ttl_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KeyScanPage {
    pub keys: Vec<KeyEntry>,
    /// Where the next page starts; `"0"` = the scan is over.
    pub cursor: String,
}

/// The header of a key tab. A field the server refuses (ACL) or does not know is `None`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KeyInfo {
    /// Escaped form.
    pub key: String,
    pub kind: String,
    /// `None` = no expiry.
    pub ttl_ms: Option<i64>,
    /// Bytes of a string, elements of a collection.
    pub length: Option<u64>,
    /// `OBJECT ENCODING`.
    pub encoding: Option<String>,
    /// `MEMORY USAGE`.
    pub memory_bytes: Option<u64>,
}

/// One page of a collection value (hash, list, set, sorted set, stream).
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ValueRequest {
    /// `""` = the start; else the `next` of the previous page: a cursor (hash, set), a
    /// rank (list, sorted set) or the last id read (stream).
    pub from: String,
    pub count: u32,
    /// Hash fields and set members only; same rule as the key search.
    pub search: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ValuePage {
    pub result: ResultSet,
    /// Where the next page starts; `None` = no more.
    pub next: Option<String>,
    /// Elements of the whole value, when known.
    pub total: Option<u64>,
}

/// A string value (exact bytes, base64), cut at the asked maximum.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StringValue {
    /// Bytes of the whole value.
    pub len: u64,
    pub base64: String,
    /// Only the first bytes are in `base64`.
    pub truncated: bool,
}

/// A command reply of the console (RESP2), capped for the interface.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", content = "v", rename_all = "camelCase")]
pub enum RespReply {
    Nil,
    Int(i64),
    /// An integer beyond ±(2^53 − 1), in decimal.
    BigInt(String),
    Simple(String),
    Bulk {
        /// UTF-8 text, else the escaped form (`binary`); cut when `truncated`.
        text: String,
        /// Bytes of the whole value.
        len: u64,
        binary: bool,
        truncated: bool,
    },
    Error(String),
    Array {
        items: Vec<RespReply>,
        /// Elements of the whole reply.
        len: u64,
        truncated: bool,
    },
}

/// What a console command may do (spec R11), which decides its safe-mode guard.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum CommandClass {
    Read,
    Write,
    /// Server-wide or destructive (`FLUSHDB`, `CONFIG SET`…): always confirmed, refused on
    /// a protected `prod` connection.
    Admin,
    /// Never sent by the console (`AUTH`, `MONITOR`, `SUBSCRIBE`…).
    Refused,
}

/// The class of one console line, and why it is refused.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CommandCheck {
    pub class: CommandClass,
    /// Shown for a `Refused` command.
    pub reason: Option<String>,
}

/// What a console run streams to the interface; `index` is the position in the list
/// of lines sent.
#[derive(Debug, Serialize)]
#[serde(
    tag = "event",
    content = "data",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ConsoleEvent {
    CommandStarted {
        index: usize,
    },
    CommandFinished {
        index: usize,
        reply: RespReply,
        elapsed_ms: u64,
        /// The console's database after the command (a `SELECT` moves it).
        db: u32,
    },
    CommandFailed {
        index: usize,
        error: AppError,
    },
    BatchFinished {
        cancelled: bool,
    },
}

fn not_available_yet() -> AppError {
    AppError::new(ErrorKind::Invalid, "not available yet")
}

/// A live key-value session (Redis). `db` is a logical database index; `key` the exact
/// bytes of a key. The default bodies refuse with `Invalid` until the driver implements
/// each method.
#[async_trait]
pub trait KeyValueSession: SessionBase {
    /// One entry per database, empty ones included.
    async fn keyspace(&self) -> AppResult<Vec<DbKeyspace>> {
        Err(not_available_yet())
    }

    /// One bounded step of `SCAN` (never `KEYS`).
    async fn scan_keys(&self, _db: u32, _scan: &KeyScan) -> AppResult<KeyScanPage> {
        Err(not_available_yet())
    }

    /// `NotFound` when the key does not exist.
    async fn key_info(&self, _db: u32, _key: &[u8]) -> AppResult<KeyInfo> {
        Err(not_available_yet())
    }

    /// One page of a collection value.
    async fn value_page(&self, _db: u32, _key: &[u8], _req: &ValueRequest) -> AppResult<ValuePage> {
        Err(not_available_yet())
    }

    /// The first `max_bytes` of a string value.
    async fn string_value(&self, _db: u32, _key: &[u8], _max_bytes: u64) -> AppResult<StringValue> {
        Err(not_available_yet())
    }

    /// `false` when the key did not exist.
    async fn delete_key(&self, _db: u32, _key: &[u8]) -> AppResult<bool> {
        Err(not_available_yet())
    }

    /// Runs one console command as typed (no `SELECT` added, no time bound).
    async fn run(&self, _args: &[Vec<u8>]) -> AppResult<RespReply> {
        Err(not_available_yet())
    }

    /// The database console commands run on (moved by a successful `SELECT`).
    fn current_db(&self) -> u32 {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::ColumnMeta;
    use crate::value::CellValue;
    use serde_json::json;

    #[test]
    fn key_value_wire_shapes() {
        fn j<T: Serialize>(v: &T) -> serde_json::Value {
            serde_json::to_value(v).unwrap()
        }

        assert_eq!(
            j(&DbKeyspace {
                schema: "db3".into(),
                keys: 12,
                expires: 2
            }),
            json!({"schema": "db3", "keys": 12, "expires": 2})
        );
        assert_eq!(
            j(&KeyScanPage {
                keys: vec![KeyEntry {
                    key: "a:\\x00".into(),
                    kind: "hash".into(),
                    ttl_ms: None,
                }],
                cursor: "18446744073709551615".into(),
            }),
            json!({"keys": [{"key": "a:\\x00", "kind": "hash", "ttlMs": null}],
                   "cursor": "18446744073709551615"})
        );
        assert_eq!(
            j(&KeyInfo {
                key: "k".into(),
                kind: "string".into(),
                ttl_ms: Some(1500),
                length: Some(3),
                encoding: Some("embstr".into()),
                memory_bytes: None,
            }),
            json!({"key": "k", "kind": "string", "ttlMs": 1500, "length": 3,
                   "encoding": "embstr", "memoryBytes": null})
        );
        assert_eq!(
            j(&ValuePage {
                result: ResultSet {
                    columns: vec![ColumnMeta {
                        name: "field".into(),
                        type_name: "text".into(),
                    }],
                    rows: vec![vec![CellValue::Text("f".into())]],
                    truncated: false,
                },
                next: Some("17".into()),
                total: None,
            }),
            json!({"result": {"columns": [{"name": "field", "typeName": "text"}],
                              "rows": [[{"t": "text", "v": "f"}]], "truncated": false},
                   "next": "17", "total": null})
        );
        assert_eq!(
            j(&StringValue {
                len: 5,
                base64: "aGVsbG8=".into(),
                truncated: false
            }),
            json!({"len": 5, "base64": "aGVsbG8=", "truncated": false})
        );

        let reply = RespReply::Array {
            items: vec![
                RespReply::Nil,
                RespReply::Int(-1),
                RespReply::BigInt("9007199254740993".into()),
                RespReply::Simple("OK".into()),
                RespReply::Bulk {
                    text: "\\xff".into(),
                    len: 1,
                    binary: true,
                    truncated: false,
                },
                RespReply::Error("WRONGTYPE x".into()),
                RespReply::Array {
                    items: vec![],
                    len: 0,
                    truncated: false,
                },
            ],
            len: 9,
            truncated: true,
        };
        let wire = json!({"t": "array", "v": {"items": [
            {"t": "nil"},
            {"t": "int", "v": -1},
            {"t": "bigInt", "v": "9007199254740993"},
            {"t": "simple", "v": "OK"},
            {"t": "bulk", "v": {"text": "\\xff", "len": 1, "binary": true, "truncated": false}},
            {"t": "error", "v": "WRONGTYPE x"},
            {"t": "array", "v": {"items": [], "len": 0, "truncated": false}}
        ], "len": 9, "truncated": true}});
        assert_eq!(j(&reply), wire);
        assert_eq!(serde_json::from_value::<RespReply>(wire).unwrap(), reply);

        assert_eq!(
            serde_json::to_value([
                CommandClass::Read,
                CommandClass::Write,
                CommandClass::Admin,
                CommandClass::Refused
            ])
            .unwrap(),
            json!(["read", "write", "admin", "refused"])
        );
        assert_eq!(
            j(&CommandCheck {
                class: CommandClass::Refused,
                reason: Some("r".into())
            }),
            json!({"class": "refused", "reason": "r"})
        );

        let ev = |e: ConsoleEvent| serde_json::to_value(e).unwrap();
        assert_eq!(
            ev(ConsoleEvent::CommandFinished {
                index: 1,
                reply: RespReply::Int(5),
                elapsed_ms: 3,
                db: 2,
            }),
            json!({"event": "commandFinished",
                   "data": {"index": 1, "reply": {"t": "int", "v": 5}, "elapsedMs": 3, "db": 2}})
        );
        assert_eq!(
            ev(ConsoleEvent::CommandStarted { index: 0 }),
            json!({"event": "commandStarted", "data": {"index": 0}})
        );
        let failed = ev(ConsoleEvent::CommandFailed {
            index: 2,
            error: AppError::new(ErrorKind::Query, "ERR x"),
        });
        assert_eq!(
            failed,
            json!({"event": "commandFailed",
                   "data": {"index": 2, "error": {"kind": "query", "message": "ERR x"}}})
        );
        assert_eq!(
            ev(ConsoleEvent::BatchFinished { cancelled: true }),
            json!({"event": "batchFinished", "data": {"cancelled": true}})
        );

        let scan: KeyScan =
            serde_json::from_value(json!({"cursor": "0", "search": "user", "kind": "hash"}))
                .unwrap();
        assert_eq!(
            scan,
            KeyScan {
                cursor: "0".into(),
                search: "user".into(),
                kind: Some("hash".into()),
            }
        );
        let any: KeyScan =
            serde_json::from_value(json!({"cursor": "42", "search": "", "kind": null})).unwrap();
        assert_eq!(any.kind, None);
        let req: ValueRequest =
            serde_json::from_value(json!({"from": "", "count": 300, "search": "a*"})).unwrap();
        assert_eq!(
            req,
            ValueRequest {
                from: "".into(),
                count: 300,
                search: "a*".into(),
            }
        );
    }
}
