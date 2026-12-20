//! ClickHouse types and their cell values (Task 5 of the ClickHouse plan, spec §6.3).
//!
//! Type names come from the server (the second header line of
//! `TabSeparatedWithNamesAndTypes`, `system.columns.type`): they are untrusted text. They are
//! read by a real parser (quoted strings with `\'` and `''`, backquoted names, nested
//! arguments) whose nesting is bounded by [`MAX_TYPE_DEPTH`] and whose input is bounded by
//! [`MAX_TYPE_NAME_BYTES`]. A name it cannot read is an unknown type: shown as text, its name
//! kept, never a panic.

use super::tsv::Fidelity;
use crate::value::{
    BYTES_PREVIEW, CellValue, TEXT_PREVIEW_CHARS, bytes_value, bytes_whole, decimal_cell,
    float_value, int_value, json_cell, text_cell,
};

/// Deepest nesting of type arguments read (`Array(Array(…))`); deeper is an unknown type.
pub const MAX_TYPE_DEPTH: usize = 64;
/// Longest type name read; longer is an unknown type.
pub const MAX_TYPE_NAME_BYTES: usize = 1 << 20;
/// Longest integer text read as a number (`Int256` has at most 77 digits and a sign).
const MAX_INT_DIGITS: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChKind {
    Int {
        signed: bool,
        bits: u16,
    },
    Float,
    Decimal,
    Bool,
    String,
    FixedString,
    /// `Date`, `Date32`, `DateTime[(tz)]`, `DateTime64(p[, tz])`, `Time`, `Time64(p)`.
    Temporal,
    /// `UUID`, `IPv4`, `IPv6`, `Enum8`, `Enum16`.
    Plain,
    /// `JSON`, `Object('json')`.
    Json,
    /// `Array`, `Map`, `Tuple`, `Nested`, `Variant`, `Dynamic`, geo types, `Interval…`, and
    /// every unknown type: text.
    Composite,
    /// `AggregateFunction(…)`: a binary state.
    AggregateState,
    Nothing,
}

/// How a column's fields are written in `TabSeparated`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextForm {
    /// Escaped text (`\t`, `\n`, `\\`, `\'`…), decoded.
    Escaped,
    /// ClickHouse's own literal (`Array`, `Map`, `Tuple`, `Nested`, geo types): its strings
    /// are already quoted and escaped inside it (`['a\'b']`) with no second layer of
    /// escaping, so the cell keeps the field exactly as sent.
    Literal,
    /// Either, value by value (`Variant`, `Dynamic`, unknown types): a scalar is escaped, an
    /// array, map or tuple may come as a literal (checked on 25.8). An escaped field never
    /// holds a bare `'` (the server writes `\'`) and a literal holds no `\` before its first
    /// `'`: escapes are decoded up to the first bare `'`, the rest is kept as sent.
    Mixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChType {
    pub kind: ChKind,
    pub nullable: bool,
    pub form: TextForm,
}

/// The kind of the type `name` (after `Nullable`, `LowCardinality` and
/// `SimpleAggregateFunction`) and whether `\N` may be its `NULL`. An unreadable name is an
/// unknown type ([`ChKind::Composite`], text); one that starts like a literal type
/// (`Array(Array(…` nested too deep) keeps the literal form.
pub fn parse_type(name: &str) -> ChType {
    let Ok(node) = parse(name) else {
        return unknown(name);
    };
    let (base, nullable) = peel(&node);
    let (kind, form) = kind_of(&base.name);
    ChType {
        kind,
        nullable,
        form,
    }
}

/// An unreadable type name: text, in the form its first word (past `Nullable` and
/// `LowCardinality`) names.
fn unknown(name: &str) -> ChType {
    let mut nullable = false;
    let mut form = TextForm::Mixed;
    for word in name.split(|c: char| c == '(' || c.is_whitespace()).filter(|w| !w.is_empty()) {
        match word {
            "Nullable" => nullable = true,
            "LowCardinality" => {}
            w => {
                if kind_of(w).1 == TextForm::Literal {
                    form = TextForm::Literal;
                }
                break;
            }
        }
    }
    ChType {
        kind: ChKind::Composite,
        nullable,
        form,
    }
}

/// Whether a field of the type `name` may be empty text: `String`, `Enum`, an aggregate
/// state, `Variant`, `Dynamic` and unknown types. A number, a date, a UUID, an address,
/// `JSON`, `FixedString(N)` (always `N` bytes) or a literal (`[]`, `{}`, `()`) never is, so
/// a blank line in a one-column result of such a type is a section break, not a row.
pub fn may_be_empty(name: &str) -> bool {
    let t = parse_type(name);
    match t.kind {
        ChKind::String | ChKind::AggregateState => true,
        ChKind::Plain => base_type(name).starts_with("Enum"),
        ChKind::Composite => t.form == TextForm::Mixed,
        _ => false,
    }
}

/// `name` without its `Nullable(…)`, `LowCardinality(…)` and `SimpleAggregateFunction(f, …)`
/// wrappers, as the server wrote it (`LowCardinality(Nullable(String))` → `String`). An
/// unreadable name comes back trimmed and otherwise unchanged.
pub fn base_type(name: &str) -> String {
    match parse(name) {
        Ok(node) => {
            let (base, _) = peel(&node);
            name[base.span.0..base.span.1].trim().to_string()
        }
        Err(()) => name.trim().to_string(),
    }
}

/// Whether the column type `name` is nullable (`Nullable(T)`, also under `LowCardinality` or
/// `SimpleAggregateFunction`).
pub fn is_nullable(name: &str) -> bool {
    parse(name).is_ok_and(|node| peel(&node).1)
}

/// One field of a result row as the decoder saw it: the bytes it kept and what it counted
/// of the whole field.
pub(super) struct Seen<'a> {
    /// The start of the field (all of it unless `len` is larger).
    pub kept: &'a [u8],
    /// Bytes of the whole field.
    pub len: u64,
    /// UTF-8 characters of the whole field (meaningful when `utf8`).
    pub chars: u64,
    /// The whole field is valid UTF-8.
    pub utf8: bool,
    /// The whole field holds a NUL byte.
    pub nul: bool,
}

impl Seen<'_> {
    fn cut(&self) -> bool {
        self.len > self.kept.len() as u64
    }
    /// The field as text when it is whole and valid UTF-8.
    fn whole_str(&self) -> Option<&str> {
        if self.cut() || !self.utf8 {
            return None;
        }
        std::str::from_utf8(self.kept).ok()
    }
}

/// The cell of one non-`NULL` field of a column of type `ty` (spec §6.3). `Full`: text and
/// JSON whole (the caller bounded the field); `Whole`: bytes too, every byte; `Preview`:
/// cut to `TEXT_PREVIEW_CHARS` / `BYTES_PREVIEW`. A value that does not read as its type
/// is shown as text, never lost.
pub(super) fn cell(ty: &ChType, v: &Seen<'_>, fidelity: Fidelity) -> CellValue {
    let full = fidelity != Fidelity::Preview;
    let whole = fidelity == Fidelity::Whole;
    let text = || string_cell(v, full, whole);
    match ty.kind {
        ChKind::AggregateState => bytes_cell(v, whole),
        ChKind::FixedString => fixed_string_cell(v, full, whole),
        ChKind::Int { signed, .. } => v
            .whole_str()
            .and_then(|s| int_cell(s, signed))
            .unwrap_or_else(text),
        ChKind::Float => v.whole_str().and_then(float_cell).unwrap_or_else(text),
        ChKind::Decimal => match v.whole_str() {
            Some(s) if is_decimal(s) => decimal_cell(s.to_string(), full),
            _ => text(),
        },
        ChKind::Bool => match v.whole_str() {
            Some("true") => CellValue::Bool(true),
            Some("false") => CellValue::Bool(false),
            _ => text(),
        },
        ChKind::Temporal => match v.whole_str() {
            Some(s) if s.len() <= TEXT_PREVIEW_CHARS => CellValue::Temporal(s.to_string()),
            _ => text(),
        },
        ChKind::Json => match v.whole_str() {
            Some(s) => json_cell(s.to_string(), full),
            None => text(),
        },
        ChKind::String | ChKind::Plain | ChKind::Composite | ChKind::Nothing => text(),
    }
}

/// Text (cut to its preview unless `full`) when the field is UTF-8, else bytes: never a
/// lossy U+FFFD.
fn string_cell(v: &Seen<'_>, full: bool, whole: bool) -> CellValue {
    if !v.utf8 {
        return bytes_cell(v, whole);
    }
    if !v.cut() {
        return match std::str::from_utf8(v.kept) {
            Ok(s) => text_cell(s.to_string(), full),
            Err(_) => bytes_cell(v, whole),
        };
    }
    // Cut: the kept start holds at least `TEXT_PREVIEW_CHARS` characters (the decoder keeps
    // four bytes per character); its last one may be split.
    let valid = match std::str::from_utf8(v.kept) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&v.kept[..e.valid_up_to()]).unwrap_or_default(),
    };
    let end = valid
        .char_indices()
        .nth(TEXT_PREVIEW_CHARS)
        .map_or(valid.len(), |(i, _)| i);
    CellValue::LongText {
        preview: valid[..end].to_string(),
        len: v.chars,
    }
}

/// Bytes: the length of the whole field, the preview of its start (`whole`, a field the
/// decoder kept whole: every byte).
fn bytes_cell(v: &Seen<'_>, whole: bool) -> CellValue {
    if whole && !v.cut() {
        return bytes_whole(v.kept);
    }
    match bytes_value(&v.kept[..v.kept.len().min(BYTES_PREVIEW)]) {
        CellValue::Bytes { hex_preview, .. } => CellValue::Bytes {
            len: v.len,
            hex_preview,
        },
        other => other,
    }
}

/// `FixedString(N)`: trailing zeros removed; text if the rest is UTF-8 without a NUL, else
/// bytes (every byte, trailing zeros included).
fn fixed_string_cell(v: &Seen<'_>, full: bool, whole: bool) -> CellValue {
    if v.cut() {
        return if v.nul {
            bytes_cell(v, whole)
        } else {
            string_cell(v, full, whole)
        };
    }
    let end = v.kept.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let rest = &v.kept[..end];
    match std::str::from_utf8(rest) {
        Ok(s) if !rest.contains(&0) => text_cell(s.to_string(), full),
        _ => bytes_cell(v, whole),
    }
}

/// An integer cell from the server's digits: `Int` within ±(2^53 − 1), else `BigInt` with
/// the exact digits (never through `f64`). `None` when `s` is not an integer.
fn int_cell(s: &str, signed: bool) -> Option<CellValue> {
    let digits = match s.strip_prefix('-') {
        Some(d) if signed => d,
        Some(_) => return None,
        None => s,
    };
    if digits.is_empty()
        || digits.len() > MAX_INT_DIGITS
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some(match s.parse::<i64>() {
        Ok(n) => int_value(n),
        Err(_) => CellValue::BigInt(s.to_string()),
    })
}

/// `nan`, `inf`, `-inf` as ClickHouse prints them, or a decimal number.
fn float_cell(s: &str) -> Option<CellValue> {
    let f = match s {
        "nan" | "-nan" | "+nan" => f64::NAN,
        "inf" | "+inf" => f64::INFINITY,
        "-inf" => f64::NEG_INFINITY,
        _ => {
            let looks_numeric = s
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.' | b'e' | b'E'));
            if !looks_numeric {
                return None;
            }
            s.parse::<f64>().ok()?
        }
    };
    Some(float_value(f))
}

/// `-?digits[.digits]`: the text of a `Decimal`.
fn is_decimal(s: &str) -> bool {
    let s = s.strip_prefix('-').unwrap_or(s);
    let (int, frac) = s.split_once('.').unwrap_or((s, "0"));
    !int.is_empty()
        && !frac.is_empty()
        && int.bytes().all(|b| b.is_ascii_digit())
        && frac.bytes().all(|b| b.is_ascii_digit())
}

// ---------------------------------------------------------------------------------------
// Type name parser

/// `Name` or `Name(arg, …)`; `span` is its place in the parsed text.
#[derive(Debug)]
struct Node {
    name: String,
    args: Vec<Arg>,
    span: (usize, usize),
}

/// One argument: the items between two commas (`'a' = 1`, `a Int32`, `3`, `String`).
type Arg = Vec<Item>;

#[derive(Debug)]
enum Item {
    Node(Node),
    /// A quoted string (`'UTC'`), a backquoted or double-quoted name, or punctuation.
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tok {
    /// An identifier, a number or any bare word (`Int32`, `0.5`, `-1`, `a.b`).
    Word,
    /// `'…'`, `"…"` or `` `…` ``.
    Quoted,
    Open,
    Close,
    Comma,
    /// `=` and any other punctuation.
    Punct,
}

/// Tokens of `s` with their byte ranges. `Err` on an unterminated quote.
fn tokens(s: &str) -> Result<Vec<(Tok, usize, usize)>, ()> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let start = i;
        let tok = match c {
            b' ' | b'\t' | b'\n' | b'\r' => {
                i += 1;
                continue;
            }
            b'(' => {
                i += 1;
                Tok::Open
            }
            b')' => {
                i += 1;
                Tok::Close
            }
            b',' => {
                i += 1;
                Tok::Comma
            }
            b'\'' | b'"' | b'`' => {
                i += 1;
                loop {
                    match b.get(i) {
                        None => return Err(()),
                        Some(b'\\') => i += 2,
                        // A doubled quote stands for itself.
                        Some(&q) if q == c && b.get(i + 1) == Some(&c) => i += 2,
                        Some(&q) if q == c => {
                            i += 1;
                            break;
                        }
                        Some(_) => i += 1,
                    }
                }
                Tok::Quoted
            }
            c if is_word_byte(c) => {
                while i < b.len() && is_word_byte(b[i]) {
                    i += 1;
                }
                Tok::Word
            }
            _ => {
                i += 1;
                Tok::Punct
            }
        };
        out.push((tok, start, i));
    }
    Ok(out)
}

fn is_word_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'$' | b'-' | b'+') || c >= 0x80
}

struct Parser<'a> {
    src: &'a str,
    toks: Vec<(Tok, usize, usize)>,
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<Tok> {
        self.toks.get(self.at).map(|t| t.0)
    }

    /// `Word [ '(' args ')' ]`, at nesting `depth`.
    fn node(&mut self, depth: usize) -> Result<Node, ()> {
        if depth > MAX_TYPE_DEPTH {
            return Err(());
        }
        let &(tok, start, end) = self.toks.get(self.at).ok_or(())?;
        if tok != Tok::Word {
            return Err(());
        }
        self.at += 1;
        let mut node = Node {
            name: self.src[start..end].to_string(),
            args: Vec::new(),
            span: (start, end),
        };
        if self.peek() == Some(Tok::Open) {
            self.at += 1;
            node.args = self.args(depth + 1)?;
            // `args` stopped on the closing parenthesis.
            node.span.1 = self.toks[self.at].2;
            self.at += 1;
        }
        Ok(node)
    }

    /// Arguments up to (not past) the closing parenthesis.
    fn args(&mut self, depth: usize) -> Result<Vec<Arg>, ()> {
        let mut args = Vec::new();
        if self.peek() == Some(Tok::Close) {
            return Ok(args);
        }
        loop {
            let mut arg = Vec::new();
            loop {
                match self.peek().ok_or(())? {
                    Tok::Comma | Tok::Close => break,
                    Tok::Word => arg.push(Item::Node(self.node(depth)?)),
                    Tok::Open => {
                        // A bare parenthesised group: read and skip it.
                        if depth + 1 > MAX_TYPE_DEPTH {
                            return Err(());
                        }
                        self.at += 1;
                        self.args(depth + 1)?;
                        self.at += 1;
                        arg.push(Item::Other);
                    }
                    Tok::Quoted | Tok::Punct => {
                        self.at += 1;
                        arg.push(Item::Other);
                    }
                }
            }
            if arg.is_empty() {
                return Err(());
            }
            args.push(arg);
            match self.peek().ok_or(())? {
                Tok::Comma => self.at += 1,
                _ => return Ok(args),
            }
        }
    }
}

/// The whole of `name` as one type. `Err` when it is not one (or too long, too deep).
fn parse(name: &str) -> Result<Node, ()> {
    if name.len() > MAX_TYPE_NAME_BYTES {
        return Err(());
    }
    let mut p = Parser {
        src: name,
        toks: tokens(name)?,
        at: 0,
    };
    let node = p.node(0)?;
    if p.at != p.toks.len() {
        return Err(());
    }
    Ok(node)
}

/// The type an argument names: `T` or a named element `name T` (the last node).
fn arg_type(arg: &Arg) -> Option<&Node> {
    match arg.as_slice() {
        [Item::Node(t)] => Some(t),
        [Item::Node(n), Item::Node(t)] if n.args.is_empty() => Some(t),
        [Item::Other, Item::Node(t)] => Some(t),
        _ => None,
    }
}

/// `node` without `Nullable`, `LowCardinality` and `SimpleAggregateFunction`, and whether a
/// `Nullable` was met.
fn peel(node: &Node) -> (&Node, bool) {
    let mut node = node;
    let mut nullable = false;
    loop {
        let inner = match (node.name.as_str(), node.args.as_slice()) {
            ("Nullable", [a]) => {
                let t = arg_type(a);
                nullable |= t.is_some();
                t
            }
            ("LowCardinality", [a]) => arg_type(a),
            ("SimpleAggregateFunction", [_, a]) => arg_type(a),
            _ => None,
        };
        match inner {
            Some(t) => node = t,
            None => return (node, nullable),
        }
    }
}

/// The kind of a type by its name, and the form of its fields.
fn kind_of(name: &str) -> (ChKind, TextForm) {
    use TextForm::{Escaped, Literal, Mixed};
    let int = |signed, bits| (ChKind::Int { signed, bits }, Escaped);
    match name {
        "Int8" => int(true, 8),
        "Int16" => int(true, 16),
        "Int32" => int(true, 32),
        "Int64" => int(true, 64),
        "Int128" => int(true, 128),
        "Int256" => int(true, 256),
        "UInt8" => int(false, 8),
        "UInt16" => int(false, 16),
        "UInt32" => int(false, 32),
        "UInt64" => int(false, 64),
        "UInt128" => int(false, 128),
        "UInt256" => int(false, 256),
        "Float32" | "Float64" | "BFloat16" => (ChKind::Float, Escaped),
        "Decimal" | "Decimal32" | "Decimal64" | "Decimal128" | "Decimal256" => {
            (ChKind::Decimal, Escaped)
        }
        "Bool" => (ChKind::Bool, Escaped),
        "String" => (ChKind::String, Escaped),
        "FixedString" => (ChKind::FixedString, Escaped),
        "Date" | "Date32" | "DateTime" | "DateTime32" | "DateTime64" | "Time" | "Time64" => {
            (ChKind::Temporal, Escaped)
        }
        "UUID" | "IPv4" | "IPv6" | "Enum8" | "Enum16" | "Enum" => (ChKind::Plain, Escaped),
        "JSON" | "Object" => (ChKind::Json, Escaped),
        "AggregateFunction" => (ChKind::AggregateState, Escaped),
        "Nothing" => (ChKind::Nothing, Escaped),
        "Array" | "Map" | "Tuple" | "Nested" | "Point" | "Ring" | "LineString"
        | "MultiLineString" | "Polygon" | "MultiPolygon" | "Geometry" => (ChKind::Composite, Literal),
        _ if name.starts_with("Interval") => (ChKind::Composite, Escaped),
        // `Variant`, `Dynamic` (each value written as its own type would be, an array as a
        // literal or escaped), and every type this build does not know.
        _ => (ChKind::Composite, Mixed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(name: &str) -> ChKind {
        parse_type(name).kind
    }

    #[test]
    fn parse_and_base_types() {
        assert_eq!(
            parse_type("LowCardinality(Nullable(String))"),
            ChType {
                kind: ChKind::String,
                nullable: true,
                form: TextForm::Escaped
            }
        );
        assert_eq!(base_type("LowCardinality(Nullable(String))"), "String");
        assert!(is_nullable("LowCardinality(Nullable(String))"));

        assert_eq!(
            parse_type("Nullable(DateTime64(3, 'UTC'))"),
            ChType {
                kind: ChKind::Temporal,
                nullable: true,
                form: TextForm::Escaped
            }
        );
        assert_eq!(
            base_type("Nullable(DateTime64(3, 'UTC'))"),
            "DateTime64(3, 'UTC')"
        );

        assert_eq!(
            kind("SimpleAggregateFunction(sum, UInt64)"),
            ChKind::Int {
                signed: false,
                bits: 64
            }
        );
        assert_eq!(base_type("SimpleAggregateFunction(sum, UInt64)"), "UInt64");
        assert!(!is_nullable("SimpleAggregateFunction(sum, UInt64)"));
        assert!(is_nullable(
            "SimpleAggregateFunction(anyLast, Nullable(String))"
        ));

        let map = "Map(String, Array(Nullable(UInt8)))";
        assert_eq!(
            parse_type(map),
            ChType {
                kind: ChKind::Composite,
                nullable: false,
                form: TextForm::Literal
            }
        );
        assert_eq!(base_type(map), map);
        assert!(!is_nullable(map));

        // As the server writes them (25.8, types line decoded): `\'` and `''` in quotes,
        // a backslash-escaped backquote.
        for e in [
            r"Enum8('a' = 1, 'b\'' = 2)",
            "Enum8('a' = 1, 'b''c' = 2)",
            r"Enum8('a\'b' = 1, 'c\'d' = 2, 'e)f' = 3, 't\tx' = 4)",
            r"Enum8('it\\\'s' = 1)",
            "Enum16('x, y' = -3, '(' = 4, ')' = 5)",
            "Enum8('' = 0)",
        ] {
            assert_eq!(kind(e), ChKind::Plain, "{e}");
            assert_eq!(base_type(e), e);
        }
        for t in [
            r"Tuple(`we\`ird` Int32, `a b` String)",
            r"Tuple(`x\\y` Int8)",
            "JSON(max_dynamic_paths=2, `a.b` UInt32, SKIP c)",
        ] {
            assert_ne!(parse_type(t).form, TextForm::Mixed, "{t} reads");
        }
        assert_eq!(base_type("  Nullable( Int32 )  "), "Int32");
    }

    #[test]
    fn every_family_has_its_kind() {
        use TextForm::{Escaped, Literal, Mixed};
        let int = |signed, bits| ChKind::Int { signed, bits };
        let cases: &[(&str, ChKind, TextForm)] = &[
            ("Int8", int(true, 8), Escaped),
            ("Int256", int(true, 256), Escaped),
            ("UInt128", int(false, 128), Escaped),
            ("Float32", ChKind::Float, Escaped),
            ("BFloat16", ChKind::Float, Escaped),
            ("Decimal(38, 10)", ChKind::Decimal, Escaped),
            ("Decimal256(20)", ChKind::Decimal, Escaped),
            ("Bool", ChKind::Bool, Escaped),
            ("String", ChKind::String, Escaped),
            ("FixedString(16)", ChKind::FixedString, Escaped),
            ("Date32", ChKind::Temporal, Escaped),
            ("DateTime('Europe/Paris')", ChKind::Temporal, Escaped),
            ("DateTime64(9)", ChKind::Temporal, Escaped),
            ("Time64(3)", ChKind::Temporal, Escaped),
            ("UUID", ChKind::Plain, Escaped),
            ("IPv6", ChKind::Plain, Escaped),
            ("JSON", ChKind::Json, Escaped),
            (
                "JSON(max_dynamic_paths=1024, a.b UInt32, SKIP a.c, SKIP REGEXP 'x.*')",
                ChKind::Json,
                Escaped,
            ),
            ("Object('json')", ChKind::Json, Escaped),
            ("Array(Nullable(String))", ChKind::Composite, Literal),
            ("Array(JSON)", ChKind::Composite, Literal),
            ("Tuple(a Int32, b String)", ChKind::Composite, Literal),
            (
                "Tuple(`odd name` Int32, `x``y` String)",
                ChKind::Composite,
                Literal,
            ),
            ("Nested(a Int32, b String)", ChKind::Composite, Literal),
            ("Point", ChKind::Composite, Literal),
            ("MultiPolygon", ChKind::Composite, Literal),
            ("Variant(String, UInt64)", ChKind::Composite, Mixed),
            ("Dynamic", ChKind::Composite, Mixed),
            ("Dynamic(max_types=10)", ChKind::Composite, Mixed),
            ("IntervalSecond", ChKind::Composite, Escaped),
            ("AggregateFunction(uniq, UInt64)", ChKind::AggregateState, Escaped),
            (
                "AggregateFunction(quantiles(0.5, 0.9), Float64)",
                ChKind::AggregateState,
                Escaped,
            ),
            ("Nothing", ChKind::Nothing, Escaped),
            ("SomethingNew(1, 'x')", ChKind::Composite, Mixed),
        ];
        for &(name, k, form) in cases {
            let t = parse_type(name);
            assert_eq!((t.kind, t.form, t.nullable), (k, form, false), "{name}");
        }
        assert_eq!(
            parse_type("Nullable(Nothing)"),
            ChType {
                kind: ChKind::Nothing,
                nullable: true,
                form: Escaped
            }
        );
    }

    #[test]
    fn which_types_may_be_empty_text() {
        for t in [
            "String",
            "LowCardinality(Nullable(String))",
            "Enum8('' = 0)",
            "Variant(String, UInt8)",
            "Dynamic",
            "AggregateFunction(groupArray, String)",
            "SomethingNew",
            "Nullable(",
        ] {
            assert!(may_be_empty(t), "{t}");
        }
        for t in [
            "UInt64",
            "Nullable(Int8)",
            "Float64",
            "Decimal(9, 2)",
            "Bool",
            "Date",
            "DateTime64(3, 'UTC')",
            "UUID",
            "IPv4",
            "JSON",
            "FixedString(4)",
            "Array(String)",
            "Map(String, UInt8)",
            "Tuple(UInt8)",
            "Point",
            "IntervalDay",
            "Nullable(Nothing)",
        ] {
            assert!(!may_be_empty(t), "{t}");
        }
    }

    #[test]
    fn unreadable_names_are_unknown_text_never_a_panic() {
        let unknown_mixed = ChType {
            kind: ChKind::Composite,
            nullable: false,
            form: TextForm::Mixed,
        };
        let deep = format!("{}String{}", "Array(".repeat(10_000), ")".repeat(10_000));
        let unclosed = "Array(".repeat(10_000);
        let long = format!("Enum8({})", "'a' = 1, ".repeat(200_000));
        for bad in [
            "",
            "   ",
            "(",
            ")",
            "String String",
            "Enum8('a = 1)",
            "'quoted'",
            long.as_str(),
        ] {
            assert_eq!(parse_type(bad), unknown_mixed, "{}", &bad[..bad.len().min(40)]);
            assert_eq!(base_type(bad), bad.trim());
            assert!(!is_nullable(bad));
        }
        // A literal type too deep or cut keeps the literal form; a nullable one is said so.
        for bad in [deep.as_str(), unclosed.as_str(), "Map(String,", "Tuple(,)x"] {
            let t = parse_type(bad);
            assert_eq!(
                (t.kind, t.form),
                (ChKind::Composite, TextForm::Literal),
                "{}",
                &bad[..bad.len().min(40)]
            );
            assert_eq!(base_type(bad), bad.trim());
        }
        assert!(parse_type("Nullable(String").nullable);
        assert!(!is_nullable("Nullable(String"));
        assert!(!is_nullable("Nullable(String))"));
        // Within the depth bound, nesting is read.
        let ok = format!(
            "{}String{}",
            "Array(".repeat(MAX_TYPE_DEPTH),
            ")".repeat(MAX_TYPE_DEPTH)
        );
        assert_eq!(kind(&ok), ChKind::Composite);
        assert_eq!(parse_type(&ok).form, TextForm::Literal);
        let too_deep = format!(
            "{}String{}",
            "Array(".repeat(MAX_TYPE_DEPTH + 1),
            ")".repeat(MAX_TYPE_DEPTH + 1)
        );
        assert_eq!(parse_type(&too_deep).form, TextForm::Literal);
        assert_eq!(base_type(&too_deep), too_deep);
    }

    fn seen(b: &[u8]) -> Seen<'_> {
        let utf8 = std::str::from_utf8(b).is_ok();
        Seen {
            kept: b,
            len: b.len() as u64,
            chars: if utf8 {
                std::str::from_utf8(b).unwrap().chars().count() as u64
            } else {
                0
            },
            utf8,
            nul: b.contains(&0),
        }
    }

    #[test]
    fn integers_stay_exact() {
        let u64t = parse_type("UInt64");
        let i256 = parse_type("Int256");
        let u8t = parse_type("UInt8");
        assert_eq!(cell(&u8t, &seen(b"255"), Fidelity::Preview), CellValue::Int(255));
        assert_eq!(
            cell(&u64t, &seen(b"18446744073709551615"), Fidelity::Preview),
            CellValue::BigInt("18446744073709551615".into())
        );
        assert_eq!(
            cell(&u64t, &seen(b"9007199254740992"), Fidelity::Preview),
            CellValue::BigInt("9007199254740992".into())
        );
        assert_eq!(
            cell(&u64t, &seen(b"9007199254740991"), Fidelity::Preview),
            CellValue::Int(9_007_199_254_740_991)
        );
        let min256 =
            "-57896044618658097711785492504343953926634992332820282019728792003956564819968";
        assert_eq!(
            cell(&i256, &seen(min256.as_bytes()), Fidelity::Preview),
            CellValue::BigInt(min256.into())
        );
        // Not an integer: kept as text.
        assert_eq!(
            cell(&u64t, &seen(b"-1"), Fidelity::Preview),
            CellValue::Text("-1".into())
        );
        assert_eq!(
            cell(&u64t, &seen(b"1e3"), Fidelity::Preview),
            CellValue::Text("1e3".into())
        );
        assert_eq!(
            cell(&u64t, &seen(b""), Fidelity::Preview),
            CellValue::Text(String::new())
        );
    }

    #[test]
    fn floats_decimals_bools() {
        let f = parse_type("Float64");
        assert_eq!(cell(&f, &seen(b"1.5"), Fidelity::Preview), CellValue::Float(1.5));
        assert_eq!(
            cell(&f, &seen(b"nan"), Fidelity::Preview),
            CellValue::Text("NaN".into())
        );
        assert_eq!(
            cell(&f, &seen(b"-nan"), Fidelity::Preview),
            CellValue::Text("NaN".into())
        );
        assert_eq!(
            cell(&f, &seen(b"inf"), Fidelity::Preview),
            CellValue::Text("Infinity".into())
        );
        assert_eq!(
            cell(&f, &seen(b"-inf"), Fidelity::Preview),
            CellValue::Text("-Infinity".into())
        );
        assert_eq!(cell(&f, &seen(b"1e-7"), Fidelity::Preview), CellValue::Float(1e-7));
        assert_eq!(
            cell(&f, &seen(b"infinity!"), Fidelity::Preview),
            CellValue::Text("infinity!".into())
        );
        let d = parse_type("Decimal(38, 10)");
        assert_eq!(
            cell(
                &d,
                &seen(b"-1234567890123456789012345678.0123456789"),
                Fidelity::Preview
            ),
            CellValue::Decimal("-1234567890123456789012345678.0123456789".into())
        );
        assert_eq!(
            cell(&d, &seen(b"12"), Fidelity::Preview),
            CellValue::Decimal("12".into())
        );
        assert_eq!(cell(&d, &seen(b"1."), Fidelity::Preview), CellValue::Text("1.".into()));
        let b = parse_type("Bool");
        assert_eq!(cell(&b, &seen(b"true"), Fidelity::Preview), CellValue::Bool(true));
        assert_eq!(cell(&b, &seen(b"false"), Fidelity::Preview), CellValue::Bool(false));
        assert_eq!(cell(&b, &seen(b"1"), Fidelity::Preview), CellValue::Text("1".into()));
    }

    #[test]
    fn strings_fixed_strings_and_states() {
        let s = parse_type("String");
        assert_eq!(
            cell(&s, &seen(b"\xff\x00"), Fidelity::Preview),
            CellValue::Bytes {
                len: 2,
                hex_preview: "ff00".into()
            }
        );
        assert_eq!(
            cell(&s, &seen("é".as_bytes()), Fidelity::Preview),
            CellValue::Text("é".into())
        );
        let fx = parse_type("FixedString(4)");
        assert_eq!(
            cell(&fx, &seen(b"ab\0\0"), Fidelity::Preview),
            CellValue::Text("ab".into())
        );
        assert_eq!(
            cell(&fx, &seen(b"\0\0\0\0"), Fidelity::Preview),
            CellValue::Text(String::new())
        );
        assert_eq!(
            cell(&fx, &seen(b"a\0b\0"), Fidelity::Preview),
            CellValue::Bytes {
                len: 4,
                hex_preview: "61006200".into()
            }
        );
        let state = parse_type("AggregateFunction(uniq, UInt64)");
        assert_eq!(
            cell(&state, &seen(b"abc"), Fidelity::Preview),
            CellValue::Bytes {
                len: 3,
                hex_preview: "616263".into()
            }
        );
    }
}
