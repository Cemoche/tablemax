//! SQL Server values as cells (spec decisions 13 and 14), never through a lossy step:
//!
//! - `bit` → `Bool`; `tinyint` … `bigint` → `Int` (`BigInt` past 2^53); `decimal` /
//!   `numeric` → `Decimal`, the exact digits at the column's scale; `real` → `Float` from its
//!   shortest text (`0.1`, not `0.100000001…`), `float` → `Float`;
//! - `money` / `smallmoney` (told by the column's type: tiberius decodes them as `f64`) →
//!   `Decimal` with 4 decimals. Exact below ±2^39 ≈ ±5.4976·10¹¹, where an f64 still tells
//!   one ten-thousandth from the next; past it the last digit may differ
//!   (`549755813888.0003` reads `549755813888.0002`; spec decision 14). A `money` inside a `sql_variant` has no money
//!   column to tell it: it is a `Float`;
//! - character types, `text`, `ntext` and `xml` → `Text`, cut to `LongText` like every
//!   engine unless `full`; `uniqueidentifier` → its text in upper case, as SQL Server
//!   prints it;
//! - `date`, `time`, `datetime`, `datetime2`, `smalldatetime`, `datetimeoffset` →
//!   `Temporal` in SQL Server's own form: `2024-01-31 10:00:00.123` for `datetime`, the
//!   scale of the value for `datetime2` and `time`, ` +01:00` for `datetimeoffset` (the
//!   local time of its offset), computed from the wire values (no time zone, no rounding
//!   beyond what the server sends);
//! - `binary`, `varbinary`, `image`, `rowversion` and CLR types (`geography`,
//!   `hierarchyid`…, raw serialized bytes) → `Bytes` (a preview, as for every engine);
//! - `sql_variant` → what its value is (tiberius decodes the inner type).

use tiberius::numeric::Numeric;
use tiberius::time::{Date, DateTime, DateTime2, DateTimeOffset, SmallDateTime, Time};
use tiberius::{Column, ColumnData, ColumnType};

use crate::driver::ColumnMeta;
use crate::value::{
    CellValue, bytes_value, decimal_cell, float_value, int_value, text_cell,
};

/// Days from 0001-01-01 (`date`, `datetime2`) to 1970-01-01.
const DAYS_0001_TO_1970: i64 = 719_162;
/// Days from 1900-01-01 (`datetime`, `smalldatetime`) to 1970-01-01.
const DAYS_1900_TO_1970: i64 = 25_567;

/// A result column for the frontend: its name and SQL Server type name.
pub(crate) fn column_meta(column: &Column) -> ColumnMeta {
    ColumnMeta {
        name: column.name().to_owned(),
        type_name: type_name(column.column_type()).to_owned(),
    }
}

/// The type name of a column as the wire tells it (nullable `smalldatetime` and
/// `smallmoney` columns travel as `datetime` and `money`).
pub(crate) fn type_name(t: ColumnType) -> &'static str {
    match t {
        ColumnType::Null => "null",
        ColumnType::Bit | ColumnType::Bitn => "bit",
        ColumnType::Int1 => "tinyint",
        ColumnType::Int2 => "smallint",
        ColumnType::Int4 | ColumnType::Intn => "int",
        ColumnType::Int8 => "bigint",
        ColumnType::Datetime4 => "smalldatetime",
        ColumnType::Float4 => "real",
        ColumnType::Float8 | ColumnType::Floatn => "float",
        ColumnType::Money => "money",
        ColumnType::Money4 => "smallmoney",
        ColumnType::Datetime | ColumnType::Datetimen => "datetime",
        ColumnType::Guid => "uniqueidentifier",
        ColumnType::Decimaln => "decimal",
        ColumnType::Numericn => "numeric",
        ColumnType::Daten => "date",
        ColumnType::Timen => "time",
        ColumnType::Datetime2 => "datetime2",
        ColumnType::DatetimeOffsetn => "datetimeoffset",
        ColumnType::BigVarBin => "varbinary",
        ColumnType::BigVarChar => "varchar",
        ColumnType::BigBinary => "binary",
        ColumnType::BigChar => "char",
        ColumnType::NVarchar => "nvarchar",
        ColumnType::NChar => "nchar",
        ColumnType::Xml => "xml",
        ColumnType::Udt => "udt",
        ColumnType::Text => "text",
        ColumnType::Image => "image",
        ColumnType::NText => "ntext",
        ColumnType::SSVariant => "sql_variant",
    }
}

/// One value of `column` as a cell; `full`: text whole (a value loaded for editing).
pub(crate) fn cell(column: &Column, data: ColumnData<'_>, full: bool) -> CellValue {
    match data {
        ColumnData::U8(Some(v)) => int_value(i64::from(v)),
        ColumnData::I16(Some(v)) => int_value(i64::from(v)),
        ColumnData::I32(Some(v)) => int_value(i64::from(v)),
        ColumnData::I64(Some(v)) => int_value(v),
        ColumnData::F32(Some(v)) => float_value(real(v)),
        ColumnData::F64(Some(v)) if is_money(column.column_type()) => {
            decimal_cell(money_text(v), full)
        }
        ColumnData::F64(Some(v)) => float_value(v),
        ColumnData::Bit(Some(v)) => CellValue::Bool(v),
        ColumnData::String(Some(s)) => text_cell(s.into_owned(), full),
        ColumnData::Guid(Some(g)) => CellValue::Text(g.to_string().to_uppercase()),
        ColumnData::Binary(Some(b)) => bytes_value(&b),
        ColumnData::Numeric(Some(n)) => decimal_cell(numeric_text(n), full),
        ColumnData::Xml(Some(x)) => text_cell(x.to_string(), full),
        ColumnData::DateTime(Some(d)) => CellValue::Temporal(datetime_text(d)),
        ColumnData::SmallDateTime(Some(d)) => CellValue::Temporal(smalldatetime_text(d)),
        ColumnData::Time(Some(t)) => CellValue::Temporal(time_text(t.increments(), t.scale())),
        ColumnData::Date(Some(d)) => CellValue::Temporal(date_text(d)),
        ColumnData::DateTime2(Some(d)) => CellValue::Temporal(datetime2_text(d)),
        ColumnData::DateTimeOffset(Some(d)) => CellValue::Temporal(datetimeoffset_text(d)),
        _ => CellValue::Null,
    }
}

fn is_money(t: ColumnType) -> bool {
    matches!(t, ColumnType::Money | ColumnType::Money4)
}

/// A `real` as the `f64` of its shortest text, the digits SQL Server shows.
fn real(v: f32) -> f64 {
    v.to_string().parse().unwrap_or(f64::from(v))
}

/// A money value (ten-thousandths, decoded as `f64`) with its 4 decimals.
fn money_text(v: f64) -> String {
    // `Display` gives the shortest text that reads back as `v`: the decimal digits the
    // server sent while they fit in an f64. Never an exponent.
    let shortest = v.to_string();
    match shortest.split_once('.') {
        None => format!("{shortest}.0000"),
        Some((whole, frac)) if frac.len() <= 4 => format!("{whole}.{frac:0<4}"),
        Some(_) => format!("{v:.4}"),
    }
}

/// The exact digits of a `decimal` / `numeric` at its scale (`numeric(10,0)` has none
/// after the point).
fn numeric_text(n: Numeric) -> String {
    let value = n.value();
    let scale = usize::from(n.scale());
    let sign = if value < 0 { "-" } else { "" };
    let digits = value.unsigned_abs().to_string();
    if scale == 0 {
        return format!("{sign}{digits}");
    }
    let padded = format!("{digits:0>width$}", width = scale + 1);
    let (whole, frac) = padded.split_at(padded.len() - scale);
    format!("{sign}{whole}.{frac}")
}

/// Year, month and day of `days` since 1970-01-01 (proleptic Gregorian calendar).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn day_text(days_since_1970: i64) -> String {
    let (y, m, d) = civil(days_since_1970);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `hh:mm:ss` and `scale` decimals of `increments` of 10^-scale s since midnight.
fn time_text(increments: u64, scale: u8) -> String {
    let unit = 10u64.pow(u32::from(scale));
    let secs = increments / unit;
    let frac = increments % unit;
    let clock = format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
    if scale == 0 {
        clock
    } else {
        format!("{clock}.{frac:0w$}", w = usize::from(scale))
    }
}

fn date_text(d: Date) -> String {
    day_text(i64::from(d.days()) - DAYS_0001_TO_1970)
}

/// `datetime`: 1/300 s ticks, shown to the nearest millisecond as SQL Server does
/// (`.003`, `.007`).
fn datetime_text(d: DateTime) -> String {
    let ms = (u64::from(d.seconds_fragments()) * 10 + 1) / 3;
    format!(
        "{} {}",
        day_text(i64::from(d.days()) - DAYS_1900_TO_1970),
        time_text(ms, 3)
    )
}

/// `smalldatetime`: minutes, seconds always `00`.
fn smalldatetime_text(d: SmallDateTime) -> String {
    format!(
        "{} {}",
        day_text(i64::from(d.days()) - DAYS_1900_TO_1970),
        time_text(u64::from(d.seconds_fragments()) * 60, 0)
    )
}

fn datetime2_text(d: DateTime2) -> String {
    let t: Time = d.time();
    format!("{} {}", date_text(d.date()), time_text(t.increments(), t.scale()))
}

/// `datetimeoffset`: the wire holds UTC; SQL Server shows the local time of the offset.
fn datetimeoffset_text(d: DateTimeOffset) -> String {
    let dt = d.datetime2();
    let t = dt.time();
    let unit = i128::from(10u64.pow(u32::from(t.scale())));
    let per_day = 86_400 * unit;
    let offset = i128::from(d.offset());
    let local = i128::from(dt.date().days()) * per_day
        + i128::from(t.increments())
        + offset * 60 * unit;
    let days = local.div_euclid(per_day);
    let rest = local.rem_euclid(per_day);
    let sign = if offset < 0 { '-' } else { '+' };
    let abs = offset.abs();
    format!(
        "{} {} {sign}{:02}:{:02}",
        day_text(days as i64 - DAYS_0001_TO_1970),
        time_text(rest as u64, t.scale()),
        abs / 60,
        abs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::{JS_MAX_SAFE_INTEGER, TEXT_PREVIEW_CHARS};
    use std::borrow::Cow;
    use tiberius::Uuid;
    use tiberius::xml::XmlData;

    fn col(t: ColumnType) -> Column {
        Column::new("c".into(), t)
    }

    fn of(t: ColumnType, data: ColumnData<'_>) -> CellValue {
        cell(&col(t), data, false)
    }

    /// `date` days of `y-m-d` (days since 0001-01-01), computed independently by counting.
    fn days_0001(y: i64, m: i64, d: i64) -> u32 {
        let leap = |y: i64| (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let mut n = 0;
        for year in 1..y {
            n += if leap(year) { 366 } else { 365 };
        }
        let months = [31, if leap(y) { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        n += months[..(m - 1) as usize].iter().sum::<i64>();
        (n + d - 1) as u32
    }

    #[test]
    fn integers_bits_and_floats() {
        assert_eq!(of(ColumnType::Int1, ColumnData::U8(Some(255))), CellValue::Int(255));
        assert_eq!(of(ColumnType::Int2, ColumnData::I16(Some(-3))), CellValue::Int(-3));
        assert_eq!(of(ColumnType::Int4, ColumnData::I32(Some(i32::MIN))), CellValue::Int(-2_147_483_648));
        assert_eq!(
            of(ColumnType::Int8, ColumnData::I64(Some(i64::MAX))),
            CellValue::BigInt("9223372036854775807".into())
        );
        assert_eq!(
            of(ColumnType::Int8, ColumnData::I64(Some(JS_MAX_SAFE_INTEGER as i64))),
            CellValue::Int(JS_MAX_SAFE_INTEGER as i64)
        );
        assert_eq!(of(ColumnType::Bitn, ColumnData::Bit(Some(true))), CellValue::Bool(true));
        assert_eq!(of(ColumnType::Float4, ColumnData::F32(Some(0.1))), CellValue::Float(0.1));
        assert_eq!(of(ColumnType::Float8, ColumnData::F64(Some(1.5e300))), CellValue::Float(1.5e300));
        for null in [
            ColumnData::I32(None),
            ColumnData::String(None),
            ColumnData::Numeric(None),
            ColumnData::DateTimeOffset(None),
            ColumnData::Binary(None),
        ] {
            assert_eq!(of(ColumnType::Int4, null), CellValue::Null);
        }
    }

    #[test]
    fn decimals_keep_every_digit() {
        let n = |v: i128, s: u8| of(ColumnType::Decimaln, ColumnData::Numeric(Some(Numeric::new_with_scale(v, s))));
        assert_eq!(n(12345, 2), CellValue::Decimal("123.45".into()));
        assert_eq!(n(-5, 3), CellValue::Decimal("-0.005".into()));
        assert_eq!(n(123, 0), CellValue::Decimal("123".into()));
        assert_eq!(n(0, 4), CellValue::Decimal("0.0000".into()));
        // decimal(38, 0) at its largest: 38 nines.
        let max = 10i128.pow(38) - 1;
        assert_eq!(n(max, 0), CellValue::Decimal("9".repeat(38)));
        assert_eq!(n(-max, 38), CellValue::Decimal(format!("-0.{}", "9".repeat(38))));
    }

    #[test]
    fn money_is_a_decimal_with_four_places() {
        let money = |t, v: f64| of(t, ColumnData::F64(Some(v)));
        assert_eq!(money(ColumnType::Money, 12.5), CellValue::Decimal("12.5000".into()));
        assert_eq!(money(ColumnType::Money, -0.0001), CellValue::Decimal("-0.0001".into()));
        assert_eq!(money(ColumnType::Money4, 214748.3647), CellValue::Decimal("214748.3647".into()));
        assert_eq!(money(ColumnType::Money, 3.0), CellValue::Decimal("3.0000".into()));
        // Money as tiberius decodes it: two 32-bit words, (high << 32 + low) / 1e4.
        let wire = |units: i64| ((units >> 32) << 32) as f64 + (units & 0xFFFF_FFFF) as f64;
        let decoded = |units: i64| money(ColumnType::Money, wire(units) / 1e4);
        // Past 2^39 a value may still read back (this one does, `tests/sqlserver_exec.rs`)…
        assert_eq!(decoded(9_223_372_036_854_775), CellValue::Decimal("922337203685.4775".into()));
        // The largest money is past what an f64 holds: its last digits differ (decision 14).
        let CellValue::Decimal(max) = decoded(i64::MAX) else { panic!() };
        assert!(max.starts_with("922337203685477."), "{max}");
        // Every amount below 2^39 reads back exactly…
        for units in [1i64, 7, 99_999, 123_456_789, (1 << 39) * 10_000 - 1] {
            let v = units as f64 / 1e4;
            let CellValue::Decimal(text) = money(ColumnType::Money, v) else { panic!() };
            assert_eq!(text.replace('.', "").trim_start_matches('0'), units.to_string(), "{units}");
        }
        // …and not past it: two ten-thousandths share an f64 there.
        assert_eq!(
            decoded(5_497_558_138_880_003),
            CellValue::Decimal("549755813888.0002".into())
        );
        // A float column is not money.
        assert_eq!(money(ColumnType::Float8, 12.5), CellValue::Float(12.5));
    }

    #[test]
    fn text_guid_xml_and_bytes() {
        let long = "é".repeat(20_000);
        let cut = of(ColumnType::NVarchar, ColumnData::String(Some(Cow::Owned(long.clone()))));
        assert!(matches!(cut, CellValue::LongText { len: 20_000, ref preview } if preview.chars().count() == TEXT_PREVIEW_CHARS));
        let whole = cell(&col(ColumnType::NVarchar), ColumnData::String(Some(Cow::Owned(long.clone()))), true);
        assert_eq!(whole, CellValue::Text(long));
        let guid = Uuid::parse_str("6f9619ff-8b86-d011-b42d-00c04fc964ff").unwrap();
        assert_eq!(
            of(ColumnType::Guid, ColumnData::Guid(Some(guid))),
            CellValue::Text("6F9619FF-8B86-D011-B42D-00C04FC964FF".into())
        );
        assert_eq!(
            of(ColumnType::Xml, ColumnData::Xml(Some(Cow::Owned(XmlData::new("<a>1</a>"))))),
            CellValue::Text("<a>1</a>".into())
        );
        assert_eq!(
            of(ColumnType::Udt, ColumnData::Binary(Some(Cow::Borrowed(&[0xE6, 0x10][..])))),
            CellValue::Bytes { len: 2, hex_preview: "e610".into() }
        );
        let big = vec![0xAB; 1000];
        let CellValue::Bytes { len, hex_preview } =
            cell(&col(ColumnType::BigVarBin), ColumnData::Binary(Some(Cow::Owned(big))), true)
        else {
            panic!()
        };
        assert_eq!((len, hex_preview.len()), (1000, 128));
    }

    #[test]
    fn dates_and_times_in_sql_server_form() {
        let t = |d| match d {
            CellValue::Temporal(s) => s,
            other => panic!("{other:?}"),
        };
        let jan31 = days_0001(2024, 1, 31);
        assert_eq!(t(of(ColumnType::Daten, ColumnData::Date(Some(Date::new(jan31))))), "2024-01-31");
        assert_eq!(t(of(ColumnType::Daten, ColumnData::Date(Some(Date::new(0))))), "0001-01-01");
        assert_eq!(
            t(of(ColumnType::Daten, ColumnData::Date(Some(Date::new(days_0001(9999, 12, 31)))))),
            "9999-12-31"
        );
        assert_eq!(t(of(ColumnType::Daten, ColumnData::Date(Some(Date::new(days_0001(2000, 2, 29)))))), "2000-02-29");
        // datetime: days since 1900, 1/300 s; .123 is stored as .123 (37 ticks = 123.33 ms).
        let since_1900 = (days_0001(2024, 1, 31) - days_0001(1900, 1, 1)) as i32;
        let ticks = (10 * 3600) * 300 + 37;
        assert_eq!(
            t(of(ColumnType::Datetimen, ColumnData::DateTime(Some(DateTime::new(since_1900, ticks))))),
            "2024-01-31 10:00:00.123"
        );
        assert_eq!(t(of(ColumnType::Datetimen, ColumnData::DateTime(Some(DateTime::new(0, 2))))), "1900-01-01 00:00:00.007");
        assert_eq!(
            t(of(ColumnType::Datetimen, ColumnData::DateTime(Some(DateTime::new(-53_690, 25_919_999))))),
            "1753-01-01 23:59:59.997"
        );
        assert_eq!(
            t(of(ColumnType::Datetime4, ColumnData::SmallDateTime(Some(SmallDateTime::new(since_1900 as u16, 61))))),
            "2024-01-31 01:01:00"
        );
        let time = Time::new(36_000 * 10_000_000 + 1_234_567, 7);
        assert_eq!(t(of(ColumnType::Timen, ColumnData::Time(Some(time)))), "10:00:00.1234567");
        assert_eq!(t(of(ColumnType::Timen, ColumnData::Time(Some(Time::new(86_399, 0))))), "23:59:59");
        assert_eq!(t(of(ColumnType::Timen, ColumnData::Time(Some(Time::new(5, 3))))), "00:00:00.005");
        let dt2 = DateTime2::new(Date::new(jan31), Time::new(36_000 * 100 + 12, 2));
        assert_eq!(t(of(ColumnType::Datetime2, ColumnData::DateTime2(Some(dt2)))), "2024-01-31 10:00:00.12");
        // 2024-01-31 23:30 UTC at +01:00 is 2024-02-01 00:30 local.
        let utc = DateTime2::new(Date::new(jan31), Time::new(23 * 3600 + 1800, 0));
        assert_eq!(
            t(of(ColumnType::DatetimeOffsetn, ColumnData::DateTimeOffset(Some(DateTimeOffset::new(utc, 60))))),
            "2024-02-01 00:30:00 +01:00"
        );
        let utc = DateTime2::new(Date::new(jan31), Time::new(3600 * 1000, 3));
        assert_eq!(
            t(of(ColumnType::DatetimeOffsetn, ColumnData::DateTimeOffset(Some(DateTimeOffset::new(utc, -330))))),
            "2024-01-30 19:30:00.000 -05:30"
        );
    }

    #[test]
    fn type_names() {
        assert_eq!(column_meta(&Column::new("m".into(), ColumnType::Money)).type_name, "money");
        assert_eq!(type_name(ColumnType::SSVariant), "sql_variant");
        assert_eq!(type_name(ColumnType::DatetimeOffsetn), "datetimeoffset");
        assert_eq!(column_meta(&col(ColumnType::NVarchar)).name, "c");
    }
}
