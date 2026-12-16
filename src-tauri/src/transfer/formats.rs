//! Export formats: the CSV, JSON and SQL `INSERT` text of rows read whole
//! (`Session::stream_rows`).
//!
//! The text is the one the grid copies (`src/lib/copyFormats.ts`): both sides are checked
//! against one file of cases, `tests/fixtures/transfer/formats.json`. A file differs from
//! a copy only where a file must: a line break after the last record (CSV, SQL) or after
//! `]` (JSON), and `""` for a CSV record made of one empty field (an empty line would be
//! skipped by CSV readers). And a file never holds a changed value: a value cut by the
//! driver (`LongText`, partial bytes), a row with the wrong number of cells or a binary
//! value that is not hex digits fails the export (`Invalid`) instead of being written.
//!
//! A SQL file is replayed elsewhere, by tools that read it as text, so three more things
//! differ from the copy there (see [`sql_literal`]): MySQL / MariaDB literals always
//! double `\` and the file starts with [`MYSQL_HEADER`]; a NUL character is never written
//! raw; SQLite integers above 2^53 are written bare.
//!
//! CSV is a raw data export: a field starting with `=`, `+`, `-`, `@`, tab or CR is
//! written as stored, never prefixed (spec §3, "Export : formats"). A spreadsheet reads
//! such a field as a formula; neutralising it would change the data, and what the CSV
//! import reads back would not be what was exported.
//!
//! Two ways to call each writer. The `write_*` methods append to a buffer the caller
//! owns and flushes (an export: chunks of `file::CHUNK_BYTES`): nothing is kept from one
//! row to the next, and a value is copied once, straight into the buffer, whatever its
//! size. The methods returning a `String` (`record`, `object`, `row`…) are the same text
//! built apart, for small uses. On error a `write_*` method leaves the buffer as it
//! found it.
//!
//! Nothing here touches a file: a cancelled or failed export is ended by
//! `FileSink::abort` (or by dropping the sink), which removes the part file. That holds
//! for any `Err` of a writer: the buffer loses the failed row only, and what was flushed
//! before it is not a complete file. The JSON array is only complete after
//! [`JsonArrayWriter::end`], an `INSERT` of several rows after its last one, and only a
//! complete export is committed.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use crate::driver::dml::push_hex_literal;
use crate::driver::sql::{push_literal, qualified, quote_ident, reserve_value};
use crate::driver::{Dialect, ObjectRef};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::value::{CellValue, JS_MAX_SAFE_INTEGER};

/// Most rows one `INSERT` statement may hold (also SQL Server's limit for `VALUES`).
pub const MAX_ROWS_PER_STATEMENT: u32 = 1000;

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

/// A value the driver cut (`LongText`, bytes whose hex text is partial) reached a writer.
fn cut() -> AppError {
    invalid("a value was cut before export")
}

fn wrong_cell_count(cells: usize, columns: usize) -> AppError {
    invalid(format!("a row has {cells} values for {columns} columns"))
}

/// The hex digits of a whole binary value: `Invalid` when the driver kept only a preview
/// (fewer than `len * 2` digits) or when the text is not hex digits.
fn whole_hex(len: u64, hex: &str) -> AppResult<&str> {
    if len.checked_mul(2) != Some(hex.len() as u64) {
        return Err(cut());
    }
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("a binary value is not written in hexadecimal"));
    }
    Ok(hex)
}

/// The text of a value where the format has no type of its own for it (a CSV field, a
/// JSON string): `cellCopyText` of the copy.
enum Plain<'a> {
    Null,
    Text(Cow<'a, str>),
    /// A whole binary value, written `0x<hex>`.
    Hex(&'a str),
}

fn plain(v: &CellValue) -> AppResult<Plain<'_>> {
    Ok(match v {
        CellValue::Null => Plain::Null,
        // A document field that does not exist (MongoDB): blank, whatever NULL is written as.
        CellValue::Absent => Plain::Text(Cow::Borrowed("")),
        CellValue::Bool(true) => Plain::Text(Cow::Borrowed("true")),
        CellValue::Bool(false) => Plain::Text(Cow::Borrowed("false")),
        CellValue::Int(i) => Plain::Text(Cow::Owned(i.to_string())),
        CellValue::Float(f) => Plain::Text(Cow::Owned(js_number_text(*f))),
        CellValue::BigInt(s)
        | CellValue::Decimal(s)
        | CellValue::Text(s)
        | CellValue::Json(s)
        | CellValue::Temporal(s) => Plain::Text(Cow::Borrowed(s)),
        CellValue::Bytes { len, hex_preview } => Plain::Hex(whole_hex(*len, hex_preview)?),
        CellValue::LongText { .. } => return Err(cut()),
    })
}

/// Runs `write` on `out`; on error `out` is cut back to what it held.
fn or_rewind<T>(out: &mut String, write: impl FnOnce(&mut String) -> AppResult<T>) -> AppResult<T> {
    let start = out.len();
    let result = write(out);
    if result.is_err() {
        out.truncate(start);
    }
    result
}

// ---------------------------------------------------------------------------------------
// Numbers
// ---------------------------------------------------------------------------------------

/// A float as JavaScript writes it (`Number::toString` of ECMAScript), so a file and a
/// copy hold the same text: the shortest digits that read back as the same number,
/// exponent notation from 1e21 and below 1e-6, `-0` as `0`, `NaN`, `Infinity`,
/// `-Infinity`. Known limit: when two shortest texts are equally close to the number,
/// Rust and JavaScript engines may pick a different last digit (about 7 floats in
/// 100,000 in a random sample); both texts read back as the same number.
pub fn js_number_text(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f == 0.0 {
        return "0".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    // Rust's `{:e}` gives the same shortest digits: `d[.ddd]e[-]x`.
    let scientific = format!("{:e}", f.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    // ECMAScript's names: `k` digits, the decimal point after the `n`th.
    let k = digits.len() as i32;
    let n = exponent + 1;
    let mut out = String::with_capacity(digits.len() + 8);
    if f < 0.0 {
        out.push('-');
    }
    if (k..=21).contains(&n) {
        out.push_str(&digits);
        out.extend(std::iter::repeat_n('0', (n - k) as usize));
    } else if (1..=21).contains(&n) {
        out.push_str(&digits[..n as usize]);
        out.push('.');
        out.push_str(&digits[n as usize..]);
    } else if (-5..=0).contains(&n) {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-n) as usize));
        out.push_str(&digits);
    } else {
        out.push_str(&digits[..1]);
        if k > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if n > 0 { '+' } else { '-' });
        out.push_str(&(n - 1).abs().to_string());
    }
    out
}

// ---------------------------------------------------------------------------------------
// CSV
// ---------------------------------------------------------------------------------------

/// The line break after each CSV record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LineBreak {
    /// RFC 4180.
    #[default]
    Crlf,
    Lf,
}

impl LineBreak {
    fn text(self) -> &'static str {
        match self {
            LineBreak::Crlf => "\r\n",
            LineBreak::Lf => "\n",
        }
    }
}

/// How a CSV file is written. The default is the copy's CSV plus a column-name line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvOptions {
    /// Between two fields ([`check_delimiter`]).
    pub delimiter: char,
    /// A first record with the column names.
    pub header: bool,
    /// The field written for NULL. With the default (empty) a NULL and an empty text are
    /// the same field, as in the copy; `NULL` or `\N` tell them apart.
    pub null_text: String,
    pub line_break: LineBreak,
    /// Starts the file with a UTF-8 byte order mark (for Excel).
    pub bom: bool,
}

impl Default for CsvOptions {
    fn default() -> Self {
        Self {
            delimiter: ',',
            header: true,
            null_text: String::new(),
            line_break: LineBreak::Crlf,
            bom: false,
        }
    }
}

/// A CSV delimiter the import can read back (`csv_in`): a tab, or one ASCII character
/// that is not a control character, a letter, a digit or a quote (`"`, `'`). `Invalid`
/// for anything else. [`CsvEncoder::new`] does not call it: whoever takes the delimiter
/// from a request must.
pub fn check_delimiter(c: char) -> AppResult<()> {
    let readable = c == '\t'
        || (c.is_ascii()
            && !c.is_ascii_control()
            && !c.is_ascii_alphanumeric()
            && c != '"'
            && c != '\'');
    if readable {
        Ok(())
    } else {
        Err(invalid(
            "the delimiter must be a tab or one ASCII character other than a letter, a digit, a quote or a control character",
        ))
    }
}

/// The text of a value as a CSV field, before quoting: NULL as `null_text`, an absent
/// document field empty, booleans `true` / `false`, numbers as their digits (floats:
/// [`js_number_text`]), bytes as `0x<hex>`, everything else as it is. `Invalid` for a
/// cut value.
pub fn csv_text<'a>(v: &'a CellValue, null_text: &'a str) -> AppResult<Cow<'a, str>> {
    Ok(match plain(v)? {
        Plain::Null => Cow::Borrowed(null_text),
        Plain::Text(t) => t,
        Plain::Hex(hex) => Cow::Owned(format!("0x{hex}")),
    })
}

/// Writes CSV records (RFC 4180): a field holding the delimiter, `"`, CR or LF is put
/// between double quotes with its quotes doubled; every record ends with the line break,
/// the last one too; a record made of one empty field is written `""`. Fields are
/// otherwise written as they are (see the module doc about formulas).
#[derive(Debug, Clone)]
pub struct CsvEncoder {
    options: CsvOptions,
}

impl CsvEncoder {
    /// The delimiter is taken as given: see [`check_delimiter`].
    pub fn new(options: CsvOptions) -> Self {
        Self { options }
    }

    pub fn options(&self) -> &CsvOptions {
        &self.options
    }

    /// What the file starts with: the byte order mark when asked, else nothing.
    pub fn start(&self) -> String {
        if self.options.bom {
            "\u{feff}".into()
        } else {
            String::new()
        }
    }

    /// The column-name record; empty when the options ask for no header.
    pub fn header(&self, names: &[String]) -> String {
        if self.options.header {
            self.record(names)
        } else {
            String::new()
        }
    }

    /// One record of fields already turned into text ([`csv_text`]), line break included.
    pub fn record<S: AsRef<str>>(&self, fields: &[S]) -> String {
        let mut out = String::new();
        self.write_record(&mut out, fields);
        out
    }

    /// Appends [`Self::record`] to `out`.
    pub fn write_record<S: AsRef<str>>(&self, out: &mut String, fields: &[S]) {
        let start = out.len();
        for (i, field) in fields.iter().enumerate() {
            self.separate(out, i);
            self.push_field(out, &[field.as_ref()]);
        }
        self.end_record(out, start, fields.len());
    }

    /// Appends the record of a row to `out`, each value copied once into it. `Invalid`
    /// for a cut value; `out` is then left as it was.
    pub fn write_row(&self, out: &mut String, row: &[CellValue]) -> AppResult<()> {
        or_rewind(out, |out| {
            let start = out.len();
            for (i, v) in row.iter().enumerate() {
                self.separate(out, i);
                match plain(v)? {
                    Plain::Null => self.push_field(out, &[self.options.null_text.as_str()]),
                    Plain::Text(t) => self.push_field(out, &[&*t]),
                    Plain::Hex(hex) => self.push_field(out, &["0x", hex]),
                }
            }
            self.end_record(out, start, row.len());
            Ok(())
        })
    }

    fn separate(&self, out: &mut String, index: usize) {
        if index > 0 {
            out.push(self.options.delimiter);
        }
    }

    fn end_record(&self, out: &mut String, start: usize, fields: usize) {
        // One empty field would make an empty line, which CSV readers skip.
        if fields == 1 && out.len() == start {
            out.push_str("\"\"");
        }
        out.push_str(self.options.line_break.text());
    }

    fn needs_quotes(&self, s: &str) -> bool {
        let delimiter = self.options.delimiter;
        if delimiter.is_ascii() {
            let d = delimiter as u8;
            s.bytes()
                .any(|b| b == d || b == b'"' || b == b'\r' || b == b'\n')
        } else {
            s.contains([delimiter, '"', '\r', '\n'])
        }
    }

    /// One field given as the pieces of its text, quoted when it has to be.
    fn push_field(&self, out: &mut String, pieces: &[&str]) {
        let len: usize = pieces.iter().map(|p| p.len()).sum();
        if !pieces.iter().any(|p| self.needs_quotes(p)) {
            reserve_value(out, len);
            pieces.iter().for_each(|p| out.push_str(p));
            return;
        }
        let quotes: usize = pieces
            .iter()
            .map(|p| p.bytes().filter(|b| *b == b'"').count())
            .sum();
        reserve_value(out, len + quotes + 2);
        out.push('"');
        for piece in pieces {
            let mut rest = *piece;
            while let Some(i) = rest.find('"') {
                out.push_str(&rest[..=i]);
                out.push('"');
                rest = &rest[i + 1..];
            }
            out.push_str(rest);
        }
        out.push('"');
    }
}

// ---------------------------------------------------------------------------------------
// JSON
// ---------------------------------------------------------------------------------------

/// Appends the pieces of a text as one JSON string, escaped like JavaScript's
/// `JSON.stringify` (and `serde_json`): `"`, `\`, and the control characters as `\b`
/// `\t` `\n` `\f` `\r` or `\u00xx`; everything else as it is.
fn push_json_string(out: &mut String, pieces: &[&str]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let escaped = |b: u8| match b {
        b'"' | b'\\' | 0x08 | b'\t' | b'\n' | 0x0c | b'\r' => 1,
        0..0x20 => 5,
        _ => 0,
    };
    let len: usize = pieces
        .iter()
        .map(|p| p.len() + p.bytes().map(escaped).sum::<usize>())
        .sum();
    reserve_value(out, len + 2);
    out.push('"');
    for piece in pieces {
        // The escaped bytes are ASCII: cutting the text at them keeps valid UTF-8.
        let mut rest = *piece;
        while let Some(i) = rest
            .bytes()
            .position(|b| b < 0x20 || b == b'"' || b == b'\\')
        {
            out.push_str(&rest[..i]);
            match rest.as_bytes()[i] {
                b'"' => out.push_str("\\\""),
                b'\\' => out.push_str("\\\\"),
                0x08 => out.push_str("\\b"),
                b'\t' => out.push_str("\\t"),
                b'\n' => out.push_str("\\n"),
                0x0c => out.push_str("\\f"),
                b'\r' => out.push_str("\\r"),
                b => {
                    out.push_str("\\u00");
                    out.push(HEX[(b >> 4) as usize] as char);
                    out.push(HEX[(b & 0x0f) as usize] as char);
                }
            }
            rest = &rest[i + 1..];
        }
        out.push_str(rest);
    }
    out.push('"');
}

/// Whether `text` is one JSON value. Read without building anything, without a depth
/// limit and without reading the numbers (a number no float can hold is still JSON).
fn is_json(text: &str) -> bool {
    serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok()
}

/// Appends valid JSON `text` without the white space outside its strings. Everything
/// else is copied as it is: number text and escapes are never rewritten.
fn push_compact_json(out: &mut String, text: &str) {
    reserve_value(out, text.len());
    let bytes = text.as_bytes();
    let mut kept_from = 0;
    let mut in_string = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            match b {
                // The escaped character belongs to the string, a quote too.
                b'\\' => i += 1,
                b'"' => in_string = false,
                _ => {}
            }
        } else if b == b'"' {
            in_string = true;
        } else if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            out.push_str(&text[kept_from..i]);
            kept_from = i + 1;
        }
        i += 1;
    }
    out.push_str(&text[kept_from.min(text.len())..]);
}

/// Appends the JSON text of a value to `out` ([`json_text`]), the value copied once.
pub fn write_json_text(out: &mut String, v: &CellValue) -> AppResult<()> {
    match v {
        CellValue::Null => out.push_str("null"),
        CellValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        // The wire never carries such an integer as `Int` (`value::int_value`): a JSON
        // number above 2^53 would be rounded by most readers, so it is a string, like
        // `BigInt`.
        CellValue::Int(i) if i.unsigned_abs() > JS_MAX_SAFE_INTEGER => {
            push_json_string(out, &[i.to_string().as_str()]);
        }
        CellValue::Int(i) => out.push_str(&i.to_string()),
        // JSON has no NaN or Infinity: their names as strings, never a silent null.
        CellValue::Float(f) if !f.is_finite() => {
            push_json_string(out, &[js_number_text(*f).as_str()]);
        }
        CellValue::Float(f) => out.push_str(&js_number_text(*f)),
        CellValue::Json(s) if is_json(s) => push_compact_json(out, s),
        other => match plain(other)? {
            Plain::Null => out.push_str("null"),
            Plain::Text(t) => push_json_string(out, &[&*t]),
            Plain::Hex(hex) => push_json_string(out, &["0x", hex]),
        },
    }
    Ok(())
}

/// The JSON text of a value: `null`, `true` / `false`, numbers as numbers (a float as
/// [`js_number_text`]; NaN, the infinities and an integer above 2^53 as strings). A
/// stored JSON value is copied as it is, without the white space outside its strings, so
/// its numbers keep every digit; stored text that is not valid JSON becomes a JSON
/// string. Big integers, decimals, text and dates are strings, bytes the string
/// `"0x<hex>"`. `Invalid` for a cut value. (An absent document field is `""` here, as
/// in the copy; [`JsonArrayWriter`] leaves its member out.)
pub fn json_text(v: &CellValue) -> AppResult<String> {
    let mut out = String::new();
    write_json_text(&mut out, v)?;
    Ok(out)
}

/// The members of an object for a list of column names: each distinct name once, at the
/// place of its first column, with the value of its last one (what a JavaScript `Map`
/// does with a repeated key).
#[derive(Debug, Default)]
struct JsonKeys {
    names: Vec<String>,
    /// `    "<name>": ` and the index of the cell written after it.
    members: Vec<(String, usize)>,
    /// The member each column belongs to.
    member_of: Vec<usize>,
}

impl JsonKeys {
    fn of(names: &[String]) -> Self {
        let mut members: Vec<(String, usize)> = Vec::with_capacity(names.len());
        let mut member_of = Vec::with_capacity(names.len());
        let mut place: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::with_capacity(names.len());
        for (cell, name) in names.iter().enumerate() {
            let at = *place.entry(name.as_str()).or_insert(members.len());
            if at == members.len() {
                let mut key = String::from("    ");
                push_json_string(&mut key, &[name.as_str()]);
                key.push_str(": ");
                members.push((key, cell));
            } else {
                members[at].1 = cell;
            }
            member_of.push(at);
        }
        Self {
            names: names.to_vec(),
            members,
            member_of,
        }
    }
}

/// One member of an object: its separator, its key, its value.
fn push_json_member(
    out: &mut String,
    written: &mut usize,
    key: &str,
    v: &CellValue,
) -> AppResult<()> {
    out.push_str(if *written == 0 { "\n" } else { ",\n" });
    out.push_str(key);
    *written += 1;
    write_json_text(out, v)
}

/// Writes rows as one JSON array of objects, indented by two spaces like the copy:
/// `[` + objects separated by `,` + `]` and a line break; `[]` without a row. The text is
/// produced object by object and is valid JSON only once [`Self::end`] is written.
#[derive(Debug, Default)]
pub struct JsonArrayWriter {
    objects: u64,
    keys: JsonKeys,
}

impl JsonArrayWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// What the file starts with.
    pub fn start() -> String {
        "[".into()
    }

    /// The next object (with the separator before it): one member per distinct column
    /// name, in column order; for a repeated name, the last value at the first place. An
    /// absent document field (`CellValue::Absent`) has no member, as in the copy: among
    /// columns of one name, the first that has a value gives the place, the last the value.
    pub fn object(&mut self, names: &[String], row: &[CellValue]) -> AppResult<String> {
        let mut out = String::new();
        self.write_object(&mut out, names, row)?;
        Ok(out)
    }

    /// Appends [`Self::object`] to `out`. `Invalid` for a cut value or a row that has not
    /// one cell per name; `out` is then left as it was and the object does not count.
    pub fn write_object(
        &mut self,
        out: &mut String,
        names: &[String],
        row: &[CellValue],
    ) -> AppResult<()> {
        if row.len() != names.len() {
            return Err(wrong_cell_count(row.len(), names.len()));
        }
        // The names are the same for every row of an export: prepared once.
        if self.keys.names != names {
            self.keys = JsonKeys::of(names);
        }
        let (first, keys) = (self.objects == 0, &self.keys);
        or_rewind(out, |out| {
            out.push_str(if first { "\n  {" } else { ",\n  {" });
            let mut written = 0;
            if row.iter().any(|v| matches!(v, CellValue::Absent)) {
                // Documents only: the members this row has, in the order they first get
                // a value.
                let mut order: Vec<usize> = Vec::new();
                let mut cell_of: Vec<Option<usize>> = vec![None; keys.members.len()];
                for (cell, v) in row.iter().enumerate() {
                    if matches!(v, CellValue::Absent) {
                        continue;
                    }
                    let member = keys.member_of[cell];
                    if cell_of[member].is_none() {
                        order.push(member);
                    }
                    cell_of[member] = Some(cell);
                }
                for member in order {
                    if let Some(cell) = cell_of[member] {
                        push_json_member(out, &mut written, &keys.members[member].0, &row[cell])?;
                    }
                }
            } else {
                for (key, cell) in &keys.members {
                    push_json_member(out, &mut written, key, &row[*cell])?;
                }
            }
            out.push_str(if written == 0 { "}" } else { "\n  }" });
            Ok(())
        })?;
        self.objects += 1;
        Ok(())
    }

    /// What closes the array, with the file's last line break.
    pub fn end(&self) -> String {
        if self.objects == 0 { "]\n" } else { "\n]\n" }.into()
    }
}

// ---------------------------------------------------------------------------------------
// SQL
// ---------------------------------------------------------------------------------------

/// What a MySQL / MariaDB file starts with, so that it reads the same wherever it is
/// replayed, as mysqldump's does. The first statement keeps what the others change in user
/// variables, which [`MYSQL_FOOTER`] puts back: the session's sql_mode, time zone and
/// client character sets. Then the file says it is UTF-8 (`SET NAMES utf8mb4`), that its
/// `TIMESTAMP` values are UTC (`time_zone = '+00:00'`: the export writes them so, see
/// `transfer::export`), and takes `NO_BACKSLASH_ESCAPES` out of the sql_mode, whatever its
/// place in the list (no other mode changes): the literals of such a file always double
/// `\` ([`sql_literal`]), which is exact when `\` escapes. All are plain statements MySQL 8
/// and MariaDB 10 / 11 accept, in ASCII (any client character set reads them), with no
/// backslash and no double quote (`ANSI_QUOTES` reads them the same). Its first lines say,
/// as comments, that a replay stopped halfway leaves those settings changed.
pub const MYSQL_HEADER: &str = "-- These statements change the sql_mode, time zone and character sets of the session,\n\
-- the end of the file puts them back. A replay that stops before the end leaves them changed.\n\
SET @__tablemax_sql_mode = @@SESSION.sql_mode, \
@__tablemax_time_zone = @@SESSION.time_zone, \
@__tablemax_character_set_client = @@SESSION.character_set_client, \
@__tablemax_character_set_results = @@SESSION.character_set_results, \
@__tablemax_collation_connection = @@SESSION.collation_connection;\n\
SET NAMES utf8mb4;\n\
SET SESSION time_zone = '+00:00';\n\
SET SESSION sql_mode = TRIM(BOTH ',' FROM REPLACE(CONCAT(',', @@SESSION.sql_mode, ','), ',NO_BACKSLASH_ESCAPES,', ','));\n\n";

/// What a complete MySQL / MariaDB file ends with ([`InsertWriter::footer`]): the session's
/// sql_mode, time zone and client character sets as [`MYSQL_HEADER`] found them, then the
/// variables cleared (mysqldump's `@OLD_…` pattern). A replay that stops before it (an
/// error, a cancel) leaves the session as the header made it (UTF-8, UTC, without
/// `NO_BACKSLASH_ESCAPES`), as a partial mysqldump file does; every literal of the file is
/// exact in that state. The footer alone (no header ran: the variables are NULL) leaves the
/// session as it is. Every statement of the file stays inside its literals in either
/// backslash mode, so whether or where the footer runs changes no statement of the file. A
/// `character_set_results` of NULL (no conversion) comes back as the header's `utf8mb4`.
pub const MYSQL_FOOTER: &str = "\n\
SET SESSION sql_mode = COALESCE(@__tablemax_sql_mode, @@SESSION.sql_mode);\n\
SET SESSION time_zone = COALESCE(@__tablemax_time_zone, @@SESSION.time_zone);\n\
SET SESSION character_set_client = COALESCE(@__tablemax_character_set_client, @@SESSION.character_set_client);\n\
SET SESSION character_set_results = COALESCE(@__tablemax_character_set_results, @@SESSION.character_set_results);\n\
SET SESSION collation_connection = COALESCE(@__tablemax_collation_connection, @@SESSION.collation_connection);\n\
SET @__tablemax_sql_mode = NULL, @__tablemax_time_zone = NULL, \
@__tablemax_character_set_client = NULL, @__tablemax_character_set_results = NULL, \
@__tablemax_collation_connection = NULL;\n";

/// `^-?[0-9]+$`: an integer written as plain digits.
fn is_integer_digits(s: &str) -> bool {
    let digits = s.strip_prefix('-').unwrap_or(s);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Whether `digits` is an integer SQLite stores as INTEGER (64 bits), written canonically.
fn is_i64_digits(digits: &str) -> bool {
    digits.parse::<i64>().is_ok_and(|n| n.to_string() == digits)
}

/// Appends a text as a literal of an exported file: `sql::push_literal`, with MySQL's `\`
/// always doubled (see [`sql_literal`]), and never a raw NUL character. A NUL inside a
/// literal ends the statement for the tools that replay a file line by line or as a C
/// string (the sqlite3 shell then runs what follows, the next row's data included, as
/// SQL; the mysql client stops), so it is written by the engine's own means, between the
/// pieces of the text: `'a' || char(0) || 'b'` on SQLite, `'a' '\0' 'b'` on MySQL /
/// MariaDB (adjacent literals are one string), `N'a' + NCHAR(0) + N'b'` on SQL Server.
/// PostgreSQL text cannot hold one: `Invalid`.
fn push_text_literal(out: &mut String, d: Dialect, text: &str) -> AppResult<()> {
    if !text.contains('\0') {
        push_literal(out, d, text, true);
        return Ok(());
    }
    let nul = match d {
        Dialect::Postgres => {
            return Err(invalid(
                "a text holds a NUL character, which PostgreSQL cannot store",
            ));
        }
        Dialect::Sqlite => " || char(0) || ",
        Dialect::MySql => " '\\0' ",
        Dialect::SqlServer => " + NCHAR(0) + ",
        // ClickHouse: its literal writes a NUL as `\0`, never raw (`sql::push_literal`).
        Dialect::ClickHouse => {
            push_literal(out, d, text, true);
            return Ok(());
        }
    };
    for (i, piece) in text.split('\0').enumerate() {
        if i > 0 {
            out.push_str(nul);
        }
        push_literal(out, d, piece, true);
    }
    Ok(())
}

/// Appends the SQL literal of a value to `out` ([`sql_literal`]), the value copied once.
pub fn write_sql_literal(out: &mut String, d: Dialect, v: &CellValue) -> AppResult<()> {
    match v {
        // A table has no absent field: a document field that does not exist is NULL.
        CellValue::Null | CellValue::Absent => out.push_str("NULL"),
        CellValue::Bool(b) => out.push_str(match (d, *b) {
            (Dialect::Postgres | Dialect::MySql, true) => "TRUE",
            (Dialect::Postgres | Dialect::MySql, false) => "FALSE",
            // SQLite: portable to old versions. SQL Server: `bit`, no boolean literal.
            (Dialect::Sqlite | Dialect::SqlServer, true) => "1",
            (Dialect::Sqlite | Dialect::SqlServer, false) => "0",
            // ClickHouse: `TRUE` / `FALSE` are `Bool` literals there.
            (Dialect::ClickHouse, true) => "TRUE",
            (Dialect::ClickHouse, false) => "FALSE",
        }),
        CellValue::Int(i) => out.push_str(&i.to_string()),
        // ClickHouse has literals for NaN and the infinities.
        CellValue::Float(f) if !f.is_finite() && d == Dialect::ClickHouse => {
            out.push_str(match *f {
                f if f.is_nan() => "nan",
                f if f > 0.0 => "inf",
                _ => "-inf",
            });
        }
        // NaN and the infinities have no numeric literal elsewhere: their names as text,
        // which the engines that have such values convert.
        CellValue::Float(f) if !f.is_finite() => {
            push_text_literal(out, d, &js_number_text(*f))?;
        }
        CellValue::Float(f) => out.push_str(&js_number_text(*f)),
        CellValue::Bytes { len, hex_preview } => {
            push_hex_literal(out, d, whole_hex(*len, hex_preview)?)?;
        }
        // SQLite keeps the type of each value: a quoted integer would come back as TEXT
        // in a column without a type. Its integers are exact as bare digits.
        CellValue::BigInt(digits) if d == Dialect::Sqlite && is_i64_digits(digits) => {
            out.push_str(digits);
        }
        // ClickHouse: bare digits, whatever their size (a quoted `Int128` / `UInt256` would
        // be converted too, but the copy writes them bare and a file is the copy).
        CellValue::BigInt(digits) if d == Dialect::ClickHouse && is_integer_digits(digits) => {
            out.push_str(digits);
        }
        // Exact digits and dates go as text literals: the column converts them, and no
        // digit is lost to a numeric literal read as a float on the way.
        CellValue::BigInt(s)
        | CellValue::Decimal(s)
        | CellValue::Text(s)
        | CellValue::Json(s)
        | CellValue::Temporal(s) => push_text_literal(out, d, s)?,
        CellValue::LongText { .. } => return Err(cut()),
    }
    Ok(())
}

/// The literal of a value in an exported file: the one of "Copy rows as SQL INSERT" but
/// for what a file must not do (below). `NULL` (an absent document field too); booleans
/// `TRUE` / `FALSE`, `1` / `0` on SQLite and SQL Server; numbers as their digits; texts,
/// big integers, decimals, JSON and dates through `sql::push_literal`; bytes through
/// `dml::push_hex_literal`. `Invalid` for a cut value. ClickHouse also writes NaN and the
/// infinities as its own `nan`, `inf`, `-inf` and a big integer as bare digits (an
/// `Int128` / `UInt256` keeps every digit whatever the column), like the copy.
///
/// Unlike the copy and the SQL preview, which are read on the session they come from:
/// - MySQL / MariaDB: `\` is always doubled, whatever the sql_mode of the session the
///   rows were read from. A file is replayed elsewhere: a `\` written single (right under
///   `NO_BACKSLASH_ESCAPES` only) lets a text such as `x\'` end its literal on a stock
///   server, and the rest of the value run as SQL. Doubled, it never leaves its literal in
///   either mode, and [`MYSQL_HEADER`] makes the replay exact.
/// - a NUL character in a text is never written raw (`push_text_literal`); on PostgreSQL
///   such a text is `Invalid`.
/// - SQLite: an integer above 2^53 is written bare, so it stays an INTEGER in a column
///   without a type.
pub fn sql_literal(d: Dialect, v: &CellValue) -> AppResult<String> {
    let mut out = String::new();
    write_sql_literal(&mut out, d, v)?;
    Ok(out)
}

/// Writes rows as `INSERT` statements for one table. With one row per statement the text
/// is the copy's: `INSERT INTO <table> (<columns>) VALUES (…);`. With more, the rows of
/// a statement follow `VALUES` one per line:
///
/// ```text
/// INSERT INTO "t" ("a", "b") VALUES
/// (1, 'x'),
/// (2, 'y');
/// ```
///
/// Every statement ends with `;` and a line break. A MySQL / MariaDB file starts with
/// [`MYSQL_HEADER`], written before anything else the writer gives (the prelude, or the
/// first row when no prelude was asked for). Call either [`Self::row`] / [`Self::finish`]
/// or [`Self::write_row`] / [`Self::write_end`], not both.
///
/// After any `Err`, the export must be abandoned (`FileSink::abort`), never ended with
/// [`Self::write_end`] and committed: only the failed row is taken back, earlier rows of
/// its statement may already be in the file, and a file must not end on a statement that
/// misses rows.
#[derive(Debug)]
pub struct InsertWriter {
    d: Dialect,
    /// `INSERT INTO <table> (<columns>) VALUES`.
    head: String,
    table: String,
    columns: usize,
    rows_per_statement: u32,
    /// [`MYSQL_HEADER`] is still to be written.
    header_pending: bool,
    /// Rows written in the statement that is still open.
    open_rows: u32,
    /// The statement [`Self::row`] is collecting.
    pending: String,
}

impl InsertWriter {
    /// `names`: the columns, in the order of the cells of each row. `Invalid` without a
    /// column or with `rows_per_statement` outside 1..=[`MAX_ROWS_PER_STATEMENT`].
    pub fn new(
        d: Dialect,
        table: &ObjectRef,
        names: &[String],
        rows_per_statement: u32,
    ) -> AppResult<Self> {
        if names.is_empty() {
            return Err(invalid("an INSERT needs at least one column"));
        }
        if !(1..=MAX_ROWS_PER_STATEMENT).contains(&rows_per_statement) {
            return Err(invalid(format!(
                "rows per INSERT must be between 1 and {MAX_ROWS_PER_STATEMENT}"
            )));
        }
        let table = qualified(d, table);
        let columns: Vec<String> = names.iter().map(|n| quote_ident(d, n)).collect();
        Ok(Self {
            d,
            head: format!("INSERT INTO {table} ({}) VALUES", columns.join(", ")),
            table,
            columns: names.len(),
            rows_per_statement,
            header_pending: d == Dialect::MySql,
            open_rows: 0,
            pending: String::new(),
        })
    }

    /// PostgreSQL: every `INSERT` says `OVERRIDING SYSTEM VALUE`, so the values of a
    /// `GENERATED ALWAYS AS IDENTITY` column are kept (without it the server refuses them).
    /// Nothing changes on the other engines.
    pub fn overriding_system_value(mut self) -> Self {
        const CLAUSE: &str = " OVERRIDING SYSTEM VALUE";
        if self.d == Dialect::Postgres && !self.head.contains(CLAUSE) {
            let at = self.head.len() - " VALUES".len();
            self.head.insert_str(at, CLAUSE);
        }
        self
    }

    /// What comes before the rows: [`MYSQL_HEADER`] on MySQL / MariaDB (unless a row was
    /// written first), `DROP TABLE IF EXISTS <table>;` when `drop_table`, then `ddl` (the
    /// table's `CREATE` statements) ended by `;`, then an empty line. Empty when nothing
    /// of it applies.
    pub fn prelude(&mut self, drop_table: bool, ddl: Option<&str>) -> String {
        let mut out = String::new();
        if std::mem::take(&mut self.header_pending) {
            out.push_str(MYSQL_HEADER);
        }
        let header = out.len();
        if drop_table {
            out.push_str("DROP TABLE IF EXISTS ");
            out.push_str(&self.table);
            out.push_str(";\n");
        }
        if let Some(ddl) = ddl.map(str::trim).filter(|ddl| !ddl.is_empty()) {
            out.push_str(ddl);
            if !ddl.ends_with(';') {
                out.push(';');
            }
            out.push('\n');
        }
        if out.len() > header {
            out.push('\n');
        }
        out
    }

    /// Adds a row; returns a complete statement once `rows_per_statement` rows are in
    /// (the first one after [`MYSQL_HEADER`] when no prelude was asked for).
    pub fn row(&mut self, row: &[CellValue]) -> AppResult<Option<String>> {
        let mut pending = std::mem::take(&mut self.pending);
        let written = self.write_row(&mut pending, row);
        self.pending = pending;
        written?;
        Ok((self.open_rows == 0).then(|| std::mem::take(&mut self.pending)))
    }

    /// The last statement, when rows are left that did not fill one.
    pub fn finish(&mut self) -> Option<String> {
        let mut pending = std::mem::take(&mut self.pending);
        self.write_end(&mut pending);
        (!pending.is_empty()).then_some(pending)
    }

    /// Appends a row to `out`, opening and closing statements as they fill: the text is
    /// produced as the rows come, a statement is never held back. `Invalid` for a cut
    /// value, a text PostgreSQL cannot store or a row that has not one cell per column;
    /// `out` is then left as it was and the row does not count (see the type's doc for
    /// what the caller must do then).
    pub fn write_row(&mut self, out: &mut String, row: &[CellValue]) -> AppResult<()> {
        if row.len() != self.columns {
            return Err(wrong_cell_count(row.len(), self.columns));
        }
        let one_line = self.rows_per_statement == 1;
        let closes = self.open_rows + 1 == self.rows_per_statement;
        or_rewind(out, |out| {
            if self.header_pending {
                out.push_str(MYSQL_HEADER);
            }
            if self.open_rows > 0 {
                out.push_str(",\n(");
            } else {
                out.push_str(&self.head);
                out.push_str(if one_line { " (" } else { "\n(" });
            }
            for (i, v) in row.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_sql_literal(out, self.d, v)?;
            }
            out.push_str(if closes { ");\n" } else { ")" });
            Ok(())
        })?;
        self.header_pending = false;
        self.open_rows = if closes { 0 } else { self.open_rows + 1 };
        Ok(())
    }

    /// Closes the statement left open by the last rows, if any.
    pub fn write_end(&mut self, out: &mut String) {
        if self.open_rows > 0 {
            out.push_str(";\n");
            self.open_rows = 0;
        }
    }

    /// What a complete file ends with, after [`Self::write_end`] (or [`Self::finish`]):
    /// [`MYSQL_FOOTER`] when the file started with [`MYSQL_HEADER`], else nothing. Never
    /// written after an `Err` (the export is abandoned then, see the type's doc).
    pub fn footer(&self) -> &'static str {
        if self.d == Dialect::MySql && !self.header_pending {
            MYSQL_FOOTER
        } else {
            ""
        }
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;
    use crate::transfer::file::FileSink;
    use crate::transfer::jobs::{JobKind, Transfers};
    use crate::value::bytes_value;

    const DIALECTS: [Dialect; 5] = [
        Dialect::Postgres,
        Dialect::MySql,
        Dialect::Sqlite,
        Dialect::SqlServer,
        Dialect::ClickHouse,
    ];

    fn text(s: &str) -> CellValue {
        CellValue::Text(s.into())
    }

    /// A whole binary value from its hex digits.
    fn bytes(hex: &str) -> CellValue {
        CellValue::Bytes {
            len: hex.len() as u64 / 2,
            hex_preview: hex.into(),
        }
    }

    fn long_text() -> CellValue {
        CellValue::LongText {
            preview: "abc".into(),
            len: 20_000,
        }
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn table() -> ObjectRef {
        ObjectRef {
            schema: Some("s".into()),
            name: "t".into(),
        }
    }

    #[test]
    fn clickhouse_sql_literals() {
        // The rows of the shared fixture hold no float NaN / infinity (JSON has none): here.
        let ch = Dialect::ClickHouse;
        let lit = |v: CellValue| sql_literal(ch, &v).unwrap();
        assert_eq!(lit(CellValue::Float(f64::NAN)), "nan");
        assert_eq!(lit(CellValue::Float(f64::INFINITY)), "inf");
        assert_eq!(lit(CellValue::Float(f64::NEG_INFINITY)), "-inf");
        assert_eq!(lit(CellValue::Float(-0.5)), "-0.5");
        assert_eq!(lit(CellValue::Bool(true)), "TRUE");
        assert_eq!(lit(CellValue::Null), "NULL");
        let min_i128 = "-170141183460469231731687303715884105728";
        assert_eq!(lit(CellValue::BigInt(min_i128.into())), min_i128);
        assert_eq!(lit(CellValue::BigInt("1e5".into())), "'1e5'");
        assert_eq!(lit(CellValue::BigInt("-".into())), "'-'");
        // A NUL is never raw: `\0` inside the one literal.
        assert_eq!(lit(CellValue::Text("a\0it's\\".into())), r"'a\0it\'s\\'");
        assert_eq!(lit(CellValue::Decimal("1.50".into())), "'1.50'");
        let mut w = InsertWriter::new(ch, &table(), &names(&["a`b"]), 1).unwrap();
        assert!(!w.prelude(false, None).contains("SET"));
    }

    fn assert_cut(e: AppError) {
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert_eq!(e.message, "a value was cut before export");
    }

    /// A whole CSV file through the methods that append to a buffer.
    fn csv_file(options: &CsvOptions, names: &[String], rows: &[Vec<CellValue>]) -> String {
        let encoder = CsvEncoder::new(options.clone());
        let mut out = encoder.start();
        out.push_str(&encoder.header(names));
        for row in rows {
            encoder.write_row(&mut out, row).unwrap();
        }
        out
    }

    /// The same file through the methods that return strings.
    fn csv_file_by_strings(
        options: &CsvOptions,
        names: &[String],
        rows: &[Vec<CellValue>],
    ) -> String {
        let encoder = CsvEncoder::new(options.clone());
        let mut out = encoder.start();
        out.push_str(&encoder.header(names));
        for row in rows {
            let fields: Vec<Cow<'_, str>> = row
                .iter()
                .map(|v| csv_text(v, &options.null_text).unwrap())
                .collect();
            out.push_str(&encoder.record(&fields));
        }
        out
    }

    fn json_file(names: &[String], rows: &[Vec<CellValue>]) -> String {
        let mut writer = JsonArrayWriter::new();
        let mut out = JsonArrayWriter::start();
        for row in rows {
            writer.write_object(&mut out, names, row).unwrap();
        }
        out.push_str(&writer.end());
        out
    }

    fn json_file_by_strings(names: &[String], rows: &[Vec<CellValue>]) -> String {
        let mut writer = JsonArrayWriter::new();
        let mut out = JsonArrayWriter::start();
        for row in rows {
            out.push_str(&writer.object(names, row).unwrap());
        }
        out.push_str(&writer.end());
        out
    }

    fn try_insert_file(
        d: Dialect,
        table: &ObjectRef,
        names: &[String],
        rows: &[Vec<CellValue>],
        rows_per_statement: u32,
    ) -> AppResult<String> {
        let mut writer = InsertWriter::new(d, table, names, rows_per_statement)?;
        let mut out = String::new();
        for row in rows {
            writer.write_row(&mut out, row)?;
        }
        writer.write_end(&mut out);
        Ok(out)
    }

    fn insert_file(
        d: Dialect,
        table: &ObjectRef,
        names: &[String],
        rows: &[Vec<CellValue>],
        rows_per_statement: u32,
    ) -> String {
        try_insert_file(d, table, names, rows, rows_per_statement).unwrap()
    }

    fn insert_file_by_strings(
        d: Dialect,
        table: &ObjectRef,
        names: &[String],
        rows: &[Vec<CellValue>],
        rows_per_statement: u32,
    ) -> String {
        let mut writer = InsertWriter::new(d, table, names, rows_per_statement).unwrap();
        let mut out = String::new();
        for row in rows {
            if let Some(statement) = writer.row(row).unwrap() {
                out.push_str(&statement);
            }
        }
        if let Some(statement) = writer.finish() {
            out.push_str(&statement);
        }
        assert_eq!(writer.finish(), None, "nothing is left after finish");
        out
    }

    #[test]
    fn csv_quotes_delimiter_quote_and_line_breaks() {
        let encoder = CsvEncoder::new(CsvOptions::default());
        assert_eq!(encoder.start(), "");
        assert_eq!(
            encoder.record(&["a,b", "say \"hi\"", "l1\nl2", "cr\rx", "plain", " spaced "]),
            "\"a,b\",\"say \"\"hi\"\"\",\"l1\nl2\",\"cr\rx\",plain, spaced \r\n"
        );
        // The delimiters of other options are ordinary characters here.
        assert_eq!(
            encoder.record(&["a;b", "a\tb", "a|b", "it's"]),
            "a;b,a\tb,a|b,it's\r\n"
        );
        assert_eq!(
            encoder.header(&names(&["id", "a,b", "q\""])),
            "id,\"a,b\",\"q\"\"\"\r\n"
        );
        // Every kind of value, straight from the cells.
        let row = [
            CellValue::Int(1),
            text("a,b"),
            CellValue::Null,
            CellValue::Bool(true),
            CellValue::Bool(false),
            CellValue::Float(0.5),
            CellValue::BigInt("9007199254740993".into()),
            CellValue::Decimal("1.50".into()),
            CellValue::Json("{\"a\":1}".into()),
            CellValue::Temporal("2025-01-01".into()),
            bytes("dead"),
        ];
        let mut out = String::from("kept");
        encoder.write_row(&mut out, &row).unwrap();
        assert_eq!(
            out,
            "kept1,\"a,b\",,true,false,0.5,9007199254740993,1.50,\"{\"\"a\"\":1}\",2025-01-01,0xdead\r\n"
        );
        assert_eq!(csv_text(&row[0], "").unwrap(), "1");
        assert_eq!(csv_text(&row[2], "").unwrap(), "");
        assert_eq!(csv_text(&row[2], "NULL").unwrap(), "NULL");
        assert_eq!(csv_text(&row[10], "").unwrap(), "0xdead");
    }

    #[test]
    fn csv_options_semicolon_tab_null_text_lf_bom() {
        let default = CsvOptions::default();
        assert_eq!(
            default,
            CsvOptions {
                delimiter: ',',
                header: true,
                null_text: String::new(),
                line_break: LineBreak::Crlf,
                bom: false,
            }
        );
        let options = CsvOptions {
            delimiter: ';',
            header: false,
            null_text: "NULL".into(),
            line_break: LineBreak::Lf,
            bom: true,
        };
        let encoder = CsvEncoder::new(options.clone());
        assert_eq!(encoder.start().as_bytes(), [0xef, 0xbb, 0xbf], "UTF-8 BOM");
        assert_eq!(encoder.header(&names(&["a", "b"])), "", "no header asked");
        let row = [text("a;b"), text("a,b"), CellValue::Null, text("")];
        let mut out = String::new();
        encoder.write_row(&mut out, &row).unwrap();
        assert_eq!(out, "\"a;b\";a,b;NULL;\n");
        // The whole file: mark, no header, records.
        assert_eq!(
            csv_file(&options, &names(&["a", "b", "c", "d"]), &[row.to_vec()]),
            "\u{feff}\"a;b\";a,b;NULL;\n"
        );

        let with = |delimiter: char, null_text: &str| {
            CsvEncoder::new(CsvOptions {
                delimiter,
                null_text: null_text.into(),
                ..CsvOptions::default()
            })
        };
        let line = |encoder: &CsvEncoder, row: &[CellValue]| {
            let mut out = String::new();
            encoder.write_row(&mut out, row).unwrap();
            out
        };
        // Tab-separated: a tab is quoted, a comma is not.
        assert_eq!(
            line(&with('\t', ""), &[text("a\tb"), text("a,b")]),
            "\"a\tb\"\ta,b\r\n"
        );
        assert_eq!(
            line(&with('|', ""), &[text("a|b"), text("c")]),
            "\"a|b\"|c\r\n"
        );
        // `\N` for NULL; a NULL text holding the delimiter is quoted like any field.
        assert_eq!(
            line(&with(',', "\\N"), &[CellValue::Null, text("")]),
            "\\N,\r\n"
        );
        assert_eq!(
            line(&with(',', "N,A"), &[CellValue::Null, text("x")]),
            "\"N,A\",x\r\n"
        );
        // A delimiter outside ASCII, and one that numbers and hex text hold.
        assert_eq!(
            line(&with('§', ""), &[text("a§b"), text("c")]),
            "\"a§b\"§c\r\n"
        );
        assert_eq!(
            line(
                &with('0', ""),
                &[CellValue::Int(10), bytes("00"), text("x")]
            ),
            "\"10\"0\"0x00\"0x\r\n"
        );

        // The encoder writes with whatever it is given (above); a request's delimiter
        // must pass `check_delimiter`, which accepts what the CSV import can read back.
        for ok in [',', ';', '\t', '|', ' ', ':', '~', '#'] {
            check_delimiter(ok).unwrap();
        }
        let refused = [
            '"', '\'', '\r', '\n', '\0', '\u{1}', '\u{1f}', '\u{7f}', 'a', 'Z', '0', '9', '§', 'é',
            '\u{a0}', '\u{feff}',
        ];
        for bad in refused {
            assert_eq!(
                check_delimiter(bad).unwrap_err().kind,
                ErrorKind::Invalid,
                "{bad:?}"
            );
        }
        // Every character: accepted exactly when it is a tab, a space or ASCII
        // punctuation other than the quotes.
        for c in (0..=0x2ffu32).filter_map(char::from_u32) {
            let readable =
                c == '\t' || ((c == ' ' || c.is_ascii_punctuation()) && c != '"' && c != '\'');
            assert_eq!(check_delimiter(c).is_ok(), readable, "{c:?}");
        }
        assert_eq!(
            serde_json::to_value(LineBreak::Crlf).unwrap(),
            serde_json::json!("crlf")
        );
        assert_eq!(
            serde_json::from_value::<LineBreak>(serde_json::json!("lf")).unwrap(),
            LineBreak::Lf
        );
    }

    #[test]
    fn single_empty_field_record_is_quoted() {
        let encoder = CsvEncoder::new(CsvOptions::default());
        assert_eq!(encoder.record(&[""]), "\"\"\r\n");
        assert_eq!(encoder.record(&["", ""]), ",\r\n", "two fields: no quotes");
        assert_eq!(encoder.record(&["x"]), "x\r\n");
        assert_eq!(encoder.header(&names(&[""])), "\"\"\r\n");
        for value in [CellValue::Null, text("")] {
            let mut out = String::from("a\r\n");
            encoder.write_row(&mut out, &[value]).unwrap();
            assert_eq!(out, "a\r\n\"\"\r\n");
        }
        // With a text for NULL, only the empty text is an empty field.
        let encoder = CsvEncoder::new(CsvOptions {
            null_text: "NULL".into(),
            ..CsvOptions::default()
        });
        let mut out = String::new();
        encoder.write_row(&mut out, &[CellValue::Null]).unwrap();
        encoder.write_row(&mut out, &[text("")]).unwrap();
        assert_eq!(out, "NULL\r\n\"\"\r\n");
    }

    #[test]
    fn csv_formula_cells_are_written_as_stored() {
        // Spec §3: a raw data export. Nothing is put before `=`, `+`, `-`, `@`, tab or CR
        // (only the CR field is quoted, as any field with a CR).
        let cells = [
            "=1+1",
            "+1",
            "-1",
            "@SUM(A1)",
            "\tx",
            "\rx",
            "=cmd|' /C calc'!A0",
        ];
        let row: Vec<CellValue> = cells.iter().map(|c| text(c)).collect();
        let encoder = CsvEncoder::new(CsvOptions::default());
        let mut out = String::new();
        encoder.write_row(&mut out, &row).unwrap();
        assert_eq!(
            out,
            "=1+1,+1,-1,@SUM(A1),\tx,\"\rx\",=cmd|' /C calc'!A0\r\n"
        );
        for cell in cells {
            assert_eq!(csv_text(&text(cell), "").unwrap(), cell);
        }
    }

    #[test]
    fn json_splices_stored_json_and_keeps_numbers() {
        let json = |s: &str| json_text(&CellValue::Json(s.into())).unwrap();
        assert_eq!(
            json(r#"{"a": 1, "b": [1.50, 12345678901234567890, 1e400], "c": "x  y"}"#),
            r#"{"a":1,"b":[1.50,12345678901234567890,1e400],"c":"x  y"}"#
        );
        assert_eq!(
            json(" [ \"a b\" ,\n\t\"q\\\" \\\\\" ] "),
            r#"["a b","q\" \\"]"#
        );
        assert_eq!(json("12345678901234567890"), "12345678901234567890");
        assert_eq!(json("null"), "null");
        // A lone surrogate escape is JSON for JavaScript too: kept as written.
        assert_eq!(json(r#""\ud800""#), r#""\ud800""#);
        // No depth limit: a deep value is still spliced, not turned into a string.
        let deep = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
        assert_eq!(json(&deep), deep);
        // Not JSON: the stored text as a JSON string, nothing lost.
        assert_eq!(json("{broken"), r#""{broken""#);
        assert_eq!(json(""), r#""""#);
        assert_eq!(json(r#"{"a":1} x"#), r#""{\"a\":1} x""#);
        assert_eq!(json("{\"a\":\"raw\ttab\"}"), r#""{\"a\":\"raw\ttab\"}""#);
        assert_eq!(json("NaN"), r#""NaN""#);

        assert_eq!(json_text(&CellValue::Null).unwrap(), "null");
        assert_eq!(json_text(&CellValue::Bool(true)).unwrap(), "true");
        assert_eq!(json_text(&CellValue::Bool(false)).unwrap(), "false");
        assert_eq!(json_text(&CellValue::Int(-42)).unwrap(), "-42");
        assert_eq!(json_text(&CellValue::Float(0.1)).unwrap(), "0.1");
        assert_eq!(json_text(&CellValue::Float(1e21)).unwrap(), "1e+21");
        assert_eq!(json_text(&CellValue::Float(-0.0)).unwrap(), "0");
        // Exact digits stay strings: a JSON number would be rounded by most readers.
        assert_eq!(
            json_text(&CellValue::BigInt("9007199254740993".into())).unwrap(),
            r#""9007199254740993""#
        );
        assert_eq!(
            json_text(&CellValue::Decimal("12345678901234567890.123456789".into())).unwrap(),
            r#""12345678901234567890.123456789""#
        );
        assert_eq!(json_text(&text("a\"b")).unwrap(), r#""a\"b""#);
        assert_eq!(
            json_text(&CellValue::Temporal("2025-01-01".into())).unwrap(),
            r#""2025-01-01""#
        );
        assert_eq!(json_text(&bytes("dead")).unwrap(), r#""0xdead""#);

        let columns = names(&["id", "doc"]);
        let rows = [
            vec![CellValue::Int(1), CellValue::Json("{\"a\": 1}".into())],
            vec![CellValue::Int(2), CellValue::Null],
        ];
        let want = "[\n  {\n    \"id\": 1,\n    \"doc\": {\"a\":1}\n  },\n  {\n    \"id\": 2,\n    \"doc\": null\n  }\n]\n";
        assert_eq!(json_file(&columns, &rows), want);
        assert_eq!(json_file_by_strings(&columns, &rows), want);
        assert_eq!(json_file(&columns, &[]), "[]\n");
        assert_eq!(json_file(&[], &[vec![]]), "[\n  {}\n]\n");
    }

    #[test]
    fn json_duplicate_names_last_wins_first_place() {
        let columns = names(&["a", "b", "a", "c", "b"]);
        let row: Vec<CellValue> = (1..=5).map(CellValue::Int).collect();
        let mut writer = JsonArrayWriter::new();
        assert_eq!(
            writer.object(&columns, &row).unwrap(),
            "\n  {\n    \"a\": 3,\n    \"b\": 5,\n    \"c\": 4\n  }"
        );
        // Other names on the same writer: the members follow the names given.
        assert_eq!(
            writer
                .object(&names(&["x", "x"]), &[text("first"), text("last")])
                .unwrap(),
            ",\n  {\n    \"x\": \"last\"\n  }"
        );
        assert_eq!(
            writer
                .object(&names(&["__proto__"]), &[CellValue::Int(1)])
                .unwrap(),
            ",\n  {\n    \"__proto__\": 1\n  }"
        );
    }

    #[test]
    fn absent_document_fields_are_blank_or_left_out() {
        let absent = CellValue::Absent;
        // CSV: blank, whatever NULL is written as.
        assert_eq!(csv_text(&absent, "NULL").unwrap(), "");
        let encoder = CsvEncoder::new(CsvOptions {
            null_text: "NULL".into(),
            ..CsvOptions::default()
        });
        let mut out = String::new();
        encoder
            .write_row(&mut out, &[CellValue::Null, absent.clone(), text("x")])
            .unwrap();
        encoder
            .write_row(&mut out, std::slice::from_ref(&absent))
            .unwrap();
        assert_eq!(out, "NULL,,x\r\n\"\"\r\n");
        // SQL: a table has no absent field.
        for d in DIALECTS {
            assert_eq!(sql_literal(d, &absent).unwrap(), "NULL");
        }
        // JSON: no member. Among columns of one name, the first with a value gives the
        // place and the last with a value gives the value.
        let columns = names(&["a", "b", "a"]);
        let object = |row: [CellValue; 3]| JsonArrayWriter::new().object(&columns, &row).unwrap();
        let int = CellValue::Int;
        assert_eq!(
            object([int(1), absent.clone(), absent.clone()]),
            "\n  {\n    \"a\": 1\n  }"
        );
        assert_eq!(
            object([absent.clone(), int(2), int(3)]),
            "\n  {\n    \"b\": 2,\n    \"a\": 3\n  }"
        );
        assert_eq!(
            object([int(1), CellValue::Null, absent.clone()]),
            "\n  {\n    \"a\": 1,\n    \"b\": null\n  }"
        );
        assert_eq!(
            object([absent.clone(), absent.clone(), absent.clone()]),
            "\n  {}"
        );
        assert_eq!(json_text(&absent).unwrap(), "\"\"");
    }

    #[test]
    fn json_strings_are_escaped_like_serde_json() {
        let mut every_control = String::new();
        for c in 0u8..0x20 {
            every_control.push(c as char);
            every_control.push('x');
        }
        let texts = [
            "",
            "plain",
            "quote \" backslash \\ slash /",
            "\u{8}\u{c}\n\r\t",
            "\u{7f}\u{80}\u{2028}\u{2029}\u{feff}",
            "é漢😀",
            "\\\"\\\"",
            every_control.as_str(),
        ];
        for t in texts {
            assert_eq!(
                json_text(&text(t)).unwrap(),
                serde_json::to_string(t).unwrap(),
                "{t:?}"
            );
            // As an object key too.
            let object = JsonArrayWriter::new()
                .object(&names(&[t]), &[CellValue::Null])
                .unwrap();
            assert_eq!(
                object,
                format!(
                    "\n  {{\n    {}: null\n  }}",
                    serde_json::to_string(t).unwrap()
                )
            );
        }
        assert_eq!(
            json_text(&text("\u{1}\u{1f}")).unwrap(),
            r#""\u0001\u001f""#
        );
    }

    #[test]
    fn json_numbers_no_double_holds_are_strings() {
        const MAX_SAFE: i64 = 9_007_199_254_740_991;
        assert_eq!(
            json_text(&CellValue::Int(MAX_SAFE)).unwrap(),
            "9007199254740991"
        );
        assert_eq!(
            json_text(&CellValue::Int(-MAX_SAFE)).unwrap(),
            "-9007199254740991"
        );
        assert_eq!(
            json_text(&CellValue::Int(MAX_SAFE + 1)).unwrap(),
            r#""9007199254740992""#
        );
        assert_eq!(
            json_text(&CellValue::Int(i64::MIN)).unwrap(),
            r#""-9223372036854775808""#
        );
        assert_eq!(json_text(&CellValue::Float(f64::NAN)).unwrap(), r#""NaN""#);
        assert_eq!(
            json_text(&CellValue::Float(f64::INFINITY)).unwrap(),
            r#""Infinity""#
        );
        assert_eq!(
            json_text(&CellValue::Float(f64::NEG_INFINITY)).unwrap(),
            r#""-Infinity""#
        );
        // CSV and SQL have no such limit: every digit, as a number.
        assert_eq!(
            csv_text(&CellValue::Int(i64::MIN), "").unwrap(),
            "-9223372036854775808"
        );
        assert_eq!(
            sql_literal(Dialect::Postgres, &CellValue::Int(i64::MAX)).unwrap(),
            "9223372036854775807"
        );
        assert_eq!(csv_text(&CellValue::Float(f64::NAN), "").unwrap(), "NaN");
    }

    #[test]
    fn json_array_is_valid_only_once_ended() {
        let columns = names(&["id"]);
        let mut writer = JsonArrayWriter::new();
        let mut out = JsonArrayWriter::start();
        for i in 0..3 {
            writer
                .write_object(&mut out, &columns, &[CellValue::Int(i)])
                .unwrap();
            assert!(
                serde_json::from_str::<serde_json::Value>(&out).is_err(),
                "an export stopped here is not a document: {out}"
            );
        }
        out.push_str(&writer.end());
        let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(parsed, serde_json::json!([{"id": 0}, {"id": 1}, {"id": 2}]));
    }

    #[test]
    fn sql_literals_per_dialect() {
        // PostgreSQL, MySQL (backslash escapes on), SQLite, SQL Server, ClickHouse.
        let cases: &[(CellValue, [&str; 5])] = &[
            (CellValue::Null, ["NULL"; 5]),
            (CellValue::Bool(true), ["TRUE", "TRUE", "1", "1", "TRUE"]),
            (
                CellValue::Bool(false),
                ["FALSE", "FALSE", "0", "0", "FALSE"],
            ),
            (CellValue::Int(-5), ["-5"; 5]),
            (CellValue::Float(0.5), ["0.5"; 5]),
            (CellValue::Float(1e21), ["1e+21"; 5]),
            (
                CellValue::Float(f64::NAN),
                ["'NaN'", "'NaN'", "'NaN'", "N'NaN'", "nan"],
            ),
            (
                CellValue::Float(f64::NEG_INFINITY),
                [
                    "'-Infinity'",
                    "'-Infinity'",
                    "'-Infinity'",
                    "N'-Infinity'",
                    "-inf",
                ],
            ),
            (
                text("it's"),
                ["'it''s'", "'it''s'", "'it''s'", "N'it''s'", r"'it\'s'"],
            ),
            (
                text(r"a\b"),
                [r"E'a\\b'", r"'a\\b'", r"'a\b'", r"N'a\b'", r"'a\\b'"],
            ),
            (
                text(r"\'); DROP TABLE t; --"),
                [
                    r"E'\\''); DROP TABLE t; --'",
                    r"'\\''); DROP TABLE t; --'",
                    r"'\''); DROP TABLE t; --'",
                    r"N'\''); DROP TABLE t; --'",
                    r"'\\\'); DROP TABLE t; --'",
                ],
            ),
            (text(""), ["''", "''", "''", "N''", "''"]),
            (
                CellValue::BigInt("9007199254740993".into()),
                [
                    "'9007199254740993'",
                    "'9007199254740993'",
                    "9007199254740993",
                    "N'9007199254740993'",
                    "9007199254740993",
                ],
            ),
            (
                CellValue::BigInt("18446744073709551615".into()),
                [
                    "'18446744073709551615'",
                    "'18446744073709551615'",
                    "'18446744073709551615'",
                    "N'18446744073709551615'",
                    "18446744073709551615",
                ],
            ),
            (
                CellValue::Decimal("1.50".into()),
                ["'1.50'", "'1.50'", "'1.50'", "N'1.50'", "'1.50'"],
            ),
            (
                CellValue::Json(r#"{"a":"it's"}"#.into()),
                [
                    r#"'{"a":"it''s"}'"#,
                    r#"'{"a":"it''s"}'"#,
                    r#"'{"a":"it''s"}'"#,
                    r#"N'{"a":"it''s"}'"#,
                    r#"'{"a":"it\'s"}'"#,
                ],
            ),
            (
                CellValue::Temporal("2025-01-01 12:00:00".into()),
                [
                    "'2025-01-01 12:00:00'",
                    "'2025-01-01 12:00:00'",
                    "'2025-01-01 12:00:00'",
                    "N'2025-01-01 12:00:00'",
                    "'2025-01-01 12:00:00'",
                ],
            ),
            (
                bytes("dead00"),
                [
                    r"E'\\xdead00'",
                    "X'dead00'",
                    "X'dead00'",
                    "0xdead00",
                    "unhex('dead00')",
                ],
            ),
            (bytes(""), [r"E'\\x'", "X''", "X''", "0x", "unhex('')"]),
        ];
        for (value, want) in cases {
            for (d, want) in DIALECTS.into_iter().zip(want) {
                assert_eq!(&sql_literal(d, value).unwrap(), want, "{d:?} {value:?}");
                let mut out = String::from("(");
                write_sql_literal(&mut out, d, value).unwrap();
                assert_eq!(out, format!("({want}"), "{d:?} {value:?}");
            }
        }
        // Hex text is written outside quotes on SQL Server: anything else is refused.
        for bad in ["zz", "00 OR 1=1", "0x", "00'"] {
            let value = CellValue::Bytes {
                len: bad.len() as u64 / 2,
                hex_preview: bad.into(),
            };
            for d in DIALECTS {
                let mut out = String::from("(");
                let e = write_sql_literal(&mut out, d, &value).unwrap_err();
                assert_eq!(e.kind, ErrorKind::Invalid, "{bad}");
                assert_eq!(out, "(", "{bad}");
            }
            assert_eq!(json_text(&value).unwrap_err().kind, ErrorKind::Invalid);
            assert_eq!(csv_text(&value, "").unwrap_err().kind, ErrorKind::Invalid);
        }
    }

    #[test]
    fn mysql_files_always_double_backslashes_and_start_with_the_header() {
        // Whatever the sql_mode of the session the rows came from: a file is replayed
        // elsewhere. Doubled, `\` cannot make the quote after it end the literal.
        let value = text(r"\'); DROP TABLE canary; -- ");
        assert_eq!(
            sql_literal(Dialect::MySql, &value).unwrap(),
            r"'\\''); DROP TABLE canary; -- '"
        );
        let columns = names(&["s"]);
        let row = std::slice::from_ref(&value);
        let head = "INSERT INTO `s`.`t` (`s`) VALUES";
        let statement = format!("{head} ({});\n", r"'\\''); DROP TABLE canary; -- '");
        let new = |per: u32| InsertWriter::new(Dialect::MySql, &table(), &columns, per).unwrap();

        // The header comes first, once: before the first row…
        let mut writer = new(1);
        assert_eq!(
            writer.row(row).unwrap().unwrap(),
            format!("{MYSQL_HEADER}{statement}")
        );
        assert_eq!(writer.row(row).unwrap().unwrap(), statement);
        // … or before the prelude, when one is asked for, even an empty one.
        let mut writer = new(1);
        assert_eq!(
            writer.prelude(true, None),
            format!("{MYSQL_HEADER}DROP TABLE IF EXISTS `s`.`t`;\n\n")
        );
        assert_eq!(writer.prelude(false, None), "");
        let mut out = String::new();
        writer.write_row(&mut out, row).unwrap();
        assert_eq!(out, statement);
        assert_eq!(new(1).prelude(false, None), MYSQL_HEADER);

        // A refused first row takes the header back with it: the next row brings it.
        let mut writer = new(2);
        let mut out = String::from("kept");
        assert_cut(writer.write_row(&mut out, &[long_text()]).unwrap_err());
        assert_eq!(out, "kept");
        for _ in 0..3 {
            writer.write_row(&mut out, row).unwrap();
        }
        assert!(
            out.starts_with(&format!("kept{MYSQL_HEADER}{head}\n(")),
            "{out}"
        );
        assert_eq!(out.matches("SET ").count(), 4, "the header once: {out}");
        // The footer follows a file that has the header, once complete.
        writer.write_end(&mut out);
        assert_eq!(writer.footer(), MYSQL_FOOTER);
        let mut nothing = new(1);
        assert_eq!(nothing.footer(), "", "no header written, no footer");
        nothing.write_end(&mut out);
        assert_eq!(nothing.footer(), "");

        // Plain statements and an empty line; no backslash, so the header and the footer
        // read the same in both modes.
        assert_eq!(
            MYSQL_HEADER,
            "-- These statements change the sql_mode, time zone and character sets of the session,\n-- the end of the file puts them back. A replay that stops before the end leaves them changed.\nSET @__tablemax_sql_mode = @@SESSION.sql_mode, @__tablemax_time_zone = @@SESSION.time_zone, @__tablemax_character_set_client = @@SESSION.character_set_client, @__tablemax_character_set_results = @@SESSION.character_set_results, @__tablemax_collation_connection = @@SESSION.collation_connection;\nSET NAMES utf8mb4;\nSET SESSION time_zone = '+00:00';\nSET SESSION sql_mode = TRIM(BOTH ',' FROM REPLACE(CONCAT(',', @@SESSION.sql_mode, ','), ',NO_BACKSLASH_ESCAPES,', ','));\n\n"
        );
        // Every variable the header keeps, the footer gives back and clears.
        for var in [
            "sql_mode",
            "time_zone",
            "character_set_client",
            "character_set_results",
            "collation_connection",
        ] {
            assert!(MYSQL_HEADER.contains(&format!("@__tablemax_{var} = @@SESSION.{var}")), "{var}");
            assert!(
                MYSQL_FOOTER.contains(&format!(
                    "SET SESSION {var} = COALESCE(@__tablemax_{var}, @@SESSION.{var});"
                )),
                "{var}"
            );
            assert!(MYSQL_FOOTER.contains(&format!("@__tablemax_{var} = NULL")), "{var}");
        }
        for text in [MYSQL_HEADER, MYSQL_FOOTER] {
            assert!(text.is_ascii() && !text.contains('"'), "{text}");
        }
        assert!(!MYSQL_HEADER.contains('\\'));
        assert!(!MYSQL_FOOTER.contains('\\'));
        // OVERRIDING SYSTEM VALUE: PostgreSQL only, once, in every statement.
        let mut pg = InsertWriter::new(Dialect::Postgres, &table(), &columns, 2)
            .unwrap()
            .overriding_system_value()
            .overriding_system_value();
        let mut out = String::new();
        for _ in 0..3 {
            pg.write_row(&mut out, &[text("x")]).unwrap();
        }
        pg.write_end(&mut out);
        assert_eq!(
            out,
            "INSERT INTO \"s\".\"t\" (\"s\") OVERRIDING SYSTEM VALUE VALUES\n('x'),\n('x');\n\
             INSERT INTO \"s\".\"t\" (\"s\") OVERRIDING SYSTEM VALUE VALUES\n('x');\n"
        );
        let mut lite = InsertWriter::new(Dialect::Sqlite, &table(), &columns, 1)
            .unwrap()
            .overriding_system_value();
        assert!(!lite.row(&[text("x")]).unwrap().unwrap().contains("OVERRIDING"));
        // The other dialects have none.
        for d in [Dialect::Postgres, Dialect::Sqlite, Dialect::SqlServer] {
            let mut writer = InsertWriter::new(d, &table(), &columns, 1).unwrap();
            assert_eq!(writer.prelude(false, None), "", "{d:?}");
            let first = writer.row(&[text("x")]).unwrap().unwrap();
            assert!(first.starts_with("INSERT INTO "), "{d:?}: {first}");
            assert_eq!(writer.footer(), "", "{d:?}");
        }
    }

    #[test]
    fn nul_is_never_written_raw_in_sql() {
        // (text, SQLite, MySQL / MariaDB, SQL Server): the NUL between the pieces of the
        // text, each piece quoted as usual.
        let cases = [
            (
                "a\0b",
                "'a' || char(0) || 'b'",
                r"'a' '\0' 'b'",
                "N'a' + NCHAR(0) + N'b'",
            ),
            (
                "\0",
                "'' || char(0) || ''",
                r"'' '\0' ''",
                "N'' + NCHAR(0) + N''",
            ),
            (
                "it's\0\0\\",
                r"'it''s' || char(0) || '' || char(0) || '\'",
                r"'it''s' '\0' '' '\0' '\\'",
                r"N'it''s' + NCHAR(0) + N'' + NCHAR(0) + N'\'",
            ),
        ];
        let kinds: [fn(String) -> CellValue; 4] = [
            CellValue::Text,
            CellValue::Json,
            CellValue::Temporal,
            CellValue::Decimal,
        ];
        for (value, sqlite, mysql, sql_server) in cases {
            for kind in kinds {
                let cell = kind(value.to_string());
                assert_eq!(sql_literal(Dialect::Sqlite, &cell).unwrap(), sqlite);
                assert_eq!(sql_literal(Dialect::MySql, &cell).unwrap(), mysql);
                assert_eq!(sql_literal(Dialect::SqlServer, &cell).unwrap(), sql_server);
                // PostgreSQL cannot store one: refused, nothing written.
                let mut out = String::from("(");
                let e = write_sql_literal(&mut out, Dialect::Postgres, &cell).unwrap_err();
                assert_eq!(e.kind, ErrorKind::Invalid);
                assert!(e.message.contains("NUL"), "{}", e.message);
                assert_eq!(out, "(");
            }
        }
        // Whole files: no NUL byte in any of them, whatever the grouping.
        let columns = names(&["id", "v"]);
        let rows = [
            vec![CellValue::Int(1), text("a\0b")],
            vec![CellValue::Int(2), text("); DROP TABLE canary; --")],
        ];
        for d in [Dialect::Sqlite, Dialect::MySql, Dialect::SqlServer] {
            for per in [1, 2] {
                let file = insert_file(d, &table(), &columns, &rows, per);
                assert!(!file.contains('\0'), "{d:?}: {file:?}");
            }
        }
        let refused = try_insert_file(Dialect::Postgres, &table(), &columns, &rows, 1);
        assert_eq!(refused.unwrap_err().kind, ErrorKind::Invalid);
        // CSV and JSON are data, not statements: the character itself, or its escape.
        assert_eq!(csv_text(&text("a\0b"), "").unwrap(), "a\0b");
        assert_eq!(json_text(&text("a\0b")).unwrap(), r#""a\u0000b""#);
    }

    /// Replays `file` in a fresh SQLite database holding `t (id, v)`, `v` without a type,
    /// and a `canary` table: the rows as (id, type of `v`, hex of `v`), and whether the
    /// canary is still there.
    fn sqlite_replay(file: &str) -> (Vec<(i64, String, String)>, bool) {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, v); CREATE TABLE canary (x);")
            .unwrap();
        db.execute_batch(file).unwrap();
        let rows = db
            .prepare("SELECT id, typeof(v), hex(v) FROM t ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let canary: i64 = db
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'canary'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (rows, canary == 1)
    }

    fn upper_hex(s: &str) -> String {
        s.bytes().map(|b| format!("{b:02X}")).collect()
    }

    #[test]
    fn sqlite_replays_a_nul_row_and_the_row_after_it() {
        // Written raw, the NUL of row 1 ended its statement for the sqlite3 shell, which
        // then ran row 2's data as SQL and dropped the canary without an error.
        let texts = [
            "a\0b",
            "); DROP TABLE canary; --",
            "\0'); DROP TABLE canary; --\0",
            "plain",
        ];
        let mut rows: Vec<Vec<CellValue>> = texts
            .iter()
            .zip(1..)
            .map(|(t, id)| vec![CellValue::Int(id), text(t)])
            .collect();
        // An integer above 2^53 keeps its type in a column that has none.
        rows.push(vec![
            CellValue::Int(5),
            CellValue::BigInt("9007199254740993".into()),
        ]);
        let object = ObjectRef {
            schema: None,
            name: "t".into(),
        };
        let mut want: Vec<(i64, String, String)> = texts
            .iter()
            .zip(1..)
            .map(|(t, id)| (id, "text".to_string(), upper_hex(t)))
            .collect();
        want.push((5, "integer".into(), upper_hex("9007199254740993")));
        for per in [1, 2, 5] {
            let file = insert_file(Dialect::Sqlite, &object, &names(&["id", "v"]), &rows, per);
            assert!(!file.contains('\0'), "{file:?}");
            let (got, canary) = sqlite_replay(&file);
            assert_eq!(got, want, "{per} rows per statement");
            assert!(canary, "{per} rows per statement: the canary table is gone");
        }
        // What the raw form did, in the library: the statement of row 1 is cut at the
        // NUL and does not replay at all.
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, v);")
            .unwrap();
        let raw = "INSERT INTO t (id, v) VALUES (1, 'a\0b');\n";
        assert!(db.execute_batch(raw).is_err(), "a raw NUL does not replay");
    }

    #[test]
    fn sqlite_integers_are_bare_only_when_sqlite_holds_them_exactly() {
        let literal =
            |digits: &str| sql_literal(Dialect::Sqlite, &CellValue::BigInt(digits.into())).unwrap();
        assert_eq!(literal("9007199254740993"), "9007199254740993");
        assert_eq!(literal("-9223372036854775808"), "-9223372036854775808");
        assert_eq!(literal("9223372036854775807"), "9223372036854775807");
        // Outside 64 bits, or not the digits of an integer: a text literal, as before.
        assert_eq!(literal("9223372036854775808"), "'9223372036854775808'");
        assert_eq!(literal("18446744073709551615"), "'18446744073709551615'");
        for odd in ["007", "-0", "+5", "1e3", "1.0", " 5", "5; DROP TABLE t", ""] {
            assert_eq!(literal(odd), format!("'{odd}'"), "{odd:?}");
        }
        // A decimal stays a text literal everywhere: its digits are exact only as text.
        assert_eq!(
            sql_literal(Dialect::Sqlite, &CellValue::Decimal("1.50".into())).unwrap(),
            "'1.50'"
        );
    }

    #[test]
    fn multi_row_insert_groups_rows() {
        let columns = names(&["id", "we\"ird"]);
        let rows: Vec<Vec<CellValue>> = (1..=5)
            .map(|i| vec![CellValue::Int(i), text(&format!("r{i}"))])
            .collect();
        let head = "INSERT INTO \"s\".\"t\" (\"id\", \"we\"\"ird\") VALUES";

        // One row per statement: the copy's text, one line each.
        let single = insert_file(Dialect::Postgres, &table(), &columns, &rows[..2], 1);
        assert_eq!(single, format!("{head} (1, 'r1');\n{head} (2, 'r2');\n"));
        assert_eq!(
            insert_file_by_strings(Dialect::Postgres, &table(), &columns, &rows[..2], 1),
            single
        );

        // Two per statement: 2 + 2 + 1.
        let grouped = format!(
            "{head}\n(1, 'r1'),\n(2, 'r2');\n{head}\n(3, 'r3'),\n(4, 'r4');\n{head}\n(5, 'r5');\n"
        );
        assert_eq!(
            insert_file(Dialect::Postgres, &table(), &columns, &rows, 2),
            grouped
        );
        assert_eq!(
            insert_file_by_strings(Dialect::Postgres, &table(), &columns, &rows, 2),
            grouped
        );
        // A statement comes back exactly when its last row is in.
        let mut writer = InsertWriter::new(Dialect::Postgres, &table(), &columns, 2).unwrap();
        assert_eq!(writer.row(&rows[0]).unwrap(), None);
        assert_eq!(
            writer.row(&rows[1]).unwrap().unwrap(),
            format!("{head}\n(1, 'r1'),\n(2, 'r2');\n")
        );
        assert_eq!(writer.row(&rows[2]).unwrap(), None);
        assert_eq!(writer.finish().unwrap(), format!("{head}\n(3, 'r3');\n"));
        assert_eq!(writer.finish(), None);

        // Rows that fill the last statement leave nothing to close.
        let exact = insert_file(Dialect::Postgres, &table(), &columns, &rows[..4], 2);
        assert!(exact.ends_with("(4, 'r4');\n"), "{exact}");
        assert_eq!(exact.matches("INSERT INTO").count(), 2);
        // No row: no statement.
        assert_eq!(
            insert_file(Dialect::Postgres, &table(), &columns, &[], 2),
            ""
        );
        assert_eq!(
            insert_file_by_strings(Dialect::Postgres, &table(), &columns, &[], 1),
            ""
        );
        // The names of each dialect.
        let one = [vec![CellValue::Int(1), CellValue::Null]];
        assert_eq!(
            insert_file(Dialect::MySql, &table(), &names(&["a", "b`c"]), &one, 1),
            format!("{MYSQL_HEADER}INSERT INTO `s`.`t` (`a`, `b``c`) VALUES (1, NULL);\n")
        );
        assert_eq!(
            insert_file(Dialect::SqlServer, &table(), &names(&["a", "b]c"]), &one, 1),
            "INSERT INTO [s].[t] ([a], [b]]c]) VALUES (1, NULL);\n"
        );
    }

    #[test]
    fn insert_prelude_drops_and_creates() {
        let mut writer = InsertWriter::new(Dialect::Postgres, &table(), &names(&["a"]), 1).unwrap();
        assert_eq!(writer.prelude(false, None), "");
        assert_eq!(writer.prelude(false, Some("  \n")), "");
        assert_eq!(
            writer.prelude(true, None),
            "DROP TABLE IF EXISTS \"s\".\"t\";\n\n"
        );
        assert_eq!(
            writer.prelude(true, Some("CREATE TABLE \"s\".\"t\" (a int)")),
            "DROP TABLE IF EXISTS \"s\".\"t\";\nCREATE TABLE \"s\".\"t\" (a int);\n\n"
        );
        // A DDL that already ends its last statement is not ended twice.
        assert_eq!(
            writer.prelude(
                false,
                Some("CREATE TABLE t (a int);\nCREATE INDEX i ON t (a);\n")
            ),
            "CREATE TABLE t (a int);\nCREATE INDEX i ON t (a);\n\n"
        );
    }

    #[test]
    fn insert_refuses_no_column_and_bad_group_size() {
        let new = |columns: &[&str], per: u32| {
            InsertWriter::new(Dialect::Sqlite, &table(), &names(columns), per)
        };
        assert_eq!(new(&[], 1).unwrap_err().kind, ErrorKind::Invalid);
        assert_eq!(new(&["a"], 0).unwrap_err().kind, ErrorKind::Invalid);
        assert_eq!(
            new(&["a"], MAX_ROWS_PER_STATEMENT + 1).unwrap_err().kind,
            ErrorKind::Invalid
        );
        new(&["a"], 1).unwrap();
        new(&["a"], MAX_ROWS_PER_STATEMENT).unwrap();
    }

    #[test]
    fn cut_values_are_refused() {
        let partial = bytes_value(&[7u8; 100]);
        assert!(
            matches!(&partial, CellValue::Bytes { len: 100, hex_preview } if hex_preview.len() < 200),
            "a preview"
        );
        for value in [long_text(), partial] {
            assert_cut(csv_text(&value, "").unwrap_err());
            assert_cut(json_text(&value).unwrap_err());
            for d in DIALECTS {
                assert_cut(sql_literal(d, &value).unwrap_err());
            }
            let row = [CellValue::Int(1), value.clone()];
            let columns = names(&["id", "v"]);

            // The buffer keeps what it held, nothing of the failed row.
            let mut out = String::from("kept");
            let csv = CsvEncoder::new(CsvOptions::default());
            assert_cut(csv.write_row(&mut out, &row).unwrap_err());
            assert_eq!(out, "kept");

            // The writers stay where they were: the failed row does not count.
            let mut json = JsonArrayWriter::new();
            assert_cut(json.write_object(&mut out, &columns, &row).unwrap_err());
            assert_cut(json.object(&columns, &row).unwrap_err());
            assert_eq!(out, "kept");
            assert_eq!(json.end(), "]\n");
            let good = [CellValue::Int(1), text("x")];
            assert!(json.object(&columns, &good).unwrap().starts_with("\n  {"));

            let mut insert = InsertWriter::new(Dialect::Postgres, &table(), &columns, 3).unwrap();
            insert.write_row(&mut out, &good).unwrap();
            let before = out.clone();
            assert_cut(insert.write_row(&mut out, &row).unwrap_err());
            assert_eq!(out, before);
            insert.write_row(&mut out, &good).unwrap();
            insert.write_end(&mut out);
            assert_eq!(
                out,
                "keptINSERT INTO \"s\".\"t\" (\"id\", \"v\") VALUES\n(1, 'x'),\n(1, 'x');\n"
            );
            let mut insert = InsertWriter::new(Dialect::Postgres, &table(), &columns, 2).unwrap();
            assert_eq!(insert.row(&good).unwrap(), None);
            assert_cut(insert.row(&row).unwrap_err());
            assert_eq!(
                insert.finish().unwrap(),
                "INSERT INTO \"s\".\"t\" (\"id\", \"v\") VALUES\n(1, 'x');\n"
            );
        }
        // A whole binary value passes, whatever its size.
        let whole = bytes_value(&[0xab, 0xcd]);
        assert_eq!(csv_text(&whole, "").unwrap(), "0xabcd");
        let big = bytes(&"ab".repeat(1000));
        assert_eq!(json_text(&big).unwrap().len(), 2000 + 4);
    }

    #[test]
    fn rows_with_a_wrong_cell_count_are_refused() {
        let columns = names(&["a", "b"]);
        for row in [vec![CellValue::Int(1)], vec![CellValue::Int(1); 3]] {
            let mut out = String::from("kept");
            let e = JsonArrayWriter::new()
                .write_object(&mut out, &columns, &row)
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(
                e.message,
                format!("a row has {} values for 2 columns", row.len())
            );
            let mut insert = InsertWriter::new(Dialect::Sqlite, &table(), &columns, 1).unwrap();
            let e = insert.write_row(&mut out, &row).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(insert.row(&row).unwrap_err().kind, ErrorKind::Invalid);
            assert_eq!(out, "kept");
        }
    }

    #[test]
    fn js_number_text_matches_ecmascript() {
        let cases = [
            (0.1 + 0.2, "0.30000000000000004"),
            (1e21, "1e+21"),
            (1.5e20, "150000000000000000000"),
            (1e-7, "1e-7"),
            (5e-324, "5e-324"),
            (f64::MAX, "1.7976931348623157e+308"),
            (-0.0, "0"),
            (0.0, "0"),
            (1.0, "1"),
            (-1.0, "-1"),
            (100.0, "100"),
            (0.5, "0.5"),
            (-2.5, "-2.5"),
            (123456.789, "123456.789"),
            (0.000001, "0.000001"),
            (0.0000001, "1e-7"),
            (1.5e-7, "1.5e-7"),
            (0.00000123, "0.00000123"),
            (999999999999999900000.0, "999999999999999900000"),
            (1e20, "100000000000000000000"),
            (123456789012345680000.0, "123456789012345680000"),
            (1.2345e25, "1.2345e+25"),
            (-1e21, "-1e+21"),
            (-1.5e-10, "-1.5e-10"),
            (9007199254740992.0, "9007199254740992"),
            (4.35, "4.35"),
            (f64::MIN_POSITIVE, "2.2250738585072014e-308"),
            (f64::NAN, "NaN"),
            (f64::INFINITY, "Infinity"),
            (f64::NEG_INFINITY, "-Infinity"),
        ];
        for (f, want) in cases {
            assert_eq!(js_number_text(f), want, "{f:e}");
        }
        // The text reads back as the same number.
        for f in [0.1 + 0.2, 1e21, 5e-324, f64::MAX, 123456.789, 1.5e-7] {
            assert_eq!(js_number_text(f).parse::<f64>().unwrap(), f);
        }
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Case {
        name: String,
        /// The wire name of a [`Dialect`].
        dialect: String,
        object: ObjectRef,
        columns: Vec<String>,
        rows: Vec<Vec<CellValue>>,
        copy: CopyTexts,
        file: FileTexts,
    }

    /// What the grid's copies give for the case (`src/lib/copyFormats.ts`, checked by
    /// `copy_formats_match_the_shared_fixture` in `src/lib/copyFormats.test.ts`).
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct CopyTexts {
        csv: String,
        csv_header: String,
        tsv: String,
        json: String,
        insert: String,
    }

    /// What an export writes: `csv` with the default options, `tsv` with a tab and LF,
    /// `insert` one row per statement, `insert3` three (`null`: the SQL export refuses
    /// the rows).
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct FileTexts {
        csv: String,
        tsv: String,
        json: String,
        insert: Option<String>,
        insert3: Option<String>,
    }

    #[test]
    fn formats_match_the_shared_fixture() {
        let cases: Vec<Case> =
            serde_json::from_str(include_str!("../../tests/fixtures/transfer/formats.json"))
                .unwrap();
        assert!(cases.len() >= 40, "{} cases", cases.len());
        let dialect = |c: &Case| {
            DIALECTS
                .into_iter()
                .find(|d| serde_json::to_value(d).unwrap() == c.dialect.as_str())
                .unwrap_or_else(|| panic!("{}: unknown dialect {}", c.name, c.dialect))
        };
        for d in DIALECTS {
            assert!(cases.iter().any(|c| dialect(c) == d), "no case for {d:?}");
        }
        let tsv = CsvOptions {
            delimiter: '\t',
            line_break: LineBreak::Lf,
            ..CsvOptions::default()
        };
        let bare = CsvOptions {
            header: false,
            ..CsvOptions::default()
        };
        for c in &cases {
            let name = &c.name;
            let csv = csv_file(&CsvOptions::default(), &c.columns, &c.rows);
            assert_eq!(csv, c.file.csv, "{name}: csv");
            assert_eq!(
                csv_file_by_strings(&CsvOptions::default(), &c.columns, &c.rows),
                c.file.csv,
                "{name}: csv by strings"
            );
            assert_eq!(
                csv_file(&tsv, &c.columns, &c.rows),
                c.file.tsv,
                "{name}: tsv"
            );
            assert_eq!(json_file(&c.columns, &c.rows), c.file.json, "{name}: json");
            assert_eq!(
                json_file_by_strings(&c.columns, &c.rows),
                c.file.json,
                "{name}: json by strings"
            );
            for (per, want) in [(1, &c.file.insert), (3, &c.file.insert3)] {
                let written = try_insert_file(dialect(c), &c.object, &c.columns, &c.rows, per);
                let Some(want) = want else {
                    let e = written.expect_err(name);
                    assert_eq!(e.kind, ErrorKind::Invalid, "{name}: insert by {per}");
                    continue;
                };
                assert_eq!(&written.unwrap(), want, "{name}: insert by {per}");
                assert_eq!(
                    &insert_file_by_strings(dialect(c), &c.object, &c.columns, &c.rows, per),
                    want,
                    "{name}: insert by {per}, by strings"
                );
            }

            // A file is the copy plus the wanted differences. The last line break:
            assert_eq!(c.file.json, format!("{}\n", c.copy.json), "{name}");
            // … for SQL too, after the header on MySQL / MariaDB. (The other SQL
            // differences are rebuilt from the copy by the frontend's test: a NUL
            // character, and SQLite's integers above 2^53.)
            let special = |v: &CellValue| match v {
                CellValue::BigInt(_) => dialect(c) == Dialect::Sqlite,
                CellValue::Text(t)
                | CellValue::Json(t)
                | CellValue::Temporal(t)
                | CellValue::Decimal(t) => t.contains('\0'),
                _ => false,
            };
            if c.copy.insert.is_empty() {
                assert_eq!(c.file.insert.as_deref(), Some(""), "{name}");
            } else if !c.rows.iter().flatten().any(special) {
                let header = match dialect(c) {
                    Dialect::MySql => MYSQL_HEADER,
                    _ => "",
                };
                assert_eq!(
                    c.file.insert,
                    Some(format!("{header}{}\n", c.copy.insert)),
                    "{name}"
                );
            }
            // … and `""` for a record of one empty field, which only one-column cases
            // can hold: every other file is the copy and a line break.
            let line_break = |copy: &str, eol: &str| format!("{copy}{eol}");
            if c.columns.len() > 1 {
                assert_eq!(c.file.csv, line_break(&c.copy.csv_header, "\r\n"), "{name}");
                assert_eq!(c.file.tsv, line_break(&c.copy.tsv, "\n"), "{name}");
                let no_header = csv_file(&bare, &c.columns, &c.rows);
                if c.rows.is_empty() {
                    assert_eq!(no_header, "", "{name}");
                } else {
                    assert_eq!(no_header, line_break(&c.copy.csv, "\r\n"), "{name}");
                }
            }
        }
        // The one-column cases do hold the difference.
        assert!(cases.iter().any(|c| c.file.csv.contains("\r\n\"\"\r\n")));
        // And the SQL differences are all there: a refused export, a NUL written by the
        // engine's means, the MySQL header; never a raw NUL.
        assert!(cases.iter().any(|c| c.file.insert.is_none()));
        let inserts = || cases.iter().filter_map(|c| c.file.insert.as_deref());
        assert!(inserts().any(|f| f.contains("char(0)")));
        assert!(inserts().any(|f| f.contains("NCHAR(0)")));
        assert!(inserts().any(|f| f.starts_with(MYSQL_HEADER)));
        assert!(
            inserts().all(|f| !f.contains('\0')),
            "a raw NUL in a SQL file"
        );
    }

    /// The file names in `dir`.
    fn listed(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[tokio::test]
    async fn cancelled_export_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("rows.json");
        let transfers = Transfers::new();
        let job = transfers.begin("w", JobKind::Export).unwrap();
        let columns = names(&["id", "v"]);

        // Cancelled half way: the array is still open, the part file is removed and
        // nothing ever exists under the chosen name.
        let sink = FileSink::create(target.clone(), &job).await.unwrap();
        let mut writer = JsonArrayWriter::new();
        sink.write(JsonArrayWriter::start().into_bytes())
            .await
            .unwrap();
        for i in 0..3 {
            let mut chunk = String::new();
            writer
                .write_object(&mut chunk, &columns, &[CellValue::Int(i), text("x")])
                .unwrap();
            sink.write(chunk.into_bytes()).await.unwrap();
        }
        assert_eq!(listed(dir.path()).len(), 1, "the part file only");
        assert!(!target.exists());
        sink.abort().await;
        assert!(listed(dir.path()).is_empty(), "{:?}", listed(dir.path()));

        // A value the writer refuses ends the export the same way.
        let sink = FileSink::create(target.clone(), &job).await.unwrap();
        let mut writer = JsonArrayWriter::new();
        sink.write(JsonArrayWriter::start().into_bytes())
            .await
            .unwrap();
        let mut chunk = String::new();
        let refused = writer.write_object(&mut chunk, &columns, &[CellValue::Int(1), long_text()]);
        assert_cut(refused.unwrap_err());
        sink.abort().await;
        assert!(listed(dir.path()).is_empty());

        // Complete: ended, committed, and a JSON document.
        let sink = FileSink::create(target.clone(), &job).await.unwrap();
        let mut writer = JsonArrayWriter::new();
        let mut chunk = JsonArrayWriter::start();
        for i in 0..3 {
            writer
                .write_object(&mut chunk, &columns, &[CellValue::Int(i), text("x")])
                .unwrap();
        }
        chunk.push_str(&writer.end());
        let len = chunk.len() as u64;
        sink.write(chunk.into_bytes()).await.unwrap();
        assert_eq!(sink.commit().await.unwrap(), len);
        assert_eq!(listed(dir.path()), vec!["rows.json"]);
        let parsed: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
        assert_eq!(parsed.as_array().unwrap().len(), 3);
    }
}
