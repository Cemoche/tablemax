//! A scripted TDS server for the driver's unit tests, on an in-memory stream.
//!
//! It logs in without TLS: the test client asks for `EncryptionLevel::NotSupported`, which
//! the driver itself never does (`connect::tls_settings`), and its stream guard is told
//! the login is done up front, as it would refuse such a server. Answers are built byte
//! by byte from MS-TDS (pre-login, LOGINACK, DONE, ERROR, COLMETADATA, ROW).

use std::sync::Arc;
use std::time::Duration;

use tiberius::{AuthMethod, Client, Config, EncryptionLevel};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio_util::compat::TokioAsyncReadCompatExt;

use super::SqlServerSession;
use super::connect::ServerInfo;
use super::guard::tests::{packet, prelogin_answer};
use super::guard::{ENCRYPT_NOT_SUP, Guarded, Watch};

/// The test login's password: never in an error, a `Debug` or a log.
pub(crate) const PASSWORD: &str = "fake-S3cret-pw";

/// TDS packet types the client sends.
pub(crate) const PRELOGIN: u8 = 0x12;
pub(crate) const LOGIN7: u8 = 0x10;

/// Reads one client message, all its packets: its packet type and payload.
pub(crate) async fn read_message(
    s: &mut (impl AsyncRead + Unpin),
) -> std::io::Result<(u8, Vec<u8>)> {
    let mut payload = Vec::new();
    loop {
        let mut header = [0u8; 8];
        s.read_exact(&mut header).await?;
        let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
        let mut body = vec![0u8; length.saturating_sub(8)];
        s.read_exact(&mut body).await?;
        payload.extend_from_slice(&body);
        if header[1] & 0x01 != 0 {
            return Ok((header[0], payload));
        }
    }
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn b_varchar(text: &str) -> Vec<u8> {
    let mut out = vec![text.encode_utf16().count() as u8];
    out.extend(utf16(text));
    out
}

fn us_varchar(text: &str) -> Vec<u8> {
    let mut out = (text.encode_utf16().count() as u16).to_le_bytes().to_vec();
    out.extend(utf16(text));
    out
}

/// A DONE token (`status`: 0 final, 0x02 error, 0x10 count).
fn done(status: u16, rows: u64) -> Vec<u8> {
    let mut out = vec![0xFD];
    out.extend_from_slice(&status.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&rows.to_le_bytes());
    out
}

/// An ERROR token.
pub(crate) fn error_token(code: u32, line: u32, message: &str) -> Vec<u8> {
    let mut body = code.to_le_bytes().to_vec();
    body.extend_from_slice(&[1, 16]);
    body.extend(us_varchar(message));
    body.extend(b_varchar("fake"));
    body.extend(b_varchar(""));
    body.extend_from_slice(&line.to_le_bytes());
    let mut out = vec![0xAA];
    out.extend_from_slice(&(body.len() as u16).to_le_bytes());
    out.extend(body);
    out
}

/// The answer to a login: LOGINACK then DONE.
pub(crate) fn login_answer() -> Vec<u8> {
    let mut body = vec![1u8];
    body.extend_from_slice(&0x7400_0004u32.to_be_bytes());
    body.extend(b_varchar("Microsoft SQL Server"));
    body.extend_from_slice(&[16, 0, 0x03, 0xE8]);
    let mut tokens = vec![0xAD];
    tokens.extend_from_slice(&(body.len() as u16).to_le_bytes());
    tokens.extend(body);
    tokens.extend(done(0, 0));
    packet(4, &tokens)
}

/// The answer to a login refused with error `code` (the server's `message`).
pub(crate) fn login_refused(code: u32, message: &str) -> Vec<u8> {
    let mut tokens = error_token(code, 1, message);
    tokens.extend(done(0x02, 0));
    packet(4, &tokens)
}

/// A response with nothing in it.
pub(crate) fn done_answer() -> Vec<u8> {
    packet(4, &done(0, 0))
}

/// A response that is a server error.
pub(crate) fn error_answer(code: u32, line: u32, message: &str) -> Vec<u8> {
    let mut tokens = error_token(code, line, message);
    tokens.extend(done(0x02, 0));
    packet(4, &tokens)
}

/// The tokens of one result set per slice, one `int` column `n`; each set's DONE says
/// more follows, the last one too when `more_after`.
fn int_sets_tokens(sets: &[&[i32]], more_after: bool) -> Vec<u8> {
    let mut tokens = Vec::new();
    for (i, values) in sets.iter().enumerate() {
        tokens.extend(int_set_start(values));
        let more = if i + 1 < sets.len() || more_after { 0x01 } else { 0 };
        tokens.extend(done(0x10 | more, values.len() as u64));
    }
    tokens
}

/// COLMETADATA of one `int` column `n`, then a ROW per value.
fn int_set_start(values: &[i32]) -> Vec<u8> {
    let mut tokens = vec![0x81];
    tokens.extend_from_slice(&1u16.to_le_bytes());
    tokens.extend_from_slice(&0u32.to_le_bytes());
    tokens.extend_from_slice(&0x0001u16.to_le_bytes());
    tokens.extend_from_slice(&[0x26, 4]);
    tokens.extend(b_varchar("n"));
    for v in values {
        tokens.extend_from_slice(&[0xD1, 4]);
        tokens.extend_from_slice(&v.to_le_bytes());
    }
    tokens
}

/// A response of one result set per slice, one `int` column `n`.
pub(crate) fn int_sets_answer(sets: &[&[i32]]) -> Vec<u8> {
    packet(4, &int_sets_tokens(sets, false))
}

/// Result sets, then a server error (`code`, at `line`).
pub(crate) fn sets_then_error_answer(sets: &[&[i32]], code: u32, line: u32, message: &str) -> Vec<u8> {
    let mut tokens = int_sets_tokens(sets, true);
    tokens.extend(error_token(code, line, message));
    tokens.extend(done(0x02, 0));
    packet(4, &tokens)
}

/// The counts of a DML statement: DONEINPROC tokens (a trigger's statements), the last one
/// the statement's own DONE.
pub(crate) fn counts_answer(counts: &[u64]) -> Vec<u8> {
    let mut tokens = Vec::new();
    for (i, &n) in counts.iter().enumerate() {
        if i + 1 < counts.len() {
            tokens.push(0xFF);
            tokens.extend_from_slice(&0x11u16.to_le_bytes());
            tokens.extend_from_slice(&0u16.to_le_bytes());
            tokens.extend_from_slice(&n.to_le_bytes());
        } else {
            tokens.extend(done(0x10, n));
        }
    }
    packet(4, &tokens)
}

/// The start of a response that goes on: a result set's metadata and rows in a packet
/// that is not the message's last.
pub(crate) fn open_int_set(values: &[i32]) -> Vec<u8> {
    let mut out = packet(4, &int_set_start(values));
    out[1] = 0x00;
    out
}

/// An ENVCHANGE token of a transaction: `ty` 8 (begun: `new` is its descriptor) or 9, 10
/// (committed, rolled back: `old` is).
pub(crate) fn transaction_change(ty: u8, new: &[u8], old: &[u8]) -> Vec<u8> {
    let mut body = vec![ty, new.len() as u8];
    body.extend_from_slice(new);
    body.push(old.len() as u8);
    body.extend_from_slice(old);
    let mut out = vec![0xE3];
    out.extend_from_slice(&(body.len() as u16).to_le_bytes());
    out.extend(body);
    out
}

/// A response of `tokens` then a final DONE (`status`).
pub(crate) fn tokens_answer(mut tokens: Vec<u8>, status: u16) -> Vec<u8> {
    tokens.extend(done(status, 0));
    packet(4, &tokens)
}

/// The end of a response a server interrupted: DONE with its ERROR bit, end of message.
pub(crate) fn interrupted_answer() -> Vec<u8> {
    packet(4, &done(0x02, 0))
}

/// Rows of an `int` column in a packet that is not the message's last (the metadata
/// already sent).
pub(crate) fn more_rows(values: &[i32]) -> Vec<u8> {
    let mut tokens = Vec::new();
    for v in values {
        tokens.extend_from_slice(&[0xD1, 4]);
        tokens.extend_from_slice(&v.to_le_bytes());
    }
    let mut out = packet(4, &tokens);
    out[1] = 0x00;
    out
}

/// [`open_int_set`] whose packet ends inside one more row: its token type and value length
/// are sent, its 4 value bytes are not.
pub(crate) fn open_int_set_cut(values: &[i32]) -> Vec<u8> {
    let mut tokens = int_set_start(values);
    tokens.extend_from_slice(&[0xD1, 4]);
    let mut out = packet(4, &tokens);
    out[1] = 0x00;
    out
}

/// The rest of that row, built to look like an attention acknowledgement (`FD 20 00 00` as
/// its value, then 9 bytes): what a reader starting there would take for one.
pub(crate) fn false_ack_rest() -> Vec<u8> {
    let mut tokens = vec![0xFD, 0x20, 0x00, 0x00];
    tokens.extend_from_slice(&[0; 9]);
    packet(4, &tokens)
}

/// The acknowledgement of an attention: DONE with its ATTN bit.
pub(crate) fn attention_ack() -> Vec<u8> {
    packet(4, &done(0x20, 0))
}

/// What a fake SQL Server 2022 reports.
pub(crate) fn server_info() -> ServerInfo {
    ServerInfo {
        product_version: "16.0.1000.6".into(),
        major: 16,
        engine_edition: 3,
    }
}

/// A login on the fake server answered with `answer`: the client (or tiberius' error),
/// and the server's end of the stream.
pub(crate) async fn login(
    answer: Vec<u8>,
) -> (
    Result<super::conn::TdsClient, tiberius::error::Error>,
    DuplexStream,
) {
    let (client, far, _) = login_watched(answer).await;
    (client, far)
}

/// [`login`], and the watch of the client's stream.
async fn login_watched(
    answer: Vec<u8>,
) -> (
    Result<super::conn::TdsClient, tiberius::error::Error>,
    DuplexStream,
    Arc<Watch>,
) {
    let (near, mut far) = tokio::io::duplex(1 << 20);
    let watch = Arc::new(Watch::default());
    watch.logged_in();
    let mut config = Config::new();
    config.encryption(EncryptionLevel::NotSupported);
    config.authentication(AuthMethod::sql_server("sa", PASSWORD));
    let serve = async {
        let (kind, _) = read_message(&mut far).await.unwrap();
        assert_eq!(kind, PRELOGIN);
        far.write_all(&prelogin_answer(ENCRYPT_NOT_SUP)).await.unwrap();
        let (kind, _) = read_message(&mut far).await.unwrap();
        assert_eq!(kind, LOGIN7);
        far.write_all(&answer).await.unwrap();
    };
    let login = Client::connect(config, Guarded::new(Box::new(near), watch.clone()).compat());
    let (client, ()) = tokio::join!(login, serve);
    (client, far, watch)
}

/// A session logged in to the fake server, and the server's end of the stream.
pub(crate) async fn session() -> (SqlServerSession, DuplexStream) {
    let (client, far, watch) = login_watched(login_answer()).await;
    let client = client.expect("fake login");
    let tls = crate::driver::tls::TlsState::Unverified;
    (SqlServerSession::new(client, watch, server_info(), tls), far)
}

/// A server that answers each request with the next canned answer, recording what it got.
pub(crate) struct Script(tokio::task::JoinHandle<Vec<(u8, Vec<u8>)>>);

impl Script {
    pub(crate) fn run(mut far: DuplexStream, answers: Vec<Vec<u8>>) -> Script {
        Script(tokio::spawn(async move {
            let mut received = Vec::new();
            for answer in answers {
                received.push(read_message(&mut far).await.expect("a request"));
                far.write_all(&answer).await.unwrap();
            }
            received
        }))
    }

    /// Every request the server got, once it answered them all.
    pub(crate) async fn finish(self) -> Vec<(u8, Vec<u8>)> {
        tokio::time::timeout(Duration::from_secs(5), self.0)
            .await
            .expect("every canned answer was asked for")
            .unwrap()
    }
}
