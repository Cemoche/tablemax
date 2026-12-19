//! Column types proposed for a new table (plan `2026-12-08-tablemax-import-export-01.md`,
//! Task 13; spec decision 11): each field's kind read from the first
//! [`INFER_RECORDS`] records, then the type of that kind in the workspace's dialect.
//!
//! A kind is only proposed when every value of the field would reach a column of that type
//! **unchanged** (the value rules of `import.rs` still apply to whatever type the user ends
//! up choosing):
//! - integers are written `-?(0|[1-9][0-9]*)`: a leading zero (`007`) or a `+` would be lost,
//!   so such a field stays text;
//! - decimals `-?(0|[1-9][0-9]*)\.[0-9]+` (no exponent): PostgreSQL `numeric` without a
//!   modifier keeps each value's scale, MySQL / MariaDB get `DECIMAL(p,s)` wide enough for
//!   every value (beyond `DECIMAL(65,30)`: text), SQLite `NUMERIC` only up to 15 significant
//!   digits (it goes through a float), else text;
//! - dates `YYYY-MM-DD` (month 01–12, day 01–31, year from 0001); timestamps
//!   `YYYY-MM-DD[ T]HH:MM:SS[.f]` with at most 6 fractional digits (what PostgreSQL and
//!   MySQL / MariaDB keep); a field mixing dates and timestamps is text (a date would gain a
//!   time);
//! - anything else, or a field with no value but NULLs, is text.

use crate::driver::Dialect;

/// Records the proposal is read from.
pub const INFER_RECORDS: usize = 1_000;
/// Bytes of the file read for the proposal at most (a record can be large).
pub const INFER_INPUT_BYTES: u64 = 16 * 1024 * 1024;
/// MySQL / MariaDB `DECIMAL` bounds.
const MYSQL_MAX_PRECISION: u32 = 65;
const MYSQL_MAX_SCALE: u32 = 30;
/// SQLite keeps a NUMERIC value exactly up to this many significant digits.
const SQLITE_MAX_DIGITS: u32 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InferredKind {
    Integer,
    BigInt,
    /// `precision` digits in all, `scale` of them after the point.
    Decimal { precision: u32, scale: u32 },
    Date,
    Timestamp { fraction: bool },
    Text,
}

/// What one field has shown so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seen {
    Nothing,
    Integer { big: bool, digits: u32 },
    /// Digits before the point (max), after it (max).
    Decimal { int: u32, scale: u32 },
    Date,
    Timestamp { fraction: bool },
    Text,
}

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `-?(0|[1-9][0-9]*)`: its digits.
fn canonical_int(s: &str) -> Option<&str> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    (all_digits(digits) && (digits == "0" || !digits.starts_with('0'))).then_some(digits)
}

fn number(s: &str, len: usize, min: u32, max: u32) -> Option<u32> {
    if s.len() != len || !all_digits(s) {
        return None;
    }
    let n: u32 = s.parse().ok()?;
    (min..=max).contains(&n).then_some(n)
}

fn is_date(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 3
        && number(parts[0], 4, 1, 9999).is_some()
        && number(parts[1], 2, 1, 12).is_some()
        && number(parts[2], 2, 1, 31).is_some()
}

/// `HH:MM:SS[.f]` (at most 6 fractional digits): whether it has a fraction.
fn time_fraction(s: &str) -> Option<bool> {
    let (hms, frac) = match s.split_once('.') {
        Some((hms, frac)) => (hms, Some(frac)),
        None => (s, None),
    };
    let parts: Vec<&str> = hms.split(':').collect();
    let ok = parts.len() == 3
        && number(parts[0], 2, 0, 23).is_some()
        && number(parts[1], 2, 0, 59).is_some()
        && number(parts[2], 2, 0, 59).is_some();
    if !ok {
        return None;
    }
    match frac {
        None => Some(false),
        Some(f) if all_digits(f) && f.len() <= 6 => Some(true),
        Some(_) => None,
    }
}

fn kind_of(value: &str) -> Seen {
    if let Some(digits) = canonical_int(value) {
        let big = value.parse::<i32>().is_err();
        return match value.parse::<i64>() {
            Ok(_) => Seen::Integer {
                big,
                digits: digits.len() as u32,
            },
            // Beyond 64 bits: a decimal of scale 0.
            Err(_) => Seen::Decimal {
                int: digits.len() as u32,
                scale: 0,
            },
        };
    }
    if let Some((int, frac)) = value.split_once('.')
        && let Some(digits) = canonical_int(int)
        && all_digits(frac)
    {
        return Seen::Decimal {
            int: digits.len() as u32,
            scale: frac.len() as u32,
        };
    }
    if value.len() == 10 && is_date(value) {
        return Seen::Date;
    }
    if value.len() > 11 {
        let (date, time) = value.split_at(10);
        if is_date(date)
            && let Some(rest) = time.strip_prefix([' ', 'T'])
            && let Some(fraction) = time_fraction(rest)
        {
            return Seen::Timestamp { fraction };
        }
    }
    Seen::Text
}

fn merge(a: Seen, b: Seen) -> Seen {
    use Seen::*;
    match (a, b) {
        (Nothing, x) | (x, Nothing) => x,
        (Text, _) | (_, Text) => Text,
        (Integer { big: b1, digits: d1 }, Integer { big: b2, digits: d2 }) => Integer {
            big: b1 || b2,
            digits: d1.max(d2),
        },
        (Integer { digits, .. }, Decimal { int, scale })
        | (Decimal { int, scale }, Integer { digits, .. }) => Decimal {
            int: int.max(digits),
            scale,
        },
        (Decimal { int: i1, scale: s1 }, Decimal { int: i2, scale: s2 }) => Decimal {
            int: i1.max(i2),
            scale: s1.max(s2),
        },
        (Date, Date) => Date,
        (Timestamp { fraction: f1 }, Timestamp { fraction: f2 }) => Timestamp {
            fraction: f1 || f2,
        },
        _ => Text,
    }
}

/// The kinds of a file's fields, record by record (memory: one small state per field).
#[derive(Debug, Clone)]
pub struct KindReader {
    seen: Vec<Seen>,
    nulls: Vec<String>,
}

impl KindReader {
    /// `fields` fields; a value equal to one of `nulls` is ignored (it will be NULL).
    pub fn new(fields: usize, nulls: &[&str]) -> Self {
        KindReader {
            seen: vec![Seen::Nothing; fields],
            nulls: nulls.iter().map(|n| n.to_string()).collect(),
        }
    }

    /// One record (fields beyond the header are ignored).
    pub fn push(&mut self, record: &[String]) {
        for (seen, value) in self.seen.iter_mut().zip(record) {
            if *seen == Seen::Text || self.nulls.iter().any(|n| n == value) {
                continue;
            }
            *seen = merge(*seen, kind_of(value));
        }
    }

    pub fn kinds(&self) -> Vec<InferredKind> {
        self.seen
            .iter()
            .map(|s| match *s {
                Seen::Nothing | Seen::Text => InferredKind::Text,
                Seen::Integer { big: false, .. } => InferredKind::Integer,
                Seen::Integer { big: true, .. } => InferredKind::BigInt,
                Seen::Decimal { int, scale } => InferredKind::Decimal {
                    precision: int.max(1) + scale,
                    scale,
                },
                Seen::Date => InferredKind::Date,
                Seen::Timestamp { fraction } => InferredKind::Timestamp { fraction },
            })
            .collect()
    }
}

/// The kind of each field of `rows` (the first [`INFER_RECORDS`]; values equal to
/// `null_text` ignored). The number of fields is the first row's.
pub fn infer_kinds(rows: &[Vec<String>], null_text: &str) -> Vec<InferredKind> {
    let fields = rows.first().map_or(0, Vec::len);
    let mut reader = KindReader::new(fields, &[null_text]);
    for row in rows.iter().take(INFER_RECORDS) {
        reader.push(row);
    }
    reader.kinds()
}

/// The text type of `d`.
pub fn text_type(d: Dialect) -> &'static str {
    match d {
        Dialect::MySql => "LONGTEXT",
        Dialect::Sqlite => "TEXT",
        _ => "text",
    }
}

/// The column type proposed for `k` in `d` (spec decision 11).
pub fn type_sql(d: Dialect, k: &InferredKind) -> String {
    use InferredKind::*;
    let s = match (d, k) {
        (Dialect::MySql, Integer) => "INT",
        (Dialect::MySql, BigInt) => "BIGINT",
        (Dialect::MySql, Decimal { precision, scale }) => {
            return if *precision <= MYSQL_MAX_PRECISION && *scale <= MYSQL_MAX_SCALE {
                format!("DECIMAL({precision},{scale})")
            } else {
                text_type(d).to_string()
            };
        }
        (Dialect::MySql, Date) => "DATE",
        (Dialect::MySql, Timestamp { fraction: false }) => "DATETIME",
        (Dialect::MySql, Timestamp { fraction: true }) => "DATETIME(6)",
        (Dialect::Sqlite, Integer | BigInt) => "INTEGER",
        (Dialect::Sqlite, Decimal { precision, .. }) if *precision <= SQLITE_MAX_DIGITS => {
            "NUMERIC"
        }
        // SQLite has no date type: text keeps them as written.
        (Dialect::Sqlite, _) => "TEXT",
        (_, Integer) => "integer",
        (_, BigInt) => "bigint",
        (_, Decimal { .. }) => "numeric",
        (_, Date) => "date",
        (_, Timestamp { .. }) => "timestamp",
        (_, Text) => return text_type(d).to_string(),
    };
    s.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use InferredKind::*;

    fn rows(cols: &[&[&str]]) -> Vec<Vec<String>> {
        let n = cols[0].len();
        (0..n)
            .map(|r| cols.iter().map(|c| c[r].to_string()).collect())
            .collect()
    }

    #[test]
    fn infer_kinds_integers_decimals_dates_timestamps() {
        let r = rows(&[
            &["1", "-20", "0"],
            &["1", "3000000000", "\\N"],
            &["1.5", "-12.25", "7"],
            &["2024-02-29", "1999-12-31", "\\N"],
            &["2024-01-01 10:00:00", "2024-01-01T23:59:59", "\\N"],
            &["2024-01-01 10:00:00.123456", "2024-01-01 10:00:00", "\\N"],
            &["99999999999999999999", "1", "\\N"],
        ]);
        assert_eq!(
            infer_kinds(&r, "\\N"),
            [
                Integer,
                BigInt,
                Decimal { precision: 4, scale: 2 },
                Date,
                Timestamp { fraction: false },
                Timestamp { fraction: true },
                Decimal { precision: 20, scale: 0 },
            ]
        );
    }

    #[test]
    fn infer_mixed_or_null_is_text() {
        let r = rows(&[
            &["1", "a"],
            &["\\N", "\\N"],
            &["007", "1"],
            &["+5", "1"],
            &["1e3", "1"],
            &["2024-01-01", "2024-01-01 10:00:00"],
            &["2024-13-01", "2024-01-01"],
            &["2024-01-01 10:00:00.1234567", "2024-01-01 10:00:00"],
            &["2024-01-01 24:00:00", "2024-01-01 10:00:00"],
            &[" 1", "2"],
            &["1.", "2"],
            &["0000-01-01", "2024-01-01"],
            &["", ""],
        ]);
        assert!(infer_kinds(&r, "\\N").iter().all(|k| *k == Text), "{:?}", infer_kinds(&r, "\\N"));
        assert!(infer_kinds(&[], "").is_empty());
        // The NULL text is ignored, an empty field too when it is the NULL text.
        assert_eq!(infer_kinds(&rows(&[&["", "5"]]), ""), [Integer]);
        let mut reader = KindReader::new(1, &["", "NULL"]);
        reader.push(&["NULL".to_string()]);
        reader.push(&["4".to_string()]);
        assert_eq!(reader.kinds(), [Integer]);
    }

    #[test]
    fn type_sql_per_dialect() {
        let (pg, my, lite) = (Dialect::Postgres, Dialect::MySql, Dialect::Sqlite);
        let all = [
            Integer,
            BigInt,
            Decimal { precision: 12, scale: 2 },
            Date,
            Timestamp { fraction: false },
            Timestamp { fraction: true },
            Text,
        ];
        let of = |d| all.iter().map(|k| type_sql(d, k)).collect::<Vec<_>>();
        assert_eq!(of(pg), ["integer", "bigint", "numeric", "date", "timestamp", "timestamp", "text"]);
        assert_eq!(
            of(my),
            ["INT", "BIGINT", "DECIMAL(12,2)", "DATE", "DATETIME", "DATETIME(6)", "LONGTEXT"]
        );
        assert_eq!(of(lite), ["INTEGER", "INTEGER", "NUMERIC", "TEXT", "TEXT", "TEXT", "TEXT"]);
        assert_eq!(type_sql(my, &Decimal { precision: 66, scale: 0 }), "LONGTEXT");
        assert_eq!(type_sql(my, &Decimal { precision: 40, scale: 31 }), "LONGTEXT");
        assert_eq!(type_sql(my, &Decimal { precision: 65, scale: 30 }), "DECIMAL(65,30)");
        assert_eq!(type_sql(lite, &Decimal { precision: 16, scale: 2 }), "TEXT");
        assert_eq!(type_sql(lite, &Decimal { precision: 15, scale: 2 }), "NUMERIC");
    }

    /// Each proposed type passes the value rule of its own column for the values it was
    /// proposed from: nothing the import would refuse or change.
    #[test]
    fn proposed_types_keep_their_values() {
        use crate::transfer::import::{rule_refusal, value_rule};
        let values = [
            "1", "-20", "3000000000", "1.5", "-12.25", "2024-02-29", "2024-01-01 10:00:00",
            "2024-01-01 10:00:00.123456", "99999999999999999999",
        ];
        for d in [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite] {
            for v in values {
                let k = infer_kinds(&[vec![v.to_string()]], "")[0];
                let ty = type_sql(d, &k);
                assert_eq!(rule_refusal(&value_rule(d, &ty), v), None, "{d:?} {v} {ty}");
            }
        }
    }
}
