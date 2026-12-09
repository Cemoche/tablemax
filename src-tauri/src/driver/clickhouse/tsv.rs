//! Streaming decoder of `TabSeparatedWithNamesAndTypes` (Task 5 of the ClickHouse plan,
//! spec §6.2): a line of column names, a line of type names, then one line per row, fields
//! separated by tabs.
//!
//! The bytes come from the server, or from whoever sits on a plain-HTTP connection: every
//! one of them is untrusted. The decoder is a byte state machine fed by chunks cut anywhere
//! (inside an escape sequence, a UTF-8 character, a `\r\n`, a header line); it never holds
//! more than its caps, whatever the response: a field keeps its preview
//! ([`PREVIEW_FIELD_BYTES`], or [`FULL_FIELD_BYTES`] then an error), a row
//! [`MAX_ROW_BYTES`], the header [`MAX_COLUMNS`] columns and [`MAX_HEADER_LINE_BYTES`] per
//! line, the raw end of the body [`EXCEPTION_TAIL_BYTES`]. Each byte is looked at once.
//!
//! Escaping is ClickHouse's: the server writes `\b \f \r \n \t \0 \' \\` and `\N` (`NULL`,
//! only as a whole field). Reading accepts what ClickHouse's own `TabSeparated` reader
//! accepts: also `\a`, `\v`, `\xHH`, and `\c` for any other byte `c` (that byte itself);
//! a `\x` without two hex digits is malformed. `Array`, `Map`, `Tuple`, `Nested` and geo
//! fields are ClickHouse literals with their own quoting (`['a\'b']`) and are kept as sent.
//!
//! A malformed or broken response is an error, never a partial result: rows handed out by
//! [`TsvDecoder::take_rows`] count only once [`TsvDecoder::finish`] returns `Ok`. The error
//! is the server's exception when one is found in the last bytes (an exception the server
//! wrote into the body after rows: tagged block, plain text, or a broken response), else a
//! short message of the decoder's own that never quotes the data.

use crate::driver::ColumnMeta;
use crate::error::{AppError, AppResult, ErrorKind};
use crate::value::{CellValue, MAX_EDIT_BYTES, TEXT_PREVIEW_CHARS};

use super::types::{self, ChType, Seen, parse_type};

/// Most columns a result may have.
pub const MAX_COLUMNS: usize = 10_000;
/// Longest header line (names, then types), raw bytes.
pub const MAX_HEADER_LINE_BYTES: usize = 8 << 20;
/// A column name longer than this many characters is cut and ends with `…`.
pub const MAX_NAME_CHARS: usize = 1_000;
/// Most bytes the cells of one row keep (after previews).
pub const MAX_ROW_BYTES: usize = 32 << 20;
/// Bytes of a field kept in [`Fidelity::Preview`]: `TEXT_PREVIEW_CHARS` characters of any
/// width. The rest is counted, not kept.
pub const PREVIEW_FIELD_BYTES: usize = 4 * TEXT_PREVIEW_CHARS;
/// Largest field read in [`Fidelity::Full`] (`value::MAX_EDIT_BYTES`); larger is `Invalid`.
pub const FULL_FIELD_BYTES: usize = MAX_EDIT_BYTES as usize;
/// The last raw bytes of the body kept to look for the server's exception.
pub const EXCEPTION_TAIL_BYTES: usize = 64 << 10;
/// Longest error message taken from the server's exception text (characters).
pub const MAX_ERROR_CHARS: usize = 2_000;

const ENDED_EARLY: &str = "the server ended the result early";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fidelity {
    /// Each field as its cell's preview (`TEXT_PREVIEW_CHARS` characters, `BYTES_PREVIEW`
    /// bytes), its length counted.
    Preview,
    /// Text and JSON whole (up to [`FULL_FIELD_BYTES`]), bytes as a preview: `query_full`.
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyEnd {
    /// The body ended normally.
    Complete,
    /// The body ended abnormally (connection or chunked encoding cut).
    Broken,
    /// The caller stopped reading (row cap reached, `is_full`).
    Abandoned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Names,
    Types,
    Rows,
}

/// Where the byte state machine is inside an escape sequence or a line end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Esc {
    None,
    /// After `\`.
    Backslash,
    /// After `\x`.
    Hex0,
    /// After `\x` and one hex digit.
    Hex1(u8),
    /// After a raw `\r`: only `\n` may follow (a `\r\n` line end).
    Cr,
}

/// UTF-8 validity of a byte stream, followed across chunks.
#[derive(Debug, Default)]
struct Utf8 {
    /// Continuation bytes still expected.
    need: u8,
    lo: u8,
    hi: u8,
    bad: bool,
}

impl Utf8 {
    fn step(&mut self, b: u8) {
        if self.need == 0 {
            let (need, lo, hi) = match b {
                0x00..=0x7f => return,
                0xc2..=0xdf => (1, 0x80, 0xbf),
                0xe0 => (2, 0xa0, 0xbf),
                0xe1..=0xec | 0xee..=0xef => (2, 0x80, 0xbf),
                0xed => (2, 0x80, 0x9f),
                0xf0 => (3, 0x90, 0xbf),
                0xf1..=0xf3 => (3, 0x80, 0xbf),
                0xf4 => (3, 0x80, 0x8f),
                _ => {
                    self.bad = true;
                    return;
                }
            };
            (self.need, self.lo, self.hi) = (need, lo, hi);
        } else if !(self.lo..=self.hi).contains(&b) {
            self.bad = true;
        } else {
            (self.need, self.lo, self.hi) = (self.need - 1, 0x80, 0xbf);
        }
    }

    fn feed(&mut self, run: &[u8]) {
        let mut i = 0;
        while !self.bad && self.need > 0 && i < run.len() {
            self.step(run[i]);
            i += 1;
        }
        if self.bad || i == run.len() {
            return;
        }
        if let Err(e) = std::str::from_utf8(&run[i..]) {
            match e.error_len() {
                Some(_) => self.bad = true,
                // An incomplete character at the end: continued by the next bytes.
                None => run[i + e.valid_up_to()..]
                    .iter()
                    .for_each(|&b| self.step(b)),
            }
        }
    }

    fn valid(&self) -> bool {
        !self.bad && self.need == 0
    }
}

/// The field being read: its kept start and what is counted of the whole.
#[derive(Debug, Default)]
struct Field {
    kept: Vec<u8>,
    /// Decoded bytes of the whole field.
    len: u64,
    /// UTF-8 characters (bytes that are not continuation bytes).
    chars: u64,
    utf8: Utf8,
    nul: bool,
    /// Raw (escaped) bytes of the field and its first two: `\N` is `NULL`.
    raw_len: u64,
    raw_head: [u8; 2],
}

impl Field {
    fn raw(&mut self, b: &[u8]) {
        let mut i = 0;
        while self.raw_len < 2 && i < b.len() {
            self.raw_head[self.raw_len as usize] = b[i];
            self.raw_len += 1;
            i += 1;
        }
        self.raw_len += (b.len() - i) as u64;
    }

    fn data(&mut self, d: &[u8], keep: usize) {
        self.len += d.len() as u64;
        self.chars += d.iter().filter(|&&b| (b as i8) >= -0x40).count() as u64;
        self.utf8.feed(d);
        self.nul |= d.contains(&0);
        let room = keep.saturating_sub(self.kept.len()).min(d.len());
        self.kept.extend_from_slice(&d[..room]);
    }

    fn is_null(&self) -> bool {
        self.raw_len == 2 && self.raw_head == *b"\\N"
    }

    fn seen(&self) -> Seen<'_> {
        Seen {
            kept: &self.kept,
            len: self.len,
            chars: self.chars,
            utf8: self.utf8.valid(),
            nul: self.nul,
        }
    }

    /// Ready for the next field; a large buffer (a `Full` field) is given back.
    fn reset(&mut self) {
        let mut kept = std::mem::take(&mut self.kept);
        kept.clear();
        if kept.capacity() > PREVIEW_FIELD_BYTES {
            kept = Vec::new();
        }
        *self = Field {
            kept,
            ..Field::default()
        };
    }
}

/// The last [`EXCEPTION_TAIL_BYTES`] raw bytes of the body (a ring).
#[derive(Debug, Default)]
struct Tail {
    buf: Vec<u8>,
    /// Once `buf` is full: the oldest byte, where the next one is written.
    head: usize,
}

impl Tail {
    fn push(&mut self, mut d: &[u8]) {
        const CAP: usize = EXCEPTION_TAIL_BYTES;
        if d.len() >= CAP {
            self.buf.clear();
            self.buf.extend_from_slice(&d[d.len() - CAP..]);
            self.head = 0;
            return;
        }
        if self.buf.len() < CAP {
            let n = (CAP - self.buf.len()).min(d.len());
            self.buf.extend_from_slice(&d[..n]);
            d = &d[n..];
        }
        while !d.is_empty() {
            let n = (CAP - self.head).min(d.len());
            self.buf[self.head..self.head + n].copy_from_slice(&d[..n]);
            self.head = (self.head + n) % CAP;
            d = &d[n..];
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let mut v = self.buf[self.head..].to_vec();
        v.extend_from_slice(&self.buf[..self.head]);
        v
    }
}

#[derive(Debug)]
struct Failure {
    error: AppError,
    /// A malformed response: the server's exception may still be arriving, so the error is
    /// given once the body ends or [`EXCEPTION_TAIL_BYTES`] more bytes came. A cap is given
    /// at once.
    wait: bool,
    /// Bytes received after the failure.
    after: usize,
}

/// Streaming decoder of one `TabSeparatedWithNamesAndTypes` body. See the module comment.
#[derive(Debug)]
pub struct TsvDecoder {
    fidelity: Fidelity,
    max_rows: Option<usize>,
    old_style: bool,
    stage: Stage,
    names: Vec<String>,
    type_names: Vec<String>,
    header_bytes: usize,
    columns: Option<Vec<ColumnMeta>>,
    types: Vec<ChType>,
    esc: Esc,
    field: Field,
    /// Raw bytes of the current line, and whether it has any besides its end.
    line_len: usize,
    line_content: bool,
    row: Vec<CellValue>,
    row_bytes: usize,
    rows: Vec<Vec<CellValue>>,
    rows_bytes: usize,
    /// Complete rows read (the row in progress is `rows_read + 1`).
    rows_read: usize,
    full: bool,
    tail: Tail,
    failure: Option<Failure>,
    #[cfg(test)]
    steps: u64,
}

impl TsvDecoder {
    /// `max_rows`: rows kept; one more complete row makes [`Self::is_full`] true (the
    /// caller then stops reading and finishes with [`BodyEnd::Abandoned`]).
    pub fn new(fidelity: Fidelity, max_rows: Option<usize>) -> Self {
        Self {
            fidelity,
            max_rows,
            old_style: true,
            stage: Stage::Names,
            names: Vec::new(),
            type_names: Vec::new(),
            header_bytes: 0,
            columns: None,
            types: Vec::new(),
            esc: Esc::None,
            field: Field::default(),
            line_len: 0,
            line_content: false,
            row: Vec::new(),
            row_bytes: 0,
            rows: Vec::new(),
            rows_bytes: 0,
            rows_read: 0,
            full: false,
            tail: Tail::default(),
            failure: None,
            #[cfg(test)]
            steps: 0,
        }
    }

    /// Whether a one-column body whose last line reads `Code: <n>. DB::Exception: …
    /// (version …)` is the server's exception (spec §6.2; on by default). Servers that cut
    /// the response after an exception (`BodyEnd::Broken`) or tag it never need it, and a
    /// genuine value of that shape (`SELECT exception FROM system.query_log`) is then read
    /// as data: the session may turn it off for them.
    pub fn set_old_style_exceptions(&mut self, on: bool) {
        self.old_style = on;
    }

    /// Decodes `chunk` (any size, cut anywhere). `Err` at a cap, or for a malformed body
    /// once the server's exception had room to arrive; the decoder then stays failed.
    pub fn push(&mut self, chunk: &[u8]) -> AppResult<()> {
        self.tail.push(chunk);
        let mut i = 0;
        while i < chunk.len() && self.failure.is_none() {
            i += self.step(&chunk[i..]);
        }
        match &mut self.failure {
            None => Ok(()),
            Some(f) => {
                f.after = f.after.saturating_add(chunk.len() - i);
                if f.wait && f.after < EXCEPTION_TAIL_BYTES {
                    Ok(())
                } else {
                    Err(self.failure_error(None))
                }
            }
        }
    }

    /// Names and full type names, once both header lines are read.
    pub fn columns(&self) -> Option<&[ColumnMeta]> {
        self.columns.as_deref()
    }

    /// The complete rows decoded since the last call (call it after each `push`).
    pub fn take_rows(&mut self) -> Vec<Vec<CellValue>> {
        self.rows_bytes = 0;
        std::mem::take(&mut self.rows)
    }

    /// `max_rows` rows were kept and another complete row came.
    pub fn is_full(&self) -> bool {
        self.full
    }

    /// Bytes the decoder holds: the header, the field and row in progress, rows not taken
    /// yet, and the exception tail.
    pub fn buffered_bytes(&self) -> usize {
        self.header_bytes
            + self.field.kept.len()
            + self.row_bytes
            + self.rows_bytes
            + self.tail.buf.len()
    }

    /// Ends the body: the columns and the rows not taken yet, or the error (the server's
    /// exception found in the last bytes, else the decoder's). `exception_tag`: the
    /// `X-ClickHouse-Exception-Tag` response header, when the server sent one.
    pub fn finish(
        self,
        end: BodyEnd,
        exception_tag: Option<&str>,
    ) -> AppResult<(Vec<ColumnMeta>, Vec<Vec<CellValue>>)> {
        let tag = exception_tag.filter(|t| valid_tag(t));
        if self.failure.is_some() {
            return Err(self.failure_error(tag));
        }
        let tail = self.tail.bytes();
        match end {
            BodyEnd::Abandoned => {}
            BodyEnd::Broken => {
                return Err(find_exception(&tail, tag).unwrap_or_else(|| query_error(ENDED_EARLY)));
            }
            BodyEnd::Complete => {
                if self.stage != Stage::Rows {
                    return Err(find_exception(&tail, tag).unwrap_or_else(|| {
                        malformed_error("its header is missing or incomplete")
                    }));
                }
                if self.esc != Esc::None || self.line_len > 0 {
                    return Err(
                        find_exception(&tail, tag).unwrap_or_else(|| query_error(ENDED_EARLY))
                    );
                }
                if let Some(tag) = tag
                    && let Some(e) = tagged(&tail, tag)
                {
                    return Err(e);
                }
                if self.old_style
                    && tag.is_none()
                    && self.types.len() == 1
                    && let Some(e) = old_style_last_line(&tail)
                {
                    return Err(e);
                }
            }
        }
        Ok((self.columns.unwrap_or_default(), self.rows))
    }

    fn failure_error(&self, tag: Option<&str>) -> AppError {
        let Some(f) = &self.failure else {
            return query_error(ENDED_EARLY);
        };
        if f.wait
            && let Some(e) = find_exception(&self.tail.bytes(), tag)
        {
            return e;
        }
        f.error.clone()
    }

    /// Where the decoder is, for a message: never the data itself.
    fn place(&self) -> String {
        match self.stage {
            Stage::Names => "the column names line".into(),
            Stage::Types => "the column types line".into(),
            Stage::Rows => format!("row {}", self.rows_read + 1),
        }
    }

    fn malformed(&mut self, what: &str) {
        let error = malformed_error(&format!("{} {what}", self.place()));
        self.fail(error, true);
    }

    fn limit(&mut self, kind: ErrorKind, message: String) {
        self.fail(AppError::new(kind, message), false);
    }

    /// Stops decoding; what was kept of the rows is let go.
    fn fail(&mut self, error: AppError, wait: bool) {
        self.rows = Vec::new();
        self.rows_bytes = 0;
        self.row = Vec::new();
        self.row_bytes = 0;
        self.field = Field::default();
        self.failure = Some(Failure {
            error,
            wait,
            after: 0,
        });
    }

    /// Bytes of a field kept, and whether it is a literal kept as sent.
    fn field_spec(&self) -> (usize, bool) {
        match self.stage {
            Stage::Names => (4 * MAX_NAME_CHARS, false),
            Stage::Types => (MAX_HEADER_LINE_BYTES, false),
            Stage::Rows => (
                match self.fidelity {
                    Fidelity::Preview => PREVIEW_FIELD_BYTES,
                    Fidelity::Full => FULL_FIELD_BYTES,
                },
                self.types.get(self.row.len()).is_some_and(|t| t.literal),
            ),
        }
    }

    /// Counts `n` raw bytes of the current line; `false` once the header cap is passed.
    fn count_line(&mut self, n: usize) -> bool {
        self.line_len = self.line_len.saturating_add(n);
        if self.stage != Stage::Rows && self.line_len > MAX_HEADER_LINE_BYTES {
            self.limit(
                ErrorKind::Query,
                format!(
                    "the result's column header is longer than {} MiB",
                    MAX_HEADER_LINE_BYTES >> 20
                ),
            );
            return false;
        }
        true
    }

    /// Decoded bytes of the current field.
    fn add(&mut self, d: &[u8]) {
        let (keep, _) = self.field_spec();
        self.field.data(d, keep);
        if self.stage != Stage::Rows {
            return;
        }
        if self.field.len > keep as u64 && self.fidelity == Fidelity::Full {
            self.limit(
                ErrorKind::Invalid,
                format!(
                    "a value of {} is larger than {} MiB",
                    self.place(),
                    FULL_FIELD_BYTES >> 20
                ),
            );
        } else if self.row_bytes + self.field.kept.len() > MAX_ROW_BYTES {
            self.limit(
                ErrorKind::Query,
                format!(
                    "{} of the result is larger than {} MiB",
                    self.place(),
                    MAX_ROW_BYTES >> 20
                ),
            );
        }
    }

    /// Reads from the start of `data` (not empty); returns how many bytes were used.
    fn step(&mut self, data: &[u8]) -> usize {
        #[cfg(test)]
        {
            self.steps += 1;
        }
        let b = data[0];
        match self.esc {
            Esc::None => {
                let n = data
                    .iter()
                    .position(|&c| matches!(c, b'\t' | b'\n' | b'\\' | b'\r'))
                    .unwrap_or(data.len());
                if n > 0 {
                    if self.count_line(n) {
                        self.line_content = true;
                        self.field.raw(&data[..n]);
                        self.add(&data[..n]);
                    }
                    return n;
                }
                if !self.count_line(1) {
                    return 1;
                }
                match b {
                    b'\t' => {
                        self.line_content = true;
                        self.end_field(true);
                    }
                    b'\n' => self.end_line(),
                    b'\r' => self.esc = Esc::Cr,
                    _ => {
                        self.line_content = true;
                        self.field.raw(b"\\");
                        if self.field_spec().1 {
                            self.add(b"\\");
                        }
                        self.esc = Esc::Backslash;
                    }
                }
            }
            Esc::Cr => {
                self.esc = Esc::None;
                if b != b'\n' {
                    self.malformed("has a carriage return outside an escape sequence");
                } else if self.count_line(1) {
                    self.end_line();
                }
            }
            Esc::Backslash => {
                self.esc = Esc::None;
                if !self.count_line(1) {
                    return 1;
                }
                self.field.raw(&[b]);
                if self.field_spec().1 {
                    self.add(&[b]);
                    return 1;
                }
                let d = match b {
                    b'b' => 0x08,
                    b'f' => 0x0c,
                    b'r' => b'\r',
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'0' => 0,
                    b'a' => 0x07,
                    b'v' => 0x0b,
                    b'x' => {
                        self.esc = Esc::Hex0;
                        return 1;
                    }
                    // `\\`, `\'`, and `\c` for any other byte (`\N` inside a field): itself.
                    other => other,
                };
                self.add(&[d]);
            }
            Esc::Hex0 | Esc::Hex1(_) => {
                let prev = self.esc;
                self.esc = Esc::None;
                if !self.count_line(1) {
                    return 1;
                }
                let Some(v) = (b as char).to_digit(16).map(|v| v as u8) else {
                    self.malformed("has a \\x escape without two hex digits");
                    return 1;
                };
                self.field.raw(&[b]);
                match prev {
                    Esc::Hex1(hi) => self.add(&[(hi << 4) | v]),
                    _ => self.esc = Esc::Hex1(v),
                }
            }
        }
        1
    }

    fn end_field(&mut self, at_tab: bool) {
        match self.stage {
            Stage::Names => {
                if !self.field.utf8.valid() {
                    let i = self.names.len() + 1;
                    self.malformed(&format!("has a name that is not valid UTF-8 (column {i})"));
                    return;
                }
                let name = cut_name(&self.field);
                self.header_bytes += name.len();
                self.names.push(name);
                if self.names.len() > MAX_COLUMNS {
                    self.limit(
                        ErrorKind::Query,
                        format!("the result has more than {MAX_COLUMNS} columns"),
                    );
                    return;
                }
            }
            Stage::Types => {
                if self.type_names.len() >= self.names.len() {
                    self.malformed("has more types than there are column names");
                    return;
                }
                let Some(t) = std::str::from_utf8(&self.field.kept)
                    .ok()
                    .filter(|_| self.field.utf8.valid())
                else {
                    let i = self.type_names.len() + 1;
                    self.malformed(&format!("has a type that is not valid UTF-8 (column {i})"));
                    return;
                };
                self.header_bytes += t.len();
                self.type_names.push(t.to_string());
            }
            Stage::Rows => {
                let i = self.row.len();
                let Some(ty) = self.types.get(i) else {
                    let n = self.types.len();
                    self.malformed(&format!("has more than {n} fields"));
                    return;
                };
                let cell = if self.field.is_null() {
                    CellValue::Null
                } else {
                    types::cell(ty, &self.field.seen(), self.fidelity == Fidelity::Full)
                };
                self.row_bytes += self.field.kept.len();
                self.row.push(cell);
                if at_tab && self.row.len() >= self.types.len() {
                    let n = self.types.len();
                    self.malformed(&format!("has more than {n} fields"));
                    return;
                }
            }
        }
        self.field.reset();
    }

    fn end_line(&mut self) {
        match self.stage {
            Stage::Names => {
                self.end_field(false);
                if self.failure.is_some() {
                    return;
                }
                self.stage = Stage::Types;
            }
            Stage::Types => {
                self.end_field(false);
                if self.failure.is_some() {
                    return;
                }
                if self.type_names.len() != self.names.len() {
                    let (n, t) = (self.names.len(), self.type_names.len());
                    self.malformed(&format!("has {t} types for {n} column names"));
                    return;
                }
                self.types = self.type_names.iter().map(|t| parse_type(t)).collect();
                self.columns = Some(
                    std::mem::take(&mut self.names)
                        .into_iter()
                        .zip(std::mem::take(&mut self.type_names))
                        .map(|(name, type_name)| ColumnMeta { name, type_name })
                        .collect(),
                );
                self.stage = Stage::Rows;
            }
            Stage::Rows => {
                let n = self.types.len();
                // A blank line between sections (`WITH TOTALS`, extremes) is not a row of
                // several columns.
                if !self.line_content && n > 1 {
                    self.line_len = 0;
                    return;
                }
                self.end_field(false);
                if self.failure.is_some() {
                    return;
                }
                if self.row.len() != n {
                    let got = self.row.len();
                    self.malformed(&format!("has {got} fields, expected {n}"));
                    return;
                }
                let row = std::mem::take(&mut self.row);
                self.rows_read += 1;
                if self.max_rows.is_some_and(|m| self.rows_read > m) {
                    self.full = true;
                } else {
                    self.rows_bytes += self.row_bytes;
                    self.rows.push(row);
                }
                self.row_bytes = 0;
            }
        }
        self.line_len = 0;
        self.line_content = false;
    }
}

/// The name a field holds, cut to [`MAX_NAME_CHARS`] characters (then `…`).
fn cut_name(f: &Field) -> String {
    let kept = match std::str::from_utf8(&f.kept) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&f.kept[..e.valid_up_to()]).unwrap_or_default(),
    };
    if f.chars as usize <= MAX_NAME_CHARS && f.len == f.kept.len() as u64 {
        return kept.to_string();
    }
    let end = kept
        .char_indices()
        .nth(MAX_NAME_CHARS)
        .map_or(kept.len(), |(i, _)| i);
    format!("{}…", &kept[..end])
}

fn query_error(message: &str) -> AppError {
    AppError::new(ErrorKind::Query, message)
}

fn malformed_error(what: &str) -> AppError {
    AppError::new(
        ErrorKind::Query,
        format!("the server's result is malformed: {what}"),
    )
}

/// The `ErrorKind` of a ClickHouse exception code (spec §6.9).
pub fn exception_kind(code: Option<u32>) -> ErrorKind {
    match code {
        Some(192 | 193 | 194 | 516) => ErrorKind::Auth,
        Some(394) => ErrorKind::Cancelled,
        Some(372) => ErrorKind::ConnectionLost,
        _ => ErrorKind::Query,
    }
}

/// The server's exception in the last bytes of a body: the block framed by `__exception__`
/// and `tag` when a tag is given and found, else the last `Code: <n>. DB::…Exception…`
/// text. The message keeps `Code: <n>. DB::Exception: <text>`, without the stack trace or
/// the `(version …)` suffix, at most [`MAX_ERROR_CHARS`] characters; the kind follows the
/// code (spec §6.9).
pub fn find_exception(tail: &[u8], tag: Option<&str>) -> Option<AppError> {
    if let Some(tag) = tag.filter(|t| valid_tag(t))
        && let Some(e) = tagged(tail, tag)
    {
        return Some(e);
    }
    let at = rfind_code(tail, false)?;
    Some(exception_error(&tail[at..], false))
}

/// An exception tag as the server makes them (16 random letters); anything else is ignored.
fn valid_tag(t: &str) -> bool {
    (1..=64).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// `\r\n__exception__\r\n<tag>\r\n<message>\r\n<length> <tag>\r\n__exception__\r\n`.
fn tagged(tail: &[u8], tag: &str) -> Option<AppError> {
    const MARK: &[u8] = b"__exception__";
    let mut end = tail.len();
    while let Some(at) = rfind(&tail[..end], MARK) {
        if let Some(rest) = after_tag_line(&tail[at + MARK.len()..], tag.as_bytes()) {
            let closing: Vec<u8> = [b" ", tag.as_bytes()].concat();
            let msg = match find(rest, &closing) {
                Some(p) => {
                    let line = rest[..p].iter().rposition(|&b| b == b'\n').unwrap_or(0);
                    &rest[..line]
                }
                None => rest,
            };
            return Some(exception_error(msg, true));
        }
        end = at;
    }
    None
}

/// `rest` after `[\r]\n<tag>[\r]\n`, if `d` starts so.
fn after_tag_line<'a>(d: &'a [u8], tag: &[u8]) -> Option<&'a [u8]> {
    let d = d.strip_prefix(b"\r").unwrap_or(d).strip_prefix(b"\n")?;
    let d = d.strip_prefix(tag)?;
    let d = d.strip_prefix(b"\r").unwrap_or(d);
    d.strip_prefix(b"\n")
}

/// A last line `… (version …)` after a `Code: <n>. DB::…Exception` line: the exception an
/// older server appended to a body it then ended normally.
fn old_style_last_line(tail: &[u8]) -> Option<AppError> {
    let mut t = tail;
    while let Some(r) = t.strip_suffix(b"\n") {
        t = r.strip_suffix(b"\r").unwrap_or(r);
    }
    let last = &t[t.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1)..];
    if !last.ends_with(b")") || find(last, b" (version ").is_none() {
        return None;
    }
    let at = rfind_code(t, true)?;
    Some(exception_error(&t[at..], false))
}

/// The last `Code: <digits>. DB::<Name>Exception` in `d` (at a line start when `line_start`).
fn rfind_code(d: &[u8], line_start: bool) -> Option<usize> {
    let mut end = d.len();
    while let Some(at) = rfind(&d[..end], b"Code: ") {
        if (!line_start || at == 0 || d[at - 1] == b'\n') && is_code_at(&d[at..]) {
            return Some(at);
        }
        end = at;
    }
    None
}

fn is_code_at(d: &[u8]) -> bool {
    let rest = &d[b"Code: ".len()..];
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 10 {
        return false;
    }
    let Some(rest) = rest[digits..].strip_prefix(b". DB::") else {
        return false;
    };
    let name = rest
        .iter()
        .take_while(|b| b.is_ascii_alphanumeric())
        .count();
    rest[..name].ends_with(b"Exception")
}

/// The error of an exception text starting with `Code: <n>.` (or any text, in a tagged
/// block). `exact`: `text` is the whole message (a tagged block); else it ends at the
/// `(version …)` suffix or the line.
fn exception_error(text: &[u8], exact: bool) -> AppError {
    let s = String::from_utf8_lossy(text);
    let mut m = s.trim_start();
    let code = m
        .strip_prefix("Code: ")
        .map(|r| r.bytes().take_while(u8::is_ascii_digit).count())
        .and_then(|n| m["Code: ".len().."Code: ".len() + n].parse::<u32>().ok());
    if let Some(p) = m.find("Stack trace") {
        m = &m[..p];
    }
    if let Some(p) = m.find(" (version ") {
        m = &m[..p];
    } else if !exact && let Some(p) = m.find('\n') {
        m = &m[..p];
    }
    let m = m.trim_end_matches(|c: char| c.is_whitespace() || c == ',' || c == ':');
    let mut message: String = m
        .chars()
        .take(MAX_ERROR_CHARS)
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .collect();
    if m.chars().nth(MAX_ERROR_CHARS).is_some() {
        message.push('…');
    }
    if message.is_empty() {
        message = "the server reported an error without a message".into();
    }
    AppError::new(exception_kind(code), message)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(hay.len());
    }
    hay.windows(needle.len()).rposition(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{BYTES_PREVIEW, TEXT_PREVIEW_CHARS, bytes_value};

    type Outcome = Result<(Vec<ColumnMeta>, Vec<Vec<CellValue>>), (ErrorKind, String)>;

    fn err(e: AppError) -> (ErrorKind, String) {
        (e.kind, e.message)
    }

    /// Decodes `pieces` as a caller would: push, take the rows, finish.
    fn decode_pieces<'a>(
        mut d: TsvDecoder,
        pieces: impl IntoIterator<Item = &'a [u8]>,
        end: BodyEnd,
        tag: Option<&str>,
    ) -> Outcome {
        let mut rows = Vec::new();
        for p in pieces {
            d.push(p).map_err(err)?;
            rows.extend(d.take_rows());
        }
        let (cols, rest) = d.finish(end, tag).map_err(err)?;
        rows.extend(rest);
        Ok((cols, rows))
    }

    fn preview() -> TsvDecoder {
        TsvDecoder::new(Fidelity::Preview, None)
    }

    fn decode(body: &[u8]) -> Outcome {
        decode_pieces(preview(), [body], BodyEnd::Complete, None)
    }

    fn decode_end(body: &[u8], end: BodyEnd, tag: Option<&str>) -> Outcome {
        decode_pieces(preview(), [body], end, tag)
    }

    fn rows_of(body: &[u8]) -> Vec<Vec<CellValue>> {
        decode(body).expect("decodes").1
    }

    fn text(s: &str) -> CellValue {
        CellValue::Text(s.into())
    }

    /// What ClickHouse writes for a string field in `TabSeparated`.
    fn esc(v: &[u8]) -> Vec<u8> {
        let mut o = Vec::new();
        for &b in v {
            match b {
                0x08 => o.extend_from_slice(b"\\b"),
                0x0c => o.extend_from_slice(b"\\f"),
                b'\r' => o.extend_from_slice(b"\\r"),
                b'\n' => o.extend_from_slice(b"\\n"),
                b'\t' => o.extend_from_slice(b"\\t"),
                0 => o.extend_from_slice(b"\\0"),
                b'\'' => o.extend_from_slice(b"\\'"),
                b'\\' => o.extend_from_slice(b"\\\\"),
                _ => o.push(b),
            }
        }
        o
    }

    /// A body: names and types escaped, rows given as already escaped fields.
    fn tsv(names: &[&str], types: &[&str], rows: &[Vec<Vec<u8>>]) -> Vec<u8> {
        let line = |fields: Vec<Vec<u8>>| {
            let mut l = fields.join(&b'\t');
            l.push(b'\n');
            l
        };
        let mut b = line(names.iter().map(|n| esc(n.as_bytes())).collect());
        b.extend(line(types.iter().map(|t| esc(t.as_bytes())).collect()));
        for r in rows {
            b.extend(line(r.clone()));
        }
        b
    }

    fn row(fields: &[&[u8]]) -> Vec<Vec<u8>> {
        fields.iter().map(|f| f.to_vec()).collect()
    }

    fn meta(name: &str, type_name: &str) -> ColumnMeta {
        ColumnMeta {
            name: name.into(),
            type_name: type_name.into(),
        }
    }

    #[test]
    fn header_and_rows_decode() {
        let (cols, rows) = decode(b"id\tname\nUInt32\tString\n1\talice\n2\tbob\n").unwrap();
        assert_eq!(cols, vec![meta("id", "UInt32"), meta("name", "String")]);
        assert_eq!(
            rows,
            vec![
                vec![CellValue::Int(1), text("alice")],
                vec![CellValue::Int(2), text("bob")]
            ]
        );
        // No rows: still the columns.
        assert_eq!(
            decode(b"x\nString\n").unwrap(),
            (vec![meta("x", "String")], vec![])
        );
        // Columns are known as soon as the header is read.
        let mut d = preview();
        d.push(b"a\nUIn").unwrap();
        assert!(d.columns().is_none());
        d.push(b"t8\n").unwrap();
        assert_eq!(d.columns(), Some(&[meta("a", "UInt8")][..]));
    }

    #[test]
    fn escapes_decode() {
        let rows = rows_of(b"s\nString\n\\b\\f\\r\\n\\t\\0\\'\\\\\n");
        assert_eq!(rows, vec![vec![text("\u{8}\u{c}\r\n\t\0'\\")]]);
        // What ClickHouse's reader also accepts: `\a`, `\v`, `\xHH`, `\c` = c.
        let rows = rows_of(b"s\nString\n\\a\\v\\x41\\x7e\\q\\\"\\/\\N!\n");
        assert_eq!(rows, vec![vec![text("\u{7}\u{b}A~q\"/N!")]]);
        // `\xff` makes the bytes non UTF-8: a binary cell, every byte counted.
        assert_eq!(
            rows_of(b"s\nString\nok\\xff\n"),
            vec![vec![CellValue::Bytes {
                len: 3,
                hex_preview: "6f6bff".into()
            }]]
        );
        // A `\x` without two hex digits is malformed.
        for bad in [&b"s\nString\n\\xg1\n"[..], b"s\nString\n\\x4\n"] {
            let (kind, msg) = decode(bad).unwrap_err();
            assert_eq!(kind, ErrorKind::Query);
            assert!(msg.contains("row 1") && msg.contains("\\x"), "{msg}");
        }
    }

    #[test]
    fn null_is_not_backslash_n_text() {
        let body = b"n\tt\nNullable(String)\tString\n\\N\t\\\\N\n\\\\N\t\\N\na\\Nb\t\\N\\N\n";
        assert_eq!(
            rows_of(body),
            vec![
                vec![CellValue::Null, text("\\N")],
                // `\N` is NULL only as a whole field; a non-nullable column shows it as
                // NULL too (the server never writes it there).
                vec![text("\\N"), CellValue::Null],
                vec![text("aNb"), text("NN")],
            ]
        );
        assert_eq!(
            rows_of(b"x\tl\nNullable(UInt64)\tArray(String)\n\\N\t['\\\\N']\n"),
            vec![vec![CellValue::Null, text("['\\\\N']")]]
        );
    }

    /// One case per row of the spec's table (§6.3): type, field as the server writes it,
    /// cell.
    fn every_type_cases() -> Vec<(&'static str, Vec<u8>, CellValue)> {
        let big = |s: &str| CellValue::BigInt(s.into());
        let binary16: [u8; 16] = [
            0xff, 0x00, 0x01, b'\t', b'\n', b'\\', 0x80, 0x7f, 0, 0, 0xfe, 3, 4, 5, 6, 0,
        ];
        vec![
            (
                "UInt64",
                b"18446744073709551615".to_vec(),
                big("18446744073709551615"),
            ),
            (
                "Int128",
                b"-170141183460469231731687303715884105728".to_vec(),
                big("-170141183460469231731687303715884105728"),
            ),
            (
                "UInt256",
                b"115792089237316195423570985008687907853269984665640564039457584007913129639935"
                    .to_vec(),
                big(
                    "115792089237316195423570985008687907853269984665640564039457584007913129639935",
                ),
            ),
            ("Int32", b"-42".to_vec(), CellValue::Int(-42)),
            (
                "UInt64",
                b"9007199254740991".to_vec(),
                CellValue::Int(9_007_199_254_740_991),
            ),
            (
                "Decimal(38, 10)",
                b"1234567890123456789012345678.0123456789".to_vec(),
                CellValue::Decimal("1234567890123456789012345678.0123456789".into()),
            ),
            ("Float64", b"nan".to_vec(), text("NaN")),
            ("Float32", b"inf".to_vec(), text("Infinity")),
            ("Float64", b"-inf".to_vec(), text("-Infinity")),
            ("Float64", b"0.1".to_vec(), CellValue::Float(0.1)),
            ("BFloat16", b"1.5".to_vec(), CellValue::Float(1.5)),
            ("Bool", b"true".to_vec(), CellValue::Bool(true)),
            ("FixedString(4)", b"ab\\0\\0".to_vec(), text("ab")),
            (
                "FixedString(16)",
                esc(&binary16),
                CellValue::Bytes {
                    len: 16,
                    hex_preview: "ff0001090a5c807f0000fe0304050600".into(),
                },
            ),
            (
                "String",
                b"\xff\\0".to_vec(),
                CellValue::Bytes {
                    len: 2,
                    hex_preview: "ff00".into(),
                },
            ),
            ("String", "naïve 🦀".as_bytes().to_vec(), text("naïve 🦀")),
            (
                "Date32",
                b"1900-01-01".to_vec(),
                CellValue::Temporal("1900-01-01".into()),
            ),
            (
                "DateTime64(9)",
                b"2026-12-08 10:30:00.123456789".to_vec(),
                CellValue::Temporal("2026-12-08 10:30:00.123456789".into()),
            ),
            (
                "DateTime('Asia/Tokyo')",
                b"2026-12-08 19:30:00".to_vec(),
                CellValue::Temporal("2026-12-08 19:30:00".into()),
            ),
            (
                "Time64(3)",
                b"12:00:00.000".to_vec(),
                CellValue::Temporal("12:00:00.000".into()),
            ),
            (
                "UUID",
                b"61f0c404-5cb3-11e7-907b-a6006ad3dba0".to_vec(),
                text("61f0c404-5cb3-11e7-907b-a6006ad3dba0"),
            ),
            ("IPv4", b"127.0.0.1".to_vec(), text("127.0.0.1")),
            ("IPv6", b"2001:db8::1".to_vec(), text("2001:db8::1")),
            ("Enum8('a' = 1, 'b\\'' = 2)", b"b\\'".to_vec(), text("b'")),
            (
                "JSON",
                b"{\"a\":\"x\\\\ty\"}".to_vec(),
                CellValue::Json("{\"a\":\"x\\ty\"}".into()),
            ),
            (
                "Array(Nullable(String))",
                b"[NULL,'a']".to_vec(),
                text("[NULL,'a']"),
            ),
            (
                "Array(String)",
                br"['it\'s','a\\b','t\tx']".to_vec(),
                text(r"['it\'s','a\\b','t\tx']"),
            ),
            ("Map(String, UInt8)", b"{'a':1}".to_vec(), text("{'a':1}")),
            (
                "Tuple(a Int32, b String)",
                b"(1,'x')".to_vec(),
                text("(1,'x')"),
            ),
            ("Point", b"(1,2)".to_vec(), text("(1,2)")),
            ("Variant(String, UInt64)", b"v\\tx".to_vec(), text("v\tx")),
            ("Dynamic", b"42".to_vec(), text("42")),
            ("IntervalSecond", b"5".to_vec(), text("5")),
            (
                "LowCardinality(Nullable(String))",
                b"\\N".to_vec(),
                CellValue::Null,
            ),
            ("LowCardinality(String)", b"lc".to_vec(), text("lc")),
            ("Nullable(Decimal(18, 4))", b"\\N".to_vec(), CellValue::Null),
            ("Nullable(Nothing)", b"\\N".to_vec(), CellValue::Null),
            (
                "SimpleAggregateFunction(sum, UInt64)",
                b"9007199254740993".to_vec(),
                big("9007199254740993"),
            ),
            (
                "AggregateFunction(uniq, UInt64)",
                esc(&[1, 2, 0, 0xff]),
                CellValue::Bytes {
                    len: 4,
                    hex_preview: "010200ff".into(),
                },
            ),
            ("SomeFutureType(7)", b"x\\ty".to_vec(), text("x\ty")),
        ]
    }

    fn every_type_body() -> Vec<u8> {
        let cases = every_type_cases();
        let names: Vec<String> = (0..cases.len()).map(|i| format!("c{i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let types: Vec<&str> = cases.iter().map(|c| c.0).collect();
        let fields: Vec<Vec<u8>> = cases.iter().map(|c| c.1.clone()).collect();
        tsv(&names, &types, &[fields])
    }

    #[test]
    fn every_type_maps_to_a_cell() {
        let cases = every_type_cases();
        let (cols, rows) = decode(&every_type_body()).unwrap();
        assert_eq!(rows.len(), 1);
        for (i, (ty, _, want)) in cases.iter().enumerate() {
            assert_eq!(cols[i].type_name, *ty, "column {i}");
            assert_eq!(rows[0][i], *want, "column {i}: {ty}");
        }
    }

    /// Splits `body` before each offset of `cuts` (sorted, deduplicated by the caller).
    fn pieces<'a>(body: &'a [u8], cuts: &[usize]) -> Vec<&'a [u8]> {
        let mut out = Vec::new();
        let mut at = 0;
        for &c in cuts {
            out.push(&body[at..c]);
            at = c;
        }
        out.push(&body[at..]);
        out
    }

    #[test]
    fn split_chunks_anywhere() {
        let bodies = [
            every_type_body(),
            b"s\tn\r\nString\tNullable(UInt8)\r\n\\b\\f\\r\\n\\t\\0\\'\\\\\t\\N\r\n\xc3\xa9\xe6\x97\xa5\xf0\x9f\xa6\x80\\x41\t7\r\n"
                .to_vec(),
        ];
        for body in &bodies {
            let whole = decode(body).unwrap();
            assert_eq!(
                decode_pieces(preview(), body.chunks(1), BodyEnd::Complete, None),
                Ok(whole.clone())
            );
            // Every single cut: inside escapes, characters, `\r\n` and the header lines.
            for k in 0..=body.len() {
                let got = decode_pieces(preview(), pieces(body, &[k]), BodyEnd::Complete, None);
                assert_eq!(got, Ok(whole.clone()), "cut at {k}");
            }
        }
    }

    /// SplitMix64: the same sequence everywhere for a seed.
    struct Rng(u64);

    impl Rng {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next_u64() % n as u64) as usize
        }
        fn chance(&mut self, num: usize, den: usize) -> bool {
            self.below(den) < num
        }
    }

    const PIECES: &[&[u8]] = &[
        b"a",
        b"Z",
        b"0",
        b" ",
        b"N",
        b"\\N",
        b"\t",
        b"\n",
        b"\r",
        b"\r\n",
        b"\\",
        b"'",
        b"\0",
        b"\x08",
        b"\x0c",
        b"`",
        b"\"",
        b"[",
        b"]",
        "é".as_bytes(),
        "日本".as_bytes(),
        "🦀".as_bytes(),
        b"\xff",
        b"\xc3",
        b"\xe6\x97",
        b"\xed\xa0\x80",
    ];

    fn gen_bytes(rng: &mut Rng, utf8_only: bool) -> Vec<u8> {
        loop {
            let n = rng.below(7);
            let v: Vec<u8> = (0..n)
                .flat_map(|_| PIECES[rng.below(PIECES.len())].to_vec())
                .collect();
            if !utf8_only || std::str::from_utf8(&v).is_ok() {
                return v;
            }
        }
    }

    /// What ClickHouse writes for a string inside a literal (`'…'`).
    fn quoted(v: &[u8]) -> Vec<u8> {
        let mut o = vec![b'\''];
        o.extend(esc(v));
        o.push(b'\'');
        o
    }

    fn string_cell(v: &[u8]) -> CellValue {
        match std::str::from_utf8(v) {
            Ok(s) => text(s),
            Err(_) => bytes_value(v),
        }
    }

    const GEN_TYPES: &[&str] = &[
        "String",
        "Nullable(String)",
        "LowCardinality(Nullable(String))",
        "UInt64",
        "Int8",
        "Array(String)",
        "Bool",
        "FixedString(3)",
        "Float64",
        "Decimal(10, 2)",
        "DateTime64(3, 'UTC')",
        "AggregateFunction(uniq, UInt64)",
        "Variant(String, UInt64)",
    ];

    /// A field of type `ty` and, when the model knows it, the cell it must give.
    fn gen_field(rng: &mut Rng, ty: &str) -> (Vec<u8>, Option<CellValue>) {
        let nullable = ty.contains("Nullable");
        if nullable && rng.chance(1, 5) {
            return (b"\\N".to_vec(), Some(CellValue::Null));
        }
        match ty {
            "String" | "Nullable(String)" | "LowCardinality(Nullable(String))" => {
                let v = if rng.chance(1, 8) {
                    b"\\N".to_vec()
                } else {
                    gen_bytes(rng, false)
                };
                (esc(&v), Some(string_cell(&v)))
            }
            "UInt64" => {
                let n = rng.next_u64() >> rng.below(64);
                let want = if n > crate::value::JS_MAX_SAFE_INTEGER {
                    CellValue::BigInt(n.to_string())
                } else {
                    CellValue::Int(n as i64)
                };
                (n.to_string().into_bytes(), Some(want))
            }
            "Int8" => {
                let n = rng.next_u64() as i8;
                (n.to_string().into_bytes(), Some(CellValue::Int(n.into())))
            }
            "Array(String)" => {
                let items: Vec<Vec<u8>> = (0..rng.below(4))
                    .map(|_| quoted(&gen_bytes(rng, false)))
                    .collect();
                let mut lit = vec![b'['];
                lit.extend(items.join(&b','));
                lit.push(b']');
                let want = string_cell(&lit);
                (lit, Some(want))
            }
            "Bool" => {
                let b = rng.chance(1, 2);
                (b.to_string().into_bytes(), Some(CellValue::Bool(b)))
            }
            "FixedString(3)" => {
                let v: Vec<u8> = (0..3)
                    .map(|_| [b'a', 0, 0xff, b'\t', b'\\'][rng.below(5)])
                    .collect();
                (esc(&v), None)
            }
            "Float64" => {
                let f = ["0.5", "nan", "-inf", "1e-7", "-0", "inf"][rng.below(6)];
                (f.as_bytes().to_vec(), None)
            }
            "Decimal(10, 2)" => (
                ["123.45", "-0.01", "0"][rng.below(3)].as_bytes().to_vec(),
                None,
            ),
            "DateTime64(3, 'UTC')" => (b"2026-12-08 10:30:00.123".to_vec(), None),
            _ => (esc(&gen_bytes(rng, false)), None),
        }
    }

    /// What a generated body must give.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Expect {
        /// The modelled rows.
        Rows,
        Error,
        /// Damaged at random: it may still be a valid body (cut at a line end, a stray `\`
        /// that makes a valid escape…).
        Any,
    }

    /// A body, the rows the model expects (`None` where it does not model a column), and
    /// what it must give.
    fn gen_body(rng: &mut Rng) -> (Vec<u8>, Vec<Vec<Option<CellValue>>>, Expect) {
        let ncols = 1 + rng.below(4);
        let types: Vec<&str> = (0..ncols)
            .map(|_| GEN_TYPES[rng.below(GEN_TYPES.len())])
            .collect();
        let names: Vec<Vec<u8>> = (0..ncols).map(|_| gen_bytes(rng, true)).collect();
        let crlf = rng.chance(1, 6);
        let nl: &[u8] = if crlf { b"\r\n" } else { b"\n" };
        let mut body = names
            .iter()
            .map(|n| esc(n))
            .collect::<Vec<_>>()
            .join(&b'\t');
        body.extend_from_slice(nl);
        body.extend(
            types
                .iter()
                .map(|t| esc(t.as_bytes()))
                .collect::<Vec<_>>()
                .join(&b'\t'),
        );
        body.extend_from_slice(nl);
        let mut want = Vec::new();
        for _ in 0..rng.below(12) {
            let (fields, cells): (Vec<_>, Vec<_>) = types.iter().map(|t| gen_field(rng, t)).unzip();
            // One empty field is a blank line: a row only for a single column.
            if ncols > 1 || !fields[0].is_empty() {
                want.push(cells);
            } else {
                want.push(vec![None]);
            }
            body.extend(fields.join(&b'\t'));
            body.extend_from_slice(nl);
        }
        let mut expect = Expect::Rows;
        match rng.below(8) {
            0 => {
                // Cut anywhere.
                let at = rng.below(body.len() + 1);
                body.truncate(at);
                expect = Expect::Any;
            }
            1 => {
                // A stray structural byte.
                let at = rng.below(body.len() + 1);
                body.insert(at, [b'\t', b'\r', b'\\', b'\n'][rng.below(4)]);
                expect = Expect::Any;
            }
            2 => {
                body.extend_from_slice(
                    b"Code: 241. DB::Exception: Memory limit (total) exceeded. (MEMORY_LIMIT_EXCEEDED) (version 24.3.1.1)\n",
                );
                expect = Expect::Error;
            }
            _ => {}
        }
        (body, want, expect)
    }

    /// Random chunk boundaries: one byte, tiny, small, or a few random cuts.
    fn gen_cuts(rng: &mut Rng, len: usize) -> Vec<usize> {
        let mut cuts = Vec::new();
        match rng.below(4) {
            0 => cuts.extend(1..len),
            1 | 2 => {
                let max = if rng.chance(1, 2) { 3 } else { 17 };
                let mut at = 0;
                loop {
                    at += 1 + rng.below(max);
                    if at >= len {
                        break;
                    }
                    cuts.push(at);
                }
            }
            _ => {
                cuts = (0..rng.below(6)).map(|_| rng.below(len + 1)).collect();
                cuts.sort_unstable();
                cuts.dedup();
            }
        }
        cuts
    }

    #[test]
    fn any_chunking_gives_the_same_result() {
        let mut checked_rows = 0;
        for seed in 0..300u64 {
            let mut rng = Rng(seed);
            let (body, want, expect) = gen_body(&mut rng);
            let end = if rng.chance(1, 10) {
                BodyEnd::Broken
            } else {
                BodyEnd::Complete
            };
            let whole = decode_end(&body, end, None);
            for _ in 0..6 {
                let cuts = gen_cuts(&mut rng, body.len());
                let got = decode_pieces(preview(), pieces(&body, &cuts), end, None);
                assert_eq!(got, whole, "seed {seed}, cuts {cuts:?}");
            }
            if end == BodyEnd::Broken || expect == Expect::Error {
                assert!(
                    whole.is_err(),
                    "seed {seed}: a broken or malformed body is an error"
                );
                continue;
            }
            if expect == Expect::Any {
                continue;
            }
            let (_, rows) = whole.unwrap_or_else(|e| panic!("seed {seed}: {e:?}"));
            assert_eq!(rows.len(), want.len(), "seed {seed}");
            for (r, (got, want)) in rows.iter().zip(&want).enumerate() {
                for (c, want) in want.iter().enumerate() {
                    if let Some(want) = want {
                        assert_eq!(&got[c], want, "seed {seed}, row {r}, column {c}");
                        checked_rows += 1;
                    }
                }
            }
        }
        assert!(
            checked_rows > 500,
            "the model checked too few cells: {checked_rows}"
        );
    }

    #[test]
    fn huge_field_keeps_a_preview_only() {
        let mut d = preview();
        d.push(b"big\tn\nString\tUInt8\n").unwrap();
        let chunk = "é".repeat(32 * 1024); // 64 KiB
        for _ in 0..1024 {
            d.push(chunk.as_bytes()).unwrap();
            assert!(d.buffered_bytes() <= 1 << 20, "{}", d.buffered_bytes());
            assert!(d.take_rows().is_empty());
        }
        d.push(b"\t7\n").unwrap();
        let rows = d.take_rows();
        let CellValue::LongText { preview: shown, len } = &rows[0][0] else {
            panic!("not long text: {:?}", rows[0][0]);
        };
        assert_eq!(*len, 32 * 1024 * 1024);
        assert_eq!(shown.chars().count(), TEXT_PREVIEW_CHARS);
        assert!(shown.chars().all(|c| c == 'é'));
        assert_eq!(rows[0][1], CellValue::Int(7));
        assert!(d.finish(BodyEnd::Complete, None).unwrap().1.is_empty());

        // A huge binary value: its length and a preview of its start.
        let mut d = preview();
        d.push(b"b\nString\n\\xff").unwrap();
        let chunk = vec![b'z'; 64 * 1024];
        for _ in 0..32 {
            d.push(&chunk).unwrap();
            assert!(d.buffered_bytes() <= 1 << 20);
        }
        d.push(b"\n").unwrap();
        let (_, rows) = d.finish(BodyEnd::Complete, None).unwrap();
        assert_eq!(
            rows[0][0],
            CellValue::Bytes {
                len: 1 + 2 * 1024 * 1024,
                hex_preview: format!("ff{}", "7a".repeat(BYTES_PREVIEW - 1)),
            }
        );
    }

    #[test]
    fn full_fidelity_keeps_text_whole_up_to_its_cap() {
        let long = "x".repeat(TEXT_PREVIEW_CHARS * 3);
        let body = tsv(
            &["t", "j", "b"],
            &["String", "JSON", "String"],
            &[row(&[
                long.as_bytes(),
                format!("\"{long}\"").as_bytes(),
                &[0xff; 200],
            ])],
        );
        let full = decode_pieces(
            TsvDecoder::new(Fidelity::Full, None),
            [&body[..]],
            BodyEnd::Complete,
            None,
        )
        .unwrap()
        .1;
        assert_eq!(full[0][0], CellValue::Text(long.clone()));
        assert_eq!(full[0][1], CellValue::Json(format!("\"{long}\"")));
        // Bytes stay a preview.
        assert!(
            matches!(&full[0][2], CellValue::Bytes { len: 200, hex_preview } if hex_preview.len() == 2 * BYTES_PREVIEW)
        );
        let cut = rows_of(&body);
        assert!(
            matches!(&cut[0][0], CellValue::LongText { len, .. } if *len == long.len() as u64)
        );

        // Above the cap of a whole value: refused, not buffered.
        let mut d = TsvDecoder::new(Fidelity::Full, None);
        d.push(b"t\nString\n").unwrap();
        let chunk = vec![b'a'; 1 << 20];
        let mut refused = None;
        for _ in 0..(FULL_FIELD_BYTES >> 20) + 2 {
            if let Err(e) = d.push(&chunk) {
                refused = Some(e);
                break;
            }
        }
        let e = refused.expect("refused above the cap");
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(
            e.message.contains("row 1") && e.message.contains("16 MiB"),
            "{}",
            e.message
        );
        // What the value kept is let go at once.
        assert!(d.buffered_bytes() <= EXCEPTION_TAIL_BYTES + 64, "{}", d.buffered_bytes());
        assert!(d.push(b"\n").is_err(), "stays failed");
    }

    #[test]
    fn row_size_is_capped() {
        // Full fidelity: three values of 11 MiB are one row of 33 MiB.
        let mut d = TsvDecoder::new(Fidelity::Full, None);
        d.push(b"a\tb\tc\nString\tString\tString\n").unwrap();
        let value = vec![b'v'; 11 << 20];
        let mut result = Ok(());
        for sep in [&b"\t"[..], b"\t", b"\n"] {
            result = d.push(&value).and_then(|()| d.push(sep));
            if result.is_err() {
                break;
            }
        }
        let e = result.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Query);
        assert_eq!(e.message, "row 1 of the result is larger than 32 MiB");
    }

    #[test]
    fn row_cap_stops_reading() {
        let mut body = b"n\nUInt32\n".to_vec();
        for i in 0..25 {
            body.extend(format!("{i}\n").bytes());
        }
        // A caller reading in small chunks stops as soon as the decoder is full.
        let mut d = TsvDecoder::new(Fidelity::Preview, Some(10));
        let mut rows = Vec::new();
        let mut read = 0;
        for c in body.chunks(4) {
            d.push(c).unwrap();
            read += c.len();
            rows.extend(d.take_rows());
            if d.is_full() {
                break;
            }
        }
        assert!(read < body.len(), "stopped before the end");
        let (cols, rest) = d.finish(BodyEnd::Abandoned, None).unwrap();
        assert_eq!(cols, vec![meta("n", "UInt32")]);
        rows.extend(rest);
        assert_eq!(
            rows,
            (0..10).map(|i| vec![CellValue::Int(i)]).collect::<Vec<_>>()
        );

        // Exactly `max_rows` rows: not full, nothing cut.
        let mut d = TsvDecoder::new(Fidelity::Preview, Some(25));
        d.push(&body).unwrap();
        assert!(!d.is_full());
        assert_eq!(d.take_rows().len(), 25);
        assert!(d.finish(BodyEnd::Complete, None).is_ok());
    }

    #[test]
    fn wrong_field_count_is_an_error() {
        let (kind, msg) = decode(b"a\tb\nUInt8\tUInt8\n1\t2\n3\n").unwrap_err();
        assert_eq!(kind, ErrorKind::Query);
        assert_eq!(
            msg,
            "the server's result is malformed: row 2 has 1 fields, expected 2"
        );
        let (_, msg) = decode(b"a\tb\nUInt8\tUInt8\n1\t2\t3\n").unwrap_err();
        assert_eq!(
            msg,
            "the server's result is malformed: row 1 has more than 2 fields"
        );
        // The message never quotes the data.
        let (_, msg) = decode(b"a\tb\nString\tString\nTOPSECRET\tx\textra\n").unwrap_err();
        assert!(!msg.contains("TOPSECRET"), "{msg}");
        // A blank line of a multi-column result is a section break (`WITH TOTALS`), not a
        // row; a single column reads it as an empty value.
        assert_eq!(
            rows_of(b"k\tc\nString\tUInt64\na\t1\n\n\t3\n"),
            vec![
                vec![text("a"), CellValue::Int(1)],
                vec![text(""), CellValue::Int(3)]
            ]
        );
        assert_eq!(rows_of(b"s\nString\n\n"), vec![vec![text("")]]);
    }

    #[test]
    fn header_problems_are_errors() {
        let cases: &[(&[u8], &str)] = &[
            (
                &b""[..],
                "the server's result is malformed: its header is missing or incomplete",
            ),
            (
                b"a\n",
                "the server's result is malformed: its header is missing or incomplete",
            ),
            (
                b"a\nUInt8",
                "the server's result is malformed: its header is missing or incomplete",
            ),
            (
                b"a\tb\nUInt8\n",
                "the server's result is malformed: the column types line has 1 types for 2 column names",
            ),
            (
                b"a\nUInt8\tUInt8\n",
                "the server's result is malformed: the column types line has more types than there are column names",
            ),
            (
                b"a\t\xff\nUInt8\tUInt8\n",
                "the server's result is malformed: the column names line has a name that is not valid UTF-8 (column 2)",
            ),
            (
                b"a\nEnum8('\xff' = 1)\n",
                "the server's result is malformed: the column types line has a type that is not valid UTF-8 (column 1)",
            ),
            (
                b"a\rb\nUInt8\n",
                "the server's result is malformed: the column names line has a carriage return outside an escape sequence",
            ),
        ];
        for &(body, want) in cases {
            assert_eq!(
                decode(body),
                Err((ErrorKind::Query, want.to_string())),
                "{body:?}"
            );
        }
    }

    #[test]
    fn column_names_are_bounded_data() {
        let long = "n".repeat(1 << 20);
        let body = tsv(
            &["", "dup", "dup", &long],
            &["UInt8"; 4],
            &[row(&[b"1", b"2", b"3", b"4"])],
        );
        let (cols, _) = decode(&body).unwrap();
        assert_eq!(cols[0].name, "");
        assert_eq!(cols[1].name, "dup");
        assert_eq!(cols[2].name, "dup");
        assert_eq!(cols[3].name, format!("{}…", "n".repeat(MAX_NAME_CHARS)));

        // A million names: refused at the cap, without reading them all.
        let mut d = preview();
        let many = b"a\t".repeat(1000);
        let mut refused = None;
        for i in 0..1000 {
            if let Err(e) = d.push(&many) {
                refused = Some((i, e));
                break;
            }
        }
        let (i, e) = refused.expect("refused");
        assert!(i <= MAX_COLUMNS / 1000 + 1, "{i}");
        assert_eq!(
            e.message,
            format!("the result has more than {MAX_COLUMNS} columns")
        );

        // One endless header line.
        let mut d = preview();
        let chunk = vec![b'x'; 1 << 20];
        let mut refused = None;
        for _ in 0..(MAX_HEADER_LINE_BYTES >> 20) + 2 {
            if let Err(e) = d.push(&chunk) {
                refused = Some(e);
                break;
            }
        }
        assert_eq!(
            refused.expect("refused").message,
            "the result's column header is longer than 8 MiB"
        );
        assert!(d.buffered_bytes() < 1 << 20);
    }

    #[test]
    fn escape_heavy_input_is_linear() {
        let mut d = preview();
        d.push(b"s\tt\nString\tString\n").unwrap();
        let before = d.steps;
        let chunk = b"\\\\".repeat(32 * 1024); // 64 KiB of `\\`
        let mut pushed = 0u64;
        for _ in 0..64 {
            d.push(&chunk).unwrap();
            pushed += chunk.len() as u64;
        }
        d.push(b"\t\\t\\0\\x41\n").unwrap();
        pushed += 11;
        // Each byte is looked at once.
        assert!(
            d.steps - before <= pushed,
            "{} steps for {pushed} bytes",
            d.steps - before
        );
        let rows = d.take_rows();
        assert!(
            matches!(&rows[0][0], CellValue::LongText { len, preview } if *len == 2 * 1024 * 1024 && preview.chars().all(|c| c == '\\'))
        );
        assert_eq!(rows[0][1], text("\t\0A"));
    }

    fn ten_rows() -> Vec<u8> {
        let mut b = b"n\tpad\nUInt64\tString\n".to_vec();
        for i in 0..10 {
            b.extend(format!("{i}\txxxxxxxx\n").bytes());
        }
        b
    }

    const TAG: &str = "dmrdfnujjqvszhav";
    const BOOM: &str = "Code: 395. DB::Exception: Value passed to 'throwIf' function is non-zero: while executing 'FUNCTION throwIf(equals(__table1.number, 2_UInt8) :: 1) -> throwIf(equals(__table1.number, 2_UInt8)) UInt8 : 0'. (FUNCTION_THROW_IF_VALUE_IS_NON_ZERO)";

    fn tagged_block(message: &str) -> Vec<u8> {
        format!(
            "\r\n__exception__\r\n{TAG}\r\n{message}\r\n{} {TAG}\r\n__exception__\r\n",
            message.len()
        )
        .into_bytes()
    }

    #[test]
    fn broken_body_after_rows_is_the_server_error() {
        let mem = "Code: 241. DB::Exception: Memory limit (total) exceeded: would use 9.31 GiB (attempt to allocate chunk of 4194304 bytes), maximum: 9.31 GiB. (MEMORY_LIMIT_EXCEEDED)";
        let mut body = ten_rows();
        body.extend(format!("{mem} (version 24.8.1.1 (official build))\n").bytes());
        let want = Err((ErrorKind::Query, mem.to_string()));
        assert_eq!(decode_end(&body, BodyEnd::Broken, None), want);
        // The same text ended normally (older servers): still the error, never ten rows.
        assert_eq!(decode_end(&body, BodyEnd::Complete, None), want);
        // Cut in the middle of the exception text: the start of it.
        let cut = &body[..body.len() - 40];
        let (kind, msg) = decode_end(cut, BodyEnd::Broken, None).unwrap_err();
        assert_eq!(kind, ErrorKind::Query);
        assert!(
            msg.starts_with("Code: 241. DB::Exception: Memory limit"),
            "{msg}"
        );
        // Broken with nothing readable.
        let ended = Err((ErrorKind::Query, ENDED_EARLY.to_string()));
        assert_eq!(decode_end(&ten_rows(), BodyEnd::Broken, None), ended);
        assert_eq!(decode_end(&ten_rows()[..60], BodyEnd::Broken, None), ended);
        // Complete, but in the middle of a row, an escape or a line end.
        for body in [
            &b"a\nUInt8\n1\n2"[..],
            b"a\nString\nx\\",
            b"a\nString\nx\\x4",
            b"a\nString\nx\r",
        ] {
            assert_eq!(decode_end(body, BodyEnd::Complete, None), ended, "{body:?}");
        }
    }

    #[test]
    fn tagged_exception_block_is_an_error() {
        let want = Err((ErrorKind::Query, BOOM.to_string()));
        let one_col = b"x\nString\na\nb\n".to_vec();
        for rows in [ten_rows(), one_col] {
            let mut body = rows.clone();
            body.extend(tagged_block(&format!("{BOOM} (version 25.11.1.1)")));
            for end in [BodyEnd::Complete, BodyEnd::Broken] {
                assert_eq!(decode_end(&body, end, Some(TAG)), want, "{end:?}");
                assert_eq!(
                    decode_pieces(preview(), body.chunks(1), end, Some(TAG)),
                    want,
                    "{end:?} byte by byte"
                );
            }
        }
        // A message on several lines, with a stack trace, is kept up to the trace.
        let mut body = ten_rows();
        body.extend(tagged_block(
            "Code: 1. DB::Exception: first line\nsecond line. Stack trace:\n\n0. DB::f()",
        ));
        assert_eq!(
            decode_end(&body, BodyEnd::Broken, Some(TAG)),
            Err((
                ErrorKind::Query,
                "Code: 1. DB::Exception: first line\nsecond line.".to_string()
            ))
        );
    }

    #[test]
    fn exception_after_ten_good_rows_is_an_error() {
        let mem =
            "Code: 241. DB::Exception: Memory limit (total) exceeded. (MEMORY_LIMIT_EXCEEDED)";
        let tagged = [
            ten_rows(),
            tagged_block(&format!("{mem} (version 25.11.1.1)")),
        ]
        .concat();
        let plain = [
            ten_rows(),
            format!("{mem} (version 23.8.1.1)\n").into_bytes(),
        ]
        .concat();
        for (body, tag) in [(&tagged, Some(TAG)), (&plain, None)] {
            for end in [BodyEnd::Complete, BodyEnd::Broken] {
                let mut d = preview();
                let mut handed_out = 0;
                for c in body.chunks(7) {
                    d.push(c).unwrap();
                    handed_out += d.take_rows().len();
                }
                // Rows may have been handed out on the way; the result is the error.
                assert!(handed_out <= 10);
                let e = d.finish(end, tag).unwrap_err();
                assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Query, mem));
            }
        }
    }

    #[test]
    fn old_style_exception_last_line() {
        let body = b"s\nString\na\nb\nCode: 395. DB::Exception: boom (version 23.8.1.1)\n";
        assert_eq!(
            decode(body),
            Err((
                ErrorKind::Query,
                "Code: 395. DB::Exception: boom".to_string()
            ))
        );
        // Turned off (a server that cuts its response instead): the line is a value.
        let mut d = preview();
        d.set_old_style_exceptions(false);
        let (_, rows) = decode_pieces(d, [&body[..]], BodyEnd::Complete, None).unwrap();
        assert_eq!(rows.len(), 3);
        // Not the last line, or not that shape: values.
        assert_eq!(
            rows_of(b"s\nString\nCode: 395. DB::Exception: boom (version 23.8.1.1)\nz\n").len(),
            2
        );
        assert_eq!(
            rows_of(b"s\nString\nCode: 395. DB::Exception: boom\n").len(),
            1
        );
        assert_eq!(rows_of(b"s\nString\n(version 1)\n").len(), 1);
        // Several columns: the line does not fit the row shape; the server's message wins.
        assert_eq!(
            decode(
                b"a\tb\nUInt8\tUInt8\n1\t2\nCode: 395. DB::Exception: boom (version 23.8.1.1)\n"
            ),
            Err((
                ErrorKind::Query,
                "Code: 395. DB::Exception: boom".to_string()
            ))
        );
        // An exception instead of any header.
        assert_eq!(
            decode(b"Code: 60. DB::Exception: Unknown table expression identifier 'nope'. (UNKNOWN_TABLE) (version 23.8.1.1)\n"),
            Err((
                ErrorKind::Query,
                "Code: 60. DB::Exception: Unknown table expression identifier 'nope'. (UNKNOWN_TABLE)"
                    .to_string()
            ))
        );
    }

    #[test]
    fn find_exception_kinds_and_message() {
        let kind = |t: &str| find_exception(t.as_bytes(), None).map(|e| e.kind);
        assert_eq!(
            kind(
                "Code: 516. DB::Exception: default: Authentication failed. (AUTHENTICATION_FAILED) (version 25.8.1.1)"
            ),
            Some(ErrorKind::Auth)
        );
        assert_eq!(
            kind("Code: 192. DB::Exception: Unknown user x."),
            Some(ErrorKind::Auth)
        );
        assert_eq!(
            kind("Code: 394. DB::Exception: Query was cancelled."),
            Some(ErrorKind::Cancelled)
        );
        assert_eq!(
            kind("Code: 372. DB::Exception: Session expired."),
            Some(ErrorKind::ConnectionLost)
        );
        assert_eq!(
            kind("Code: 497. DB::Exception: Not enough privileges."),
            Some(ErrorKind::Query)
        );
        assert_eq!(
            kind("Code: 210. DB::NetException: Connection reset by peer."),
            Some(ErrorKind::Query)
        );
        assert_eq!(kind("no exception here"), None);
        assert_eq!(kind("Code: x. DB::Exception: no digits"), None);
        assert_eq!(kind("Code: 1. Not::Exception: wrong namespace"), None);

        // Bounded, single line unless framed, no control characters.
        let huge = format!(
            "Code: 1. DB::Exception: {}\u{7}end\nnext line",
            "y".repeat(100_000)
        );
        let e = find_exception(huge.as_bytes(), None).unwrap();
        assert_eq!(e.message.chars().count(), MAX_ERROR_CHARS + 1);
        assert!(e.message.ends_with('…'));
        let e = find_exception(b"Code: 1. DB::Exception: a\x07b\nnext", None).unwrap();
        assert_eq!(e.message, "Code: 1. DB::Exception: a b");
        // The last exception wins; an unusable tag is ignored.
        let e = find_exception(
            b"Code: 1. DB::Exception: old\nrows\nCode: 2. DB::Exception: new (version 1.2)\n",
            Some("bad/tag"),
        )
        .unwrap();
        assert_eq!(e.message, "Code: 2. DB::Exception: new");
    }

    #[test]
    fn crlf_lines_and_a_lone_carriage_return() {
        assert_eq!(
            rows_of(b"a\tb\r\nUInt8\tString\r\n1\tx\r\n\r\n2\ty\r\n"),
            vec![
                vec![CellValue::Int(1), text("x")],
                vec![CellValue::Int(2), text("y")]
            ]
        );
        let (kind, msg) = decode(b"a\tb\nUInt8\tUInt8\n1\r2\n").unwrap_err();
        assert_eq!(kind, ErrorKind::Query);
        assert_eq!(
            msg,
            "the server's result is malformed: row 1 has a carriage return outside an escape sequence"
        );
    }

    #[test]
    fn a_failed_decoder_hands_out_nothing_more() {
        let mut d = preview();
        d.push(b"a\nUInt8\n1\n2\n").unwrap();
        // Malformed: the error waits for the server's exception text (if any)…
        d.push(b"3\t4\n5\n").unwrap();
        assert!(d.take_rows().is_empty());
        // …and comes once enough bytes followed.
        let mut refused = false;
        for _ in 0..(EXCEPTION_TAIL_BYTES / 1024) + 1 {
            if d.push(&[b'z'; 1024]).is_err() {
                refused = true;
                break;
            }
        }
        assert!(refused);
        assert!(d.push(b"\n").is_err());
        assert!(d.finish(BodyEnd::Abandoned, None).is_err());
    }
}
