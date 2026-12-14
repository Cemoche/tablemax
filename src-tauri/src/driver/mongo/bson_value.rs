//! BSON values for display: the cell of the table view (spec §5, "Correspondance des types
//! BSON") and a whole document as relaxed Extended JSON, canonical Extended JSON or shell
//! syntax (copy and detail).

use std::io;

use mongodb::bson::spec::BinarySubtype;
use mongodb::bson::{Binary, Bson, Document};
use serde::{Deserialize, Serialize};

use crate::value::{CellValue, bytes_value, float_value, int_value, json_value, text_value};

/// How a whole document is written out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DocFormat {
    /// Relaxed Extended JSON: numbers as plain JSON numbers, dates as ISO strings.
    RelaxedJson,
    /// Canonical Extended JSON: every value keeps its BSON type.
    CanonicalJson,
    /// mongosh syntax: `ObjectId("…")`, `ISODate("…")`, `NumberLong("…")`…
    Shell,
}

/// The table-view cell of a BSON value.
pub fn cell(v: &Bson) -> CellValue {
    match v {
        Bson::String(s) => text_value(s.clone()),
        Bson::Boolean(b) => CellValue::Bool(*b),
        Bson::Null => CellValue::Null,
        Bson::Int32(i) => CellValue::Int(i64::from(*i)),
        Bson::Int64(i) => int_value(*i),
        Bson::Double(f) => float_value(*f),
        Bson::Decimal128(d) => CellValue::Decimal(d.to_string()),
        Bson::DateTime(d) => match iso_millis(d.timestamp_millis()) {
            Some(iso) => CellValue::Temporal(iso),
            None => canonical_text(v),
        },
        Bson::ObjectId(id) => CellValue::Text(id.to_hex()),
        Bson::Binary(b) => match uuid_of(b) {
            Some(u) => CellValue::Text(u),
            None => bytes_value(&b.bytes),
        },
        Bson::Document(_) | Bson::Array(_) => {
            json_value(one_line(&v.clone().into_relaxed_extjson()))
        }
        _ => canonical_text(v),
    }
}

/// A value without a cell of its own: its canonical Extended JSON, as text.
fn canonical_text(v: &Bson) -> CellValue {
    text_value(one_line(&v.clone().into_canonical_extjson()))
}

/// The UUID text of a subtype-4 binary of 16 bytes.
fn uuid_of(b: &Binary) -> Option<String> {
    if b.subtype != BinarySubtype::Uuid {
        return None;
    }
    b.to_uuid().ok().map(|u| u.to_string())
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` of a BSON date (milliseconds since the epoch, UTC); `None`
/// outside years 0 to 9999, which ISO 8601 writes only with an expanded year.
pub(crate) fn iso_millis(ms: i64) -> Option<String> {
    const DAY: i64 = 86_400_000;
    let (days, rem) = (ms.div_euclid(DAY), ms.rem_euclid(DAY));
    // Civil date from days since 1970-01-01 (H. Hinnant, "chrono-Compatible Low-Level
    // Date Algorithms"), with eras of 400 years starting on March 1st.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (0..=9999).contains(&year).then(|| {
        format!(
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
            rem / 3_600_000,
            rem / 60_000 % 60,
            rem / 1000 % 60,
            rem % 1000
        )
    })
}

/// `d` written in `f`, indented by 2 spaces.
pub fn format_document(d: &Document, f: DocFormat) -> String {
    let json = match f {
        DocFormat::RelaxedJson => Bson::Document(d.clone()).into_relaxed_extjson(),
        DocFormat::CanonicalJson => Bson::Document(d.clone()).into_canonical_extjson(),
        DocFormat::Shell => {
            let mut out = String::new();
            shell_document(d, 0, &mut out);
            return out;
        }
    };
    // Serializing a `Value` cannot fail (string keys only).
    serde_json::to_string_pretty(&json).unwrap_or_default()
}

/// JSON on one line with a space after `:` and `,` (`{"a": 1, "b": [1, 2]}`): JSON cells
/// and the filters `input::filter_with` writes.
pub(crate) fn one_line(v: &serde_json::Value) -> String {
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut out, OneLine);
    // Writing a `Value` to a Vec cannot fail, and serde_json writes UTF-8.
    let _ = v.serialize(&mut ser);
    String::from_utf8(out).unwrap_or_default()
}

/// How [`relaxed_bounded`] lays its JSON out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Layout {
    /// Indented by 2 spaces, as [`format_document`] writes a document.
    Indented,
    /// On one line, as [`one_line`] writes it.
    OneLine,
}

/// `v` in relaxed Extended JSON (keys in their BSON order), cut on a character boundary
/// once it would pass `max_bytes`: the text, and whether it was cut. Writing stops there,
/// so a 16 MiB value never becomes a 16 MiB string.
pub(crate) fn relaxed_bounded(v: Bson, max_bytes: usize, layout: Layout) -> (String, bool) {
    let json = v.into_relaxed_extjson();
    let mut out = Capped {
        bytes: Vec::new(),
        max: max_bytes,
        full: false,
    };
    // The only error is `Capped` refusing more: what was written so far is kept.
    let _ = match layout {
        Layout::Indented => serde_json::to_writer_pretty(&mut out, &json),
        Layout::OneLine => json.serialize(&mut serde_json::Serializer::with_formatter(
            &mut out, OneLine,
        )),
    };
    let text = match String::from_utf8(out.bytes) {
        Ok(text) => text,
        // Cut inside a character: up to the last whole one.
        Err(e) => {
            let valid = e.utf8_error().valid_up_to();
            let mut bytes = e.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).unwrap_or_default()
        }
    };
    (text, out.full)
}

/// A writer that keeps at most `max` bytes and refuses the rest.
struct Capped {
    bytes: Vec<u8>,
    max: usize,
    full: bool,
}

impl io::Write for Capped {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let room = self.max.saturating_sub(self.bytes.len());
        if buf.len() > room {
            self.bytes.extend_from_slice(&buf[..room]);
            self.full = true;
            return Err(io::Error::other("full"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// serde_json's compact output plus a space after `:` and `,`.
struct OneLine;

impl serde_json::ser::Formatter for OneLine {
    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }

    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }

    fn begin_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }
}

// ---- Shell syntax ----
//
// Meant to be pasted into mongosh, which runs JavaScript: nothing from the data may become
// code. Strings, keys, code, symbols, binary data and regexes that a literal cannot hold
// safely are JSON strings (with U+2028 / U+2029 escaped); numbers, dates, ids and
// timestamps are digits or hex written by this module; `__proto__` is a computed key.

const INDENT: usize = 2;

fn shell_document(d: &Document, indent: usize, out: &mut String) {
    if d.is_empty() {
        out.push_str("{}");
        return;
    }
    out.push_str("{\n");
    for (i, (k, v)) in d.iter().enumerate() {
        if i > 0 {
            out.push_str(",\n");
        }
        push_indent(out, indent + INDENT);
        shell_key(k, out);
        out.push_str(": ");
        shell_value(v, indent + INDENT, out);
    }
    out.push('\n');
    push_indent(out, indent);
    out.push('}');
}

fn shell_array(a: &[Bson], indent: usize, out: &mut String) {
    if a.is_empty() {
        out.push_str("[]");
        return;
    }
    out.push_str("[\n");
    for (i, v) in a.iter().enumerate() {
        if i > 0 {
            out.push_str(",\n");
        }
        push_indent(out, indent + INDENT);
        shell_value(v, indent + INDENT, out);
    }
    out.push('\n');
    push_indent(out, indent);
    out.push(']');
}

fn push_indent(out: &mut String, n: usize) {
    out.extend(std::iter::repeat_n(' ', n));
}

/// A key bare when it is a JavaScript identifier, else quoted. `__proto__` is a computed
/// key: bare or quoted, it would set the object's prototype instead of a field.
fn shell_key(k: &str, out: &mut String) {
    let mut chars = k.chars();
    let ident = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if k == "__proto__" {
        out.push('[');
        out.push_str(&json_string(k));
        out.push(']');
    } else if ident {
        out.push_str(k);
    } else {
        out.push_str(&json_string(k));
    }
}

/// A JSON string literal, which is also a JavaScript one; U+2028 and U+2029 escaped too
/// (raw, older JavaScript parsers read them as line breaks).
fn json_string(s: &str) -> String {
    serde_json::Value::from(s)
        .to_string()
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn shell_value(v: &Bson, indent: usize, out: &mut String) {
    use std::fmt::Write;
    match v {
        Bson::Document(d) => shell_document(d, indent, out),
        Bson::Array(a) => shell_array(a, indent, out),
        Bson::String(s) | Bson::Symbol(s) => out.push_str(&json_string(s)),
        Bson::Boolean(b) => out.push_str(if *b { "true" } else { "false" }),
        Bson::Null => out.push_str("null"),
        Bson::Undefined => out.push_str("undefined"),
        Bson::Int32(i) => {
            let _ = write!(out, "{i}");
        }
        Bson::Int64(i) => {
            let _ = write!(out, "NumberLong(\"{i}\")");
        }
        Bson::Double(f) => out.push_str(&js_number(*f)),
        Bson::Decimal128(d) => {
            let _ = write!(out, "NumberDecimal(\"{d}\")");
        }
        Bson::ObjectId(id) => {
            let _ = write!(out, "ObjectId(\"{}\")", id.to_hex());
        }
        Bson::DateTime(d) => {
            let ms = d.timestamp_millis();
            let _ = match iso_millis(ms) {
                Some(iso) => write!(out, "ISODate(\"{iso}\")"),
                None => write!(out, "new Date({ms})"),
            };
        }
        Bson::Binary(b) => {
            let _ = match uuid_of(b) {
                Some(u) => write!(out, "UUID(\"{u}\")"),
                None => write!(
                    out,
                    "BinData({}, \"{}\")",
                    u8::from(b.subtype),
                    base64_of(v)
                ),
            };
        }
        Bson::Timestamp(t) => {
            let _ = write!(out, "Timestamp({}, {})", t.time, t.increment);
        }
        Bson::RegularExpression(r) => regex_shell(&r.pattern, &r.options, out),
        Bson::JavaScriptCode(code) => {
            let _ = write!(out, "Code({})", json_string(code));
        }
        Bson::JavaScriptCodeWithScope(c) => {
            let _ = write!(out, "Code({}, ", json_string(&c.code));
            shell_document(&c.scope, indent, out);
            out.push(')');
        }
        Bson::DbPointer(_) => {
            // The crate keeps a pointer's parts private: read them from its Extended JSON.
            let json = v.clone().into_relaxed_extjson();
            let p = &json["$dbPointer"];
            let _ = write!(
                out,
                "DBPointer({}, ObjectId({}))",
                p["$ref"], p["$id"]["$oid"]
            );
        }
        Bson::MinKey => out.push_str("MinKey()"),
        Bson::MaxKey => out.push_str("MaxKey()"),
    }
}

/// The base64 text of a binary value (from its Extended JSON: the crate's encoder).
fn base64_of(v: &Bson) -> String {
    match &v.clone().into_relaxed_extjson()["$binary"]["base64"] {
        serde_json::Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

/// A double as a JavaScript number literal (`2.0`, `1e+300`, `NaN`, `-Infinity`).
fn js_number(f: f64) -> String {
    if f.is_nan() {
        "NaN".into()
    } else if f.is_infinite() {
        let name = if f > 0.0 { "Infinity" } else { "-Infinity" };
        name.into()
    } else {
        serde_json::Value::from(f).to_string()
    }
}

/// `/pattern/flags` when that literal holds the regex exactly and nothing in it can end it
/// early: flags among `i`, `m`, `s`, `u` (BSON options that are also JavaScript flags), each
/// once, and a pattern [`literal_safe`]. Anything else is
/// `BSONRegExp(<JSON pattern>, <JSON options>)`, so data never leaves its string.
fn regex_shell(pattern: &str, options: &str, out: &mut String) {
    let mut seen = Vec::new();
    let flags_ok = options.chars().all(|c| {
        let fresh = !seen.contains(&c);
        seen.push(c);
        fresh && matches!(c, 'i' | 'm' | 's' | 'u')
    });
    if flags_ok && literal_safe(pattern) {
        out.push('/');
        // `//` would start a comment: an empty pattern is the empty group.
        out.push_str(if pattern.is_empty() { "(?:)" } else { pattern });
        out.push('/');
        out.push_str(options);
    } else {
        out.push_str("BSONRegExp(");
        out.push_str(&json_string(pattern));
        out.push_str(", ");
        out.push_str(&json_string(options));
        out.push(')');
    }
}

/// Whether `pattern` can sit between `/…/` as is: the literal's only unescaped `/` outside
/// a class is then the closing one. No line break, no lone `\` at the end (it would escape
/// the closing `/`), no class left open (it would swallow it), no leading `*` (`/*` opens a
/// comment).
fn literal_safe(pattern: &str) -> bool {
    if pattern.starts_with('*') {
        return false;
    }
    let (mut escaped, mut class) = (false, false);
    for c in pattern.chars() {
        if matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
            return false;
        }
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '[' => class = true,
            ']' => class = false,
            '/' if !class => return false,
            _ => {}
        }
    }
    !escaped && !class
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::TEXT_PREVIEW_CHARS;
    use mongodb::bson::oid::ObjectId;
    use mongodb::bson::spec::BinarySubtype;
    use mongodb::bson::{Binary, DateTime, JavaScriptCodeWithScope, Regex, Timestamp, doc};
    use serde_json::{Value, json};

    const OID: &str = "65f1a2b3c4d5e6f708091a2b";
    const UUID: &str = "0e8bd5f4-3c0b-4b8e-9f6e-0a1b2c3d4e5f";
    /// 0000-01-01T00:00:00.000Z and 10000-01-01T00:00:00.000Z.
    const YEAR_0_MS: i64 = -62_167_219_200_000;
    const YEAR_10000_MS: i64 = 253_402_300_800_000;

    fn ejson(v: Value) -> Bson {
        Bson::try_from(v).unwrap()
    }

    fn oid() -> Bson {
        Bson::ObjectId(ObjectId::parse_str(OID).unwrap())
    }

    fn regex(pattern: &str, options: &str) -> Bson {
        Bson::RegularExpression(Regex {
            pattern: pattern.into(),
            options: options.into(),
        })
    }

    fn text(s: &str) -> CellValue {
        CellValue::Text(s.into())
    }

    #[test]
    fn every_bson_type_maps_to_a_cell() {
        // String (truncated like SQL text), Boolean, Null.
        assert_eq!(cell(&Bson::String("paid".into())), text("paid"));
        assert!(matches!(
            cell(&Bson::String("é".repeat(TEXT_PREVIEW_CHARS + 1))),
            CellValue::LongText { len, .. } if len == (TEXT_PREVIEW_CHARS + 1) as u64
        ));
        assert_eq!(cell(&Bson::Boolean(true)), CellValue::Bool(true));
        assert_eq!(cell(&Bson::Null), CellValue::Null);
        // Int32 / Int64: Int, BigInt beyond 2^53; Double: Float; Decimal128: Decimal.
        assert_eq!(cell(&Bson::Int32(-7)), CellValue::Int(-7));
        assert_eq!(
            cell(&Bson::Int64((1 << 53) - 1)),
            CellValue::Int(9_007_199_254_740_991)
        );
        assert_eq!(
            cell(&Bson::Int64(1 << 53)),
            CellValue::BigInt("9007199254740992".into())
        );
        assert_eq!(
            cell(&Bson::Int64(i64::MIN)),
            CellValue::BigInt("-9223372036854775808".into())
        );
        assert_eq!(cell(&Bson::Double(1.5)), CellValue::Float(1.5));
        assert_eq!(cell(&Bson::Double(f64::NAN)), text("NaN"));
        assert_eq!(
            cell(&ejson(
                json!({"$numberDecimal": "12345678901234567890.123456789"})
            )),
            CellValue::Decimal("12345678901234567890.123456789".into())
        );
        // DateTime: ISO 8601 in UTC with milliseconds; outside years 0-9999 its canonical form.
        assert_eq!(
            cell(&Bson::DateTime(DateTime::from_millis(1_700_000_000_123))),
            CellValue::Temporal("2023-11-14T22:13:20.123Z".into())
        );
        assert_eq!(
            cell(&Bson::DateTime(DateTime::from_millis(-1))),
            CellValue::Temporal("1969-12-31T23:59:59.999Z".into())
        );
        assert_eq!(
            cell(&Bson::DateTime(DateTime::from_millis(YEAR_0_MS))),
            CellValue::Temporal("0000-01-01T00:00:00.000Z".into())
        );
        assert_eq!(
            cell(&Bson::DateTime(DateTime::from_millis(YEAR_10000_MS))),
            text(r#"{"$date": {"$numberLong": "253402300800000"}}"#)
        );
        assert_eq!(
            cell(&Bson::DateTime(DateTime::from_millis(YEAR_0_MS - 1))),
            text(r#"{"$date": {"$numberLong": "-62167219200001"}}"#)
        );
        // ObjectId: its 24 hex digits.
        assert_eq!(cell(&oid()), text(OID));
        // Binary: bytes, but subtype 4 (UUID) as a UUID; the legacy subtype 3 stays bytes.
        assert_eq!(cell(&ejson(json!({"$uuid": UUID}))), text(UUID));
        assert_eq!(
            cell(&Bson::Binary(Binary {
                subtype: BinarySubtype::Generic,
                bytes: vec![0xde, 0xad],
            })),
            CellValue::Bytes {
                len: 2,
                hex_preview: "dead".into()
            }
        );
        assert!(matches!(
            cell(&Bson::Binary(Binary {
                subtype: BinarySubtype::UuidOld,
                bytes: vec![7; 16],
            })),
            CellValue::Bytes { len: 16, .. }
        ));
        // Document and Array: relaxed Extended JSON on one line, capped like SQL JSON.
        assert_eq!(
            cell(&Bson::Document(
                doc! {"z": 1, "id": oid(), "n": Bson::Int64(5), "a": []}
            )),
            CellValue::Json(format!(
                r#"{{"z": 1, "id": {{"$oid": "{OID}"}}, "n": 5, "a": []}}"#
            ))
        );
        assert_eq!(
            cell(&Bson::Array(vec![
                Bson::Int32(1),
                "x".into(),
                doc! {}.into()
            ])),
            CellValue::Json(r#"[1, "x", {}]"#.into())
        );
        assert!(matches!(
            cell(&Bson::Array(vec![Bson::String(
                "é".repeat(TEXT_PREVIEW_CHARS)
            )])),
            CellValue::LongText { .. }
        ));
        // Every other type: its canonical Extended JSON.
        let others = [
            (
                Bson::Timestamp(Timestamp {
                    time: 1,
                    increment: 2,
                }),
                r#"{"$timestamp": {"t": 1, "i": 2}}"#,
            ),
            (
                regex("^a", "i"),
                r#"{"$regularExpression": {"pattern": "^a", "options": "i"}}"#,
            ),
            (Bson::MinKey, r#"{"$minKey": 1}"#),
            (Bson::MaxKey, r#"{"$maxKey": 1}"#),
            (Bson::JavaScriptCode("f()".into()), r#"{"$code": "f()"}"#),
            (
                Bson::JavaScriptCodeWithScope(JavaScriptCodeWithScope {
                    code: "f(x)".into(),
                    scope: doc! {"x": 1},
                }),
                r#"{"$code": "f(x)", "$scope": {"x": {"$numberInt": "1"}}}"#,
            ),
            (Bson::Symbol("s".into()), r#"{"$symbol": "s"}"#),
            (Bson::Undefined, r#"{"$undefined": true}"#),
        ];
        for (v, want) in others {
            assert_eq!(cell(&v), text(want), "{v:?}");
        }
        let pointer = ejson(json!({"$dbPointer": {"$ref": "db.c", "$id": {"$oid": OID}}}));
        assert_eq!(
            cell(&pointer),
            text(&format!(
                r#"{{"$dbPointer": {{"$ref": "db.c", "$id": {{"$oid": "{OID}"}}}}}}"#
            ))
        );
    }

    #[test]
    fn dates_match_the_crate_rfc3339() {
        for ms in [
            0,
            1,
            -1,
            951_782_400_000,     // 2000-02-29
            4_107_542_399_999,   // 2100-02-28T23:59:59.999
            -2_208_988_800_000,  // 1900-01-01
            253_402_300_799_999, // 9999-12-31T23:59:59.999
            YEAR_0_MS,
        ] {
            let CellValue::Temporal(iso) = cell(&Bson::DateTime(DateTime::from_millis(ms))) else {
                panic!("{ms} is not a date cell");
            };
            assert_eq!(
                DateTime::parse_rfc3339_str(&iso)
                    .unwrap()
                    .timestamp_millis(),
                ms,
                "{iso}"
            );
        }
    }

    #[test]
    fn shell_format_examples() {
        let d = doc! {
            "_id": oid(),
            "at": DateTime::from_millis(1_700_000_000_123),
            "n": Bson::Int64(42),
            "price": ejson(json!({"$numberDecimal": "9.99"})),
            "u": ejson(json!({"$uuid": UUID})),
            "bin": Binary { subtype: BinarySubtype::Generic, bytes: vec![1, 2, 3] },
            "ts": Timestamp { time: 1_700_000_000, increment: 3 },
            "re": regex(r"^a\/b", "i"),
            "i": 7,
            "f": 1.5,
            "s": "say \"hi\"",
            "ok": true,
            "none": Bson::Null,
            "a.b": [1, {}],
            "nested": {"x": []},
        };
        let want = format!(
            r#"{{
  _id: ObjectId("{OID}"),
  at: ISODate("2023-11-14T22:13:20.123Z"),
  n: NumberLong("42"),
  price: NumberDecimal("9.99"),
  u: UUID("{UUID}"),
  bin: BinData(0, "AQID"),
  ts: Timestamp(1700000000, 3),
  re: /^a\/b/i,
  i: 7,
  f: 1.5,
  s: "say \"hi\"",
  ok: true,
  none: null,
  "a.b": [
    1,
    {{}}
  ],
  nested: {{
    x: []
  }}
}}"#
        );
        assert_eq!(format_document(&d, DocFormat::Shell), want);
        assert_eq!(format_document(&doc! {}, DocFormat::Shell), "{}");

        // The rarer types, one field each.
        let one = |v: Bson| {
            let out = format_document(&doc! {"v": v}, DocFormat::Shell);
            out.strip_prefix("{\n  v: ")
                .and_then(|s| s.strip_suffix("\n}"))
                .unwrap_or_else(|| panic!("{out}"))
                .to_string()
        };
        assert_eq!(one(Bson::Double(2.0)), "2.0");
        assert_eq!(one(Bson::Double(1e300)), "1e+300");
        assert_eq!(one(Bson::Double(f64::NAN)), "NaN");
        assert_eq!(one(Bson::Double(f64::NEG_INFINITY)), "-Infinity");
        assert_eq!(one(Bson::Int32(-3)), "-3");
        assert_eq!(
            one(Bson::DateTime(DateTime::from_millis(YEAR_10000_MS))),
            "new Date(253402300800000)"
        );
        assert_eq!(
            one(Bson::Binary(Binary {
                subtype: BinarySubtype::UserDefined(0x80),
                bytes: vec![0xff],
            })),
            r#"BinData(128, "/w==")"#
        );
        assert_eq!(one(regex("", "")), "/(?:)/");
        assert_eq!(one(regex(r"[/]\]x", "imsu")), r"/[/]\]x/imsu");
        // Anything a `/…/flags` literal could not hold exactly, or that would let the data
        // end it early, goes through BSONRegExp with JSON strings: options that are not JS
        // flags (`x`, `l`, or code), a trailing lone `\` (it would escape the closing `/`),
        // a bare `/`, a line break, an open class, a leading `*` (`/*` opens a comment).
        let unsafe_cases = [
            (
                "a",
                "i, x: require('child_process').execSync('id')",
                r#"BSONRegExp("a", "i, x: require('child_process').execSync('id')")"#,
            ),
            ("a", "x", r#"BSONRegExp("a", "x")"#),
            ("a", "ii", r#"BSONRegExp("a", "ii")"#),
            (r"a\", "", r#"BSONRegExp("a\\", "")"#),
            (r"a\\\", "i", r#"BSONRegExp("a\\\\\\", "i")"#),
            ("a/b", "", r#"BSONRegExp("a/b", "")"#),
            ("a\nb", "", r#"BSONRegExp("a\nb", "")"#),
            ("a\u{2028}", "", r#"BSONRegExp("a\u2028", "")"#),
            ("[a", "", r#"BSONRegExp("[a", "")"#),
            ("*/ x", "", r#"BSONRegExp("*/ x", "")"#),
            ("*", "", r#"BSONRegExp("*", "")"#),
        ];
        for (pattern, options, want) in unsafe_cases {
            assert_eq!(
                one(regex(pattern, options)),
                want,
                "{pattern:?} {options:?}"
            );
        }
        assert_eq!(one(regex(r"a\\", "")), r"/a\\/");
        assert_eq!(one(Bson::JavaScriptCode("f()".into())), r#"Code("f()")"#);
        assert_eq!(
            one(Bson::JavaScriptCodeWithScope(JavaScriptCodeWithScope {
                code: "f(x)".into(),
                scope: doc! {"x": 1},
            })),
            "Code(\"f(x)\", {\n    x: 1\n  })"
        );
        assert_eq!(one(Bson::Symbol("s".into())), r#""s""#);
        assert_eq!(
            one(ejson(
                json!({"$dbPointer": {"$ref": "db.c", "$id": {"$oid": OID}}})
            )),
            format!(r#"DBPointer("db.c", ObjectId("{OID}"))"#)
        );
        assert_eq!(one(Bson::Undefined), "undefined");
        assert_eq!(one(Bson::MinKey), "MinKey()");
        assert_eq!(one(Bson::MaxKey), "MaxKey()");
        // Keys that are not identifiers are quoted; `__proto__` is a computed key (quoted
        // or bare, it would set the object's prototype instead of a field).
        let keys = format_document(
            &doc! {"$x": 1, "": 2, "a-b": 3, "_9": 4, "9a": 5, "__proto__": 6, "x\u{2028}": 7},
            DocFormat::Shell,
        );
        assert_eq!(
            keys,
            concat!(
                "{\n  $x: 1,\n  \"\": 2,\n  \"a-b\": 3,\n  _9: 4,\n  \"9a\": 5,\n",
                "  [\"__proto__\"]: 6,\n  \"x\\u2028\": 7\n}"
            )
        );
        // Strings and code are JSON strings, line and paragraph separators escaped too.
        assert_eq!(
            one(Bson::String("a\u{2028}b\u{2029}\"".into())),
            r#""a\u2028b\u2029\"""#
        );
        assert_eq!(
            one(Bson::JavaScriptCode("x\u{2028}\")); y(".into())),
            r#"Code("x\u2028\")); y(")"#
        );
    }

    #[test]
    fn relaxed_and_canonical_formats() {
        let d = doc! {
            "z": oid(),
            "n": Bson::Int64(5),
            "i": 1,
            "f": 2.0,
            "at": DateTime::from_millis(0),
            "u": ejson(json!({"$uuid": UUID})),
        };
        let relaxed = format_document(&d, DocFormat::RelaxedJson);
        assert!(
            relaxed.starts_with("{\n  \"z\": {\n    \"$oid\""),
            "{relaxed}"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&relaxed).unwrap(),
            json!({
                "z": {"$oid": OID},
                "n": 5,
                "i": 1,
                "f": 2.0,
                "at": {"$date": "1970-01-01T00:00:00Z"},
                "u": {"$binary": {"base64": "DovV9DwLS46fbgobLD1OXw==", "subType": "04"}},
            })
        );
        let canonical = format_document(&d, DocFormat::CanonicalJson);
        assert!(
            canonical.starts_with("{\n  \"z\": {\n    \"$oid\""),
            "{canonical}"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&canonical).unwrap(),
            json!({
                "z": {"$oid": OID},
                "n": {"$numberLong": "5"},
                "i": {"$numberInt": "1"},
                "f": {"$numberDouble": "2.0"},
                "at": {"$date": {"$numberLong": "0"}},
                "u": {"$binary": {"base64": "DovV9DwLS46fbgobLD1OXw==", "subType": "04"}},
            })
        );
        // Field order is the document's, and canonical reads back to the same document.
        let keys: Vec<&str> = d.keys().map(String::as_str).collect();
        let parsed: serde_json::Map<String, Value> = serde_json::from_str(&canonical).unwrap();
        assert_eq!(parsed.keys().map(String::as_str).collect::<Vec<_>>(), keys);
        assert_eq!(
            Bson::try_from(Value::Object(parsed)).unwrap(),
            Bson::Document(d)
        );
    }

    #[test]
    fn doc_format_wire_names() {
        assert_eq!(
            serde_json::to_string(&[
                DocFormat::RelaxedJson,
                DocFormat::CanonicalJson,
                DocFormat::Shell
            ])
            .unwrap(),
            r#"["relaxedJson","canonicalJson","shell"]"#
        );
    }

    #[test]
    fn one_line_spacing() {
        assert_eq!(
            one_line(&json!({"a": [1, {"b": null}], "c": {}, "d": []})),
            r#"{"a": [1, {"b": null}], "c": {}, "d": []}"#
        );
    }

    #[test]
    fn bounded_json_keeps_key_order_and_cuts_on_a_character() {
        // Key order is the BSON order (an index's compound keys), not sorted.
        let keys = Bson::Document(doc! {"z": 1, "a": -1, "m": "2dsphere"});
        assert_eq!(
            relaxed_bounded(keys.clone(), 1024, Layout::OneLine),
            (r#"{"z": 1, "a": -1, "m": "2dsphere"}"#.to_string(), false)
        );
        let indented = relaxed_bounded(keys.clone(), 1024, Layout::Indented);
        assert_eq!(
            indented.0,
            "{\n  \"z\": 1,\n  \"a\": -1,\n  \"m\": \"2dsphere\"\n}"
        );
        assert!(!indented.1);
        assert_eq!(
            indented.0,
            format_document(
                &doc! {"z": 1, "a": -1, "m": "2dsphere"},
                DocFormat::RelaxedJson
            )
        );
        // Exactly the bound: whole. One byte less: cut, flagged.
        let n = indented.0.len();
        assert_eq!(
            relaxed_bounded(keys.clone(), n, Layout::Indented),
            (indented.0.clone(), false)
        );
        let (cut, flagged) = relaxed_bounded(keys, n - 1, Layout::Indented);
        assert!(flagged);
        assert_eq!(cut, indented.0[..n - 1]);
        // A cut inside a multi-byte character keeps only whole characters.
        let (cut, flagged) = relaxed_bounded(Bson::String("ééé".into()), 4, Layout::OneLine);
        assert!(flagged);
        assert_eq!(cut, "\"é");
        // A large value is never written out whole.
        let big = Bson::String("x".repeat(4 * 1024 * 1024));
        let (cut, flagged) = relaxed_bounded(big, 1000, Layout::Indented);
        assert!(flagged);
        assert_eq!(cut.len(), 1000);
        assert_eq!(
            relaxed_bounded(Bson::Array(vec![]), 0, Layout::OneLine),
            (String::new(), true)
        );
    }
}
