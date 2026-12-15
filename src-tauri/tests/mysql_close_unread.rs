//! `driver::mysql::close_unread` (#646): a connection in the middle of a result set too big
//! to read is closed at once, without reading what the server still sends, against a fake
//! server (`common/fake_mysql.rs`) whose result set does not end before the client closes.
//! mysql_async has no call for it (its `disconnect` and its `Drop` read the rest first):
//! this pins the behaviour `close_unread` relies on. No database needed.

#[path = "common/fake_mysql.rs"]
mod fake_mysql;

use std::time::Duration;

use fake_mysql::{FakeServer, Step};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, OptsBuilder};
use tablemax_lib::driver::mysql::close_unread;

/// Rows the fake server would send: far more bytes than every socket buffer on the way
/// holds (about 12 bytes a row), so only a client that reads them all lets it finish.
const ROWS: u64 = 20_000_000;

/// OK packet: no rows changed, autocommit (protocol 41).
fn ok() -> Vec<u8> {
    vec![0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00]
}

/// A length-encoded string (shorter than 251 bytes).
fn lenenc(s: &[u8]) -> Vec<u8> {
    let mut out = vec![u8::try_from(s.len()).unwrap()];
    out.extend_from_slice(s);
    out
}

/// The definition of a text column `n` (protocol 41).
fn column(name: &[u8]) -> Vec<u8> {
    let mut p = Vec::new();
    for part in [&b"def"[..], b"", b"", b"", name, name] {
        p.extend(lenenc(part));
    }
    p.push(0x0c);
    p.extend_from_slice(&45u16.to_le_bytes()); // utf8mb4
    p.extend_from_slice(&64u32.to_le_bytes());
    p.push(0xfd); // VAR_STRING
    p.extend_from_slice(&0u16.to_le_bytes());
    p.push(0);
    p.extend_from_slice(&[0, 0]);
    p
}

/// A connection to `server` that sends nothing but the handshake (settings given, not
/// read from the server).
async fn connect(server: &FakeServer) -> Conn {
    let opts = OptsBuilder::default()
        .ip_or_hostname("127.0.0.1")
        .tcp_port(server.addr.port())
        .user(Some("someone"))
        .pass(Some("fake-pass"))
        .prefer_socket(false)
        .max_allowed_packet(Some(16 * 1024 * 1024))
        .wait_timeout(Some(28_800));
    Conn::new(opts).await.unwrap()
}

/// In the middle of a result set the client will never read to its end, `close_unread`
/// returns at once and closes the connection: the server's next writes fail, long before
/// it has sent everything. A client that read the rest (mysql_async's own `disconnect`
/// or `Drop`) would let all of it be sent.
#[tokio::test]
async fn closes_in_the_middle_of_a_result_without_reading_it() {
    let server = FakeServer::start(vec![
        Step::Send(ok()),
        Step::Recv,
        Step::Send(vec![1]),
        Step::Send(column(b"n")),
        Step::Flood(lenenc(b"0123456"), ROWS),
    ])
    .await;
    let mut conn = connect(&server).await;
    {
        let mut result = conn.query_iter("SELECT n FROM endless").await.unwrap();
        let first: Option<mysql_async::Row> = result.next().await.unwrap();
        assert!(first.is_some());
    }
    close_unread(conn);
    let got = tokio::time::timeout(Duration::from_secs(60), server.finish())
        .await
        .expect("the fake server still writes: the connection was not closed");
    assert!(got.closed_early, "the client read the result to its end");
    assert!(got.flooded < ROWS, "{} rows sent", got.flooded);
}
