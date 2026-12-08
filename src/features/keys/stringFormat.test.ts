import { expect, test, vi } from "vitest";
import {
  JSON_VIEW_BYTES,
  asJson,
  asText,
  completeUtf8,
  cutEscaped,
  decodeBase64,
  detectFormat,
  escapeBytes,
  hexDump,
  hexOf,
  quoteArg,
  shownKey,
  utf8Text,
  visibleKey,
} from "./stringFormat";

const bytes = (...b: number[]) => new Uint8Array(b);
const utf8 = (s: string) => new TextEncoder().encode(s);
/** Base64 of raw bytes (btoa takes one character per byte). */
const b64 = (b: Uint8Array) => btoa(String.fromCharCode(...b));

test("decode_base64_is_exact_and_capped: every byte value comes back, never more than the cap", () => {
  const all = Uint8Array.from({ length: 256 }, (_, i) => i);
  expect([...decodeBase64(b64(all))]).toEqual([...all]);
  expect(decodeBase64("")).toHaveLength(0);
  // The cap cuts before decoding (whole base64 groups), then to the byte.
  for (const cap of [0, 1, 2, 3, 4, 100, 255, 256, 1000]) {
    expect([...decodeBase64(b64(all), cap)]).toEqual([...all.subarray(0, cap)]);
  }
  expect(() => decodeBase64("not base64!")).toThrow();
});

test("detects_json_text_hex: a JSON object or array, else UTF-8 text, else bytes", () => {
  expect(detectFormat(utf8('{"a":1}'))).toBe("json");
  expect(detectFormat(utf8(" [1, 2]\n"))).toBe("json");
  expect(detectFormat(utf8("hello"))).toBe("text");
  expect(detectFormat(utf8("héllo ✓ 😀"))).toBe("text");
  expect(detectFormat(utf8(""))).toBe("text");
  // A scalar is text (a counter, a quoted word), and so is JSON that does not parse.
  expect(detectFormat(utf8("42"))).toBe("text");
  expect(detectFormat(utf8('"word"'))).toBe("text");
  expect(detectFormat(utf8('{"a":'))).toBe("text");
  expect(detectFormat(bytes(0xff, 0xfe))).toBe("hex");
  expect(detectFormat(bytes(0x61, 0xc3))).toBe("hex");
  // Markup and addresses are text like any other: nothing is recognised in them.
  expect(detectFormat(utf8("<img src=x onerror=alert(1)>"))).toBe("text");
  expect(detectFormat(utf8("https://example.com/"))).toBe("text");
});

test("as_json indents without changing a value: big numbers, key order and duplicates stay", () => {
  expect(asJson('{"b":12345678901234567890,"a":[1,{"x":null}],"b":1}')).toBe(
    '{\n  "b": 12345678901234567890,\n  "a": [\n    1,\n    {\n      "x": null\n    }\n  ],\n  "b": 1\n}',
  );
  expect(asJson("[]")).toBe("[]");
  expect(asJson("42")).toBeNull();
  expect(asJson("{oops}")).toBeNull();
  expect(asJson("")).toBeNull();
});

test("escapes_invalid_utf8: text as is when it is UTF-8, else the reversible escaped form", () => {
  expect(asText(utf8("a:b é\n\tline"))).toBe("a:b é\n\tline");
  // A leading BOM is part of the value.
  expect(asText(bytes(0xef, 0xbb, 0xbf, 0x61))).toBe("\ufeffa");
  // Not UTF-8: the same form as a key (driver/redis/key.rs `escape_examples`).
  expect(asText(bytes(0xff))).toBe("\\xff");
  expect(asText(bytes(0x61, 0xc3))).toBe("a\\xc3");
  expect(asText(bytes(0x00, 0xff, 0x3a, 0x61, 0x5c, 0x62))).toBe("\\x00\\xff:a\\\\b");
  expect(asText(bytes(0xff, 0x0a, 0x7f, 0xc3, 0xa9))).toBe("\\xff\\x0a\\x7fé");
  expect(escapeBytes(utf8("\\x41"))).toBe("\\\\x41");
  // Ill-formed sequences: an overlong form, a surrogate, above U+10FFFF, a cut character.
  expect(escapeBytes(bytes(0xc0, 0xaf))).toBe("\\xc0\\xaf");
  expect(escapeBytes(bytes(0xed, 0xa0, 0x80))).toBe("\\xed\\xa0\\x80");
  expect(escapeBytes(bytes(0xf4, 0x90, 0x80, 0x80))).toBe("\\xf4\\x90\\x80\\x80");
  expect(escapeBytes(bytes(0xe2, 0x82, 0x41))).toBe("\\xe2\\x82A");
  expect(escapeBytes(utf8("😀"))).toBe("😀");
  expect(utf8Text(bytes(0xed, 0xa0, 0x80))).toBeNull();
});

test("escape agrees with the strict decoder on random bytes (valid text is never escaped beyond \\ and controls)", () => {
  let seed = 7;
  const next = () => (seed = (seed * 1103515245 + 12345) & 0x7fffffff) >> 16;
  for (let n = 0; n < 500; n++) {
    const b = Uint8Array.from({ length: next() % 12 }, () => (next() % 4 === 0 ? next() & 0xff : 0x20 + (next() % 0x5f)));
    const valid = utf8Text(b) !== null;
    // Without the doubled backslashes, a "\x" left starts an escaped byte.
    const escaped = escapeBytes(b).split("\\\\").join("");
    // A byte of 0x80 and over written \xHH means the bytes were not UTF-8, and only then.
    expect(/\\x[89a-f][0-9a-f]/.test(escaped), `bytes ${[...b]}`).toBe(!valid);
  }
});

test("complete_utf8 drops only a character cut at the end of a partial value", () => {
  const e = utf8("aé"); // 61 c3 a9
  expect([...completeUtf8(e)]).toEqual([...e]);
  expect([...completeUtf8(e.subarray(0, 2))]).toEqual([0x61]);
  const smile = utf8("😀"); // f0 9f 98 80
  expect(completeUtf8(smile.subarray(0, 3))).toHaveLength(0);
  expect(completeUtf8(smile.subarray(0, 1))).toHaveLength(0);
  expect([...completeUtf8(smile)]).toEqual([...smile]);
  expect([...completeUtf8(utf8("abc"))]).toEqual([0x61, 0x62, 0x63]);
  expect(completeUtf8(bytes())).toHaveLength(0);
  // Bytes that are not text stay: the value is binary, nothing to repair.
  expect([...completeUtf8(bytes(0x61, 0xff))]).toEqual([0x61, 0xff]);
  expect([...completeUtf8(bytes(0x80, 0x80, 0x80, 0x80))]).toEqual([0x80, 0x80, 0x80, 0x80]);
});

test("hex_dump_lines: offset, sixteen bytes in two groups, printable ASCII", () => {
  expect(hexDump(bytes())).toEqual([]);
  const b = Uint8Array.from({ length: 18 }, (_, i) => (i === 0 ? 0 : 0x40 + i));
  b[17] = 0xff;
  expect(hexDump(b)).toEqual([
    "00000000  00 41 42 43 44 45 46 47  48 49 4a 4b 4c 4d 4e 4f  |.ABCDEFGHIJKLMNO|",
    "00000010  50 ff                                             |P.|",
  ]);
  expect(hexDump(new Uint8Array(33))).toHaveLength(3);
  expect(hexDump(new Uint8Array(33))[2].startsWith("00000020  00 ")).toBe(true);
  expect(hexOf(bytes(0xde, 0xad, 0x00))).toBe("dead00");
});

test("quote_arg_cases: bare when redis-cli reads it as one word, else double quotes with its escapes", () => {
  expect(quoteArg("abc")).toBe("abc");
  expect(quoteArg("shop:cart:42")).toBe("shop:cart:42");
  expect(quoteArg("é")).toBe("é");
  expect(quoteArg("a b")).toBe('"a b"');
  expect(quoteArg('"')).toBe('"\\""');
  expect(quoteArg("it's")).toBe('"it\'s"');
  expect(quoteArg("#tag")).toBe('"#tag"');
  expect(quoteArg("")).toBe('""');
  // The key arrives escaped: "\\\\" is one backslash, "\\x00" one byte.
  expect(quoteArg("\\\\")).toBe('"\\\\"');
  expect(quoteArg("\\x00")).toBe('"\\x00"');
  expect(quoteArg("a\\x0ab\\x0d\\x09\\xFF")).toBe('"a\\nb\\r\\t\\xff"');
  // The text of an escape (a backslash, then x41) is not the byte 0x41.
  expect(quoteArg("\\\\x41")).toBe('"\\\\x41"');
  // A no-break space or a line separator never passes for a bare word.
  expect(quoteArg("a\u00a0b")).toBe('"a\u00a0b"');
});

test("cut_escaped never cuts inside an escape sequence or a surrogate pair", () => {
  expect(cutEscaped("short", 10)).toBe("short");
  expect(cutEscaped("abcdefghij", 4)).toBe("abcd…");
  // "ab" + "\x00" is 6 characters: at 4 the escape does not fit, it is left out whole.
  expect(cutEscaped("ab\\x00cd", 4)).toBe("ab…");
  expect(cutEscaped("ab\\x00cd", 6)).toBe("ab\\x00…");
  expect(cutEscaped("abc\\\\de", 4)).toBe("abc…");
  expect(cutEscaped("ab😀cd", 3)).toBe("ab…");
  expect(cutEscaped("ab😀cd", 4)).toBe("ab😀…");
});

test("json_is_capped: over the limit a text is not parsed at all, and the value opens as text", () => {
  const big = "[" + "1,".repeat(JSON_VIEW_BYTES / 2) + "1]";
  expect(big.length).toBeGreaterThan(JSON_VIEW_BYTES);
  const parse = vi.spyOn(JSON, "parse");
  try {
    expect(asJson(big)).toBeNull();
    expect(detectFormat(new TextEncoder().encode(big))).toBe("text");
    expect(parse).not.toHaveBeenCalled();
    // At the limit it still is JSON.
    const fits = "[" + " ".repeat(JSON_VIEW_BYTES - 3) + "1]";
    expect(fits).toHaveLength(JSON_VIEW_BYTES);
    expect(asJson(fits)).toBe("[\n  1\n]");
  } finally {
    parse.mockRestore();
  }
});

test("visible_key: characters that hide or reorder text are drawn as their bytes; the rest is untouched", () => {
  // Bidi override, isolates and marks.
  expect(visibleKey("user\u202etxt.exe")).toBe("user\\xe2\\x80\\xaetxt.exe");
  expect(visibleKey("\u2066a\u2067b\u2068c\u2069")).toBe("\\xe2\\x81\\xa6a\\xe2\\x81\\xa7b\\xe2\\x81\\xa8c\\xe2\\x81\\xa9");
  expect(visibleKey("a\u200eb\u200fc")).toBe("a\\xe2\\x80\\x8eb\\xe2\\x80\\x8fc");
  // Zero-width characters, the BOM, soft hyphen, a C1 control, separators, spaces that are not the space.
  expect(visibleKey("a\u200bb")).toBe("a\\xe2\\x80\\x8bb");
  expect(visibleKey("\ufeffa")).toBe("\\xef\\xbb\\xbfa");
  expect(visibleKey("a\u00adb")).toBe("a\\xc2\\xadb");
  expect(visibleKey("a\u0085b")).toBe("a\\xc2\\x85b");
  expect(visibleKey("a\u2028b\u2029")).toBe("a\\xe2\\x80\\xa8b\\xe2\\x80\\xa9");
  expect(visibleKey("a\u00a0b\u3000")).toBe("a\\xc2\\xa0b\\xe3\\x80\\x80");
  // Ordinary text, escapes already there and an ASCII space stay as they are.
  for (const plain of ["shop:cart:42", "café ✓ 😀 日本", "a b", "\\x00\\xff:a\\\\b", ""]) {
    expect(visibleKey(plain)).toBe(plain);
  }
  // Two keys that differ only by such a character never read the same; neither keeps it raw.
  for (const hidden of ["\u202e", "\u2066", "\u2069", "\u200e", "\u200f", "\u200b", "\u200d", "\u00a0", "\u2060"]) {
    const a = visibleKey(`pay${hidden}ments`);
    expect(a).not.toBe(visibleKey("payments"));
    expect(a.includes(hidden)).toBe(false);
  }
  // Not the same as a key holding the text of those escapes (its backslashes are doubled).
  expect(visibleKey("a\\\\xe2\\\\x80\\\\xaeb")).not.toBe(visibleKey("a\u202eb"));
  // The drawn form is still the key: redis-cli reads it back to the same bytes.
  expect(quoteArg(visibleKey("a\u202eb"))).toBe('"a\\xe2\\x80\\xaeb"');
});

test("shown_key cuts the drawn form, reading only the start of a huge name", () => {
  expect(shownKey("a\u202eb", 100)).toBe("a\\xe2\\x80\\xaeb");
  // 12 characters of escape for one character: the cut counts what is drawn, whole escapes only.
  expect(shownKey("ab\u202ecd", 8)).toBe("ab\\xe2…");
  expect(shownKey("ab\u202ecd", 14)).toBe("ab\\xe2\\x80\\xae…");
  const huge = "k:" + "\u202e".repeat(2_000_000);
  const shown = shownKey(huge, 1024);
  expect(shown.length).toBeLessThanOrEqual(1025);
  expect(shown.endsWith("…")).toBe(true);
  expect(shown.includes("\u202e")).toBe(false);
});
