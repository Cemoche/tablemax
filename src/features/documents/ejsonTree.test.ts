import { expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import {
  CHILD_PAGE,
  childrenOf,
  copyValue,
  DocReader,
  dedented,
  fieldPath,
  FILTER_VALUE_MAX,
  MAX_DEPTH,
  memberOf,
  pathFilterOff,
  readText,
  rootSpan,
  SHOWN_MAX,
  spanAt,
  stringHead,
  valueInfo,
} from "./ejsonTree";

const S = strings.documents;

/** The value of the top-level field `name` of `src`. */
function field(src: string, name: string) {
  const root = rootSpan(src);
  if (!root) throw new Error("not JSON");
  const span = memberOf(src, root, name);
  if (!span) throw new Error(`no ${name}`);
  return span;
}

test("numbers keep their digits: an Int64 past 2^53 is never rounded", () => {
  const src = '{\n  "big": 9007199254740993,\n  "neg": -9223372036854775808,\n  "small": 5,\n  "d": 1.0,\n  "e": 1e300\n}';
  const big = field(src, "big");
  expect(src.slice(big.start, big.end)).toBe("9007199254740993");
  expect(valueInfo(src, big)).toMatchObject({ type: "int64", shown: "9007199254740993", filterOff: null });
  expect(copyValue(src, big)).toBe("9007199254740993");
  expect(valueInfo(src, field(src, "neg")).type).toBe("int64");
  // Relaxed JSON writes Int32 and a small Int64 alike: the type says both.
  expect(valueInfo(src, field(src, "small")).type).toBe("integer");
  expect(valueInfo(src, field(src, "d"))).toMatchObject({ type: "double", shown: "1.0" });
  expect(valueInfo(src, field(src, "e")).type).toBe("double");
});

test("every Extended JSON wrapper is a typed value, not a document", () => {
  const src = JSON.stringify(
    {
      oid: { $oid: "64b7f0c2a1b2c3d4e5f60718" },
      date: { $date: "2026-01-02T03:04:05.006Z" },
      old: { $date: { $numberLong: "-62135596800001" } },
      dec: { $numberDecimal: "12345678901234567890.123456789" },
      long: { $numberLong: "42" },
      nan: { $numberDouble: "NaN" },
      bin: { $binary: { base64: "AAEC", subType: "00" } },
      uuid: { $binary: { base64: "EjRWeJASNFZ4kBI0VniQEg==", subType: "04" } },
      re: { $regularExpression: { pattern: "^a.b$", options: "i" } },
      ts: { $timestamp: { t: 1700000000, i: 3 } },
      code: { $code: "function () {}" },
      sym: { $symbol: "s" },
      min: { $minKey: 1 },
      max: { $maxKey: 1 },
      undef: { $undefined: true },
      ptr: { $dbPointer: { $ref: "c", $id: { $oid: "64b7f0c2a1b2c3d4e5f60718" } } },
      doc: { a: 1, b: { c: [1, 2] } },
      arr: [1, "x", null],
      t: true,
      n: null,
      s: "text",
    },
    null,
    2,
  );
  const type = (n: string) => valueInfo(src, field(src, n)).type;
  expect(type("oid")).toBe("objectId");
  expect(valueInfo(src, field(src, "oid")).shown).toBe("64b7f0c2a1b2c3d4e5f60718");
  expect(copyValue(src, field(src, "oid"))).toBe("64b7f0c2a1b2c3d4e5f60718");
  expect(type("date")).toBe("date");
  expect(copyValue(src, field(src, "date"))).toBe("2026-01-02T03:04:05.006Z");
  expect(type("old")).toBe("date");
  expect(copyValue(src, field(src, "old"))).toBe("-62135596800001");
  expect(type("dec")).toBe("decimal128");
  expect(copyValue(src, field(src, "dec"))).toBe("12345678901234567890.123456789");
  expect(type("long")).toBe("int64");
  expect(type("nan")).toBe("double");
  expect(type("bin")).toBe("binary");
  expect(type("uuid")).toBe("uuid");
  expect(type("re")).toBe("regex");
  expect(valueInfo(src, field(src, "re")).shown).toBe("/^a.b$/i");
  expect(type("ts")).toBe("timestamp");
  expect(type("code")).toBe("javascript");
  expect(type("sym")).toBe("symbol");
  expect(type("min")).toBe("minKey");
  expect(type("max")).toBe("maxKey");
  expect(type("undef")).toBe("undefined");
  expect(type("ptr")).toBe("dbPointer");
  expect(valueInfo(src, field(src, "doc"))).toMatchObject({ type: "document", container: true, shown: S.tree.fields(2) });
  expect(valueInfo(src, field(src, "arr"))).toMatchObject({ type: "array", container: true, shown: S.tree.elements(3) });
  expect(type("t")).toBe("boolean");
  expect(type("n")).toBe("null");
  expect(type("s")).toBe("string");
  // Values no equality filter can match: off, with the type named.
  for (const n of ["bin", "code", "undef", "ptr"]) {
    expect(valueInfo(src, field(src, n)).filterOff, n).toBe(S.valueMenu.notFilterable(S.types[type(n)]));
  }
  for (const n of ["oid", "date", "dec", "uuid", "re", "doc", "arr", "s", "n"]) {
    expect(valueInfo(src, field(src, n)).filterOff, n).toBeNull();
  }
});

test("a document whose first key looks like a wrapper but holds more is a document", () => {
  const src = '{"x": {"$oid": "a", "other": 1}}';
  expect(valueInfo(src, field(src, "x")).type).toBe("document");
});

test("strings: shown escaped and cut, copied raw and whole", () => {
  const evil = "abc‮dcba​\ttab";
  const src = JSON.stringify({ s: evil, long: "x".repeat(15 * 1024 * 1024) });
  const s = field(src, "s");
  // Bidi override and zero-width written as escapes, the tab as \t: nothing reorders the row.
  expect(valueInfo(src, s).shown).toBe("abc\\xe2\\x80\\xaedcba\\xe2\\x80\\x8b\\ttab");
  expect(copyValue(src, s)).toBe(evil);
  // A 15 MiB string: what a row shows is cut, decoding only the head.
  const long = field(src, "long");
  const t0 = performance.now();
  const info = valueInfo(src, long);
  expect(performance.now() - t0).toBeLessThan(200);
  expect(info.shown.length).toBe(SHOWN_MAX + S.cutMark.length);
  expect(info.filterOff).toBe(S.valueMenu.tooLarge);
  const escaped = '"a\\u00e9\\n\\"b"';
  expect(stringHead(escaped, spanAt(escaped, 0)!, 10)).toEqual({ text: 'aé\n"b', cut: false });
  expect(stringHead(escaped, spanAt(escaped, 0)!, 2)).toEqual({ text: "aé", cut: true });
});

test("children: a level at a time, at most a page of them, the total counted", () => {
  const src = JSON.stringify({ arr: Array.from({ length: 100_000 }, (_, i) => ({ i })) });
  const arr = field(src, "arr");
  const t0 = performance.now();
  const { children, total } = childrenOf(src, arr, CHILD_PAGE);
  expect(performance.now() - t0).toBeLessThan(1000);
  expect(total).toBe(100_000);
  expect(children).toHaveLength(CHILD_PAGE);
  expect(children[999].key).toBe("999");
  expect(src.slice(children[999].value.start, children[999].value.end)).toBe('{"i":999}');
});

test("200 levels of nesting are read without recursion, one level per call", () => {
  let doc = "1";
  for (let i = 0; i < 200; i++) doc = `{"a${i}": ${doc}}`;
  const root = rootSpan(doc);
  expect(root?.kind).toBe("object");
  let span = root!;
  for (let i = 199; i >= 0; i--) {
    const { children } = childrenOf(doc, span);
    expect(children[0].key).toBe(`a${i}`);
    span = children[0].value;
  }
  expect(span.kind).toBe("number");
  // A string holding brackets does not fool the reader.
  const tricky = '{"s": "}]{[\\"", "n": 2}';
  expect(childrenOf(tricky, rootSpan(tricky)!).children.map((c) => c.key)).toEqual(["s", "n"]);
});

test("copy of a nested document is its JSON without the indentation of where it sits", () => {
  const src = JSON.stringify({ a: { b: { c: 1 } } }, null, 2);
  const a = field(src, "a");
  expect(dedented(src, a)).toBe('{\n  "b": {\n    "c": 1\n  }\n}');
  expect(copyValue(src, a)).toBe('{\n  "b": {\n    "c": 1\n  }\n}');
});

test("field paths: dotted when exact, else a JSON array (names as strings, indexes as numbers)", () => {
  const F = false;
  const T = true;
  expect(fieldPath(["items", "0", "sku"], [F, T, F])).toEqual({ text: "items.0.sku", dotted: true });
  // Quotes, brackets inside, spaces, unicode: dot notation reads them as they are.
  expect(fieldPath(['a"b', "c]", "d e", "é"], [F, F, F, F])).toEqual({ text: 'a"b.c].d e.é', dotted: true });
  // A dot, a leading $, an empty name: dot notation cannot write them.
  expect(fieldPath(["a.b", "c"], [F, F])).toEqual({ text: '["a.b","c"]', dotted: false });
  expect(fieldPath(["$x"], [F])).toEqual({ text: '["$x"]', dotted: false });
  expect(fieldPath([""], [F])).toEqual({ text: '[""]', dotted: false });
  // A name starting with "[" would read as the JSON form of another path (#616).
  expect(fieldPath(['["ab"]'], [F])).toEqual({ text: '["[\\"ab\\"]"]', dotted: false });
  expect(fieldPath(["ab"], [F]).text).not.toBe(fieldPath(['["ab"]'], [F]).text);
  // A field named like a number and an array index are the same text in dot notation.
  expect(fieldPath(["scores", "2024"], [F, F])).toEqual({ text: '["scores","2024"]', dotted: false });
  expect(fieldPath(["scores", "0"], [F, T])).toEqual({ text: "scores.0", dotted: true });
  expect(fieldPath(["a.b", "0"], [F, T])).toEqual({ text: '["a.b",0]', dotted: false });
  // "-1" is never an index: plain. Any all-digit name ("01" too) could read as one: JSON.
  expect(fieldPath(["-1"], [F]).dotted).toBe(true);
  expect(fieldPath(["01"], [F]).dotted).toBe(false);
});

test("filter paths: an odd name inside an array is refused ($getField does not look into arrays)", () => {
  expect(pathFilterOff(["a.b"], [false])).toBeNull();
  expect(pathFilterOff(["items", "0", "sku"], [false, true, false])).toBeNull();
  expect(pathFilterOff(["items", "0", "a.b"], [false, true, false])).toBe(S.valueMenu.oddNameInArray);
  expect(pathFilterOff([], [])).toBe(S.valueMenu.noField);
  const big = JSON.stringify({ v: "x".repeat(FILTER_VALUE_MAX) });
  expect(valueInfo(big, field(big, "v")).filterOff).toBe(S.valueMenu.tooLarge);
});

const notJson = (src: string) => {
  const r = readText(src);
  expect(r.root, src).toBeNull();
  expect(r.problem, src).toMatch(/not valid JSON/);
  // Nothing downstream reads it: the tree shows the problem, the menu finds no value.
  expect(new DocReader(src).root, src).toBeNull();
  expect(rootSpan(src), src).toBeNull();
};

test("malformed text is refused, never shown as a partial tree (#616)", () => {
  for (const src of [
    '{"a": tru}',
    '{"a": 1,}',
    '{"a" 1}',
    '{"a": "\\x"}',
    '{"a": "\\u12g4"}',
    '{"a": "unclosed',
    '{"a": [1, 2}',
    "{]",
    "[1 2]",
    '{"a": 01}',
    '{"a": -}',
    '{"a": 1.}',
    // A raw control character inside a string.
    '{"a": "tab\there"}',
    "{} x",
    '{"a": 1}}',
    "",
    "   ",
  ]) {
    notJson(src);
  }
  // The position is said, one-based.
  expect(readText('{"a": tru}').problem).toBe(strings.documents.tree.notJson(7));
});

test("depth is bounded: deeper than MAX_DEPTH is refused with its own message", () => {
  const nest = (n: number) => "[".repeat(n) + "]".repeat(n);
  expect(readText(nest(MAX_DEPTH)).root?.kind).toBe("array");
  const deep = readText(nest(MAX_DEPTH + 1));
  expect(deep.root).toBeNull();
  expect(deep.problem).toBe(strings.documents.tree.tooDeep(MAX_DEPTH));
  // A million levels: one loop, no stack overflow.
  expect(readText(nest(1_000_000)).problem).toBe(strings.documents.tree.tooDeep(MAX_DEPTH));
});

test("keys named like Object.prototype members are plain fields, and nothing is polluted", () => {
  const src = '{"constructor": {"a": 1}, "__proto__": {"polluted": 1}, "toString": {"x": 1}, "hasOwnProperty": {"y": 2}, "valueOf": {"z": 3}}';
  for (const k of ["constructor", "__proto__", "toString", "hasOwnProperty", "valueOf"]) {
    expect(valueInfo(src, field(src, k)), k).toMatchObject({ type: "document", container: true });
    // As a lone first key, too (the wrapper lookup reads the first key).
    const one = `{"v": {${JSON.stringify(k)}: 1}}`;
    expect(valueInfo(one, field(one, "v")).type, k).toBe("document");
  }
  const r = new DocReader(src);
  expect(r.children(r.root!, CHILD_PAGE).children.map((c) => c.key)).toEqual([
    "constructor",
    "__proto__",
    "toString",
    "hasOwnProperty",
    "valueOf",
  ]);
  expect(({} as Record<string, unknown>).polluted).toBeUndefined();
  expect(Object.prototype.hasOwnProperty.call(Object.prototype, "polluted")).toBe(false);
});

test("duplicate keys are all listed, in order", () => {
  const src = '{"a": 1, "a": {"b": 2}}';
  const { children } = childrenOf(src, rootSpan(src)!);
  expect(children.map((c) => [c.key, c.value.kind])).toEqual([
    ["a", "number"],
    ["a", "object"],
  ]);
});

test("a huge number is typed and cut without BigInt over its digits", () => {
  const digits = "9".repeat(200_000);
  const src = `{"n": ${digits}, "m": -${digits}, "i": 9223372036854775807, "j": -9223372036854775808}`;
  const spy = vi.spyOn(globalThis, "BigInt");
  try {
    const info = valueInfo(src, field(src, "n"));
    expect(info.shown.length).toBe(SHOWN_MAX + S.cutMark.length);
    // Past the Int64 range: no BSON integer holds it; it reads as a double.
    expect(info.type).toBe("double");
    expect(valueInfo(src, field(src, "m")).type).toBe("double");
    expect(spy.mock.calls.every(([a]) => String(a).length <= 20)).toBe(true);
  } finally {
    spy.mockRestore();
  }
  expect(valueInfo(src, field(src, "i")).type).toBe("int64");
  expect(valueInfo(src, field(src, "j")).type).toBe("int64");
  expect(copyValue(src, field(src, "n"))).toBe(digits);
});
