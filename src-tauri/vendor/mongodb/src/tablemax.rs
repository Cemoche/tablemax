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
//!
//! **#784, the servers of a topology are bounded** ([`refuse_if_too_many`], called from
//! `TopologyDescription::update`): in discovery mode the published driver added every host a
//! member listed in its `hello` (`hosts`, `passives`, `arbiters`) to the topology, with no
//! maximum, one monitor task and one pool per host. A member that lists more than
//! [`MAX_LISTED_HOSTS`] (50: a replica set has at most 50 members), or whose reply would take
//! the topology past [`MAX_SERVERS`] (100: 50 members and the seeds typed under other names),
//! is marked as a server in error ("this server lists more members than a MongoDB replica
//! set can have") and its hosts are not added; the connect then fails with that cause. SRV
//! polling (`TopologyDescription::sync_hosts`) ignores a DNS answer of more than
//! [`MAX_SERVERS`] hosts. The seed hosts (typed, or from the first SRV lookup) are bounded by
//! the app (`driver/mongo/options.rs`).

// Every change to the published crate is marked "TableMax (#770)": `lib.rs`, this file,
// `cmap/conn/stream_description.rs`, `cmap/conn/wire/message.rs`, `bson_util.rs`.
// Marked "TableMax (#784)": this file, `sdam/description/topology.rs` (`update`, `sync_hosts`).
// Also "TableMax (#783)" (`client/auth/scram.rs`): a SCRAM iteration count over 1,000,000 is refused.
// Also "TableMax (#915)" (`client/session.rs`, `client/executor.rs`): a session records the
// address of the server selected for its latest operation, before its command is sent, and
// `ClientSession::tablemax_last_server` reads it. A cancelled export (`driver/mongo/export.rs`)
// sends its `killSessions` to that server only: the published driver exposes a cursor's server
// only once the cursor is built, too late for a `find` cancelled while it runs.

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

/// The most hosts one `hello` reply may list (`hosts` + `passives` + `arbiters`).
pub(crate) const MAX_LISTED_HOSTS: usize = 50;

/// The most servers a topology holds.
pub(crate) const MAX_SERVERS: usize = 100;

/// `Some(error)` when `sd`, a reply of a member of the topology whose servers are `known`,
/// lists more hosts than a replica set has, or would take the topology past [`MAX_SERVERS`]:
/// the caller then records `sd`'s server as in error and adds nothing.
pub(crate) fn refuse_if_too_many<V>(
    known: &std::collections::HashMap<crate::options::ServerAddress, V>,
    sd: &crate::sdam::ServerDescription,
) -> Option<crate::error::Error> {
    let Ok(Some(reply)) = sd.reply.as_ref() else {
        return None;
    };
    let r = &reply.command_response;
    let lists = [&r.hosts, &r.passives, &r.arbiters];
    let listed: usize = lists.iter().map(|l| l.as_ref().map_or(0, Vec::len)).sum();
    let too_many = listed > MAX_LISTED_HOSTS || {
        // A primary's reply replaces the others' servers; any other member's adds to them.
        sd.server_type != crate::sdam::ServerType::RsPrimary && {
            let new = lists
                .iter()
                .filter_map(|l| l.as_ref())
                .flatten()
                .filter_map(|h| crate::options::ServerAddress::parse(h).ok())
                .filter(|a| !known.contains_key(a))
                .count();
            known.len() + new > MAX_SERVERS
        }
    };
    too_many.then(|| {
        crate::error::Error::invalid_response(
            "this server lists more members than a MongoDB replica set can have",
        )
    })
}
