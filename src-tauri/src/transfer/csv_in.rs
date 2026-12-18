//! CSV reading for imports: detection of the delimiter and the encoding, a preview, and a
//! streamed reader of records.
//!
//! The file is chosen by the user and its values end up in `INSERT` statements, so this
//! reader never guesses and never repairs:
//!
//! - **Values are text, untouched.** No trimming, no type detection: `007`, `1e5`, ` x `
//!   and `NULL` come out as written. An empty field and `""` are both the empty string
//!   (the import turns its "NULL text", empty by default, into NULL).
//! - **Strict.** A record whose field count differs from the header's, bytes that are not
//!   valid UTF-8, a NUL byte, a quoted field that is never closed, text after a closing
//!   quote (`"a"b`) and a record above the limits below are errors that name the physical
//!   line the record starts on (1 = the first line of the file). Nothing is padded, cut
//!   or replaced. After an error the reader keeps returning that error.
//! - **Bounded.** The file is read through one 64 KiB buffer; a record holds at most
//!   [`MAX_RECORD_BYTES`] of field text and [`MAX_FIELDS`] fields, and at most
//!   [`MAX_RECORD_BYTES`] of empty lines are skipped in front of it, so a quote left open,
//!   a file without line breaks or a file of nothing but line breaks stops there: one
//!   call never reads the whole file. A preview reads at most [`PREVIEW_INPUT_BYTES`].
//! - **Two encodings**, UTF-8 and Windows-1252 ([`decode_windows_1252`], no encoding
//!   crate). A UTF-8 byte order mark is skipped; a UTF-16 or UTF-32 one is refused.
//!   [`detect`] picks UTF-8 when the sample is valid UTF-8 and falls back to Windows-1252
//!   otherwise, saying that this fallback is a guess (`encoding_certain`).
//!
//! Line breaks: LF, CRLF and a lone CR each end a record outside quotes and count as one
//! physical line; inside quotes they are kept as written. Lines that are entirely empty
//! are skipped. A quote opens a quoted field only as the first character of the field:
//! anywhere else (`5" disk`, ` "x"`) it is an ordinary character, kept as written.
//!
//! The parser is written here rather than taken from the `csv` crate the plan named: that
//! crate grows a record without limit, ends an unclosed quoted field silently at the end
//! of the file and accepts text after a closing quote, which lets a missing quote swallow
//! lines without any error. The test `matches_csv_core_on_accepted_input` checks that
//! whatever this parser accepts is read exactly as `csv-core` (the parser of that crate)
//! reads it.
//!
//! Everything here blocks (file reads): call it from `spawn_blocking`. There is no cancel
//! hook: a caller checks its own flag between two records, and the limits above bound the
//! time one call can take.

use std::collections::HashSet;
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use memchr::memchr3;
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult, ErrorKind};

/// How much of the start of a file [`detect`] looks at ([`read_head`] reads exactly that).
pub const SNIFF_BYTES: usize = 64 * 1024;
/// How many records of the sample vote for the delimiter.
pub const SNIFF_RECORDS: usize = 20;
/// The delimiters [`detect`] tries, in tie-break order.
pub const SNIFF_DELIMITERS: [char; 4] = [',', ';', '\t', '|'];
/// Most field text one record may hold. 64 MiB is also the default `max_allowed_packet`
/// of MySQL 8: a larger value could not be sent in one statement there anyway.
pub const MAX_RECORD_BYTES: usize = 64 * 1024 * 1024;
/// Most fields one record may have (the column limit of a spreadsheet, and above the
/// column limits of PostgreSQL, MySQL and a default SQLite).
pub const MAX_FIELDS: usize = 16_384;
/// A previewed field or header name is cut to this many characters (display only).
pub const PREVIEW_FIELD_CHARS: usize = 1_000;

/// Most bytes of the file a preview reads, whatever the number of rows asked for.
pub const PREVIEW_INPUT_BYTES: u64 = 16 * 1024 * 1024;

/// A preview stops adding rows once what it keeps (text and one `String` per field) is
/// above this.
const PREVIEW_MAX_BYTES: usize = 8 * 1024 * 1024;
/// Size of the one buffer the file is read through.
const READ_BUF: usize = 64 * 1024;
/// A record buffer that grew above this is released before the next record.
const KEEP_BYTES: usize = 1024 * 1024;

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
const NOT_UTF8: &str = "not valid UTF-8 (try Windows-1252)";
const NUL_BYTE: &str =
    "a NUL byte: the file is not UTF-8 or Windows-1252 text (UTF-16 is not supported)";
const UNCLOSED_QUOTE: &str = "a quoted field is never closed";
const NOT_A_FILE: &str = "this is not a regular file";
const TEXT_AFTER_QUOTE: &str = "text after a closing quote";
const UTF16_FILE: &str = "this file is UTF-16 or UTF-32 text: only UTF-8 and Windows-1252 files can be read, save it as UTF-8";

/// The text encoding of a CSV file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CsvEncoding {
    Utf8,
    Windows1252,
}

/// How a CSV file is read: detected by [`sniff`], then changed by the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CsvReadOptions {
    pub delimiter: char,
    pub quote: char,
    pub encoding: CsvEncoding,
    /// The first record holds the column names.
    pub header: bool,
}

impl CsvReadOptions {
    /// The quote is `"` or `'`. The delimiter is one ASCII character that is not the
    /// quote, a letter, a digit or a control character other than tab (so never CR, LF or
    /// NUL: with NUL as the delimiter a UTF-16 file would pass for text).
    pub fn check(&self) -> AppResult<()> {
        if self.quote != '"' && self.quote != '\'' {
            return Err(invalid("the quote character must be \" or '"));
        }
        let d = self.delimiter;
        if !d.is_ascii()
            || d == self.quote
            || d.is_ascii_alphanumeric()
            || (d.is_ascii_control() && d != '\t')
        {
            return Err(invalid(
                "the delimiter must be one ASCII character other than the quote, a letter, a digit and a control character (tab is accepted)",
            ));
        }
        Ok(())
    }
}

/// One delimiter [`detect`] tried: `records` of the sampled records have `fields` fields
/// (the most frequent count above 1; both 0 when the delimiter never splits a record).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DelimiterCandidate {
    pub delimiter: char,
    pub fields: usize,
    pub records: usize,
}

/// What [`detect`] found in the start of a file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CsvDetection {
    pub options: CsvReadOptions,
    /// False when the encoding is a guess that can show wrong characters without any
    /// error: the sample is not valid UTF-8, so Windows-1252 was assumed (any byte
    /// decodes in it). True for UTF-8: a byte order mark or a valid sample, and the rest
    /// of the file is validated while it is read.
    pub encoding_certain: bool,
    /// Every delimiter tried, best first: what the user can switch to.
    pub delimiter_candidates: Vec<DelimiterCandidate>,
}

/// One record of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    /// Physical line the record starts on (1 = the first line of the file).
    pub line: u64,
    pub fields: Vec<String>,
}

/// Why a header name was replaced in a preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum HeaderIssueKind {
    Empty,
    Duplicate,
}

/// A header name a preview shows as `column_<n>`: empty, or already used by an earlier
/// field (compared without case and surrounding spaces).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeaderIssue {
    /// Index of the field, from 0.
    pub field: usize,
    pub kind: HeaderIssueKind,
    /// The name as the file has it.
    pub name: String,
}

/// What would stop an import of the previewed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CsvProblem {
    pub line: Option<u64>,
    /// The message the import would fail with (`line 12: 3 fields, expected 5`).
    pub message: String,
}

/// The first records of a file, for display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CsvPreview {
    pub options: CsvReadOptions,
    /// Names to show: the header's, `column_<n>` for an empty or repeated name (see
    /// `header_issues`) and for every field of a file without header.
    pub headers: Vec<String>,
    /// Fields cut to [`PREVIEW_FIELD_CHARS`] characters. A row keeps the number of fields
    /// the file gives it, even when the header has another count (see `problem`).
    pub rows: Vec<Vec<String>>,
    /// Physical line each row starts on.
    pub lines: Vec<u64>,
    pub size_bytes: u64,
    pub header_issues: Vec<HeaderIssue>,
    /// The first thing among the previewed records that an import would fail on. A wrong
    /// field count keeps the preview going; anything else ends it at that record.
    pub problem: Option<CsvProblem>,
    /// The preview stopped before the rows asked for because it reached a budget
    /// ([`PREVIEW_INPUT_BYTES`] of the file read, or the size of what it keeps): the file
    /// may hold more, and what was not read was not checked.
    pub truncated: bool,
    /// The column type proposed for each field of a new table, in the workspace's dialect
    /// (`transfer::infer`, read from the first records of the file; filled by the import
    /// commands, empty here).
    pub inferred: Vec<String>,
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

fn io_err(what: &str, e: std::io::Error) -> AppError {
    AppError::new(ErrorKind::Io, format!("{what}: {e}"))
}

/// A reading failure, with the line it is about when there is one.
#[derive(Debug, Clone)]
struct Fail {
    line: Option<u64>,
    kind: ErrorKind,
    message: String,
}

impl Fail {
    fn at(line: u64, message: impl Into<String>) -> Self {
        Fail {
            line: Some(line),
            kind: ErrorKind::Invalid,
            message: message.into(),
        }
    }

    fn io(e: std::io::Error) -> Self {
        Fail {
            line: None,
            kind: ErrorKind::Io,
            message: format!("could not read the file: {e}"),
        }
    }

    fn text(&self) -> String {
        match self.line {
            Some(line) => format!("line {line}: {}", self.message),
            None => self.message.clone(),
        }
    }

    fn into_app(self) -> AppError {
        AppError::new(self.kind, self.text())
    }
}

#[derive(Debug, Clone, Copy)]
struct Limits {
    /// Field text of one record, and line-break bytes of the empty lines in front of it.
    record_bytes: usize,
    fields: usize,
    /// Bytes of the input a preview reads.
    preview_bytes: u64,
}

const LIMITS: Limits = Limits {
    record_bytes: MAX_RECORD_BYTES,
    fields: MAX_FIELDS,
    preview_bytes: PREVIEW_INPUT_BYTES,
};

fn size_text(bytes: usize) -> String {
    const MIB: usize = 1024 * 1024;
    if bytes >= MIB && bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else {
        format!("{bytes} bytes")
    }
}

fn count_text(found: usize, expected: usize) -> String {
    let noun = if found == 1 { "field" } else { "fields" };
    format!("{found} {noun}, expected {expected}")
}

fn append(out: &mut Vec<u8>, bytes: &[u8], limits: Limits, line: u64) -> Result<(), Fail> {
    if bytes.len() > limits.record_bytes.saturating_sub(out.len()) {
        return Err(Fail::at(
            line,
            format!(
                "a record is longer than {} (is a quote left open?)",
                size_text(limits.record_bytes)
            ),
        ));
    }
    out.try_reserve(bytes.len())
        .map_err(|_| Fail::at(line, "not enough memory for this record"))?;
    out.extend_from_slice(bytes);
    Ok(())
}

fn is_wide_bom(head: &[u8]) -> bool {
    head.starts_with(&[0xFF, 0xFE])
        || head.starts_with(&[0xFE, 0xFF])
        || head.starts_with(&[0x00, 0x00, 0xFE, 0xFF])
}

enum State {
    /// Between two records: line breaks here are empty lines.
    RecordStart,
    FieldStart,
    Unquoted,
    Quoted,
    /// After a quote inside a quoted field: the end of the field, or half of `""`.
    QuoteSeen,
}

/// Splits a byte stream into records of raw fields. Memory: the read buffer and the
/// field text of the current record (`out`, with the end of each field in `ends`).
struct Parser<R> {
    src: R,
    buf: Box<[u8]>,
    pos: usize,
    len: usize,
    eof: bool,
    consumed: u64,
    /// Physical line of the next byte.
    line: u64,
    /// The last byte taken was a CR: a LF right after it belongs to the same line break.
    after_cr: bool,
    delimiter: u8,
    quote: u8,
    limits: Limits,
    out: Vec<u8>,
    ends: Vec<usize>,
    /// The last `read_record` ran into the end of the input: what it returned (nothing,
    /// a record without line break, an unclosed quote) was decided by that end.
    ended_at_eof: bool,
}

impl<R: Read> Parser<R> {
    /// `delimiter` and `quote` are ASCII ([`CsvReadOptions::check`]). Skips a UTF-8 byte
    /// order mark and refuses a UTF-16 or UTF-32 one.
    fn new(src: R, delimiter: char, quote: char, limits: Limits) -> Result<Self, Fail> {
        let mut parser = Parser {
            src,
            buf: vec![0; READ_BUF].into_boxed_slice(),
            pos: 0,
            len: 0,
            eof: false,
            consumed: 0,
            line: 1,
            after_cr: false,
            delimiter: delimiter as u8,
            quote: quote as u8,
            limits,
            out: Vec::new(),
            ends: Vec::new(),
            ended_at_eof: false,
        };
        while parser.len < 4 && !parser.eof {
            let n = parser.read_at(parser.len)?;
            parser.len += n;
            parser.eof = n == 0;
        }
        let head = &parser.buf[..parser.len];
        if head.starts_with(UTF8_BOM) {
            parser.pos = UTF8_BOM.len();
            parser.consumed = UTF8_BOM.len() as u64;
        } else if is_wide_bom(head) {
            return Err(Fail {
                line: None,
                kind: ErrorKind::Invalid,
                message: UTF16_FILE.into(),
            });
        }
        Ok(parser)
    }

    fn read_at(&mut self, at: usize) -> Result<usize, Fail> {
        loop {
            match self.src.read(&mut self.buf[at..]) {
                Ok(n) => return Ok(n.min(self.buf.len() - at)),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(Fail::io(e)),
            }
        }
    }

    /// True when `buf[pos..len]` holds at least one byte; false at the end of the input.
    fn fill(&mut self) -> Result<bool, Fail> {
        if self.pos < self.len {
            return Ok(true);
        }
        if self.eof {
            return Ok(false);
        }
        let n = self.read_at(0)?;
        self.pos = 0;
        self.len = n;
        self.eof = n == 0;
        Ok(n > 0)
    }

    /// Takes `n` bytes that are not line breaks.
    fn take(&mut self, n: usize) {
        if n > 0 {
            self.pos += n;
            self.consumed += n as u64;
            self.after_cr = false;
        }
    }

    /// Takes one CR or LF and counts the physical line.
    fn take_line_break(&mut self, byte: u8) {
        self.pos += 1;
        self.consumed += 1;
        if byte == b'\r' {
            self.line += 1;
            self.after_cr = true;
        } else {
            if !self.after_cr {
                self.line += 1;
            }
            self.after_cr = false;
        }
    }

    fn end_field(&mut self, line: u64) -> Result<(), Fail> {
        if self.ends.len() >= self.limits.fields {
            return Err(Fail::at(
                line,
                format!("more than {} fields", self.limits.fields),
            ));
        }
        self.ends.push(self.out.len());
        Ok(())
    }

    /// Reads the next record into `out` / `ends` and returns the line it starts on;
    /// `None` at the end of the input.
    fn read_record(&mut self) -> Result<Option<u64>, Fail> {
        if self.out.capacity() > KEEP_BYTES {
            self.out = Vec::new();
        }
        self.out.clear();
        self.ends.clear();
        self.ended_at_eof = false;
        let mut state = State::RecordStart;
        let mut start = self.line;
        let mut skipped = 0;
        loop {
            if !self.fill()? {
                self.ended_at_eof = true;
                return match state {
                    State::RecordStart => Ok(None),
                    State::Quoted => Err(Fail::at(start, UNCLOSED_QUOTE)),
                    State::FieldStart | State::Unquoted | State::QuoteSeen => {
                        self.end_field(start)?;
                        Ok(Some(start))
                    }
                };
            }
            let chunk = &self.buf[self.pos..self.len];
            let first = chunk[0];
            match state {
                State::RecordStart => {
                    if first == b'\r' || first == b'\n' {
                        // Bounded like a record: a file of line breaks only must not
                        // keep one call busy for its whole length.
                        if skipped >= self.limits.record_bytes {
                            return Err(Fail::at(
                                start,
                                format!(
                                    "more than {} of empty lines",
                                    size_text(self.limits.record_bytes)
                                ),
                            ));
                        }
                        skipped += 1;
                        self.take_line_break(first);
                    } else {
                        start = self.line;
                        state = State::FieldStart;
                    }
                }
                State::FieldStart => {
                    if first == self.quote {
                        self.take(1);
                        state = State::Quoted;
                    } else {
                        state = State::Unquoted;
                    }
                }
                State::Unquoted => match memchr3(self.delimiter, b'\r', b'\n', chunk) {
                    None => {
                        append(&mut self.out, chunk, self.limits, start)?;
                        self.take(chunk.len());
                    }
                    Some(at) => {
                        let byte = chunk[at];
                        append(&mut self.out, &chunk[..at], self.limits, start)?;
                        self.take(at);
                        self.end_field(start)?;
                        if byte == self.delimiter {
                            self.take(1);
                            state = State::FieldStart;
                        } else {
                            self.take_line_break(byte);
                            return Ok(Some(start));
                        }
                    }
                },
                State::Quoted => match memchr3(self.quote, b'\r', b'\n', chunk) {
                    None => {
                        append(&mut self.out, chunk, self.limits, start)?;
                        self.take(chunk.len());
                    }
                    Some(at) => {
                        let byte = chunk[at];
                        if byte == self.quote {
                            append(&mut self.out, &chunk[..at], self.limits, start)?;
                            self.take(at + 1);
                            state = State::QuoteSeen;
                        } else {
                            append(&mut self.out, &chunk[..=at], self.limits, start)?;
                            self.take(at);
                            self.take_line_break(byte);
                        }
                    }
                },
                State::QuoteSeen => {
                    if first == self.quote {
                        append(&mut self.out, &[first], self.limits, start)?;
                        self.take(1);
                        state = State::Quoted;
                    } else if first == self.delimiter {
                        self.take(1);
                        self.end_field(start)?;
                        state = State::FieldStart;
                    } else if first == b'\r' || first == b'\n' {
                        self.end_field(start)?;
                        self.take_line_break(first);
                        return Ok(Some(start));
                    } else {
                        return Err(Fail::at(start, TEXT_AFTER_QUOTE));
                    }
                }
            }
        }
    }

    fn field_count(&self) -> usize {
        self.ends.len()
    }

    fn field(&self, index: usize) -> &[u8] {
        let from = if index == 0 { 0 } else { self.ends[index - 1] };
        &self.out[from..self.ends[index]]
    }

    /// The fields of the current record as text. A field is decoded on its own: the
    /// delimiter and the quote are ASCII, so cutting before decoding is safe in UTF-8 and
    /// in Windows-1252, and a character cut by a delimiter is an error.
    fn decode(&self, line: u64, encoding: CsvEncoding) -> Result<Vec<String>, Fail> {
        if self.out.contains(&0) {
            return Err(Fail::at(line, NUL_BYTE));
        }
        let mut fields = Vec::with_capacity(self.field_count());
        for index in 0..self.field_count() {
            let raw = self.field(index);
            fields.push(match encoding {
                CsvEncoding::Utf8 => std::str::from_utf8(raw)
                    .map_err(|_| Fail::at(line, NOT_UTF8))?
                    .to_owned(),
                CsvEncoding::Windows1252 => decode_windows_1252(raw),
            });
        }
        Ok(fields)
    }

    #[cfg(test)]
    fn buffered(&self) -> usize {
        self.buf.len() + self.out.capacity() + self.ends.capacity() * size_of::<usize>()
    }
}

/// 0x80–0x9F of Windows-1252 as the WHATWG Encoding standard maps them (the five bytes
/// the code page leaves undefined become the C1 controls of the same value).
const WINDOWS_1252_HIGH: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

/// Windows-1252 bytes as text: 0x80–0x9F by the WHATWG table, everything else is Latin-1.
/// Every byte decodes, so this never fails (and cannot tell a wrong encoding).
pub fn decode_windows_1252(b: &[u8]) -> String {
    let mut text = String::with_capacity(b.len());
    for &byte in b {
        text.push(match byte {
            0x80..=0x9F => WINDOWS_1252_HIGH[usize::from(byte - 0x80)],
            _ => char::from(byte),
        });
    }
    text
}

/// Opens a file to read and checks ON THE HANDLE that it is a regular file, so that
/// nothing put at that path in between (a FIFO, a device) is ever read. Returns its size.
fn open_file(path: &Path) -> AppResult<(File, u64)> {
    let file = match open_for_reading(path) {
        Ok(file) => file,
        // Windows refuses to open a directory at all.
        Err(_) if path.is_dir() => return Err(invalid(NOT_A_FILE)),
        Err(e) => return Err(io_err("could not open the file", e)),
    };
    let meta = file
        .metadata()
        .map_err(|e| io_err("could not open the file", e))?;
    if !meta.is_file() {
        return Err(invalid(NOT_A_FILE));
    }
    Ok((file, meta.len()))
}

/// Non-blocking, so that a FIFO opens at once (and is then refused as not a regular
/// file) instead of blocking the thread until somebody writes to it. The flag changes
/// nothing for a regular file.
#[cfg(unix)]
fn open_for_reading(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

#[cfg(not(unix))]
fn open_for_reading(path: &Path) -> std::io::Result<File> {
    File::open(path)
}

/// The first [`SNIFF_BYTES`] bytes of a file (all of it when it is shorter): what
/// [`sniff`] and [`detect`] expect.
pub fn read_head(path: &Path) -> AppResult<Vec<u8>> {
    let (file, _) = open_file(path)?;
    let mut head = Vec::with_capacity(SNIFF_BYTES);
    file.take(SNIFF_BYTES as u64)
        .read_to_end(&mut head)
        .map_err(|e| io_err("could not read the file", e))?;
    Ok(head)
}

/// The options [`detect`] proposes for a file that starts with `head`.
pub fn sniff(head: &[u8]) -> CsvReadOptions {
    detect(head).options
}

/// Proposes how to read a file from its first [`SNIFF_BYTES`] bytes (more is ignored;
/// a shorter `head` is taken as the whole file). The same bytes always give the same
/// answer.
///
/// - Encoding: UTF-8 with a UTF-8 byte order mark or when the sample is valid UTF-8 (a
///   character cut by the end of a full sample is tolerated); Windows-1252 otherwise,
///   with `encoding_certain` false.
/// - Delimiter: among [`SNIFF_DELIMITERS`], the one that gives the same field count
///   (above 1) on the most records of the first [`SNIFF_RECORDS`], ties in that order,
///   `,` when none splits anything. The sample is parsed with `"` as the quote, so a
///   delimiter inside a quoted field does not count; a last record cut by the end of the
///   sample is left out.
/// - Quote `"`, header yes.
pub fn detect(head: &[u8]) -> CsvDetection {
    let whole = head.len() < SNIFF_BYTES;
    let head = &head[..head.len().min(SNIFF_BYTES)];
    let (encoding, encoding_certain) = detect_encoding(head, whole);
    let mut delimiter_candidates: Vec<DelimiterCandidate> = SNIFF_DELIMITERS
        .iter()
        .map(|&delimiter| score_delimiter(head, whole, delimiter))
        .collect();
    // Stable: equal scores keep the order of `SNIFF_DELIMITERS`.
    delimiter_candidates.sort_by_key(|c| std::cmp::Reverse(c.records));
    let delimiter = delimiter_candidates
        .first()
        .filter(|c| c.records > 0)
        .map_or(SNIFF_DELIMITERS[0], |c| c.delimiter);
    CsvDetection {
        options: CsvReadOptions {
            delimiter,
            quote: '"',
            encoding,
            header: true,
        },
        encoding_certain,
        delimiter_candidates,
    }
}

fn detect_encoding(head: &[u8], whole: bool) -> (CsvEncoding, bool) {
    if head.starts_with(UTF8_BOM) {
        return (CsvEncoding::Utf8, true);
    }
    if is_wide_bom(head) {
        // Reading refuses the file; nothing here is decoded as Windows-1252.
        return (CsvEncoding::Utf8, false);
    }
    match std::str::from_utf8(head) {
        Ok(_) => (CsvEncoding::Utf8, true),
        Err(e) if e.error_len().is_none() && !whole => (CsvEncoding::Utf8, true),
        Err(_) => (CsvEncoding::Windows1252, false),
    }
}

fn score_delimiter(head: &[u8], whole: bool, delimiter: char) -> DelimiterCandidate {
    let mut best = DelimiterCandidate {
        delimiter,
        fields: 0,
        records: 0,
    };
    let limits = Limits {
        record_bytes: SNIFF_BYTES,
        ..LIMITS
    };
    let Ok(mut parser) = Parser::new(head, delimiter, '"', limits) else {
        return best;
    };
    let mut counts = Vec::with_capacity(SNIFF_RECORDS);
    while counts.len() < SNIFF_RECORDS {
        match parser.read_record() {
            Ok(Some(_)) if parser.ended_at_eof && !whole => break,
            Ok(Some(_)) => counts.push(parser.field_count()),
            Ok(None) | Err(_) => break,
        }
    }
    for (index, &fields) in counts.iter().enumerate() {
        if fields < 2 || counts[..index].contains(&fields) {
            continue;
        }
        let records = counts.iter().filter(|&&c| c == fields).count();
        if records > best.records {
            best = DelimiterCandidate {
                delimiter,
                fields,
                records,
            };
        }
    }
    best
}

fn column_name(number: usize) -> String {
    format!("column_{number}")
}

fn cut(text: String, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        // A new string: the cut one would keep the memory of the whole field.
        Some((at, _)) => text[..at].to_owned(),
        None => text,
    }
}

/// The names a preview shows for a header, and the names it had to replace.
fn display_headers(names: Vec<String>) -> (Vec<String>, Vec<HeaderIssue>) {
    let key = |name: &str| name.trim().to_lowercase();
    let mut taken = HashSet::new();
    let mut issues = Vec::new();
    let mut shown: Vec<Option<String>> = Vec::with_capacity(names.len());
    for (field, name) in names.into_iter().enumerate() {
        let k = key(&name);
        let kind = if k.is_empty() {
            Some(HeaderIssueKind::Empty)
        } else if !taken.insert(k) {
            Some(HeaderIssueKind::Duplicate)
        } else {
            None
        };
        match kind {
            Some(kind) => {
                issues.push(HeaderIssue { field, kind, name });
                shown.push(None);
            }
            None => shown.push(Some(name)),
        }
    }
    let headers = shown
        .into_iter()
        .enumerate()
        .map(|(field, name)| {
            name.unwrap_or_else(|| {
                // `column_<n>`, with a suffix while the file already uses that name.
                let mut candidate = column_name(field + 1);
                let mut suffix = 2;
                while !taken.insert(key(&candidate)) {
                    candidate = format!("{}_{suffix}", column_name(field + 1));
                    suffix += 1;
                }
                candidate
            })
        })
        .collect();
    (headers, issues)
}

/// The first `max_rows` records of a file, for display. Blocking.
///
/// Fails only when nothing can be shown: invalid options, a file that cannot be read, a
/// UTF-16 or UTF-32 file. A problem in the content (wrong field count, bytes that do not
/// decode, an unclosed quote, a record above the limits) is reported in
/// [`CsvPreview::problem`] with what was read before it, so the user can change the
/// options and look again.
///
/// Reads at most [`PREVIEW_INPUT_BYTES`] of the file, however long its records are: the
/// rows complete by then are returned with [`CsvPreview::truncated`] set.
pub fn preview(path: &Path, opts: &CsvReadOptions, max_rows: usize) -> AppResult<CsvPreview> {
    opts.check()?;
    let (file, size_bytes) = open_file(path)?;
    preview_reader(file, size_bytes, opts, max_rows, LIMITS)
}

fn preview_reader<R: Read>(
    reader: R,
    size_bytes: u64,
    opts: &CsvReadOptions,
    max_rows: usize,
    limits: Limits,
) -> AppResult<CsvPreview> {
    opts.check()?;
    let mut preview = CsvPreview {
        options: opts.clone(),
        headers: Vec::new(),
        rows: Vec::new(),
        lines: Vec::new(),
        size_bytes,
        header_issues: Vec::new(),
        problem: None,
        truncated: false,
        inferred: Vec::new(),
    };
    let source = Budget {
        inner: reader,
        left: limits.preview_bytes,
        cut: false,
    };
    let mut parser =
        Parser::new(source, opts.delimiter, opts.quote, limits).map_err(Fail::into_app)?;
    let cost = |fields: &[String]| -> usize {
        fields
            .iter()
            .map(|field| field.len() + size_of::<String>())
            .sum()
    };
    let mut header_pending = opts.header;
    let mut expected = None;
    let mut kept = 0;
    loop {
        if !header_pending {
            if preview.rows.len() >= max_rows {
                break;
            }
            if kept > PREVIEW_MAX_BYTES {
                preview.truncated = true;
                break;
            }
        }
        let read = parser.read_record();
        if parser.ended_at_eof && parser.src.cut {
            // The end the parser saw is the end of the budget, not of the file: a last
            // record or an unclosed quote there says nothing about the file.
            preview.truncated = true;
            break;
        }
        let read = match read {
            Ok(Some(line)) => parser
                .decode(line, opts.encoding)
                .map(|fields| Some((line, fields))),
            Ok(None) => Ok(None),
            Err(fail) => Err(fail),
        };
        let (line, fields) = match read {
            Ok(Some(record)) => record,
            Ok(None) => break,
            Err(fail) if fail.kind == ErrorKind::Invalid => {
                preview.problem.get_or_insert(CsvProblem {
                    line: fail.line,
                    message: fail.text(),
                });
                break;
            }
            Err(fail) => return Err(fail.into_app()),
        };
        let fields: Vec<String> = fields
            .into_iter()
            .map(|field| cut(field, PREVIEW_FIELD_CHARS))
            .collect();
        if header_pending {
            header_pending = false;
            expected = Some(fields.len());
            (preview.headers, preview.header_issues) = display_headers(fields);
            kept += cost(&preview.headers);
            continue;
        }
        let expected = *expected.get_or_insert(fields.len());
        if fields.len() != expected {
            preview.problem.get_or_insert(CsvProblem {
                line: Some(line),
                message: Fail::at(line, count_text(fields.len(), expected)).text(),
            });
        }
        kept += cost(&fields);
        preview.rows.push(fields);
        preview.lines.push(line);
    }
    if !opts.header {
        preview.headers = (1..=expected.unwrap_or(0)).map(column_name).collect();
    }
    Ok(preview)
}

/// Hands out at most `left` bytes of `inner`, then says whether more were there (`cut`).
struct Budget<R> {
    inner: R,
    left: u64,
    cut: bool,
}

impl<R: Read> Read for Budget<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.left == 0 {
            // One more byte tells a file cut by the budget from a file that ends there.
            let mut probe = [0];
            self.cut = self.cut || self.inner.read(&mut probe)? > 0;
            return Ok(0);
        }
        let most = (buf.len() as u64).min(self.left) as usize;
        let n = self.inner.read(&mut buf[..most])?.min(most);
        self.left -= n as u64;
        Ok(n)
    }
}

/// The records of a CSV file, read one at a time in bounded memory. Blocking.
pub struct CsvRecords {
    parser: Parser<Box<dyn Read + Send>>,
    encoding: CsvEncoding,
    headers: Vec<String>,
    /// Field count every record must have: the header's, or the first record's.
    expected: Option<usize>,
    /// The first record of a file without header, already read to count its fields.
    pending: Option<Record>,
    failed: Option<Fail>,
}

impl fmt::Debug for CsvRecords {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CsvRecords")
            .field("headers", &self.headers)
            .field("bytes_read", &self.bytes_read())
            .finish_non_exhaustive()
    }
}

impl CsvRecords {
    /// Opens a file and reads its first record (the header, or the record that gives the
    /// field count). Fails like [`CsvRecords::next_record`] when that record is broken.
    pub fn open(path: &Path, opts: &CsvReadOptions) -> AppResult<CsvRecords> {
        opts.check()?;
        let (file, _) = open_file(path)?;
        Self::from_reader(Box::new(file), opts)
    }

    /// Like [`CsvRecords::open`] for bytes that do not come from a file.
    pub fn from_reader(
        reader: Box<dyn Read + Send>,
        opts: &CsvReadOptions,
    ) -> AppResult<CsvRecords> {
        Self::with_limits(reader, opts, LIMITS)
    }

    fn with_limits(
        reader: Box<dyn Read + Send>,
        opts: &CsvReadOptions,
        limits: Limits,
    ) -> AppResult<CsvRecords> {
        opts.check()?;
        let mut parser =
            Parser::new(reader, opts.delimiter, opts.quote, limits).map_err(Fail::into_app)?;
        let first = match parser.read_record().map_err(Fail::into_app)? {
            Some(line) => Some(Record {
                line,
                fields: parser.decode(line, opts.encoding).map_err(Fail::into_app)?,
            }),
            None => None,
        };
        let expected = first.as_ref().map(|record| record.fields.len());
        let (headers, pending) = match first {
            None => (Vec::new(), None),
            Some(record) if opts.header => (record.fields, None),
            Some(record) => (
                (1..=record.fields.len()).map(column_name).collect(),
                Some(record),
            ),
        };
        Ok(CsvRecords {
            parser,
            encoding: opts.encoding,
            headers,
            expected,
            pending,
            failed: None,
        })
    }

    /// The column names: the first record as the file has it (empty and repeated names
    /// included), or `column_1…` for a file read without header. Empty for an empty file.
    pub fn headers(&self) -> &[String] {
        &self.headers
    }

    /// The next record, `None` at the end of the file. Errors are `Invalid` and start
    /// with the line of the record (`line 12: 3 fields, expected 5`, `line 12: not valid
    /// UTF-8 (try Windows-1252)`, `line 12: a quoted field is never closed`), or `Io`.
    /// After an error every call returns it again: nothing is read past a broken record.
    pub fn next_record(&mut self) -> AppResult<Option<Record>> {
        if let Some(fail) = &self.failed {
            return Err(fail.clone().into_app());
        }
        self.read().map_err(|fail| {
            self.failed = Some(fail.clone());
            fail.into_app()
        })
    }

    fn read(&mut self) -> Result<Option<Record>, Fail> {
        if let Some(record) = self.pending.take() {
            return Ok(Some(record));
        }
        let Some(line) = self.parser.read_record()? else {
            return Ok(None);
        };
        let found = self.parser.field_count();
        if let Some(expected) = self.expected
            && found != expected
        {
            return Err(Fail::at(line, count_text(found, expected)));
        }
        Ok(Some(Record {
            line,
            fields: self.parser.decode(line, self.encoding)?,
        }))
    }

    /// The line of the record [`CsvRecords::next_record`] failed on, when the error is
    /// about one.
    pub fn failed_line(&self) -> Option<u64> {
        self.failed.as_ref().and_then(|fail| fail.line)
    }

    /// Bytes of the file parsed so far (the file size once the last record is read).
    pub fn bytes_read(&self) -> u64 {
        self.parser.consumed
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use super::*;

    const GIB: u64 = 1024 * 1024 * 1024;

    fn opts(delimiter: char) -> CsvReadOptions {
        CsvReadOptions {
            delimiter,
            quote: '"',
            encoding: CsvEncoding::Utf8,
            header: true,
        }
    }

    fn reader(data: &[u8], o: &CsvReadOptions) -> AppResult<CsvRecords> {
        CsvRecords::from_reader(Box::new(Cursor::new(data.to_vec())), o)
    }

    fn drain(records: &mut CsvRecords) -> AppResult<Vec<Record>> {
        let mut rows = Vec::new();
        while let Some(record) = records.next_record()? {
            rows.push(record);
        }
        Ok(rows)
    }

    /// Headers and records of `data`.
    fn read_all(data: &[u8], o: &CsvReadOptions) -> AppResult<(Vec<String>, Vec<Record>)> {
        let mut records = reader(data, o)?;
        let rows = drain(&mut records)?;
        Ok((records.headers().to_vec(), rows))
    }

    fn rec(line: u64, fields: &[&str]) -> Record {
        Record {
            line,
            fields: fields.iter().map(|f| (*f).to_owned()).collect(),
        }
    }

    fn strings(fields: &[&str]) -> Vec<String> {
        fields.iter().map(|f| (*f).to_owned()).collect()
    }

    fn temp(data: &[u8]) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(data).unwrap();
        file.flush().unwrap();
        file
    }

    fn preview_of(data: &[u8], o: &CsvReadOptions, max_rows: usize) -> AppResult<CsvPreview> {
        preview_reader(data, data.len() as u64, o, max_rows, LIMITS)
    }

    /// The same bytes over and over, `left` bytes in all, never held in memory.
    struct Repeat {
        unit: Vec<u8>,
        at: usize,
        left: u64,
        served: Arc<AtomicU64>,
    }

    impl Repeat {
        fn new(unit: &[u8], total: u64) -> (Self, Arc<AtomicU64>) {
            let served = Arc::new(AtomicU64::new(0));
            let repeat = Repeat {
                unit: unit.to_vec(),
                at: 0,
                left: total,
                served: served.clone(),
            };
            (repeat, served)
        }
    }

    impl Read for Repeat {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = (buf.len() as u64).min(self.left) as usize;
            let mut done = 0;
            while done < n {
                let take = (n - done).min(self.unit.len() - self.at);
                buf[done..done + take].copy_from_slice(&self.unit[self.at..self.at + take]);
                self.at = (self.at + take) % self.unit.len();
                done += take;
            }
            self.left -= n as u64;
            self.served.fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        }
    }

    /// Hands out one byte per read: every token is split across two reads.
    struct OneByte(Cursor<Vec<u8>>);

    impl Read for OneByte {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(1);
            self.0.read(&mut buf[..n])
        }
    }

    /// SplitMix64: a fixed sequence for a seed, whatever the version of `rand`.
    struct Seeded(u64);

    impl Seeded {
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

        fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
            &items[self.below(items.len())]
        }
    }

    // ----- options -----

    #[test]
    fn check_accepts_ascii_delimiters_and_two_quotes() {
        for delimiter in [',', ';', '\t', '|', ' ', ':', '#', '~', '\''] {
            opts(delimiter).check().unwrap();
        }
        let mut single = opts(',');
        single.quote = '\'';
        single.check().unwrap();
        // The other quote character is an ordinary delimiter.
        single.delimiter = '"';
        single.check().unwrap();

        // The quote, line breaks, NUL and the other control characters, letters, digits
        // and anything that is not ASCII.
        for delimiter in [
            '"', '\r', '\n', '\0', '\u{1}', '\u{1F}', '\u{7F}', 'a', 'Z', '7', 'é', '\u{2028}',
        ] {
            let err = opts(delimiter).check().unwrap_err();
            assert_eq!(err.kind, ErrorKind::Invalid, "{delimiter:?}");
            assert!(err.message.contains("delimiter"), "{}", err.message);
        }
        for quote in ['`', ',', 'x', '\u{201C}'] {
            let mut bad = opts(';');
            bad.quote = quote;
            let err = bad.check().unwrap_err();
            assert_eq!(err.kind, ErrorKind::Invalid, "{quote:?}");
            assert!(err.message.contains("quote"), "{}", err.message);
        }
        // Every entry point checks them.
        let mut bad = opts(',');
        bad.quote = ',';
        assert_eq!(reader(b"a,b\n", &bad).unwrap_err().kind, ErrorKind::Invalid);
        assert_eq!(
            preview_of(b"a,b\n", &bad, 10).unwrap_err().kind,
            ErrorKind::Invalid
        );
    }

    #[test]
    fn options_wire_shape() {
        assert_eq!(
            serde_json::to_value(opts(',')).unwrap(),
            json!({"delimiter": ",", "quote": "\"", "encoding": "utf8", "header": true})
        );
        let read: CsvReadOptions = serde_json::from_value(
            json!({"delimiter": "\t", "quote": "'", "encoding": "windows1252", "header": false}),
        )
        .unwrap();
        assert_eq!(
            read,
            CsvReadOptions {
                delimiter: '\t',
                quote: '\'',
                encoding: CsvEncoding::Windows1252,
                header: false,
            }
        );
        // No path and no unknown encoding from the webview.
        for bad in [
            json!({"delimiter": ",", "quote": "\"", "encoding": "utf8", "header": true, "path": "/etc/passwd"}),
            json!({"delimiter": ",", "quote": "\"", "encoding": "utf16", "header": true}),
            json!({"delimiter": ",,", "quote": "\"", "encoding": "utf8", "header": true}),
        ] {
            assert!(serde_json::from_value::<CsvReadOptions>(bad).is_err());
        }
    }

    #[test]
    fn preview_and_detection_wire_shape() {
        let preview = preview_of(b"id,,ID\n1,2\n", &opts(','), 10).unwrap();
        assert_eq!(
            serde_json::to_value(&preview).unwrap(),
            json!({
                "options": {"delimiter": ",", "quote": "\"", "encoding": "utf8", "header": true},
                "headers": ["id", "column_2", "column_3"],
                "rows": [["1", "2"]],
                "lines": [2],
                "sizeBytes": 11,
                "headerIssues": [
                    {"field": 1, "kind": "empty", "name": ""},
                    {"field": 2, "kind": "duplicate", "name": "ID"},
                ],
                "problem": {"line": 2, "message": "line 2: 2 fields, expected 3"},
                "truncated": false,
                "inferred": [],
            })
        );
        assert_eq!(
            serde_json::to_value(detect(b"a;b\n1;2\n")).unwrap(),
            json!({
                "options": {"delimiter": ";", "quote": "\"", "encoding": "utf8", "header": true},
                "encodingCertain": true,
                "delimiterCandidates": [
                    {"delimiter": ";", "fields": 2, "records": 2},
                    {"delimiter": ",", "fields": 0, "records": 0},
                    {"delimiter": "\t", "fields": 0, "records": 0},
                    {"delimiter": "|", "fields": 0, "records": 0},
                ],
            })
        );
    }

    // ----- detection -----

    #[test]
    fn sniff_detects_comma_semicolon_tab_pipe() {
        for delimiter in [',', ';', '\t', '|'] {
            let d = delimiter;
            let text = format!("id{d}name{d}note\n1{d}Ada{d}x\n2{d}Bob{d}y\n");
            assert_eq!(sniff(text.as_bytes()), opts(delimiter), "{delimiter:?}");
        }
        // A spreadsheet export in French: semicolons, decimal commas in the values.
        assert_eq!(sniff(b"nom;prix\nA;3,14\nB;2,50\n").delimiter, ';');
        // Equal scores: the order `,` `;` tab `|`.
        assert_eq!(sniff(b"a,b;c\n1,2;3\n").delimiter, ',');
        assert_eq!(sniff(b"a|b\tc\n1|2\t3\n").delimiter, '\t');
        // Nothing splits anything: the default.
        assert_eq!(sniff(b"name\nAda\nBob\n"), opts(','));
        assert_eq!(sniff(b""), opts(','));
    }

    #[test]
    fn sniff_ignores_delimiters_inside_quoted_fields() {
        // Semicolons and line breaks only inside quotes: they are data.
        let text = b"\"a;b;c\",1\n\"d;e;f\",2\n\"g\n;h;\ni\",3\n";
        let found = detect(text);
        assert_eq!(found.options.delimiter, ',');
        assert_eq!(
            found.delimiter_candidates[0],
            DelimiterCandidate {
                delimiter: ',',
                fields: 2,
                records: 3
            }
        );
        let semicolon = found
            .delimiter_candidates
            .iter()
            .find(|c| c.delimiter == ';')
            .unwrap();
        assert_eq!(semicolon.records, 0);
    }

    #[test]
    fn sniff_returns_candidates_best_first() {
        // `;` splits every record in 3; `,` only two of them (in 2); tab and `|` nothing.
        let found = detect(b"a;b;c\n1,5;x;y\n2,5;x;y\n3;x;y\n");
        assert_eq!(
            found.delimiter_candidates,
            vec![
                DelimiterCandidate {
                    delimiter: ';',
                    fields: 3,
                    records: 4
                },
                DelimiterCandidate {
                    delimiter: ',',
                    fields: 2,
                    records: 2
                },
                DelimiterCandidate {
                    delimiter: '\t',
                    fields: 0,
                    records: 0
                },
                DelimiterCandidate {
                    delimiter: '|',
                    fields: 0,
                    records: 0
                },
            ]
        );
        assert_eq!(found.options.delimiter, ';');
        // Two counts as frequent as each other: the one seen first.
        let tie = detect(b"a,b\n1,2,3\n4,5\n6,7,8\n");
        assert_eq!(tie.delimiter_candidates[0].fields, 2);
        assert_eq!(tie.delimiter_candidates[0].records, 2);
    }

    #[test]
    fn sniff_is_deterministic_and_bounded() {
        // Commas in the sample, semicolons only after it: the sample decides, and the
        // record cut by its end does not vote.
        let mut text = Vec::new();
        while text.len() < SNIFF_BYTES - 100 {
            text.extend_from_slice(b"1,2,3\n");
        }
        text.extend_from_slice(&b"x".repeat(200));
        assert!(text.len() > SNIFF_BYTES);
        let records_in_sample = SNIFF_RECORDS;
        text.extend_from_slice(b"\n");
        for _ in 0..100_000 {
            text.extend_from_slice(b"a;b;c;d;\xE9\n");
        }
        let first = detect(&text);
        assert_eq!(first, detect(&text));
        assert_eq!(first, detect(&text[..SNIFF_BYTES]));
        assert_eq!(first.options, opts(','));
        assert!(first.encoding_certain);
        assert_eq!(first.delimiter_candidates[0].records, records_in_sample);

        // Only the first records vote, even in a sample full of other lines.
        let mut late = b"a,b\n".repeat(SNIFF_RECORDS);
        late.extend_from_slice(&b"a;b;c\n".repeat(500));
        assert_eq!(sniff(&late).delimiter, ',');

        // A sample whose only record is cut by its end has nothing to count.
        let mut unit = b"x".repeat(4095);
        unit.push(b';');
        let cut = unit.repeat(SNIFF_BYTES / 4096);
        assert_eq!(cut.len(), SNIFF_BYTES);
        assert_eq!(detect(&cut).delimiter_candidates[0].records, 0);
        // The same bytes as a whole (shorter) file are one record.
        let whole = detect(&cut[..SNIFF_BYTES - 4096]);
        assert_eq!(whole.options.delimiter, ';');
        assert_eq!(
            whole.delimiter_candidates[0],
            DelimiterCandidate {
                delimiter: ';',
                fields: 16,
                records: 1
            }
        );
    }

    #[test]
    fn sniff_detects_windows_1252() {
        let found = detect(b"nom;ville\nJos\xE9;Orl\xE9ans\n");
        assert_eq!(
            found.options,
            CsvReadOptions {
                delimiter: ';',
                quote: '"',
                encoding: CsvEncoding::Windows1252,
                header: true,
            }
        );
        assert!(!found.encoding_certain, "the fallback is a guess");
        let (_, rows) = read_all(b"nom;ville\nJos\xE9;Orl\xE9ans\n", &found.options).unwrap();
        assert_eq!(rows, vec![rec(2, &["José", "Orléans"])]);
    }

    #[test]
    fn detection_reports_encoding_certainty() {
        let certain = |head: &[u8]| {
            let found = detect(head);
            (found.options.encoding, found.encoding_certain)
        };
        assert_eq!(certain(b"a,b\n1,2\n"), (CsvEncoding::Utf8, true));
        assert_eq!(
            certain("nom\nJosé €\n".as_bytes()),
            (CsvEncoding::Utf8, true)
        );
        assert_eq!(certain(b"\xEF\xBB\xBFa,b\n"), (CsvEncoding::Utf8, true));
        // One invalid byte anywhere in the sample is enough to leave UTF-8.
        let mut mixed = "é,".repeat(1000).into_bytes();
        mixed.push(0xE9);
        mixed.extend_from_slice(b"\n");
        assert_eq!(certain(&mixed), (CsvEncoding::Windows1252, false));
        // Overlong and surrogate forms are not UTF-8.
        assert_eq!(certain(b"a\xC0\xAFb\n"), (CsvEncoding::Windows1252, false));
        assert_eq!(
            certain(b"a\xED\xA0\x80b\n"),
            (CsvEncoding::Windows1252, false)
        );
        // UTF-16 is never decoded as Windows-1252: reading refuses the file.
        assert_eq!(certain(b"\xFF\xFEa\x00,\x00"), (CsvEncoding::Utf8, false));
        assert_eq!(certain(b"\xFE\xFF\x00a\x00,"), (CsvEncoding::Utf8, false));
    }

    #[test]
    fn sniff_tolerates_a_cut_character_only_in_a_full_sample() {
        // "é" is C3 A9: the sample ends between the two bytes.
        let mut full = b"a".repeat(SNIFF_BYTES - 1);
        full.extend_from_slice("é".as_bytes());
        full.extend_from_slice(b"\n");
        assert_eq!(detect(&full).options.encoding, CsvEncoding::Utf8);
        assert_eq!(
            detect(&full[..SNIFF_BYTES]).options.encoding,
            CsvEncoding::Utf8
        );
        // A whole file that ends in half a character is not UTF-8.
        let found = detect(b"a,b\n1,\xC3");
        assert_eq!(found.options.encoding, CsvEncoding::Windows1252);
        assert!(!found.encoding_certain);
    }

    #[test]
    fn read_head_stops_at_the_sample_size() {
        let small = temp(b"a,b\n1,2\n");
        assert_eq!(read_head(small.path()).unwrap(), b"a,b\n1,2\n");
        let big = temp(&b"0123456789abcdef".repeat(SNIFF_BYTES / 8));
        assert_eq!(read_head(big.path()).unwrap().len(), SNIFF_BYTES);
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_head(dir.path()).unwrap_err().kind, ErrorKind::Invalid);
    }

    // ----- byte order marks and encodings -----

    #[test]
    fn bom_is_stripped() {
        let data = b"\xEF\xBB\xBFid,name\n1,Ada\n";
        let file = temp(data);
        let head = read_head(file.path()).unwrap();
        assert_eq!(sniff(&head), opts(','));
        let mut records = CsvRecords::open(file.path(), &opts(',')).unwrap();
        assert_eq!(records.headers(), ["id", "name"]);
        assert_eq!(drain(&mut records).unwrap(), vec![rec(2, &["1", "Ada"])]);
        assert_eq!(records.bytes_read(), data.len() as u64);
        assert_eq!(
            preview(file.path(), &opts(','), 10).unwrap().headers,
            ["id", "name"]
        );

        // A quote right after the mark still opens a quoted field.
        let (headers, _) = read_all(b"\xEF\xBB\xBF\"id,x\",name\n", &opts(',')).unwrap();
        assert_eq!(headers, ["id,x", "name"]);
        // Only at the very start: later it is data (U+FEFF), kept.
        let (_, rows) = read_all(b"a\n\xEF\xBB\xBFb\n", &opts(',')).unwrap();
        assert_eq!(rows, vec![rec(2, &["\u{FEFF}b"])]);
        // The mark alone is an empty file.
        assert_eq!(
            read_all(b"\xEF\xBB\xBF", &opts(',')).unwrap(),
            (vec![], vec![])
        );
        // The mark says UTF-8 even when the user picked Windows-1252: no "ï»¿" in a name.
        let mut latin = opts(',');
        latin.encoding = CsvEncoding::Windows1252;
        assert_eq!(read_all(data, &latin).unwrap().0, ["id", "name"]);
    }

    #[test]
    fn utf16_and_utf32_boms_are_refused() {
        let files: [&[u8]; 4] = [
            b"\xFF\xFEa\x00,\x00b\x00\n\x001\x00,\x002\x00\n\x00",
            b"\xFE\xFF\x00a\x00,\x00b\x00\n\x001\x00,\x002\x00\n",
            b"\xFF\xFE\x00\x00a\x00\x00\x00",
            b"\x00\x00\xFE\xFFa\x00\x00\x00",
        ];
        for data in files {
            for encoding in [CsvEncoding::Utf8, CsvEncoding::Windows1252] {
                let mut o = opts(',');
                o.encoding = encoding;
                let err = reader(data, &o).unwrap_err();
                assert_eq!(err.kind, ErrorKind::Invalid);
                assert!(err.message.contains("UTF-16"), "{}", err.message);
                let err = preview_of(data, &o, 10).unwrap_err();
                assert!(err.message.contains("UTF-16"), "{}", err.message);
            }
            // Detection never proposes to decode it as Windows-1252 either.
            assert_eq!(sniff(data).encoding, CsvEncoding::Utf8);
        }
    }

    #[test]
    fn nul_bytes_are_refused_with_the_line() {
        // UTF-16 without a mark is valid UTF-8 full of NULs: never imported as such.
        let utf16 = b"a\x00,\x00b\x00\n\x001\x00,\x002\x00\n\x00";
        let err = reader(utf16, &opts(',')).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(
            err.message.starts_with("line 1: a NUL byte"),
            "{}",
            err.message
        );

        for encoding in [CsvEncoding::Utf8, CsvEncoding::Windows1252] {
            let mut o = opts(',');
            o.encoding = encoding;
            let mut records = reader(b"a,b\n1,2\n3,x\x00y\n5,6\n", &o).unwrap();
            assert_eq!(records.next_record().unwrap(), Some(rec(2, &["1", "2"])));
            let err = records.next_record().unwrap_err();
            assert!(
                err.message.starts_with("line 3: a NUL byte"),
                "{}",
                err.message
            );
            assert_eq!(records.failed_line(), Some(3));
        }
        // Inside quotes too.
        let err = read_all(b"a\n\"x\x00\"\n", &opts(',')).unwrap_err();
        assert!(
            err.message.starts_with("line 2: a NUL byte"),
            "{}",
            err.message
        );
    }

    #[test]
    fn invalid_utf8_reports_line() {
        let mut data = b"id,name\n".to_vec();
        for i in 2..12 {
            data.extend_from_slice(format!("{i},é\n").as_bytes());
        }
        data.extend_from_slice(b"12,Jos\xE9\n13,ok\n");
        let mut records = reader(&data, &opts(',')).unwrap();
        for line in 2..12 {
            assert_eq!(records.next_record().unwrap().unwrap().line, line);
        }
        let err = records.next_record().unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, "line 12: not valid UTF-8 (try Windows-1252)");
        assert_eq!(records.failed_line(), Some(12));

        // A broken header fails at open.
        let err = reader(b"id,n\xFFm\n1,2\n", &opts(',')).unwrap_err();
        assert_eq!(err.message, "line 1: not valid UTF-8 (try Windows-1252)");
        // A character cut in two by a delimiter is not one character.
        let err = read_all(b"a,b\n\xC3,\xA9\n", &opts(',')).unwrap_err();
        assert_eq!(err.message, "line 2: not valid UTF-8 (try Windows-1252)");
        // Overlong forms, surrogates and a cut last character are refused, never replaced.
        for bad in [&b"a\n\xC0\xAF\n"[..], b"a\n\xED\xA0\x80\n", b"a\nx\xE2\x82"] {
            let err = read_all(bad, &opts(',')).unwrap_err();
            assert_eq!(err.message, "line 2: not valid UTF-8 (try Windows-1252)");
        }
        // The same bytes read as Windows-1252, as the message says.
        let mut latin = opts(',');
        latin.encoding = CsvEncoding::Windows1252;
        let (_, rows) = read_all(&data, &latin).unwrap();
        assert_eq!(rows[10], rec(12, &["12", "José"]));
    }

    #[test]
    fn windows_1252_table_matches_whatwg() {
        for (byte, expected) in [
            (0x80u8, '€'),
            (0x8A, 'Š'),
            (0x9F, 'Ÿ'),
            (0x81, '\u{0081}'),
            (0xE9, 'é'),
        ] {
            assert_eq!(
                decode_windows_1252(&[byte]),
                expected.to_string(),
                "{byte:#x}"
            );
        }
        // index-windows-1252.txt of the Encoding standard, 0x80 to 0x9F.
        let high: Vec<u8> = (0x80..=0x9F).collect();
        assert_eq!(
            decode_windows_1252(&high),
            "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8D}Ž\u{8F}\u{90}‘’“”•–—˜™š›œ\u{9D}žŸ"
        );
        // Everything else is the code point of the byte.
        for byte in (0x00..=0x7F).chain(0xA0..=0xFF) {
            assert_eq!(
                decode_windows_1252(&[byte]),
                char::from(byte).to_string(),
                "{byte:#x}"
            );
        }
        assert_eq!(decode_windows_1252(b"caf\xE9 \x80 5"), "café € 5");
        assert_eq!(decode_windows_1252(b""), "");
    }

    // ----- records -----

    #[test]
    fn quoted_fields_with_delimiters_and_newlines() {
        let data = b"a,b\n\"x,1\",\"line1\nline2\"\n\"say \"\"hi\"\"\",\"\"\n\"\r\n\",\" pad \"\n";
        let (headers, rows) = read_all(data, &opts(',')).unwrap();
        assert_eq!(headers, ["a", "b"]);
        assert_eq!(
            rows,
            vec![
                rec(2, &["x,1", "line1\nline2"]),
                rec(4, &["say \"hi\"", ""]),
                rec(5, &["\r\n", " pad "]),
            ]
        );
        // A quote that does not open a field is an ordinary character.
        let (_, rows) = read_all(b"a,b\n5\" disk, \"x\"\n", &opts(',')).unwrap();
        assert_eq!(rows, vec![rec(2, &["5\" disk", " \"x\""])]);
    }

    #[test]
    fn values_stay_text_untouched() {
        let data = b"a,b,c,d\n007, 1e5 ,2024-01-02,NULL\n+1.50,\"  \",0x00FF,\\N\n,\"\",null,TRUE\n\t,x ,\" y\",1.0\n";
        let (_, rows) = read_all(data, &opts(',')).unwrap();
        assert_eq!(
            rows,
            vec![
                rec(2, &["007", " 1e5 ", "2024-01-02", "NULL"]),
                rec(3, &["+1.50", "  ", "0x00FF", "\\N"]),
                // An empty field and `""` are the same empty text.
                rec(4, &["", "", "null", "TRUE"]),
                rec(5, &["\t", "x ", " y", "1.0"]),
            ]
        );
    }

    #[test]
    fn line_numbers_follow_physical_lines() {
        let data = b"id,note\n1,\"a\nb\nc\"\n2,x\n\n3,\"p\r\nq\"\r\n4,z";
        let (_, rows) = read_all(data, &opts(',')).unwrap();
        assert_eq!(
            rows,
            vec![
                rec(2, &["1", "a\nb\nc"]),
                rec(5, &["2", "x"]),
                rec(7, &["3", "p\r\nq"]),
                rec(9, &["4", "z"]),
            ]
        );
        // The line of an error is the line its record starts on.
        let err = read_all(b"id,note\n1,\"a\nb\"\n2,\"c\nd\",extra\n", &opts(',')).unwrap_err();
        assert_eq!(err.message, "line 4: 3 fields, expected 2");
    }

    #[test]
    fn lone_cr_and_mixed_line_breaks() {
        // Old Mac files: CR only.
        let (headers, rows) = read_all(b"a,b\r1,2\r3,4\r", &opts(',')).unwrap();
        assert_eq!(headers, ["a", "b"]);
        assert_eq!(rows, vec![rec(2, &["1", "2"]), rec(3, &["3", "4"])]);
        // CRLF, LF and CR in one file, each one line.
        let (_, rows) = read_all(b"a,b\r\n1,2\n3,4\r5,6\r\n\r\n7,8", &opts(',')).unwrap();
        assert_eq!(
            rows,
            vec![
                rec(2, &["1", "2"]),
                rec(3, &["3", "4"]),
                rec(4, &["5", "6"]),
                rec(6, &["7", "8"]),
            ]
        );
        // Inside quotes line breaks are data, kept byte for byte, and still counted.
        let (_, rows) = read_all(b"a\n\"x\ry\r\nz\n\r\"\nend\n", &opts(',')).unwrap();
        assert_eq!(rows, vec![rec(2, &["x\ry\r\nz\n\r"]), rec(7, &["end"])]);
    }

    #[test]
    fn blank_lines_are_skipped() {
        let (_, rows) = read_all(b"\n\na,b\n\n1,2\n\r\n\n3,4\n\n\n", &opts(',')).unwrap();
        assert_eq!(rows, vec![rec(5, &["1", "2"]), rec(8, &["3", "4"])]);
        // `""` is a record of one empty field, not an empty line.
        let (_, rows) = read_all(b"a\n\"\"\n\nx\n", &opts(',')).unwrap();
        assert_eq!(rows, vec![rec(2, &[""]), rec(4, &["x"])]);
        // A line of spaces is not empty: it is a record, here with the wrong field count.
        let err = read_all(b"a,b\n1,2\n   \n", &opts(',')).unwrap_err();
        assert_eq!(err.message, "line 3: 1 field, expected 2");
    }

    #[test]
    fn empty_file_and_header_only() {
        for header in [true, false] {
            let mut o = opts(',');
            o.header = header;
            for data in [&b""[..], b"\n", b"\r\n\r\n\n"] {
                let (headers, rows) = read_all(data, &o).unwrap();
                assert!(headers.is_empty() && rows.is_empty(), "{data:?}");
                let shown = preview_of(data, &o, 10).unwrap();
                assert!(shown.headers.is_empty() && shown.rows.is_empty());
                assert_eq!(shown.problem, None);
            }
        }
        for data in [&b"id,name"[..], b"id,name\n", b"id,name\r\n\r\n"] {
            let mut records = reader(data, &opts(',')).unwrap();
            assert_eq!(records.headers(), ["id", "name"]);
            assert_eq!(records.next_record().unwrap(), None);
            // The end stays the end.
            assert_eq!(records.next_record().unwrap(), None);
            assert_eq!(records.bytes_read(), data.len() as u64);
            let shown = preview_of(data, &opts(','), 10).unwrap();
            assert_eq!(shown.headers, ["id", "name"]);
            assert!(shown.rows.is_empty());
        }
        let empty = temp(b"");
        let mut records = CsvRecords::open(empty.path(), &opts(',')).unwrap();
        assert!(records.headers().is_empty());
        assert_eq!(records.next_record().unwrap(), None);
        assert_eq!(preview(empty.path(), &opts(','), 10).unwrap().size_bytes, 0);
    }

    #[test]
    fn trailing_blank_lines_and_missing_final_newline() {
        let expected = vec![rec(2, &["1", "2"]), rec(3, &["3", ""])];
        for tail in ["", "\n", "\r\n", "\r", "\n\n\n", "\r\n\r\n\r\n"] {
            let data = format!("a,b\n1,2\n3,{tail}");
            let (_, rows) = read_all(data.as_bytes(), &opts(',')).unwrap();
            assert_eq!(rows, expected, "{tail:?}");
        }
        // A quoted field closed by the end of the file.
        let (_, rows) = read_all(b"a,b\n1,\"x\"", &opts(',')).unwrap();
        assert_eq!(rows, vec![rec(2, &["1", "x"])]);
    }

    #[test]
    fn field_count_mismatch_reports_line() {
        let mut data = b"a,b,c,d,e\n".to_vec();
        for _ in 2..12 {
            data.extend_from_slice(b"1,2,3,4,5\n");
        }
        data.extend_from_slice(b"1,2,3\n1,2,3,4,5\n");
        let mut records = reader(&data, &opts(',')).unwrap();
        for line in 2..12 {
            assert_eq!(records.next_record().unwrap().unwrap().line, line);
        }
        let err = records.next_record().unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, "line 12: 3 fields, expected 5");
        assert_eq!(records.failed_line(), Some(12));

        // Too many fields are refused as well: nothing is dropped.
        let err = read_all(b"a,b,c,d,e\n1,2,3,4,5,6\n", &opts(',')).unwrap_err();
        assert_eq!(err.message, "line 2: 6 fields, expected 5");
        // A delimiter at the end of a line is one more (empty) field.
        let err = read_all(b"a,b\n1,2,\n", &opts(',')).unwrap_err();
        assert_eq!(err.message, "line 2: 3 fields, expected 2");
    }

    #[test]
    fn errors_are_sticky() {
        let mut records = reader(b"a,b\n1,2\n3\n4,5\n", &opts(',')).unwrap();
        assert_eq!(records.failed_line(), None);
        assert_eq!(records.next_record().unwrap(), Some(rec(2, &["1", "2"])));
        let first = records.next_record().unwrap_err();
        assert_eq!(first.message, "line 3: 1 field, expected 2");
        // The good record after the broken one is never handed out.
        for _ in 0..3 {
            let again = records.next_record().unwrap_err();
            assert_eq!(again.message, first.message);
            assert_eq!(records.failed_line(), Some(3));
        }
    }

    #[test]
    fn unclosed_quote_reports_line() {
        // The quote opened on line 3 swallows the rest of the file: an error, not a row.
        let data = b"a,b\n1,2\n3,\"x\n4,5\n6,7\n";
        let mut records = reader(data, &opts(',')).unwrap();
        assert_eq!(records.next_record().unwrap(), Some(rec(2, &["1", "2"])));
        let err = records.next_record().unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, "line 3: a quoted field is never closed");
        assert_eq!(records.failed_line(), Some(3));

        // In the header, and as the last byte of the file.
        let err = reader(b"a,\"b\n1,2\n", &opts(',')).unwrap_err();
        assert_eq!(err.message, "line 1: a quoted field is never closed");
        let err = read_all(b"a\n\"", &opts(',')).unwrap_err();
        assert_eq!(err.message, "line 2: a quoted field is never closed");
        // An escaped quote at the end does not close the field.
        let err = read_all(b"a\n\"x\"\"", &opts(',')).unwrap_err();
        assert_eq!(err.message, "line 2: a quoted field is never closed");
    }

    #[test]
    fn text_after_a_closing_quote_is_refused() {
        // Without this rule the quote opened on line 2 would be "closed" by the one on
        // line 4 and three lines would become one row of two fields, silently.
        let data = b"a,b\n1,\"x\n2,y\n3,\"z\n4,w\n";
        let err = read_all(data, &opts(',')).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, "line 2: text after a closing quote");

        for bad in [&b"a\n\"x\"y\n"[..], b"a\n\"x\" \n", b"a,b\n\"x\" ,y\n"] {
            let err = read_all(bad, &opts(',')).unwrap_err();
            assert_eq!(err.message, "line 2: text after a closing quote", "{bad:?}");
        }
    }

    #[test]
    fn single_quote_option() {
        let mut o = opts(',');
        o.quote = '\'';
        let data = b"a,b\n'x,1','it''s'\n\"q\",'multi\nline'\n";
        let (_, rows) = read_all(data, &o).unwrap();
        assert_eq!(
            rows,
            vec![rec(2, &["x,1", "it's"]), rec(3, &["\"q\"", "multi\nline"])]
        );
        // With the default quote the apostrophes are data and the commas split.
        let err = read_all(data, &opts(',')).unwrap_err();
        assert_eq!(err.message, "line 2: 3 fields, expected 2");
        let err = read_all(b"a\n'x\n", &o).unwrap_err();
        assert_eq!(err.message, "line 2: a quoted field is never closed");
    }

    #[test]
    fn no_header_names_columns() {
        let mut o = opts(',');
        o.header = false;
        let mut records = reader(b"1,Ada\n2,Bob\n", &o).unwrap();
        assert_eq!(records.headers(), ["column_1", "column_2"]);
        assert_eq!(
            drain(&mut records).unwrap(),
            vec![rec(1, &["1", "Ada"]), rec(2, &["2", "Bob"])]
        );
        // The first record gives the field count.
        let err = read_all(b"1,Ada\n2\n", &o).unwrap_err();
        assert_eq!(err.message, "line 2: 1 field, expected 2");

        let shown = preview_of(b"1,Ada\n2,Bob\n", &o, 10).unwrap();
        assert_eq!(shown.headers, ["column_1", "column_2"]);
        assert_eq!(
            shown.rows,
            vec![strings(&["1", "Ada"]), strings(&["2", "Bob"])]
        );
        assert_eq!(shown.lines, [1, 2]);
        assert!(shown.header_issues.is_empty());
    }

    #[test]
    fn reader_errors_surface_as_io() {
        struct Broken(usize);
        impl Read for Broken {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.0 += 1;
                match self.0 {
                    1 => {
                        buf[..8].copy_from_slice(b"a,b\n1,2\n");
                        Ok(8)
                    }
                    // Not an error: the read is tried again.
                    2 => Err(std::io::ErrorKind::Interrupted.into()),
                    _ => Err(std::io::Error::other("the disk went away")),
                }
            }
        }
        let mut records = CsvRecords::from_reader(Box::new(Broken(0)), &opts(',')).unwrap();
        assert_eq!(records.next_record().unwrap(), Some(rec(2, &["1", "2"])));
        let err = records.next_record().unwrap_err();
        assert_eq!(err.kind, ErrorKind::Io);
        assert!(
            err.message.contains("the disk went away"),
            "{}",
            err.message
        );
        assert_eq!(records.failed_line(), None);
        assert_eq!(records.next_record().unwrap_err().kind, ErrorKind::Io);
        // A preview has nothing to show for a file that cannot be read.
        let err = preview_reader(Broken(0), 0, &opts(','), 10, LIMITS).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Io);
    }

    #[test]
    fn files_that_are_not_regular_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let err = CsvRecords::open(dir.path(), &opts(',')).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(
            preview(dir.path(), &opts(','), 10).unwrap_err().kind,
            ErrorKind::Invalid
        );
        let missing = dir.path().join("missing.csv");
        assert_eq!(
            CsvRecords::open(&missing, &opts(',')).unwrap_err().kind,
            ErrorKind::Io
        );
        assert_eq!(
            preview(&missing, &opts(','), 10).unwrap_err().kind,
            ErrorKind::Io
        );
    }

    /// Nobody ever writes to this FIFO: an open that waited for a writer would hang the
    /// test. It opens at once and is refused on the handle.
    #[cfg(unix)]
    #[test]
    fn a_fifo_is_refused_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe.csv");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        let err = CsvRecords::open(&fifo, &opts(',')).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, "this is not a regular file");
        assert_eq!(
            preview(&fifo, &opts(','), 10).unwrap_err().kind,
            ErrorKind::Invalid
        );
        assert_eq!(read_head(&fifo).unwrap_err().kind, ErrorKind::Invalid);

        // A link to a regular file is the file: the user may well pick one.
        let target = dir.path().join("data.csv");
        std::fs::write(&target, "a,b\n1,2\n").unwrap();
        let link = dir.path().join("link.csv");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mut records = CsvRecords::open(&link, &opts(',')).unwrap();
        assert_eq!(drain(&mut records).unwrap(), vec![rec(2, &["1", "2"])]);
    }

    #[test]
    fn one_byte_reads_give_the_same_records() {
        let data = "\u{FEFF}id;note\r\n1;\"a;\"\"b\"\"\r\nc\"\r\n\r\n2;é€\r3;\n4;x".as_bytes();
        let o = opts(';');
        let whole = read_all(data, &o).unwrap();
        assert_eq!(
            whole.1,
            vec![
                rec(2, &["1", "a;\"b\"\r\nc"]),
                rec(5, &["2", "é€"]),
                rec(6, &["3", ""]),
                rec(7, &["4", "x"]),
            ]
        );
        let mut slow =
            CsvRecords::from_reader(Box::new(OneByte(Cursor::new(data.to_vec()))), &o).unwrap();
        assert_eq!(slow.headers(), whole.0);
        assert_eq!(drain(&mut slow).unwrap(), whole.1);
        assert_eq!(slow.bytes_read(), data.len() as u64);
    }

    // ----- limits -----

    #[test]
    fn oversized_record_is_refused_without_reading_the_rest() {
        let slack = 2 * READ_BUF as u64;
        // One line of 1 GiB without any line break.
        let (endless, served) = Repeat::new(&b"x".repeat(4096), GIB);
        let err = CsvRecords::from_reader(Box::new(endless), &opts(',')).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(
            err.message,
            "line 1: a record is longer than 64 MiB (is a quote left open?)"
        );
        assert!(served.load(Ordering::Relaxed) <= MAX_RECORD_BYTES as u64 + slack);

        // A quote opened on line 3 in front of 1 GiB of lines: the error names line 3 and
        // the reader stops at the limit instead of swallowing the file.
        let (lines, served) = Repeat::new(b"4,some text that never ends\n", GIB);
        let source = Cursor::new(b"a,b\n1,2\n3,\"".to_vec()).chain(lines);
        let mut records = CsvRecords::from_reader(Box::new(source), &opts(',')).unwrap();
        assert_eq!(records.next_record().unwrap(), Some(rec(2, &["1", "2"])));
        let err = records.next_record().unwrap_err();
        assert_eq!(
            err.message,
            "line 3: a record is longer than 64 MiB (is a quote left open?)"
        );
        assert_eq!(records.failed_line(), Some(3));
        assert!(served.load(Ordering::Relaxed) <= MAX_RECORD_BYTES as u64 + slack);
        // The buffer of the refused record is bounded by the limit (a doubling at most).
        assert!(records.parser.buffered() <= 2 * MAX_RECORD_BYTES + READ_BUF + 1024 * 1024);
    }

    #[test]
    fn record_limit_is_exact() {
        let limits = Limits {
            record_bytes: 10,
            fields: 4,
            ..LIMITS
        };
        let read = |data: &[u8]| {
            CsvRecords::with_limits(Box::new(Cursor::new(data.to_vec())), &opts(','), limits)
                .and_then(|mut records| drain(&mut records))
        };
        // Ten bytes of field text pass, quotes and delimiters not counted.
        assert_eq!(read(b"a\n\"0123456789\"\n").unwrap().len(), 1);
        assert_eq!(read(b"a,b,c,d\n012,345,67,89\n").unwrap().len(), 1);
        let err = read(b"a\n01234567890\n").unwrap_err();
        assert_eq!(
            err.message,
            "line 2: a record is longer than 10 bytes (is a quote left open?)"
        );
        let err = read(b"a,b\n012345,\"6789\"\"\"\n").unwrap_err();
        assert!(
            err.message.starts_with("line 2: a record is longer"),
            "{}",
            err.message
        );
        // Four fields pass, five do not.
        let err = read(b"a,b,c,d,e\n").unwrap_err();
        assert_eq!(err.message, "line 1: more than 4 fields");
        let err = read(b"a,b,c,d\n1,2,3,4,\n").unwrap_err();
        assert_eq!(err.message, "line 2: more than 4 fields");
    }

    #[test]
    fn a_million_columns_are_refused() {
        let mut data = b"c,".repeat(1_000_000);
        data.extend_from_slice(b"c\n1,2\n");
        let err = reader(&data, &opts(',')).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(
            err.message,
            format!("line 1: more than {MAX_FIELDS} fields")
        );
        // The preview says so too and keeps nothing of the line.
        let shown = preview_of(&data, &opts(','), 10).unwrap();
        assert!(shown.headers.is_empty() && shown.rows.is_empty());
        assert_eq!(
            shown.problem.unwrap().message,
            format!("line 1: more than {MAX_FIELDS} fields")
        );
        // Detection survives it and proposes nothing for this delimiter.
        let found = detect(&data);
        assert!(found.delimiter_candidates.iter().all(|c| c.records == 0));
        // The limit itself passes.
        let mut wide = b"c,".repeat(MAX_FIELDS - 1);
        wide.extend_from_slice(b"c\n");
        assert_eq!(
            reader(&wide, &opts(',')).unwrap().headers().len(),
            MAX_FIELDS
        );
    }

    #[test]
    fn reads_a_large_file_incrementally() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        {
            let mut out = std::io::BufWriter::new(file.as_file_mut());
            out.write_all(b"id,name,note\r\n").unwrap();
            for i in 0..200_000 {
                let line = format!("{i},name-{i},\"some text, quoted\"\r\n");
                out.write_all(line.as_bytes()).unwrap();
            }
            out.flush().unwrap();
        }
        let size = file.as_file().metadata().unwrap().len();
        let mut records = CsvRecords::open(file.path(), &opts(',')).unwrap();
        assert_eq!(records.headers(), ["id", "name", "note"]);
        // Opening read the header, not the file.
        assert!(records.bytes_read() < 100);
        let mut last = records.bytes_read();
        let mut count = 0u64;
        while let Some(record) = records.next_record().unwrap() {
            assert_eq!(record.line, count + 2);
            assert_eq!(
                record.fields,
                [
                    count.to_string(),
                    format!("name-{count}"),
                    "some text, quoted".to_owned()
                ]
            );
            assert!(
                records.bytes_read() > last,
                "bytes_read grows with every record"
            );
            last = records.bytes_read();
            // Never more than the read buffer and one small record.
            assert!(records.parser.buffered() <= READ_BUF + 4096);
            count += 1;
        }
        assert_eq!(count, 200_000);
        assert_eq!(records.bytes_read(), size);
    }

    /// Reads `total` bytes that exist nowhere (256 KiB records generated while they are
    /// read) and checks that the buffers never grow.
    fn stream_in_constant_memory(total: u64) {
        let mut unit = Vec::new();
        for field in 0..4 {
            unit.extend_from_slice(&b"abcdefgh".repeat(8 * 1024 - 1));
            unit.extend_from_slice(if field < 3 { b"1234567," } else { b"1234567\n" });
        }
        assert_eq!(unit.len(), 256 * 1024);
        let (source, served) = Repeat::new(&unit, total);
        let mut o = opts(',');
        o.header = false;
        let mut records = CsvRecords::from_reader(Box::new(source), &o).unwrap();
        let mut count = 0u64;
        let mut most = 0;
        while let Some(record) = records.next_record().unwrap() {
            count += 1;
            assert_eq!(record.line, count);
            assert_eq!(record.fields.len(), 4);
            most = most.max(records.parser.buffered());
        }
        assert_eq!(count, total / unit.len() as u64);
        assert_eq!(records.bytes_read(), total);
        assert_eq!(served.load(Ordering::Relaxed), total);
        assert!(
            most <= KEEP_BYTES + READ_BUF,
            "buffers grew to {most} bytes"
        );
    }

    #[test]
    fn one_gigabyte_stream_in_constant_memory() {
        stream_in_constant_memory(GIB);
    }

    /// The same over 10 GiB (past every 32-bit counter): about a minute in a debug build,
    /// so on demand only:
    /// `cargo test --manifest-path src-tauri/Cargo.toml --lib ten_gigabytes -- --ignored`
    #[test]
    #[ignore = "about a minute in a debug build; one_gigabyte_stream_in_constant_memory runs by default"]
    fn ten_gigabytes_stream_in_constant_memory() {
        stream_in_constant_memory(10 * GIB);
    }

    #[test]
    fn empty_lines_are_bounded() {
        let slack = 2 * READ_BUF as u64;
        // 1 GiB of line breaks after the last record: the call that skips them stops at
        // the limit instead of reading to the end of the file.
        let (breaks, served) = Repeat::new(&b"\n".repeat(4096), GIB);
        let source = Cursor::new(b"a,b\n1,2\n".to_vec()).chain(breaks);
        let mut records = CsvRecords::from_reader(Box::new(source), &opts(',')).unwrap();
        assert_eq!(records.next_record().unwrap(), Some(rec(2, &["1", "2"])));
        let err = records.next_record().unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, "line 3: more than 64 MiB of empty lines");
        assert_eq!(records.failed_line(), Some(3));
        assert!(served.load(Ordering::Relaxed) <= MAX_RECORD_BYTES as u64 + slack);

        // A file of nothing but CR: opening it stops at the limit too.
        let (breaks, served) = Repeat::new(&b"\r".repeat(4096), GIB);
        let err = CsvRecords::from_reader(Box::new(breaks), &opts(',')).unwrap_err();
        assert_eq!(err.message, "line 1: more than 64 MiB of empty lines");
        assert!(served.load(Ordering::Relaxed) <= MAX_RECORD_BYTES as u64 + slack);

        // The limit is exact, and CRLF counts for its two bytes.
        let limits = Limits {
            record_bytes: 6,
            ..LIMITS
        };
        let read = |data: &[u8]| {
            CsvRecords::with_limits(Box::new(Cursor::new(data.to_vec())), &opts(','), limits)
                .and_then(|mut records| drain(&mut records))
        };
        assert_eq!(
            read(b"\n\n\n\n\n\na\n\r\n\r\n\r\nb\n").unwrap(),
            vec![rec(11, &["b"])]
        );
        let err = read(b"a\nb\n\n\n\n\n\n\n\nc\n").unwrap_err();
        assert_eq!(err.message, "line 3: more than 6 bytes of empty lines");

        // The preview has its own, smaller budget: it stops there and says so.
        let (breaks, served) = Repeat::new(&b"\r".repeat(4096), GIB);
        let shown = preview_reader(breaks, GIB, &opts(','), 100, LIMITS).unwrap();
        assert!(shown.truncated);
        assert!(shown.headers.is_empty() && shown.rows.is_empty());
        assert_eq!(shown.problem, None);
        assert!(served.load(Ordering::Relaxed) <= PREVIEW_INPUT_BYTES + 1);
    }

    // ----- preview -----

    #[test]
    fn preview_caps_rows_and_field_length() {
        let long = "é".repeat(5_000);
        let mut data = format!("id,text\n1,{long}\n").into_bytes();
        for i in 2..=500 {
            data.extend_from_slice(format!("{i},short\n").as_bytes());
        }
        let file = temp(&data);
        let shown = preview(file.path(), &opts(','), 100).unwrap();
        assert_eq!(shown.options, opts(','));
        assert_eq!(shown.headers, ["id", "text"]);
        assert_eq!(shown.rows.len(), 100);
        assert_eq!(shown.lines, (2..=101).collect::<Vec<u64>>());
        assert_eq!(shown.rows[0][1], "é".repeat(PREVIEW_FIELD_CHARS));
        assert_eq!(shown.rows[0][1].capacity(), shown.rows[0][1].len());
        assert_eq!(shown.rows[99], ["100", "short"]);
        assert_eq!(shown.size_bytes, data.len() as u64);
        assert_eq!(shown.problem, None);
        assert!(!shown.truncated);
        assert_eq!(preview(file.path(), &opts(','), 0).unwrap().rows.len(), 0);

        // Cut for display only: the import reads the whole value.
        let mut records = CsvRecords::open(file.path(), &opts(',')).unwrap();
        assert_eq!(records.next_record().unwrap().unwrap().fields[1], long);

        // Rows stop once what is kept (text and one `String` per field, header included)
        // is above the budget, whatever `max_rows` says.
        let wide = "x".repeat(PREVIEW_FIELD_CHARS);
        let mut row = vec![wide.as_str(); 1_000].join(",");
        row.push('\n');
        let mut big = row.clone().into_bytes();
        for _ in 0..12 {
            big.extend_from_slice(row.as_bytes());
        }
        let shown = preview_of(&big, &opts(','), 1_000).unwrap();
        let cost = |fields: &[String]| -> usize {
            fields.iter().map(|f| f.len() + size_of::<String>()).sum()
        };
        let expected = (PREVIEW_MAX_BYTES - cost(&shown.headers)) / cost(&shown.rows[0]) + 1;
        assert_eq!(shown.rows.len(), expected);
        assert!(expected < 12 && shown.truncated);
        // Empty fields are not free: 100 rows of 16 384 of them are not all kept.
        let mut empty = b"c,".repeat(MAX_FIELDS - 1);
        empty.extend_from_slice(b"c\n");
        let mut line = b",".repeat(MAX_FIELDS - 1);
        line.push(b'\n');
        empty.extend_from_slice(&line.repeat(100));
        let shown = preview_of(&empty, &opts(','), 100).unwrap();
        assert!(
            shown.rows.len() < 30 && shown.truncated,
            "{}",
            shown.rows.len()
        );
        assert_eq!(shown.problem, None);
    }

    #[test]
    fn preview_reads_a_bounded_part_of_the_file() {
        // One field without end after the header: the preview reads its budget, not the
        // file, and does not call the cut field a row or an unclosed quote.
        for start in [&b"a\n"[..], b"a\n\""] {
            let (endless, served) = Repeat::new(&b"x".repeat(4096), GIB);
            let source = Cursor::new(start.to_vec()).chain(endless);
            let shown = preview_reader(source, GIB, &opts(','), 100, LIMITS).unwrap();
            assert_eq!(shown.headers, ["a"]);
            assert!(shown.rows.is_empty() && shown.truncated);
            assert_eq!(shown.problem, None);
            assert!(served.load(Ordering::Relaxed) <= PREVIEW_INPUT_BYTES + 1);
        }

        // Rows of 1 MiB: cut to 1 000 characters each, they would never fill what the
        // preview keeps. The bytes read are what stops it.
        let mut unit = b"x".repeat(1024 * 1024 - 1);
        unit.push(b'\n');
        let (lines, served) = Repeat::new(&unit, GIB);
        let source = Cursor::new(b"a\n".to_vec()).chain(lines);
        let shown = preview_reader(source, GIB, &opts(','), 1_000, LIMITS).unwrap();
        assert_eq!(shown.rows.len(), 15, "the 16th row is cut by the budget");
        assert!(
            shown
                .rows
                .iter()
                .all(|row| row[0].len() == PREVIEW_FIELD_CHARS)
        );
        assert_eq!(shown.lines, (2..=16).collect::<Vec<u64>>());
        assert!(shown.truncated);
        assert_eq!(shown.problem, None);
        assert!(served.load(Ordering::Relaxed) <= PREVIEW_INPUT_BYTES + 1);

        // What the cut means, with a budget of 10 bytes.
        let limits = Limits {
            preview_bytes: 10,
            ..LIMITS
        };
        let look = |data: &[u8]| preview_reader(data, data.len() as u64, &opts(','), 100, limits);
        // A record cut by the budget is not shown.
        let shown = look(b"a,b\n1,2\n3,4\n5,6\n").unwrap();
        assert_eq!(shown.rows, vec![strings(&["1", "2"])]);
        assert!(shown.truncated);
        assert_eq!(shown.problem, None);
        // A quote that the budget leaves open is not reported as unclosed.
        let shown = look(b"a,b\n1,\"xxxxxxxxxx\"\n").unwrap();
        assert!(shown.rows.is_empty() && shown.truncated);
        assert_eq!(shown.problem, None);
        // A file that ends exactly at the budget is whole: its last record counts, and
        // so does its unclosed quote.
        let shown = look(b"a,b\n1,2\n3,").unwrap();
        assert_eq!(shown.rows, vec![strings(&["1", "2"]), strings(&["3", ""])]);
        assert!(!shown.truncated);
        let shown = look(b"a,b\n1,2\n\"3").unwrap();
        assert!(!shown.truncated);
        assert_eq!(shown.problem.unwrap().line, Some(3));
        // A problem in a complete record is still a problem under a cut.
        let shown = look(b"a,b\n1\n3,4\n5,6\n").unwrap();
        assert!(shown.truncated);
        assert_eq!(
            shown.problem.unwrap().message,
            "line 2: 1 field, expected 2"
        );
    }

    #[test]
    fn preview_reports_header_issues() {
        let data = "id,,Name, name ,ID,  ,column_2,x\n1,2,3,4,5,6,7,8\n".as_bytes();
        let shown = preview_of(data, &opts(','), 10).unwrap();
        assert_eq!(
            shown.headers,
            [
                "id",
                "column_2_2",
                "Name",
                "column_4",
                "column_5",
                "column_6",
                "column_2",
                "x"
            ]
        );
        let issue = |field, kind, name: &str| HeaderIssue {
            field,
            kind,
            name: name.to_owned(),
        };
        assert_eq!(
            shown.header_issues,
            vec![
                issue(1, HeaderIssueKind::Empty, ""),
                issue(3, HeaderIssueKind::Duplicate, " name "),
                issue(4, HeaderIssueKind::Duplicate, "ID"),
                issue(5, HeaderIssueKind::Empty, "  "),
            ]
        );
        assert_eq!(shown.problem, None);
        // The names shown are all different.
        let unique: HashSet<String> = shown.headers.iter().map(|h| h.to_lowercase()).collect();
        assert_eq!(unique.len(), shown.headers.len());
        // The reader keeps the names of the file: the import maps fields by position.
        assert_eq!(
            reader(data, &opts(',')).unwrap().headers(),
            ["id", "", "Name", " name ", "ID", "  ", "column_2", "x"]
        );
    }

    #[test]
    fn preview_reports_ragged_rows_without_padding() {
        let data = b"a,b,c\n1,2,3\n4,5\n6,7,8,9\n10,11,12\n";
        let shown = preview_of(data, &opts(','), 10).unwrap();
        assert_eq!(
            shown.rows,
            vec![
                strings(&["1", "2", "3"]),
                strings(&["4", "5"]),
                strings(&["6", "7", "8", "9"]),
                strings(&["10", "11", "12"]),
            ]
        );
        assert_eq!(shown.lines, [2, 3, 4, 5]);
        // The first one is what the import would stop on.
        assert_eq!(
            shown.problem,
            Some(CsvProblem {
                line: Some(3),
                message: "line 3: 2 fields, expected 3".into(),
            })
        );
        let err = read_all(data, &opts(',')).unwrap_err();
        assert_eq!(err.message, "line 3: 2 fields, expected 3");

        // A wrong delimiter still shows the file, so that it can be changed.
        let shown = preview_of(b"a;b\n1;2,5\n3;4\n", &opts(','), 10).unwrap();
        assert_eq!(shown.headers, ["a;b"]);
        assert_eq!(shown.rows.len(), 2);
        assert_eq!(shown.problem.unwrap().line, Some(2));
    }

    #[test]
    fn preview_stops_at_a_broken_record() {
        let cases: [(&[u8], &str); 4] = [
            (
                b"a,b\n1,2\n3,Jos\xE9\n5,6\n",
                "line 3: not valid UTF-8 (try Windows-1252)",
            ),
            (
                b"a,b\n1,2\n3,\"x\n5,6\n",
                "line 3: a quoted field is never closed",
            ),
            (
                b"a,b\n1,2\n\"3\"x,4\n5,6\n",
                "line 3: text after a closing quote",
            ),
            (b"a,b\n1,2\n3,\x00\n5,6\n", "line 3: a NUL byte"),
        ];
        for (data, message) in cases {
            let shown = preview_of(data, &opts(','), 10).unwrap();
            assert_eq!(shown.headers, ["a", "b"]);
            assert_eq!(shown.rows, vec![strings(&["1", "2"])], "{message}");
            let problem = shown.problem.unwrap();
            assert_eq!(problem.line, Some(3));
            assert!(problem.message.starts_with(message), "{}", problem.message);
        }
        // A header that cannot be read: nothing to show but the reason.
        let shown = preview_of(b"a,\xFF\n1,2\n", &opts(','), 10).unwrap();
        assert!(shown.headers.is_empty() && shown.rows.is_empty());
        assert_eq!(shown.problem.unwrap().line, Some(1));
    }

    // ----- properties -----

    /// Fields as Task 3's `CsvEncoder` writes them (plan, Task 3): quotes when the field
    /// holds the delimiter, a quote, CR or LF, with quotes doubled; a record of one empty
    /// field is `""`; a line break after every record. Returns the bytes and the line
    /// each record starts on.
    fn write_csv(
        rows: &[Vec<String>],
        delimiter: char,
        crlf: bool,
        bom: bool,
    ) -> (Vec<u8>, Vec<u64>) {
        let mut text = String::new();
        if bom {
            text.push('\u{FEFF}');
        }
        let mut starts = Vec::new();
        for row in rows {
            starts.push(text.len());
            if row.len() == 1 && row[0].is_empty() {
                text.push_str("\"\"");
            }
            for (index, field) in row.iter().enumerate() {
                if index > 0 {
                    text.push(delimiter);
                }
                if field.contains([delimiter, '"', '\r', '\n']) {
                    text.push('"');
                    text.push_str(&field.replace('"', "\"\""));
                    text.push('"');
                } else {
                    text.push_str(field);
                }
            }
            text.push_str(if crlf { "\r\n" } else { "\n" });
        }
        let bytes = text.into_bytes();
        // Physical lines, counted the plain way: LF, CRLF and a lone CR are one each.
        let mut lines = Vec::new();
        let (mut line, mut at, mut after_cr) = (1u64, 0, false);
        for start in starts {
            for &byte in &bytes[at..start] {
                if byte == b'\r' || (byte == b'\n' && !after_cr) {
                    line += 1;
                }
                after_cr = byte == b'\r';
            }
            at = start;
            lines.push(line);
        }
        (bytes, lines)
    }

    #[test]
    fn round_trip_with_the_export_rules() {
        // Pieces that a reader could be tempted to change, or to split on.
        const PIECES: &[&str] = &[
            "",
            "a",
            "Z",
            "0",
            "007",
            "1e5",
            "-0",
            "+1",
            "1.50",
            "NULL",
            "null",
            "\\N",
            "true",
            "2024-02-30",
            " ",
            "  ",
            "\t",
            ",",
            ";",
            "|",
            "\"",
            "\"\"",
            "'",
            "\n",
            "\r",
            "\r\n",
            "é",
            "€",
            "日本",
            "𝄞",
            "\u{00A0}",
            "\u{2028}",
            "0x00FF",
            "=1+1",
            "#",
            "\\",
            "/*",
        ];
        let mut seed = Seeded(0x0229_C5F0);
        for case in 0..400 {
            let delimiter = *seed.pick(&SNIFF_DELIMITERS);
            let (crlf, bom) = (seed.below(2) == 0, seed.below(4) == 0);
            let columns = 1 + seed.below(6);
            let rows: Vec<Vec<String>> = (0..1 + seed.below(12))
                .map(|_| {
                    (0..columns)
                        .map(|_| (0..seed.below(5)).map(|_| *seed.pick(PIECES)).collect())
                        .collect()
                })
                .collect();
            let (bytes, lines) = write_csv(&rows, delimiter, crlf, bom);
            let context = format!("case {case}: {:?}", String::from_utf8_lossy(&bytes));

            let mut o = opts(delimiter);
            o.header = false;
            let (_, read) = read_all(&bytes, &o).expect(&context);
            let expected: Vec<Record> = rows
                .iter()
                .zip(&lines)
                .map(|(fields, &line)| Record {
                    line,
                    fields: fields.clone(),
                })
                .collect();
            assert_eq!(read, expected, "{context}");

            // The same file with its first record as the header.
            let mut records = reader(&bytes, &opts(delimiter)).expect(&context);
            assert_eq!(records.headers(), rows[0], "{context}");
            assert_eq!(
                drain(&mut records).expect(&context),
                expected[1..],
                "{context}"
            );
            assert_eq!(records.bytes_read(), bytes.len() as u64, "{context}");

            // And read one byte at a time.
            let slow = OneByte(Cursor::new(bytes.clone()));
            let mut records = CsvRecords::from_reader(Box::new(slow), &o).expect(&context);
            assert_eq!(drain(&mut records).expect(&context), expected, "{context}");
        }
    }

    /// The records `csv-core` (the parser of the `csv` crate) reads, with its defaults:
    /// `,`, `"` doubled, CR / LF / CRLF as record ends.
    fn csv_core_records(data: &[u8]) -> Vec<Vec<Vec<u8>>> {
        let mut core = csv_core::Reader::new();
        let mut out = vec![0u8; data.len() + 8];
        let mut ends = vec![0usize; data.len() + 8];
        let (mut input, mut out_at, mut ends_at) = (data, 0, 0);
        let mut records = Vec::new();
        loop {
            let (result, nin, nout, nend) =
                core.read_record(input, &mut out[out_at..], &mut ends[ends_at..]);
            input = &input[nin..];
            out_at += nout;
            ends_at += nend;
            match result {
                csv_core::ReadRecordResult::InputEmpty => {}
                csv_core::ReadRecordResult::Record => {
                    let mut from = 0;
                    let fields = ends[..ends_at]
                        .iter()
                        .map(|&end| {
                            let field = out[from..end].to_vec();
                            from = end;
                            field
                        })
                        .collect();
                    records.push(fields);
                    out_at = 0;
                    ends_at = 0;
                }
                csv_core::ReadRecordResult::End => return records,
                csv_core::ReadRecordResult::OutputFull
                | csv_core::ReadRecordResult::OutputEndsFull => {
                    panic!("the buffers are larger than the input")
                }
            }
        }
    }

    fn raw_records(data: &[u8]) -> Result<Vec<Vec<Vec<u8>>>, Fail> {
        let mut parser = Parser::new(data, ',', '"', LIMITS)?;
        let mut records = Vec::new();
        while parser.read_record()?.is_some() {
            records.push(
                (0..parser.field_count())
                    .map(|index| parser.field(index).to_vec())
                    .collect(),
            );
        }
        Ok(records)
    }

    #[test]
    fn matches_csv_core_on_accepted_input() {
        const BYTES: &[u8] = b",,,\"\"\"\r\n\n ab\xC3\xA9";
        let mut seed = Seeded(0x0229_C04E);
        let (mut accepted, mut refused) = (0, 0);
        for _ in 0..20_000 {
            let data: Vec<u8> = (0..seed.below(24)).map(|_| *seed.pick(BYTES)).collect();
            match raw_records(&data) {
                Ok(records) => {
                    accepted += 1;
                    assert_eq!(
                        records,
                        csv_core_records(&data),
                        "{:?}",
                        String::from_utf8_lossy(&data)
                    );
                }
                Err(fail) => {
                    refused += 1;
                    assert!(
                        fail.message == UNCLOSED_QUOTE || fail.message == TEXT_AFTER_QUOTE,
                        "{}",
                        fail.message
                    );
                }
            }
        }
        assert!(
            accepted > 5_000 && refused > 1_000,
            "{accepted} / {refused}"
        );

        // What is refused here and read without a word there.
        let swallowed = b"a,b\n1,\"x\n2,y\n3,\"z\n";
        assert_eq!(
            csv_core_records(swallowed)[1],
            vec![b"1".to_vec(), b"x\n2,y\n3,z".to_vec()]
        );
        assert!(raw_records(swallowed).is_err());
        let open = b"a,b\n1,\"x\n2,y\n";
        assert_eq!(csv_core_records(open).len(), 2);
        assert!(raw_records(open).is_err());
    }

    #[test]
    fn random_bytes_never_panic_and_always_end() {
        const BYTES: &[u8] =
            b",,;;\t|\"\"''\r\r\n\n\n  aZ09\x00\x7F\x80\x81\xA0\xC3\xA9\xE2\x82\xAC\xEF\xBB\xBF\xFE\xFF";
        let limits = Limits {
            record_bytes: 64,
            fields: 8,
            preview_bytes: 120,
        };
        let mut seed = Seeded(0x0229_F022);
        for _ in 0..4_000 {
            let data: Vec<u8> = (0..seed.below(160)).map(|_| *seed.pick(BYTES)).collect();
            let o = CsvReadOptions {
                delimiter: *seed.pick(&[',', ';', '\t', '|', ' ', ':']),
                quote: *seed.pick(&['"', '\'']),
                encoding: *seed.pick(&[CsvEncoding::Utf8, CsvEncoding::Windows1252]),
                header: seed.below(2) == 0,
            };
            let context = format!("{data:?} {o:?}");

            let found = detect(&data);
            assert_eq!(found, detect(&data), "{context}");
            found.options.check().expect(&context);

            let source = Box::new(Cursor::new(data.clone()));
            match CsvRecords::with_limits(source, &o, limits) {
                Err(e) => assert_eq!(e.kind, ErrorKind::Invalid, "{context}"),
                Ok(mut records) => {
                    let width = records.headers().len();
                    // A record takes at least one byte: more calls than bytes is a loop.
                    let mut calls = 0;
                    loop {
                        calls += 1;
                        assert!(calls <= data.len() + 2, "{context}");
                        match records.next_record() {
                            Ok(Some(record)) => {
                                assert_eq!(record.fields.len(), width, "{context}");
                                assert!(record.line >= 1, "{context}");
                                let bytes: usize = record.fields.iter().map(String::len).sum();
                                // Windows-1252 text takes up to 3 bytes per byte in UTF-8.
                                assert!(bytes <= 3 * limits.record_bytes, "{context}");
                            }
                            Ok(None) => {
                                assert_eq!(records.bytes_read(), data.len() as u64, "{context}");
                                break;
                            }
                            Err(e) => {
                                assert_eq!(e.kind, ErrorKind::Invalid, "{context}");
                                assert!(e.message.starts_with("line "), "{context}");
                                assert!(records.failed_line().is_some(), "{context}");
                                break;
                            }
                        }
                    }
                    assert!(records.bytes_read() <= data.len() as u64, "{context}");
                }
            }

            match preview_reader(&data[..], data.len() as u64, &o, 5, limits) {
                Err(e) => assert!(e.message.contains("UTF-16"), "{context}"),
                Ok(shown) => {
                    assert!(shown.rows.len() <= 5, "{context}");
                    assert_eq!(shown.rows.len(), shown.lines.len(), "{context}");
                    let names: HashSet<String> = shown
                        .headers
                        .iter()
                        .map(|h| h.trim().to_lowercase())
                        .collect();
                    assert_eq!(names.len(), shown.headers.len(), "{context}");
                }
            }
        }
    }
}
