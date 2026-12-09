//! The query bar's input (filter, projection, sort, collation, hint): JSON5 text read as
//! relaxed Extended JSON (`{"$oid": …}`, `{"$date": …}`), with the operators that run
//! JavaScript on the server refused at any depth. Errors are `Invalid`, written
//! `"<field>: <detail>"` so the query bar shows them under the right input.

use std::fmt;

use mongodb::bson::{Bson, Document, bson};
use mongodb::options::Hint;
use serde::Deserialize;
use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json};

use super::bson_value::one_line;
use crate::error::{AppError, AppResult, ErrorKind};

/// Operators that run JavaScript on the server: refused wherever they appear.
pub const FORBIDDEN_OPERATORS: &[&str] = &["$where", "$function", "$accumulator"];
/// Deepest nesting of objects and arrays read: what a stored document may have (100
/// levels). Parsing recurses once per level; at this depth it stays well inside the 2 MiB
/// stack of a worker or test thread, even in a debug build (150 overflowed one).
const MAX_DEPTH: usize = 100;
/// Levels `filter_with` may add around a value: `{$and: [{…}, {$expr: {$eq: [_,
/// {$literal: value}]}}]}`. Values nest at most `MAX_DEPTH - FILTER_WRAP` levels, so every
/// filter it returns parses back.
const FILTER_WRAP: usize = 6;
/// Longest path reached with `$getField`: each segment past the first nests two levels
/// (`{$getField: {field, input: …}}`), inside the five of `{$and: [{$expr: {$eq: […]}}]}`.
const GET_FIELD_PATH_MAX: usize = (MAX_DEPTH - 5) / 2;
/// Largest input read, in bytes (UTF-8): parsing costs about a hundred times the text in
/// memory, so a pasted or generated monster is refused before it is read.
const MAX_INPUT_BYTES: usize = 1024 * 1024;
const FILTER: &str = "filter";
const HINT: &str = "hint";

fn invalid(field: &str, detail: impl fmt::Display) -> AppError {
    AppError::new(ErrorKind::Invalid, format!("{field}: {detail}"))
}

/// The document typed in `field` (`filter`, `project`, `sort`, `collation`, `hint`);
/// `None` when the text is blank.
pub fn parse_object(field: &str, text: &str) -> AppResult<Option<Document>> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let doc = match read(text).map_err(|e| invalid(field, e))? {
        Bson::Document(d) => d,
        other => {
            return Err(invalid(
                field,
                format!("expected an object {{…}}, not {}", bson_kind(&other)),
            ));
        }
    };
    check_operators(field, &doc)?;
    Ok(Some(doc))
}

/// One Extended JSON value the interface sends back (`field` names it in the error): a
/// document's `_id` in the form a page gave it. Same reader and limits as [`parse_object`];
/// the value is data to compare with, so no operator is looked for in it.
pub fn parse_value(field: &str, text: &str) -> AppResult<Bson> {
    let value = read(text).map_err(|e| invalid(field, e))?;
    check_nul(field, &value)?;
    Ok(value)
}

/// The hint: an object gives the index keys, a JSON string or bare text (one line, not
/// JSON5) the index name; `None` when blank.
pub fn parse_hint(text: &str) -> AppResult<Option<Hint>> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let value = match read(t) {
        Ok(v) => v,
        // Not JSON5: the bare name of an index (`status_1`).
        Err(_)
            if !t.starts_with(['{', '[', '"', '\'', '/'])
                && !t.contains(['\n', '\r'])
                && t.len() <= MAX_INPUT_BYTES =>
        {
            return Ok(Some(Hint::Name(t.to_string())));
        }
        Err(e) => return Err(invalid(HINT, e)),
    };
    match value {
        Bson::Document(d) => {
            check_operators(HINT, &d)?;
            Ok(Some(Hint::Keys(d)))
        }
        Bson::String(name) if name.trim().is_empty() => Err(invalid(HINT, "empty index name")),
        Bson::String(name) => Ok(Some(Hint::Name(name))),
        Bson::Array(_) => Err(invalid(
            HINT,
            "expected an object {…} or an index name, not an array",
        )),
        other => Err(invalid(
            HINT,
            format!(
                "{t} reads as {}, not as an index name: quote it ('{t}') or give the index \
                 keys ({{field: 1}})",
                bson_kind(&other)
            ),
        )),
    }
}

/// `filter` with the condition "the field at `path` equals `value_ejson`" (Extended JSON)
/// added: appended, or joined with `$and` when the filter already has that key. A path
/// with a segment that is empty, contains `.` or starts with `$` is reached with
/// `$getField` inside `$expr`; the others are joined with `.`. The result is relaxed
/// Extended JSON on one line, and always parses back with [`parse_object`]: a value that
/// would make it too large or too deep is refused.
pub fn filter_with(filter: &str, path: &[String], value_ejson: &str) -> AppResult<String> {
    let refused = |detail: &dyn fmt::Display| {
        invalid(FILTER, format!("cannot filter on this value: {detail}"))
    };
    if path.is_empty() {
        return Err(invalid(FILTER, "no field to filter on"));
    }
    let longest = if path.iter().map(String::as_str).any(needs_get_field) {
        GET_FIELD_PATH_MAX
    } else {
        MAX_DEPTH
    };
    if path.len() > longest {
        return Err(refused(&format!(
            "its path is deeper than {longest} levels"
        )));
    }
    let base = parse_object(FILTER, filter)?.unwrap_or_default();
    let value = read_within::<{ MAX_DEPTH - FILTER_WRAP }>(value_ejson).map_err(|e| refused(&e))?;
    let (key, cond) = condition(path, value);
    let out = if base.contains_key(&key) {
        let mut added = Document::new();
        added.insert(key, cond);
        let mut out = Document::new();
        out.insert("$and", vec![Bson::Document(base), Bson::Document(added)]);
        out
    } else {
        let mut out = base;
        out.insert(key, cond);
        out
    };
    let text = one_line(&Bson::Document(out).into_relaxed_extjson());
    // The query bar sends it through parse_object: size, depth and operators checked there.
    parse_object(FILTER, &text).map_err(|e| {
        let detail = e.message.strip_prefix("filter: ").unwrap_or(&e.message);
        refused(&detail)
    })?;
    Ok(text)
}

/// A path segment a dotted path cannot reach: empty, with a `.` or starting with `$`.
fn needs_get_field(segment: &str) -> bool {
    segment.is_empty() || segment.contains('.') || segment.starts_with('$')
}

/// The key and value of the condition "the field at `path` equals `value`".
fn condition(path: &[String], value: Bson) -> (String, Bson) {
    if !path.iter().map(String::as_str).any(needs_get_field) {
        // A regex or a document whose keys look like operators would be read as a
        // match expression: `$eq` compares them as values.
        let literal = match &value {
            Bson::RegularExpression(_) => false,
            Bson::Document(d) => !d.keys().any(|k| k.starts_with('$')),
            _ => true,
        };
        let cond = if literal {
            value
        } else {
            bson!({"$eq": value})
        };
        return (path.join("."), cond);
    }
    let mut get = Bson::Null;
    for (i, segment) in path.iter().enumerate() {
        // `$getField` reads a string starting with `$` as a field path: `$literal` keeps
        // it a name.
        let field = if segment.starts_with('$') {
            bson!({"$literal": segment.as_str()})
        } else {
            Bson::String(segment.clone())
        };
        get = if i == 0 {
            bson!({"$getField": field})
        } else {
            bson!({"$getField": {"field": field, "input": get}})
        };
    }
    // In an expression a `$` string is a field path and an object an expression: the
    // value goes in `$literal`.
    ("$expr".into(), bson!({"$eq": [get, {"$literal": value}]}))
}

/// What BSON writes as a C string cannot hold a NUL: a field name, a regular expression.
/// The driver would refuse to encode it, with a message about the server's reply; this
/// says which input is wrong.
fn check_nul(field: &str, v: &Bson) -> AppResult<()> {
    match nul_in(v) {
        Some(what) => Err(invalid(
            field,
            format!("{what} cannot contain a NUL character (\\u0000)"),
        )),
        None => Ok(()),
    }
}

fn nul_in_document(d: &Document) -> Option<&'static str> {
    d.iter().find_map(|(k, v)| {
        if k.contains('\0') {
            Some("a field name")
        } else {
            nul_in(v)
        }
    })
}

fn nul_in(v: &Bson) -> Option<&'static str> {
    match v {
        Bson::Document(d) => nul_in_document(d),
        Bson::Array(a) => a.iter().find_map(nul_in),
        Bson::RegularExpression(r) if r.pattern.contains('\0') || r.options.contains('\0') => {
            Some("a regular expression")
        }
        Bson::JavaScriptCodeWithScope(c) => nul_in_document(&c.scope),
        _ => None,
    }
}

fn check_operators(field: &str, d: &Document) -> AppResult<()> {
    if let Some(what) = nul_in_document(d) {
        return Err(invalid(
            field,
            format!("{what} cannot contain a NUL character (\\u0000)"),
        ));
    }
    match forbidden_in_document(d) {
        Some(op) => Err(invalid(
            field,
            format!("{op} is not allowed: it runs JavaScript on the server"),
        )),
        None => Ok(()),
    }
}

fn forbidden_in_document(d: &Document) -> Option<&'static str> {
    d.iter().find_map(|(k, v)| {
        FORBIDDEN_OPERATORS
            .iter()
            .find(|op| **op == k)
            .copied()
            .or_else(|| forbidden_in(v))
    })
}

fn forbidden_in(v: &Bson) -> Option<&'static str> {
    match v {
        Bson::Document(d) => forbidden_in_document(d),
        Bson::Array(a) => a.iter().find_map(forbidden_in),
        Bson::JavaScriptCodeWithScope(c) => forbidden_in_document(&c.scope),
        _ => None,
    }
}

fn bson_kind(v: &Bson) -> &'static str {
    match v {
        Bson::Array(_) => "an array",
        Bson::String(_) => "a string",
        Bson::Int32(_) | Bson::Int64(_) | Bson::Double(_) | Bson::Decimal128(_) => "a number",
        Bson::Boolean(_) => "a boolean",
        Bson::Null => "null",
        _ => "an Extended JSON value",
    }
}

/// JSON5 text read as Extended JSON (relaxed or canonical forms), refused above
/// [`MAX_INPUT_BYTES`] or [`MAX_DEPTH`].
fn read(text: &str) -> Result<Bson, String> {
    read_within::<MAX_DEPTH>(text)
}

/// [`read`] with at most `DEPTH` levels of nesting.
fn read_within<const DEPTH: usize>(text: &str) -> Result<Bson, String> {
    if text.len() > MAX_INPUT_BYTES {
        return Err(format!(
            "too large ({} KiB, at most {} KiB)",
            text.len().div_ceil(1024),
            MAX_INPUT_BYTES / 1024
        ));
    }
    let Input::<DEPTH>(json) = json5::from_str(text).map_err(|e| e.to_string())?;
    Bson::try_from(json).map_err(|e| e.to_string())
}

/// JSON5 read into a `serde_json::Value`, keys in order, nesting bounded by `DEPTH`; NaN
/// and ±Infinity become `{"$numberDouble": …}` (a JSON number has no such value: the
/// `Value` would hold `null`).
struct Input<const DEPTH: usize>(Value);

impl<'de, const DEPTH: usize> Deserialize<'de> for Input<DEPTH> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Level::<DEPTH>(0).deserialize(d).map(Input)
    }
}

/// The nesting depth of the value being read, at most `DEPTH`.
#[derive(Clone, Copy)]
struct Level<const DEPTH: usize>(usize);

impl<const DEPTH: usize> Level<DEPTH> {
    fn deeper<E: de::Error>(self) -> Result<Self, E> {
        if self.0 >= DEPTH {
            Err(E::custom(format!("nested deeper than {DEPTH} levels")))
        } else {
            Ok(Self(self.0 + 1))
        }
    }
}

impl<'de, const DEPTH: usize> DeserializeSeed<'de> for Level<DEPTH> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de, const DEPTH: usize> Visitor<'de> for Level<DEPTH> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON5 value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(Value::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }

    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(match serde_json::Number::from_f64(v) {
            Some(n) => Value::Number(n),
            None => {
                let name = if v.is_nan() {
                    "NaN"
                } else if v > 0.0 {
                    "Infinity"
                } else {
                    "-Infinity"
                };
                json!({"$numberDouble": name})
            }
        })
    }

    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(Value::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Value, E> {
        Ok(Value::String(v))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let inner = self.deeper()?;
        let mut items = Vec::new();
        while let Some(v) = seq.next_element_seed(inner)? {
            items.push(v);
        }
        Ok(Value::Array(items))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let inner = self.deeper()?;
        let mut out = Map::new();
        while let Some(k) = map.next_key::<String>()? {
            // A repeated key keeps its first place and its last value, as in JavaScript.
            let v = map.next_value_seed(inner)?;
            out.insert(k, v);
        }
        Ok(Value::Object(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use mongodb::bson::oid::ObjectId;
    use mongodb::bson::{Bson, DateTime, doc};

    const OID: &str = "65f1a2b3c4d5e6f708091a2b";

    fn obj(field: &str, text: &str) -> Document {
        parse_object(field, text)
            .unwrap_or_else(|e| panic!("{text}: {}", e.message))
            .unwrap_or_else(|| panic!("{text}: blank"))
    }

    fn invalid(field: &str, text: &str) -> String {
        let e = parse_object(field, text).expect_err(text);
        assert_eq!(e.kind, ErrorKind::Invalid, "{text}");
        assert!(
            e.message.starts_with(&format!("{field}: ")),
            "{text}: {}",
            e.message
        );
        e.message
    }

    #[test]
    fn parse_accepts_json5_and_extended_json() {
        assert_eq!(
            obj("filter", "{status: 'paid', total: {$gt: 100},}"),
            doc! {"status": "paid", "total": {"$gt": 100}}
        );
        assert_eq!(
            obj("filter", &format!(r#"{{"_id": {{"$oid": "{OID}"}}}}"#)),
            doc! {"_id": ObjectId::parse_str(OID).unwrap()}
        );
        // Relaxed and canonical forms, comments, big integers kept exact.
        let d = obj(
            "filter",
            r#"{
              // paid since 2024
              at: {$gte: {$date: "2024-01-01T00:00:00Z"}},
              n: {$numberLong: "9007199254740993"},
              big: 9007199254740993,
              i: {"$numberInt": "7"},
              d: {$numberDecimal: "1.10"},
            }"#,
        );
        assert_eq!(
            d.get("at"),
            Some(&Bson::Document(
                doc! {"$gte": DateTime::from_millis(1_704_067_200_000)}
            ))
        );
        assert_eq!(d.get("n"), Some(&Bson::Int64(9_007_199_254_740_993)));
        assert_eq!(d.get("big"), Some(&Bson::Int64(9_007_199_254_740_993)));
        assert_eq!(d.get("i"), Some(&Bson::Int32(7)));
        assert!(
            matches!(d.get("d"), Some(Bson::Decimal128(v)) if v.to_string() == "1.10"),
            "{d:?}"
        );
        // JSON5 numbers that plain JSON lacks stay doubles (not null).
        let d = obj("filter", "{a: NaN, b: -Infinity, c: 0x10, e: .5}");
        assert!(matches!(d.get("a"), Some(Bson::Double(f)) if f.is_nan()));
        assert_eq!(d.get("b"), Some(&Bson::Double(f64::NEG_INFINITY)));
        assert_eq!(d.get("c"), Some(&Bson::Int32(16)));
        assert_eq!(d.get("e"), Some(&Bson::Double(0.5)));
        // A sort keeps its key order.
        let s = obj("sort", "{b: 1, a: -1, _id: 1}");
        assert_eq!(s.keys().collect::<Vec<_>>(), ["b", "a", "_id"]);
        // Blank is no document; `{}` is an empty one.
        assert_eq!(parse_object("filter", "").unwrap(), None);
        assert_eq!(parse_object("filter", " \n\t ").unwrap(), None);
        assert_eq!(obj("project", " {} "), doc! {});
    }

    #[test]
    fn parse_rejects_non_object_and_reports_field() {
        let m = invalid("filter", "[1]");
        assert!(m.contains("object"), "{m}");
        for (field, text) in [
            ("project", "'a'"),
            ("sort", "1"),
            ("collation", "null"),
            // An Extended JSON value is not a document either.
            ("filter", &format!(r#"{{"$oid": "{OID}"}}"#)),
        ] {
            let m = invalid(field, text);
            assert!(m.contains("object"), "{text}: {m}");
        }
        // Syntax errors say where.
        let m = invalid("filter", "{a 1}");
        assert!(m.contains("line 1 column"), "{m}");
        invalid("collation", "{locale: ");
        invalid("filter", "{a: 1} x");
        // Malformed Extended JSON.
        invalid("filter", r#"{"_id": {"$oid": "zz"}}"#);
        invalid("filter", r#"{"n": {"$numberLong": 5}}"#);
        // Nesting is bounded (no stack overflow on pasted garbage).
        let deep = format!("{}1{}", "{a: ".repeat(101), "}".repeat(101));
        let m = invalid("filter", &deep);
        assert!(m.contains("nested"), "{m}");
        let deep = format!("{{a: {}{}}}", "[".repeat(100_000), "]".repeat(100_000));
        invalid("filter", &deep);
        // At the bound is fine.
        let ok = format!("{}1{}", "{a: ".repeat(100), "}".repeat(100));
        obj("filter", &ok);
    }

    #[test]
    fn forbidden_operators_rejected_at_any_depth() {
        for (field, text, op) in [
            ("filter", "{$where: 'this.a > 1'}", "$where"),
            (
                "filter",
                "{$expr: {$function: {body: 'function() { return true }', args: [], lang: 'js'}}}",
                "$function",
            ),
            (
                "filter",
                "{$or: [{a: 1}, {$and: [{$where: 'sleep(100)'}]}]}",
                "$where",
            ),
            (
                "project",
                "{x: {$accumulator: {init: 'function() {}'}}}",
                "$accumulator",
            ),
            ("sort", "{a: 1, b: [{c: {$function: {}}}]}", "$function"),
            ("hint", "{a: {$where: 1}}", "$where"),
        ] {
            let m = invalid(field, text);
            assert!(m.contains(op), "{text}: {m}");
        }
        // The names as values, or longer names, are not those operators.
        obj(
            "filter",
            "{note: '$where', where: 1, $whereabouts: '$function'}",
        );
        // parse_hint and filter_with refuse them too.
        assert!(
            parse_hint("{a: {$function: 1}}")
                .unwrap_err()
                .message
                .starts_with("hint: ")
        );
        let e = filter_with("{$where: '1'}", &["a".into()], "1").unwrap_err();
        assert!(e.message.starts_with("filter: "), "{}", e.message);
        let e = filter_with("", &["a".into()], "{$where: '1'}").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.contains("$where"), "{}", e.message);
    }

    #[test]
    fn a_nul_in_a_name_or_a_regex_is_refused_with_its_field() {
        let js = "function() { return true }";
        for (field, text) in [
            ("filter", format!(r#"{{"$where\u0000": "{js}"}}"#)),
            (
                "filter",
                r#"{$and: [{a: 1}, {b: {"c\u0000d": 1}}]}"#.to_string(),
            ),
            ("project", r#"{"a\u0000": 1}"#.to_string()),
            ("sort", r#"{"\u0000": 1}"#.to_string()),
            (
                "filter",
                r#"{a: {$regularExpression: {pattern: "a\u0000b", options: ""}}}"#.to_string(),
            ),
        ] {
            let m = invalid(field, &text);
            assert!(m.contains("cannot contain a NUL character"), "{text}: {m}");
        }
        let e = parse_hint(r#"{"a\u0000": 1}"#).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.starts_with("hint: a field name"), "{}", e.message);
        let e = parse_value("id", r#"{"a\u0000": 1}"#).unwrap_err();
        assert!(e.message.starts_with("id: a field name"), "{}", e.message);
        // In a value a NUL is data.
        assert!(
            parse_object("filter", r#"{a: "x\u0000y"}"#)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn hint_is_keys_or_index_name() {
        assert_eq!(parse_hint("").unwrap(), None);
        assert_eq!(parse_hint("  ").unwrap(), None);
        assert_eq!(
            parse_hint("{status: 1, _id: -1}").unwrap(),
            Some(Hint::Keys(doc! {"status": 1, "_id": -1}))
        );
        assert_eq!(
            parse_hint("'status_1'").unwrap(),
            Some(Hint::Name("status_1".into()))
        );
        assert_eq!(
            parse_hint(r#""status_1""#).unwrap(),
            Some(Hint::Name("status_1".into()))
        );
        assert_eq!(
            parse_hint(" status_1 ").unwrap(),
            Some(Hint::Name("status_1".into()))
        );
        assert_eq!(
            parse_hint("total_-1_status_1").unwrap(),
            Some(Hint::Name("total_-1_status_1".into()))
        );
        // Comments before the keys or the name.
        assert_eq!(
            parse_hint("// the status index\n{status: 1}").unwrap(),
            Some(Hint::Keys(doc! {"status": 1}))
        );
        assert_eq!(
            parse_hint("/* by name */ 'status_1'").unwrap(),
            Some(Hint::Name("status_1".into()))
        );
        for text in [
            "[1]",
            "{a: ",
            "1",
            "'unterminated",
            "''",
            "\"  \"",
            "// c\n{a: ",
            "NaN",
            "-Infinity",
            "true",
            "null",
        ] {
            let e = parse_hint(text).expect_err(text);
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert!(e.message.starts_with("hint: "), "{text}: {}", e.message);
        }
        // Values that read as something else say how to give a name.
        for text in ["NaN", "-Infinity", "1", "true", "null"] {
            let m = parse_hint(text).unwrap_err().message;
            assert!(m.contains(&format!("'{text}'")), "{text}: {m}");
        }
        assert!(parse_hint("''").unwrap_err().message.contains("empty"));
    }

    #[test]
    fn parse_rejects_oversized_input() {
        let fits = format!("{{a: '{}'}}", "x".repeat(MAX_INPUT_BYTES - 7));
        assert_eq!(fits.len(), MAX_INPUT_BYTES);
        obj("filter", &fits);
        let over = format!("{{a: '{}'}}", "x".repeat(MAX_INPUT_BYTES - 6));
        let m = invalid("filter", &over);
        assert!(m.contains("too large"), "{m}");
        // A huge array is refused before it is read (memory stays bounded).
        let numbers = format!("{{a: [{}0]}}", "0,".repeat(8 * 1024 * 1024));
        let m = invalid("project", &numbers);
        assert!(m.contains("too large"), "{m}");
        let e = parse_hint(&format!("{{{}}}", "a: 1,".repeat(MAX_INPUT_BYTES))).unwrap_err();
        assert!(e.message.starts_with("hint: ") && e.message.contains("too large"));
        // filter_with: the value, and the filter it would give.
        let big = format!("'{}'", "x".repeat(MAX_INPUT_BYTES));
        let e = filter_with("", &["a".into()], &big).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.starts_with("filter: ") && e.message.contains("too large"));
        let half = format!("'{}'", "x".repeat(MAX_INPUT_BYTES / 2 + 10));
        let once = filter_with("", &["a".into()], &half).unwrap();
        let e = filter_with(&once, &["b".into()], &half).unwrap_err();
        assert!(e.message.contains("too large"), "{}", e.message);
    }

    fn path(p: &[&str]) -> Vec<String> {
        p.iter().map(|s| s.to_string()).collect()
    }

    /// `filter_with`, checking that the result parses back as a filter.
    fn with(filter: &str, p: &[&str], value: &str) -> String {
        let out = filter_with(filter, &path(p), value)
            .unwrap_or_else(|e| panic!("{filter} + {p:?} = {value}: {}", e.message));
        obj("filter", &out);
        out
    }

    #[test]
    fn filter_with_escapes_odd_names() {
        // Plain names: dotted path, value as is.
        assert_eq!(with("", &["status"], r#""paid""#), r#"{"status": "paid"}"#);
        assert_eq!(with("{}", &["a", "b"], "5"), r#"{"a.b": 5}"#);
        // Appended to an existing filter; a key already there joins with $and.
        assert_eq!(
            with("{status: 'paid'}", &["total"], r#"{"$numberLong": "7"}"#),
            r#"{"status": "paid", "total": 7}"#
        );
        assert_eq!(
            with("{total: {$gt: 5}}", &["total"], "7"),
            r#"{"$and": [{"total": {"$gt": 5}}, {"total": 7}]}"#
        );
        // Typed values keep their type.
        assert_eq!(
            with("", &["_id"], &format!(r#"{{"$oid": "{OID}"}}"#)),
            format!(r#"{{"_id": {{"$oid": "{OID}"}}}}"#)
        );
        assert_eq!(
            with("", &["at"], r#"{"$date": {"$numberLong": "0"}}"#),
            r#"{"at": {"$date": "1970-01-01T00:00:00Z"}}"#
        );
        assert_eq!(
            with("", &["n"], "9007199254740993"),
            r#"{"n": 9007199254740993}"#
        );
        // A regex or a document with operator-like keys is compared, not interpreted.
        assert_eq!(
            with(
                "",
                &["re"],
                r#"{"$regularExpression": {"pattern": "^a", "options": ""}}"#
            ),
            r#"{"re": {"$eq": {"$regularExpression": {"pattern": "^a", "options": ""}}}}"#
        );
        assert_eq!(
            with("", &["d"], r#"{"$gt": 1}"#),
            r#"{"d": {"$eq": {"$gt": 1}}}"#
        );
        assert_eq!(with("", &["d"], r#"{"x": 1}"#), r#"{"d": {"x": 1}}"#);
        // Odd names: $getField in $expr, the value as a $literal.
        assert_eq!(
            with("", &["a.b"], "1"),
            r#"{"$expr": {"$eq": [{"$getField": "a.b"}, {"$literal": 1}]}}"#
        );
        assert_eq!(
            with("", &["$x"], r#""$y""#),
            r#"{"$expr": {"$eq": [{"$getField": {"$literal": "$x"}}, {"$literal": "$y"}]}}"#
        );
        assert_eq!(
            with("", &[""], "null"),
            r#"{"$expr": {"$eq": [{"$getField": ""}, {"$literal": null}]}}"#
        );
        assert_eq!(
            with("", &["a", "b.c"], "1"),
            r#"{"$expr": {"$eq": [{"$getField": {"field": "b.c", "input": {"$getField": "a"}}}, {"$literal": 1}]}}"#
        );
        assert_eq!(
            with("", &["$a", "b", "$c"], "1"),
            concat!(
                r#"{"$expr": {"$eq": [{"$getField": {"field": {"$literal": "$c"}, "input": "#,
                r#"{"$getField": {"field": "b", "input": {"$getField": {"$literal": "$a"}}}}}}, "#,
                r#"{"$literal": 1}]}}"#
            )
        );
        // A second odd condition joins the first with $and.
        let once = with("{status: 'paid'}", &["a.b"], "1");
        assert_eq!(
            with(&once, &["$x"], "2"),
            concat!(
                r#"{"$and": [{"status": "paid", "$expr": {"$eq": [{"$getField": "a.b"}, {"$literal": 1}]}}, "#,
                r#"{"$expr": {"$eq": [{"$getField": {"$literal": "$x"}}, {"$literal": 2}]}}]}"#
            )
        );
        // Errors: the filter's own (named "filter"), a bad value, no path.
        let e = filter_with("[1]", &path(&["a"]), "1").unwrap_err();
        assert!(e.message.starts_with("filter: "), "{}", e.message);
        let e = filter_with("", &path(&["a"]), "{x").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        let e = filter_with("", &[], "1").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
    }

    #[test]
    fn filter_with_output_always_parses_back() {
        // Values nest at most 94 levels: with the deepest wrapping ($and around an $expr
        // condition) the filter is 100 levels deep, which parse_object reads back.
        let nested = |n: usize| format!("{}1{}", "[".repeat(n), "]".repeat(n));
        let deepest = nested(MAX_DEPTH - FILTER_WRAP);
        let plain = with("", &["a"], &deepest);
        with(&plain, &["a"], &deepest);
        let odd = with("", &["a.b"], &deepest);
        with(&odd, &["a.b"], &deepest);
        // One level more: a clear error, never a filter that does not parse.
        let e = filter_with("", &path(&["a"]), &nested(MAX_DEPTH - FILTER_WRAP + 1)).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(
            e.message
                .starts_with("filter: cannot filter on this value: nested deeper"),
            "{}",
            e.message
        );
        // A long path nests $getField: the longest one allowed still parses back.
        let odd_path = |n: usize| (0..n).map(|i| format!("a.{i}")).collect::<Vec<_>>();
        let longest = odd_path(GET_FIELD_PATH_MAX);
        let base = with("", &["$x"], "1");
        let out = filter_with(&base, &longest, "1").unwrap();
        let out = filter_with(&out, &longest, &deepest).unwrap();
        obj("filter", &out);
        let e = filter_with("", &odd_path(GET_FIELD_PATH_MAX + 1), "1").unwrap_err();
        assert!(e.message.contains("path is deeper"), "{}", e.message);
        let long: Vec<String> = (0..200).map(|i| format!("a{i}")).collect();
        let e = filter_with("", &long, "1").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
    }
}
