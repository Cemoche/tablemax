//! A relay in front of a PostgreSQL test server that answers chosen statements itself
//! with the server's cancel reply (57014), as a late cancel request does on a busy server
//! once in a while: every time, on purpose (#676, #686, #688). Included with `#[path]` by
//! the test files that use it.
#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::SeqCst;

use tablemax_lib::driver::ConnectParams;
use tablemax_lib::driver::tls::SslMode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::common::ssl;

/// The statement a [`Refuser`] answers itself, as the server answers a statement that
/// a query-cancel interrupt reached (57014 "due to user request").
#[derive(Clone, Copy)]
pub enum Refused {
    /// `ROLLBACK`, inside the read's failed transaction (it stays open). On a busy server
    /// that happens to two `ROLLBACK`s in a row (#676): a request still on its way when
    /// the read's statement failed lands on the next statement, and the server signals
    /// the backend twice per request.
    Rollback,
    /// `ROLLBACK`, refused in order: the relay sends the server a `Sync` in its place and
    /// turns the server's answer (a ReadyForQuery) into the refusal, so it comes behind
    /// whatever the client pipelined before (a driver that prepares each statement and
    /// closes the previous one meanwhile). The transaction stays open.
    RollbackByServer,
    /// The read's first statement (its transaction probe), outside any transaction.
    /// PostgreSQL answers so when the session's own `statement_timeout` fires while the
    /// statement is parsed (#686): the timeout is re-armed for the statement and its
    /// "timed out" mark cleared, so the pending interrupt reads as a user's cancel.
    Probe,
    /// The message that opens the read's transaction, refused at its `BEGIN` (no
    /// transaction opened), as a statement timeout can be at its parse, like `Probe`.
    Begin,
}

impl Refused {
    /// The body of a simple query (`Q`) message this refusal answers.
    fn matches(self, body: &[u8]) -> bool {
        match self {
            Self::Rollback | Self::RollbackByServer => body == b"ROLLBACK\0",
            Self::Probe => body.starts_with(b"SELECT pg_catalog.now() OPERATOR(pg_catalog.=)"),
            Self::Begin => body.starts_with(b"BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;"),
        }
    }

    /// The transaction status of the `ReadyForQuery` after the error.
    fn status(self) -> u8 {
        match self {
            Self::Rollback | Self::RollbackByServer => b'E',
            Self::Probe | Self::Begin => b'I',
        }
    }
}

/// A relay to the server that answers the next `refuse` statements of one kind
/// ([`Refused`]) itself with the server's cancel reply, and passes everything else on:
/// what happens on a busy server once in a while, every time. Plain text only (TLS off).
pub struct Refuser {
    pub port: u16,
    refuse: Arc<AtomicUsize>,
    pub hold: Arc<Hold>,
    task: tokio::task::JoinHandle<()>,
}

/// When `held`, a refusal waits for `release` before it is written, after telling `seen`:
/// the test acts while the statement is, for the client, still running.
#[derive(Default)]
pub struct Hold {
    pub held: std::sync::atomic::AtomicBool,
    /// The refusal is worded as a statement timeout by a server whose `lc_messages` is not
    /// English (#717), instead of the English cancel.
    pub translated: std::sync::atomic::AtomicBool,
    pub seen: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}

impl Refuser {
    pub async fn start(server: &ConnectParams, what: Refused) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let refuse = Arc::new(AtomicUsize::new(0));
        let hold = Arc::new(Hold::default());
        let upstream = (server.host.clone(), server.port);
        let (left, holding) = (refuse.clone(), hold.clone());
        let task = tokio::spawn(async move {
            // The session's connection, then any cancel request: each relayed alike.
            while let Ok((client, _)) = listener.accept().await {
                let server = TcpStream::connect(upstream.clone()).await.unwrap();
                tokio::spawn(Self::relay(
                    client,
                    server,
                    what,
                    left.clone(),
                    holding.clone(),
                ));
            }
        });
        Self {
            port,
            refuse,
            hold,
            task,
        }
    }

    /// `server` with the relay's address, TLS off.
    pub fn params(&self, server: &ConnectParams) -> ConnectParams {
        ConnectParams {
            host: "127.0.0.1".into(),
            port: self.port,
            ssl: ssl(SslMode::Disable, None),
            ..server.clone()
        }
    }

    /// The next `n` statements of the relay's kind are refused.
    pub fn refuse(&self, n: usize) {
        self.refuse.store(n, SeqCst);
    }

    /// Refusals not used yet.
    pub fn left(&self) -> usize {
        self.refuse.load(SeqCst)
    }

    async fn relay(
        client: TcpStream,
        server: TcpStream,
        what: Refused,
        refuse: Arc<AtomicUsize>,
        hold: Arc<Hold>,
    ) {
        let (mut from_client, to_client) = client.into_split();
        let (mut from_server, mut to_server) = server.into_split();
        let to_client = Arc::new(tokio::sync::Mutex::new(to_client));
        let back = to_client.clone();
        // Each ReadyForQuery the client waits for, in order: `true` for one the relay
        // turns into the refusal (`RollbackByServer`). The startup's comes first.
        let order = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([false])));
        let in_order = matches!(what, Refused::RollbackByServer);
        let replies = order.clone();
        // Otherwise the server is silent whenever a refusal is written: in these tests the
        // single-row responses are flushed whole at Sync, so the client sends its next
        // statement only after a complete response, and the relay relies on that (the
        // client library pipelines in general).
        tokio::spawn(async move {
            if in_order {
                Self::forward_in_order(from_server, &back, &replies).await;
            } else {
                let mut buf = vec![0u8; 64 * 1024];
                while let Ok(n) = from_server.read(&mut buf).await {
                    if n == 0 || back.lock().await.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            }
            let _ = back.lock().await.shutdown().await;
        });
        // Startup packet: its length (itself included), then the body; no type byte.
        let Ok(len) = from_client.read_u32().await else {
            return;
        };
        let mut body = vec![0u8; len as usize - 4];
        if from_client.read_exact(&mut body).await.is_err() {
            return;
        }
        let _ = to_server.write_u32(len).await;
        let _ = to_server.write_all(&body).await;
        // Then messages: a type byte, a length (itself included), the body.
        while let Ok(kind) = from_client.read_u8().await {
            let Ok(len) = from_client.read_u32().await else {
                break;
            };
            let mut body = vec![0u8; len as usize - 4];
            if from_client.read_exact(&mut body).await.is_err() {
                break;
            }
            let refused = kind == b'Q'
                && what.matches(&body)
                && refuse
                    .fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1))
                    .is_ok();
            if in_order && (kind == b'S' || kind == b'Q') {
                // A refused `ROLLBACK` goes to the server as a `Sync`: it answers with a
                // ReadyForQuery only, in order, which the other half turns into the refusal.
                order.lock().unwrap().push_back(refused);
                if refused {
                    if to_server.write_all(&[b'S', 0, 0, 0, 4]).await.is_err() {
                        break;
                    }
                    continue;
                }
            }
            if refused {
                if hold.held.load(SeqCst) {
                    hold.seen.notify_one();
                    hold.release.notified().await;
                }
                let _ = to_client
                    .lock()
                    .await
                    .write_all(&cancelled_reply(what.status(), hold.translated.load(SeqCst)))
                    .await;
                continue;
            }
            let mut msg = vec![kind];
            msg.extend_from_slice(&len.to_be_bytes());
            msg.extend_from_slice(&body);
            if to_server.write_all(&msg).await.is_err() {
                break;
            }
        }
        let _ = to_server.shutdown().await;
    }
}

impl Refuser {
    /// Server to client, message by message: each ReadyForQuery takes the next entry of
    /// `order`, and one marked `true` is sent as the refusal instead.
    async fn forward_in_order(
        mut from_server: tokio::net::tcp::OwnedReadHalf,
        back: &tokio::sync::Mutex<tokio::net::tcp::OwnedWriteHalf>,
        order: &std::sync::Mutex<std::collections::VecDeque<bool>>,
    ) {
        while let Ok(kind) = from_server.read_u8().await {
            let Ok(len) = from_server.read_u32().await else {
                break;
            };
            let mut msg = vec![kind];
            msg.extend_from_slice(&len.to_be_bytes());
            msg.resize(len as usize + 1, 0);
            if from_server.read_exact(&mut msg[5..]).await.is_err() {
                break;
            }
            let refusal = kind == b'Z' && order.lock().unwrap().pop_front() == Some(true);
            let out = if refusal {
                cancelled_reply(b'E', false)
            } else {
                msg
            };
            if back.lock().await.write_all(&out).await.is_err() {
                break;
            }
        }
    }
}

impl Drop for Refuser {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What the server sends for a statement a query-cancel interrupt reached: `ErrorResponse`
/// 57014, then `ReadyForQuery` with the transaction `status` (`E`: a failed transaction,
/// `I`: none). `translated`: the French wording of a statement timeout (same code).
pub fn cancelled_reply(status: u8, translated: bool) -> Vec<u8> {
    let message = if translated {
        "annulation de la requête à cause du délai écoulé pour l'exécution de l'instruction"
    } else {
        "canceling statement due to user request"
    };
    let mut fields = Vec::new();
    for (code, value) in [
        (b'S', "ERROR"),
        (b'V', "ERROR"),
        (b'C', "57014"),
        (b'M', message),
    ] {
        fields.push(code);
        fields.extend_from_slice(value.as_bytes());
        fields.push(0);
    }
    fields.push(0);
    let mut reply = vec![b'E'];
    reply.extend_from_slice(&(fields.len() as u32 + 4).to_be_bytes());
    reply.extend_from_slice(&fields);
    reply.extend_from_slice(&[b'Z', 0, 0, 0, 5, status]);
    reply
}
