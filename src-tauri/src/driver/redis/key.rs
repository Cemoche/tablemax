//! Key names on the wire and logical databases as schemas (spec R3, R5).
//!
//! A Redis key is any byte string. It travels to the interface in a reversible escaped
//! form: UTF-8 text as is, `\` written `\\`, every control byte (C0 and DEL) and every
//! byte that is not part of valid UTF-8 written `\xHH` (lower-case hex), like
//! `redis-cli` shows them. [`unescape`] gives the exact bytes back.
//!
//! Logical database `n` is the schema `db<n>` (the name `INFO keyspace` uses).

use crate::error::{AppError, AppResult, ErrorKind};

/// The escaped form of `bytes` (see the module documentation).
pub fn escape(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let hex = |out: &mut String, b: u8| out.push_str(&format!("\\x{b:02x}"));
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                c if c.is_ascii_control() => hex(&mut out, c as u8),
                c => out.push(c),
            }
        }
        for &b in chunk.invalid() {
            hex(&mut out, b);
        }
    }
    out
}

/// The bytes of an escaped key; `Invalid` for an escape sequence other than `\\` and
/// `\xHH` (two hex digits), or a trailing `\`.
pub fn unescape(s: &str) -> AppResult<Vec<u8>> {
    let bad = |what: &str| {
        AppError::new(
            ErrorKind::Invalid,
            format!("invalid key escape {what}: use \\\\ or \\xHH"),
        )
    };
    let mut out = Vec::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        match chars.next() {
            Some('\\') => out.push(b'\\'),
            Some('x') => {
                let digits: String = chars.by_ref().take(2).collect();
                let valid = digits.len() == 2 && digits.chars().all(|d| d.is_ascii_hexdigit());
                if !valid {
                    return Err(bad(&format!("\"\\x{digits}\"")));
                }
                out.push(u8::from_str_radix(&digits, 16).map_err(|_| bad("\\x"))?);
            }
            Some(other) => return Err(bad(&format!("\"\\{other}\""))),
            None => return Err(bad("at the end")),
        }
    }
    Ok(out)
}

/// The database index of a schema `db<n>` (`n` a `u32` written without leading zero);
/// `Invalid` for any other name.
pub fn schema_db(schema: &str) -> AppResult<u32> {
    let invalid = || {
        AppError::new(
            ErrorKind::Invalid,
            format!("not a Redis database: {schema:?} (expected db0, db1, …)"),
        )
    };
    let digits = schema.strip_prefix("db").ok_or_else(invalid)?;
    let canonical = !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'));
    if !canonical {
        return Err(invalid());
    }
    digits.parse::<u32>().map_err(|_| invalid())
}

/// The schema of database `db`: `db<n>`.
pub fn schema_name(db: u32) -> String {
    format!("db{db}")
}

/// The `MATCH` pattern of a search as typed (spec R6): `None` for `""` (every key); a
/// text with `*`, `?` or `[` is a Redis glob, sent as is; any other text means "contains",
/// whatever the case: `*` around it, each ASCII letter as a class of its two cases
/// (`user` → `*[uU][sS][eE][rR]*`), `\` and `]` escaped. Always sent as an argument of its
/// own, never spliced into a command line.
pub fn match_pattern(search: &str) -> Option<Vec<u8>> {
    if search.is_empty() {
        return None;
    }
    if search.contains(['*', '?', '[']) {
        return Some(search.as_bytes().to_vec());
    }
    let mut out = Vec::with_capacity(search.len() * 4 + 2);
    out.push(b'*');
    for &b in search.as_bytes() {
        match b {
            b if b.is_ascii_alphabetic() => {
                out.extend_from_slice(&[b'[', b.to_ascii_lowercase(), b.to_ascii_uppercase(), b']'])
            }
            b'\\' | b']' => out.extend_from_slice(&[b'\\', b]),
            b => out.push(b),
        }
    }
    out.push(b'*');
    Some(out)
}

/// One argument the way `redis-cli` reads it back: bare when it is plain text, else in
/// double quotes with `\"`, `\\`, `\n`, `\r`, `\t`, `\a`, `\b` and `\xHH`. Lossless: the
/// console's line parser gives the same bytes back.
pub fn quote_arg(arg: &[u8]) -> String {
    let plain = |c: char| !c.is_control() && !c.is_whitespace() && !matches!(c, '"' | '\'' | '\\');
    if let Ok(text) = std::str::from_utf8(arg)
        && !text.is_empty()
        && !text.starts_with('#')
        && text.chars().all(plain)
    {
        return text.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for chunk in arg.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\u{7}' => out.push_str("\\a"),
                '\u{8}' => out.push_str("\\b"),
                c if c.is_control() => {
                    let mut buf = [0u8; 4];
                    for b in c.encode_utf8(&mut buf).bytes() {
                        out.push_str(&format!("\\x{b:02x}"));
                    }
                }
                c => out.push(c),
            }
        }
        for b in chunk.invalid() {
            out.push_str(&format!("\\x{b:02x}"));
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::RngExt;

    #[test]
    fn escape_examples() {
        assert_eq!(escape(b"a:b"), "a:b");
        assert_eq!(escape("é".as_bytes()), "é");
        assert_eq!(escape(b"\\"), "\\\\");
        assert_eq!(escape(b"\x00"), "\\x00");
        assert_eq!(escape(b"\n"), "\\x0a");
        assert_eq!(escape(b"\xff"), "\\xff");
        assert_eq!(escape(b"\x7f"), "\\x7f");
        assert_eq!(escape(b""), "");
        // A truncated multi-byte sequence is escaped byte by byte, the rest kept.
        assert_eq!(escape(b"a\xc3"), "a\\xc3");
        assert_eq!(escape(b"\x00\xff:a\\b"), "\\x00\\xff:a\\\\b");
        // The text of an escape sequence is not an escape: its backslash is doubled.
        assert_eq!(escape(b"\\x41"), "\\\\x41");
    }

    #[test]
    fn escape_round_trips_any_bytes() {
        let pieces: [&[u8]; 8] = [
            "é".as_bytes(),
            "日本".as_bytes(),
            b"\\",
            b"\\x41",
            b":",
            b"\x00",
            b"\xff",
            "\u{80}".as_bytes(),
        ];
        let mut rng = rand::rng();
        for _ in 0..10_000 {
            let mut bytes = Vec::new();
            for _ in 0..rng.random_range(0..24) {
                if rng.random_range(0..2) == 0 {
                    bytes.push(rng.random_range(0..=255u8));
                } else {
                    bytes.extend_from_slice(pieces[rng.random_range(0..pieces.len())]);
                }
            }
            let escaped = escape(&bytes);
            assert!(
                !escaped.chars().any(|c| c.is_ascii_control()),
                "{escaped:?}"
            );
            assert_eq!(unescape(&escaped).unwrap(), bytes, "{escaped:?}");
        }
    }

    #[test]
    fn unescape_rejects_bad_sequences() {
        for bad in ["\\q", "\\x4", "a\\", "\\x4g", "\\x", "\\n"] {
            let err = unescape(bad).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Invalid, "{bad:?}");
        }
        assert_eq!(unescape("\\xFF\\x0A").unwrap(), b"\xff\n");
        assert_eq!(unescape("é").unwrap(), "é".as_bytes());
    }

    #[test]
    fn schema_names() {
        assert_eq!(schema_db("db0").unwrap(), 0);
        assert_eq!(schema_db("db15").unwrap(), 15);
        assert_eq!(schema_db("db123").unwrap(), 123);
        assert_eq!(schema_db("db4294967295").unwrap(), u32::MAX);
        for bad in [
            "db",
            "db01",
            "3",
            "DB3",
            "db-1",
            "db+1",
            "db 1",
            "db4294967296",
            "",
        ] {
            let err = schema_db(bad).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Invalid, "{bad:?}");
        }
        assert_eq!(schema_name(0), "db0");
        assert_eq!(schema_name(42), "db42");
        assert_eq!(schema_db(&schema_name(u32::MAX)).unwrap(), u32::MAX);
    }

    fn pattern(search: &str) -> Option<String> {
        match_pattern(search).map(|p| String::from_utf8(p).unwrap())
    }

    #[test]
    fn contains_pattern_is_case_insensitive_and_escaped() {
        assert_eq!(pattern("user").as_deref(), Some("*[uU][sS][eE][rR]*"));
        assert_eq!(pattern("a\\b").as_deref(), Some("*[aA]\\\\[bB]*"));
        assert_eq!(pattern("x]:1").as_deref(), Some("*[xX]\\]:1*"));
        assert_eq!(pattern("é").as_deref(), Some("*é*"));
        for glob in ["a*b", "x?", "[ab]", "user:*"] {
            assert_eq!(pattern(glob).as_deref(), Some(glob), "{glob}");
        }
        assert_eq!(pattern(""), None);
    }

    #[test]
    fn quote_arg_cases() {
        assert_eq!(quote_arg(b"abc"), "abc");
        assert_eq!(quote_arg(b"a b"), "\"a b\"");
        assert_eq!(quote_arg(b"\""), "\"\\\"\"");
        assert_eq!(quote_arg(b"\\"), "\"\\\\\"");
        assert_eq!(quote_arg(b"\x00"), "\"\\x00\"");
        assert_eq!(quote_arg("é".as_bytes()), "é");
        assert_eq!(quote_arg(b""), "\"\"");
        assert_eq!(quote_arg(b"a\nb\xff"), "\"a\\nb\\xff\"");
        assert_eq!(quote_arg(b"#c"), "\"#c\"");
    }

    /// The console's parser reads a quoted argument back to the same bytes.
    #[test]
    fn quote_arg_round_trips_through_the_console_parser() {
        let mut rng = rand::rng();
        for _ in 0..2_000 {
            let bytes: Vec<u8> = (0..rng.random_range(0..16))
                .map(|_| rng.random_range(0..=255u8))
                .collect();
            let line = format!("UNLINK {}", quote_arg(&bytes));
            let args = super::super::command::parse_line(&line).unwrap();
            assert_eq!(args, Some(vec![b"UNLINK".to_vec(), bytes]), "{line:?}");
        }
    }
}
