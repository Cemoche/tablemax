//! TableMax's change to this copy of mongodb 3.9.1 (#770): the size of a server reply the
//! driver reads, and the memory it sets aside for it, are bounded by the driver itself rather
//! than by what the server says. A MongoDB server (or anyone on the path of a connection
//! without verified TLS) could make the published driver hold 256 MiB to 2 GiB per connection
//! (a pool of 10, plus the monitors) and get the app killed for it.
//!
//! - **The read limit is capped** at the driver's own default, [`MAX_MESSAGE_SIZE_BYTES`]
//!   (`DEFAULT_MAX_MESSAGE_SIZE_BYTES`, 48 MiB; real servers announce 48,000,000, below
//!   it). The published driver took the `maxMessageSizeBytes` of each connection's own
//!   handshake as that connection's limit, up to `i32::MAX`, for every read on it:
//!   commands, the app's `hello`, authentication, `getMore`, streamed replies, heartbeats.
//!   It is capped where it is stored (`StreamDescription::from_hello_reply`), so that no
//!   reader can miss it, and again where a reply is read (`Message::read_from`). A longer
//!   reply is refused unread with the driver's own error ("Message length … over maximum
//!   …"), as before for one over the handshake's value.
//! - **A reply's body is read in bounded steps** ([`read_body`]): memory grows with the bytes
//!   actually received, never with the length the header announces. The published driver
//!   allocated the whole announced length first (`vec![0u8; len]`), so a header alone set
//!   48 MiB aside. Same for `OP_COMPRESSED` (its body; the only compressor this build
//!   accepts, "none", then copies the bytes received).
//! - **A document is set aside by the bytes it really has** (`bson_util::read_document_bytes`):
//!   a bounded first step, then growth with the bytes read from the reply (already in
//!   memory); a document claiming more than the reply holds is an error. The published
//!   driver reserved the claimed length first: a 37-byte reply reserved 2 GiB.
//!
//! Nothing changes for a server that sends what it announces under 48 MiB.

// Every change to the published crate is marked "TableMax (#770)": `lib.rs`, this file,
// `cmap/conn/stream_description.rs`, `cmap/conn/wire/message.rs`, `bson_util.rs`.
// Also "TableMax (#783)" (`client/auth/scram.rs`): a SCRAM iteration count over 1,000,000 is refused.

use tokio::io::{AsyncRead, AsyncReadExt};

use crate::error::Result;

/// The largest reply read, whatever a handshake announces: the driver's own default.
pub(crate) const MAX_MESSAGE_SIZE_BYTES: i32 =
    crate::cmap::conn::wire::message::DEFAULT_MAX_MESSAGE_SIZE_BYTES;

/// What is set aside before the first byte of a body or a document: the rest grows with the
/// bytes received, at most doubling what is already there.
pub(crate) const FIRST_STEP: usize = 64 * 1024;

/// `announced`, the `maxMessageSizeBytes` of a handshake, capped at [`MAX_MESSAGE_SIZE_BYTES`].
pub(crate) fn cap_message_size(announced: i32) -> i32 {
    announced.min(MAX_MESSAGE_SIZE_BYTES)
}

/// Reads exactly `len` bytes from `reader` (the body of a reply whose header announced it),
/// with memory set aside step by step: at most twice the bytes received so far (and never
/// more than `len`), plus [`FIRST_STEP`]. Ends like `read_exact`: an early end of the stream is
/// an `UnexpectedEof` I/O error.
pub(crate) async fn read_body<R: AsyncRead + Unpin>(reader: &mut R, len: usize) -> Result<Vec<u8>> {
    let mut buf: Vec<u8> = Vec::new();
    while buf.len() < len {
        if buf.len() == buf.capacity() {
            buf.reserve_exact((len - buf.len()).min(buf.len().max(FIRST_STEP)));
        }
        let room = (buf.capacity() - buf.len()).min(len - buf.len());
        let n = (&mut *reader).take(room as u64).read_buf(&mut buf).await?;
        if n == 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
        }
    }
    Ok(buf)
}
