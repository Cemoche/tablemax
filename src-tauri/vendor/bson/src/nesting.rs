//! TableMax's change to this copy of bson 2.15.0 (#619): decoding refuses a value nested
//! deeper than [`MAX_NESTING`] levels with an error, where the crate recursed once per level
//! until the stack overflowed (a stack overflow aborts the process: a MongoDB server could
//! end the app with one deeply nested reply). Both ways of decoding are bounded:
//!
//! - raw BSON into `Document` / `Bson` (`TryFrom<&RawDocument>`, `TryFrom<&RawArray>`,
//!   `TryFrom<RawBsonRef>`, `TryFrom<RawBson>`, `RawDocumentBuf::to_document`): through
//!   [`document`], [`array`] and [`value`] here, which also no longer copy each level;
//! - serde from raw bytes (`from_slice`, `Document::from_reader`, every type the `mongodb`
//!   crate reads from a reply, fields it ignores included): `de/raw.rs` counts the documents
//!   and arrays it enters (`DeserializerOptions::depth`).
//!
//! Each level must also cost little stack, or the limit is reached only after the stack is
//! gone: the values that do not nest are handled out of the recursive path, by helpers that
//! are never inlined (`de/raw.rs`: `deserialize_hint`; `de/serde.rs`: `BsonVisitor::visit_map`
//! and `extended_json_value`, with `$code` / `$scope` in small functions of their own). Code
//! with scope recurses through about twice the frames of a document, so it counts as two
//! levels, as upstream counts it (counted as one, a 256-level chain needed 2.3 MiB in debug).
//! Measured at this limit, chains of documents, arrays, code with scope or the three mixed,
//! accepted or a million levels deep: at most about 1.2 MiB of stack in a debug build and
//! 0.5 MiB in a release one (a tokio worker or a test thread has 2).
//!
//! The serde deserializer of decoded values (`from_bson`, `from_document`; the driver reads
//! a failed authentication through it, flattened fields buffered) counts no depth: its input,
//! a decoded value, is bounded already. Measured at the limit: about 1.2 MiB in debug, 0.25
//! MiB in release.
//!
//! Upstream has its own limit (RUST-2472, bson 3.x, not released when this was written), with
//! the same kind of split.

// Every change to the published crate is marked "TableMax (#619)": `lib.rs`, this file,
// `de/raw.rs`, `de/serde.rs`, `raw/document.rs`, `raw/array.rs`, `raw/bson_ref.rs`.

use crate::{
    raw::{Error, RawArray, RawBsonRef, RawDocument, Result},
    Bson,
    Document,
    JavaScriptCodeWithScope,
};

/// Deepest nesting decoded, the outermost document being level 1, a code-with-scope value
/// counting as two (itself and its scope, as upstream counts them): MongoDB's own limit for
/// the BSON it handles (200), with room for the documents a reply wraps a stored one in
/// (`{cursor: {firstBatch: [doc]}}`).
pub const MAX_NESTING: usize = 256;

/// The message of the error a value nested too deeply gives.
pub const NESTING_ERROR: &str = "BSON nested too deeply";

/// The level inside a container at `depth`, unless that is past [`MAX_NESTING`].
pub(crate) fn deeper(depth: usize) -> Option<usize> {
    (depth < MAX_NESTING).then_some(depth + 1)
}

fn too_deep() -> Error {
    Error::malformed(NESTING_ERROR)
}

/// `raw`, inside containers `depth` deep, as a [`Document`]. Plain loops and a leaf helper
/// that is never inlined: each level costs as little stack as possible.
pub(crate) fn document(raw: &RawDocument, depth: usize) -> Result<Document> {
    let depth = deeper(depth).ok_or_else(too_deep)?;
    let mut out = Document::new();
    for item in raw {
        let (key, v) = item?;
        out.insert(key.to_owned(), value(v, depth)?);
    }
    Ok(out)
}

/// `raw`, inside containers `depth` deep, as values.
pub(crate) fn array(raw: &RawArray, depth: usize) -> Result<Vec<Bson>> {
    let depth = deeper(depth).ok_or_else(too_deep)?;
    let mut out = Vec::new();
    for item in raw {
        out.push(value(item?, depth)?);
    }
    Ok(out)
}

/// `raw`, inside containers `depth` deep, as a [`Bson`].
pub(crate) fn value(raw: RawBsonRef<'_>, depth: usize) -> Result<Bson> {
    Ok(match raw {
        RawBsonRef::Document(d) => Bson::Document(document(d, depth)?),
        RawBsonRef::Array(a) => Bson::Array(array(a, depth)?),
        // The value is a level of its own, its scope one more (as in `de/raw.rs`).
        RawBsonRef::JavaScriptCodeWithScope(c) => {
            Bson::JavaScriptCodeWithScope(JavaScriptCodeWithScope {
                code: c.code.to_owned(),
                scope: document(c.scope, deeper(depth).ok_or_else(too_deep)?)?,
            })
        }
        leaf => self::leaf(leaf)?,
    })
}

/// A value that is not a container: converting it does not recurse.
#[inline(never)]
fn leaf(raw: RawBsonRef<'_>) -> Result<Bson> {
    Bson::try_from(raw.to_raw_bson())
}
