//! A fake MySQL server that speaks just enough of the handshake to send what a real
//! server cannot be made to send: an auth switch to any plugin name, a malformed key,
//! a second switch… (#520). No TLS: the client must connect with `SslMode::Disable`.
//!
//! It accepts ONE connection, sends its greeting, reads the client's handshake
//! response, then plays its script; every packet the client sent is kept, so a test
//! can check what reached the server (never the password, for one).
#![allow(dead_code)]

use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

/// How long the server waits for a client packet before giving up.
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// One step of the server's script, after the client's handshake response.
#[derive(Clone, Debug)]
pub enum Step {
    /// Sends this payload as the next packet of the exchange.
    Send(Vec<u8>),
    /// Reads one packet from the client; the script ends when the client closes.
    Recv,
    /// Sends this payload as packet after packet, up to this many times, until the client
    /// closes the connection (a result set too big to read to its end).
    Flood(Vec<u8>, u64),
}

/// What the client sent: its packets' payloads, the handshake response first, and
/// whether it closed the connection before the script ended.
#[derive(Debug, Default)]
pub struct Received {
    pub packets: Vec<Vec<u8>>,
    pub closed_early: bool,
    /// How many packets of a [`Step::Flood`] were written before it ended.
    pub flooded: u64,
}

impl Received {
    /// Whether `needle` appears in any packet the client sent.
    pub fn contains(&self, needle: &[u8]) -> bool {
        self.packets
            .iter()
            .any(|p| p.windows(needle.len()).any(|w| w == needle))
    }
}

/// A listening fake server; `finish` returns what the client sent.
pub struct FakeServer {
    pub addr: SocketAddr,
    task: JoinHandle<Received>,
}

impl FakeServer {
    pub async fn start(script: Vec<Step>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            serve(sock, script).await
        });
        FakeServer { addr, task }
    }

    pub async fn finish(self) -> Received {
        tokio::time::timeout(READ_TIMEOUT * 2, self.task)
            .await
            .expect("the fake server did not finish")
            .expect("the fake server panicked")
    }
}

async fn serve(mut sock: TcpStream, script: Vec<Step>) -> Received {
    let mut got = Received::default();
    let mut seq = 0u8;
    write_packet(&mut sock, seq, &greeting()).await;
    let steps = std::iter::once(Step::Recv).chain(script);
    for step in steps {
        match step {
            Step::Send(payload) => {
                seq = seq.wrapping_add(1);
                if sock.write_all(&frame(seq, &payload)).await.is_err() {
                    got.closed_early = true;
                    break;
                }
            }
            Step::Flood(payload, times) => {
                for _ in 0..times {
                    seq = seq.wrapping_add(1);
                    if sock.write_all(&frame(seq, &payload)).await.is_err() {
                        got.closed_early = true;
                        break;
                    }
                    got.flooded += 1;
                }
                if got.closed_early {
                    break;
                }
            }
            Step::Recv => match read_packet(&mut sock).await {
                Some((s, payload)) => {
                    seq = s;
                    got.packets.push(payload);
                }
                None => {
                    got.closed_early = true;
                    break;
                }
            },
        }
    }
    got
}

/// `payload` as one packet with sequence id `seq`.
pub fn frame(seq: u8, payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(payload.len()).unwrap().to_le_bytes();
    let mut out = vec![len[0], len[1], len[2], seq];
    out.extend_from_slice(payload);
    out
}

async fn write_packet(sock: &mut TcpStream, seq: u8, payload: &[u8]) {
    sock.write_all(&frame(seq, payload)).await.unwrap();
}

/// One packet: (sequence id, payload); `None` at EOF, on an error or after the timeout.
async fn read_packet(sock: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let read = async {
        let mut head = [0u8; 4];
        sock.read_exact(&mut head).await.ok()?;
        let len = u32::from_le_bytes([head[0], head[1], head[2], 0]) as usize;
        let mut payload = vec![0u8; len];
        sock.read_exact(&mut payload).await.ok()?;
        Some((head[3], payload))
    };
    tokio::time::timeout(READ_TIMEOUT, read).await.ok().flatten()
}

/// Protocol 41, secure connection, plugin auth (lenenc data), deprecate EOF; no TLS.
const CAPABILITIES: u32 = 0x1 | 0x2 | 0x4 | 0x8 | 0x200 | 0x2000 | 0x8000 // lower half
    | 0x1_0000 | 0x2_0000 | 0x8_0000 | 0x20_0000 | 0x100_0000;

/// The capability flag of a server that offers TLS (`CLIENT_SSL`).
pub const CLIENT_SSL: u32 = 0x800;

/// The initial handshake (v10) of a MySQL 8.0 server asking for mysql_native_password.
fn greeting() -> Vec<u8> {
    greeting_with(0)
}

/// [`greeting`] with `extra` capability flags ([`CLIENT_SSL`]: the server offers TLS).
pub fn greeting_with(extra: u32) -> Vec<u8> {
    let caps = (CAPABILITIES | extra).to_le_bytes();
    let mut p = vec![10u8];
    p.extend_from_slice(b"8.0.40-fake\0");
    p.extend_from_slice(&7u32.to_le_bytes());
    p.extend_from_slice(b"abcdefgh"); // scramble part 1
    p.push(0);
    p.extend_from_slice(&caps[..2]);
    p.push(45); // utf8mb4_general_ci
    p.extend_from_slice(&2u16.to_le_bytes()); // SERVER_STATUS_AUTOCOMMIT
    p.extend_from_slice(&caps[2..]);
    p.push(21); // scramble length
    p.extend_from_slice(&[0; 10]);
    p.extend_from_slice(b"ijklmnopqrst\0"); // scramble part 2
    p.extend_from_slice(b"mysql_native_password\0");
    p
}

/// An auth switch request to `plugin` with `data` (the nonce).
pub fn auth_switch(plugin: &[u8], data: &[u8]) -> Vec<u8> {
    let mut p = vec![0xfe];
    p.extend_from_slice(plugin);
    p.push(0);
    p.extend_from_slice(data);
    p
}

/// An ERR packet (protocol 41: with the SQL state).
pub fn err(code: u16, state: &str, message: &str) -> Vec<u8> {
    let mut p = vec![0xff];
    p.extend_from_slice(&code.to_le_bytes());
    p.push(b'#');
    p.extend_from_slice(state.as_bytes());
    p.extend_from_slice(message.as_bytes());
    p
}

/// `n` bytes of nonce (no zero: some plugins read it up to a terminator).
pub fn nonce(n: usize) -> Vec<u8> {
    (0..n).map(|i| b'A' + (i % 26) as u8).collect()
}
