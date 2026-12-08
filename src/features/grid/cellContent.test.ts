import { expect, test } from "vitest";
import type { CellValue } from "../../lib/types";
import { cellContent } from "./cellContent";

test("NULL and empty string are displayed differently", () => {
  const n = cellContent({ t: "null" });
  const e = cellContent({ t: "text", v: "" });
  expect(n).toMatchObject({ kind: "null", display: "NULL" });
  expect(e.display).toBe("EMPTY");
  expect(e.copyText).toBe("");
  expect(n.display).not.toBe(e.display);
});

test("absent_cell_is_blank_not_null: a missing document field shows nothing, unlike NULL", () => {
  const a = cellContent({ t: "absent" });
  expect(a).toEqual({ kind: "absent", display: "", copyText: "", placeholder: false });
  expect(a.kind).not.toBe(cellContent({ t: "null" }).kind);
  expect(a.display).not.toBe(cellContent({ t: "text", v: "" }).display);
});

test("placeholders_uppercase_dim: NULL, EMPTY and DEFAULT are upper-case placeholders, values are not", () => {
  expect(cellContent({ t: "null" })).toMatchObject({ display: "NULL", placeholder: true });
  expect(cellContent({ t: "text", v: "" })).toMatchObject({ display: "EMPTY", placeholder: true, kind: "text" });
  expect(cellContent("default")).toMatchObject({ display: "DEFAULT", placeholder: true, copyText: "" });
  // The text "NULL" typed in a cell is a value, drawn like any other.
  expect(cellContent({ t: "text", v: "NULL" })).toMatchObject({ display: "NULL", placeholder: false });
  expect(cellContent({ t: "int", v: 0 }).placeholder).toBe(false);
});

test("bigInt and decimal keep exact digits", () => {
  expect(cellContent({ t: "bigInt", v: "18446744073709551615" }).display).toBe("18446744073709551615");
  const d = cellContent({ t: "decimal", v: "12345678901234567890.123456789" });
  expect(d.display).toBe("12345678901234567890.123456789");
  expect(d.copyText).toBe("12345678901234567890.123456789");
  expect(d.kind).toBe("number");
});

test("long text shows ellipsis but copies the preview", () => {
  const c = cellContent({ t: "longText", v: { preview: "abc", len: 99999 } });
  expect(c.display).toBe("abc…");
  expect(c.copyText).toBe("abc");
});

test("bytes, json, bool, numbers, temporal", () => {
  expect(cellContent({ t: "bytes", v: { len: 2, hexPreview: "00ff" } }).display).toBe("<binary 2 B> 00ff");
  expect(cellContent({ t: "json", v: '{\n  "a": 1,\n  "b": [1, 2]\n}' }).display).toBe('{ "a": 1, "b": [1, 2] }');
  expect(cellContent({ t: "bool", v: true })).toMatchObject({ kind: "boolean", display: "true" });
  expect(cellContent({ t: "int", v: 5 })).toMatchObject({ kind: "number", display: "5" });
  expect(cellContent({ t: "float", v: 1.5 })).toMatchObject({ kind: "number", display: "1.5" });
  expect(cellContent({ t: "temporal", v: "2024-01-02" }).kind).toBe("text");
});

test("multi-line text is shown on one line but copied intact", () => {
  const c = cellContent({ t: "text", v: "a\nb" });
  expect(c.display).toBe("a b");
  expect(c.copyText).toBe("a\nb");
});

test("an i64 beyond 2^53 parsed from the Rust wire JSON keeps its exact digits", () => {
  // Exact output of serde_json for int_value(i64::MAX) (value.rs tests).
  const max: CellValue = JSON.parse('{"t":"bigInt","v":"9223372036854775807"}');
  expect(cellContent(max)).toMatchObject({
    kind: "number",
    display: "9223372036854775807",
    copyText: "9223372036854775807",
  });
  const min: CellValue = JSON.parse('{"t":"bigInt","v":"-9223372036854775808"}');
  expect(cellContent(min).display).toBe("-9223372036854775808");
  // What the old Int encoding would have produced: a rounded JS number.
  expect(String(JSON.parse("9223372036854775807"))).not.toBe("9223372036854775807");
});

test("a float shows at most 15 significant digits but copies its exact value", () => {
  const c = cellContent({ t: "float", v: 15.299999999999999 });
  expect(c).toMatchObject({ kind: "number", display: "15.3", copyText: "15.299999999999999" });
  expect(cellContent({ t: "float", v: 0.1 + 0.2 })).toMatchObject({ display: "0.3", copyText: "0.30000000000000004" });
  // Values that fit in 15 digits are shown as they are, exponents included.
  expect(cellContent({ t: "float", v: 123456.789 }).display).toBe("123456.789");
  expect(cellContent({ t: "float", v: -2.5e-7 }).display).toBe("-2.5e-7");
  expect(cellContent({ t: "float", v: 1e21 }).display).toBe("1e+21");
  expect(cellContent({ t: "float", v: 1.2345678901234567e30 }).display).toBe("1.23456789012346e+30");
  // An int keeps every digit.
  expect(cellContent({ t: "int", v: 9007199254740991 }).display).toBe("9007199254740991");
});

test("a whole float that is exact keeps every digit; a bigger or fractional one past 1e15 reads as rounded", () => {
  // Exact whole numbers (up to 2^53 - 1): shown as they are, never rounded to look exact.
  expect(cellContent({ t: "float", v: 1733660000123456 }).display).toBe("1733660000123456");
  expect(cellContent({ t: "float", v: 9007199254740991 }).display).toBe("9007199254740991");
  expect(cellContent({ t: "float", v: -9007199254740991 }).display).toBe("-9007199254740991");
  // Past that, or with a fraction from 1e15 up: 15 digits in exponent form (%.15g), so the
  // rounding shows.
  expect(cellContent({ t: "float", v: 9007199254740994 })).toMatchObject({
    display: "9.00719925474099e+15",
    copyText: "9007199254740994",
  });
  expect(cellContent({ t: "float", v: 1234567890123456.8 }).display).toBe("1.23456789012346e+15");
  expect(cellContent({ t: "float", v: -1e17 }).display).toBe("-1e+17");
});
