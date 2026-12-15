//! A fake MongoDB server that speaks just enough of the wire protocol (`OP_MSG`, no TLS, no
//! authentication) to send what a real server never sends: replies nested a million levels
//! deep (#619), replies whose header announces more than a real server sends (#672). Every
//! command gets a plausible answer of a standalone server; a test replaces the answers it
//! wants through its `Answer` function (or its `WireAnswer`, for the bytes on the wire).
#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::Arc;

use mongodb::bson::{Bson, DateTime, Document, RawDocumentBuf, doc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

const OP_MSG: i32 = 2013;

/// A test's answer to one command (`name`, the command document): `Some(bytes)` replaces the
/// fake's own reply with that BSON document, `None` keeps it.
pub type Answer = Arc<dyn Fn(&str, &Document) -> Option<Vec<u8>> + Send + Sync>;

/// A test's answer at the wire level (#672): a reply whose header the test writes itself.
pub type WireAnswer = Arc<dyn Fn(&str, &Document) -> Option<Wire> + Send + Sync>;

/// What a [`WireAnswer`] sends back.
pub enum Wire {
    /// A BSON document, framed as an `OP_MSG` reply (what an [`Answer`] gives).
    Body(Vec<u8>),
    /// A header that announces `length` bytes with the op code `op`, then `then`, then
    /// `zeros` zero bytes (written a chunk at a time: the fake holds no large buffer). When
    /// that is less than announced, the connection stays open and silent.
    Announce {
        length: i32,
        op: i32,
        then: Vec<u8>,
        zeros: usize,
    },
}

pub struct FakeMongo {
    pub addr: SocketAddr,
    task: JoinHandle<()>,
    seen: Arc<std::sync::Mutex<Vec<String>>>,
}

impl FakeMongo {
    /// The names of the commands received so far, in order of arrival (all connections).
    pub fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for FakeMongo {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Listens on a free loopback port and answers every connection until dropped.
pub async fn start(answer: Answer) -> FakeMongo {
    start_wire(Arc::new(move |name, command| answer(name, command).map(Wire::Body))).await
}

/// [`start`] with answers at the wire level.
pub async fn start_wire(answer: WireAnswer) -> FakeMongo {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve(stream, answer.clone(), log.clone()));
        }
    });
    FakeMongo { addr, task, seen }
}

async fn serve(
    mut stream: TcpStream,
    answer: WireAnswer,
    seen: Arc<std::sync::Mutex<Vec<String>>>,
) {
    loop {
        let mut header = [0_u8; 16];
        if stream.read_exact(&mut header).await.is_err() {
            return;
        }
        let len = i32::from_le_bytes(header[0..4].try_into().unwrap()) as usize;
        let request_id = i32::from_le_bytes(header[4..8].try_into().unwrap());
        let op = i32::from_le_bytes(header[12..16].try_into().unwrap());
        let mut body = vec![0_u8; len.saturating_sub(16)];
        if stream.read_exact(&mut body).await.is_err() || op != OP_MSG {
            return;
        }
        // flagBits, then the sections: the command is the body section (kind 0).
        let mut at = 4;
        let mut command = None;
        while at < body.len() {
            let kind = body[at];
            at += 1;
            let size = i32::from_le_bytes(body[at..at + 4].try_into().unwrap()) as usize;
            if kind == 0 {
                let raw = RawDocumentBuf::from_bytes(body[at..at + size].to_vec()).unwrap();
                command = Some(raw.to_document().unwrap());
            }
            at += size;
        }
        let Some(command) = command else { return };
        let name = command.keys().next().cloned().unwrap_or_default();
        seen.lock().unwrap().push(name.clone());
        let reply = match answer(&name, &command) {
            Some(Wire::Body(reply)) => reply,
            Some(Wire::Announce {
                length,
                op,
                then,
                zeros,
            }) => {
                announce(&mut stream, request_id, length, op, &then, zeros).await;
                return;
            }
            None => default_reply(&name, &command),
        };
        let mut message = Vec::with_capacity(reply.len() + 21);
        message.extend_from_slice(&((reply.len() + 21) as i32).to_le_bytes());
        message.extend_from_slice(&request_id.wrapping_add(1_000_000).to_le_bytes());
        message.extend_from_slice(&request_id.to_le_bytes());
        message.extend_from_slice(&OP_MSG.to_le_bytes());
        message.extend_from_slice(&0_u32.to_le_bytes());
        message.push(0);
        message.extend_from_slice(&reply);
        if stream.write_all(&message).await.is_err() {
            return;
        }
    }
}

/// Writes a [`Wire::Announce`] reply, then holds the connection open until the client goes.
async fn announce(
    stream: &mut TcpStream,
    request_id: i32,
    length: i32,
    op: i32,
    then: &[u8],
    zeros: usize,
) {
    let mut header = Vec::with_capacity(16 + then.len());
    header.extend_from_slice(&length.to_le_bytes());
    header.extend_from_slice(&request_id.wrapping_add(1_000_000).to_le_bytes());
    header.extend_from_slice(&request_id.to_le_bytes());
    header.extend_from_slice(&op.to_le_bytes());
    header.extend_from_slice(then);
    if stream.write_all(&header).await.is_err() {
        return;
    }
    let chunk = [0_u8; 64 * 1024];
    let mut left = zeros;
    while left > 0 {
        let n = left.min(chunk.len());
        if stream.write_all(&chunk[..n]).await.is_err() {
            return;
        }
        left -= n;
    }
    // Silent until the client closes the connection (a read of 0 bytes or an error).
    let mut sink = [0_u8; 1024];
    while matches!(stream.read(&mut sink).await, Ok(n) if n > 0) {}
}

/// The `hello` reply of a MongoDB 7.0 standalone.
pub fn hello() -> Document {
    doc! {
        "helloOk": true,
        "isWritablePrimary": true,
        "ismaster": true,
        "maxBsonObjectSize": 16 * 1024 * 1024,
        "maxMessageSizeBytes": 48_000_000,
        "maxWriteBatchSize": 100_000,
        "localTime": DateTime::now(),
        "logicalSessionTimeoutMinutes": 30,
        "connectionId": 1,
        "minWireVersion": 0,
        "maxWireVersion": 21,
        "readOnly": false,
        "ok": 1.0,
    }
}

/// A cursor reply holding `batch`, already exhausted.
pub fn cursor(ns: &str, batch: Vec<Document>) -> Document {
    let batch: Vec<Bson> = batch.into_iter().map(Bson::Document).collect();
    doc! { "cursor": { "id": 0_i64, "ns": ns, "firstBatch": batch }, "ok": 1.0 }
}

fn default_reply(name: &str, command: &Document) -> Vec<u8> {
    let db = command.get_str("$db").unwrap_or("test");
    let coll = command.get_str(name).unwrap_or("c");
    let reply = match name {
        "hello" | "isMaster" | "ismaster" => hello(),
        "buildInfo" | "buildinfo" => doc! { "version": "7.0.0", "ok": 1.0 },
        "listCollections" => cursor(
            &format!("{db}.$cmd.listCollections"),
            vec![doc! {
                "name": "c", "type": "collection", "options": {},
                "info": { "readOnly": false },
            }],
        ),
        "listDatabases" => doc! {
            "databases": [{ "name": "test", "sizeOnDisk": 1, "empty": false }],
            "totalSize": 1, "ok": 1.0,
        },
        "find" | "aggregate" => cursor(&format!("{db}.{coll}"), vec![doc! { "_id": 1, "a": 1 }]),
        "listIndexes" => cursor(
            &format!("{db}.{coll}"),
            vec![doc! { "v": 2, "key": { "_id": 1 }, "name": "_id_" }],
        ),
        "dbStats" => doc! { "db": db, "collections": 1, "objects": 1, "dataSize": 1.0, "ok": 1.0 },
        "count" => doc! { "n": 1, "ok": 1.0 },
        "explain" => doc! {
            "queryPlanner": { "winningPlan": { "stage": "COLLSCAN" } },
            "ok": 1.0,
        },
        "endSessions" | "ping" | "killCursors" => doc! { "ok": 1.0 },
        _ => doc! { "ok": 0.0, "errmsg": format!("no such command: '{name}'"), "code": 59 },
    };
    bytes_of(&reply)
}

pub fn bytes_of(d: &Document) -> Vec<u8> {
    RawDocumentBuf::from_document(d).unwrap().into_bytes()
}

/// The bytes of `{a: {a: … {}}}`, `levels` documents inside one another, built without
/// recursion: 8 bytes a level.
pub fn nested(levels: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(8 * levels);
    for i in (1..levels).rev() {
        bytes.extend_from_slice(&((5 + 8 * i) as i32).to_le_bytes());
        bytes.extend_from_slice(&[0x03, b'a', 0]);
    }
    bytes.extend_from_slice(&[5, 0, 0, 0, 0]);
    bytes.extend(std::iter::repeat_n(0_u8, levels - 1));
    bytes
}

/// The bytes of `{a: Code("x", {a: Code("x", … {})})}`, `levels` documents each holding
/// the next one as the scope of a JavaScript code with scope: 18 bytes a level.
pub fn nested_code(levels: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(18 * levels);
    for i in (1..levels).rev() {
        bytes.extend_from_slice(&((5 + 18 * i) as i32).to_le_bytes());
        bytes.extend_from_slice(&[0x0F, b'a', 0]);
        bytes.extend_from_slice(&((10 + 5 + 18 * (i - 1)) as i32).to_le_bytes());
        bytes.extend_from_slice(&2_i32.to_le_bytes());
        bytes.extend_from_slice(b"x\0");
    }
    bytes.extend_from_slice(&[5, 0, 0, 0, 0]);
    bytes.extend(std::iter::repeat_n(0_u8, levels - 1));
    bytes
}

/// `base` with one more top-level field, `key`, holding `levels` nested documents.
pub fn with_deep(base: &Document, key: &str, levels: usize) -> Vec<u8> {
    let mut bytes = bytes_of(base);
    bytes.pop();
    bytes.push(0x03);
    bytes.extend_from_slice(key.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(&nested(levels));
    bytes.push(0);
    let len = bytes.len() as i32;
    bytes[0..4].copy_from_slice(&len.to_le_bytes());
    bytes
}
