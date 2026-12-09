import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import type { RespReply } from "../../lib/types";
import { MAX_DEPTH, MAX_REPLY_CHARS, MAX_REPLY_LINES, MAX_TEXT_CHARS, formatReply, inertText, replyType } from "./formatReply";

/** The last item of `list` (or the one `back` from the end). */
const last = <T,>(list: T[], back = 1): T | undefined => list[list.length - back];

const S = strings.console.reply;
const bulk = (text: string, extra: Partial<{ len: number; binary: boolean; truncated: boolean }> = {}): RespReply => ({
  t: "bulk",
  v: { text, len: text.length, binary: false, truncated: false, ...extra },
});
const array = (items: RespReply[], extra: Partial<{ len: number; truncated: boolean }> = {}): RespReply => ({
  t: "array",
  v: { items, len: items.length, truncated: false, ...extra },
});

test("nil_int_bulk_error", () => {
  expect(formatReply({ t: "nil" })).toEqual(["(nil)"]);
  expect(formatReply({ t: "int", v: 5 })).toEqual(["(integer) 5"]);
  expect(formatReply({ t: "int", v: -12 })).toEqual(["(integer) -12"]);
  expect(formatReply({ t: "bigInt", v: "9223372036854775807" })).toEqual(["(integer) 9223372036854775807"]);
  expect(formatReply({ t: "simple", v: "OK" })).toEqual(["OK"]);
  expect(formatReply(bulk("hello"))).toEqual(['"hello"']);
  expect(formatReply(bulk(""))).toEqual(['""']);
  expect(formatReply({ t: "error", v: "WRONGTYPE Operation against a key" })).toEqual([
    "(error) WRONGTYPE Operation against a key",
  ]);
});

test("nested_arrays_like_redis_cli", () => {
  const reply = array([bulk("a"), array([bulk("b"), { t: "int", v: 1 }]), { t: "nil" }]);
  expect(formatReply(reply)).toEqual(['1) "a"', '2) 1) "b"', "   2) (integer) 1", "3) (nil)"]);
  // The index column is as wide as the largest index, like redis-cli.
  const ten = formatReply(array(Array.from({ length: 10 }, (_, i) => ({ t: "int", v: i }) as RespReply)));
  expect(ten[0]).toBe(" 1) (integer) 0");
  expect(ten[9]).toBe("10) (integer) 9");
});

test("empty_array", () => {
  expect(formatReply(array([]))).toEqual(["(empty array)"]);
  // An array the backend emptied by cutting is not "empty".
  expect(formatReply(array([], { len: 7, truncated: true }))).toEqual([S.more(7)]);
});

test("binary_bulk_escaped", () => {
  // The backend's escaped form (`\\`, `\xHH`) is shown as it is: no backslash is doubled.
  expect(formatReply(bulk("\\xff\\x00a\\\\b", { binary: true, len: 5 }))).toEqual(['"\\xff\\x00a\\\\b"']);
  // Text: a backslash and a quote are escaped, like redis-cli does.
  expect(formatReply(bulk('a\\b"c'))).toEqual(['"a\\\\b\\"c"']);
  expect(formatReply(bulk('say "hi"', { binary: true }))).toEqual(['"say \\"hi\\""']);
});

test("truncated_note", () => {
  const cut = formatReply(array([bulk("a"), bulk("b")], { len: 50_000, truncated: true }));
  expect(cut).toEqual(['1) "a"', '2) "b"', "… 49,998 more"]);
  expect(formatReply(bulk("abc", { len: 536_870_912, truncated: true }))).toEqual([
    `"abc"${S.bulkCut(536_870_912)}`,
  ]);
  // Truncated without a count that says how much: said all the same.
  expect(formatReply(array([bulk("a")], { len: 1, truncated: true }))).toEqual(['1) "a"', S.moreUnknown]);
});

test("control_characters_and_ansi_sequences_are_inert", () => {
  const [line] = formatReply(bulk("\u001b[31mred\u001b[0m\r\n\ttab\u0000\u0007\b\u007f"));
  expect(line).toBe('"\\x1b[31mred\\x1b[0m\\r\\n\\ttab\\x00\\a\\b\\x7f"');
  // A status or an error line: no line break may start a forged second line.
  expect(formatReply({ t: "simple", v: "OK\n(integer) 1\u001b[2J" })).toEqual(["OK\\n(integer) 1\\x1b[2J"]);
  expect(formatReply({ t: "error", v: "ERR \u009b31m x" })).toEqual(["(error) ERR \\xc2\\x9b31m\\xe2\\x80\\xa8x"]);
  for (const reply of [bulk("a\u001b]0;title\u0007"), { t: "simple", v: "\u001b[H" } as RespReply]) {
    // eslint-disable-next-line no-control-regex
    for (const l of formatReply(reply)) expect(l).not.toMatch(/[\u0000-\u001f\u007f-\u009f]/);
  }
});

test("invisible_and_reordering_characters_are_escaped", () => {
  // Right-to-left override, zero-width space, no-break space, BOM, a lone surrogate.
  expect(inertText("a‮b​c d﻿")).toBe("a\\xe2\\x80\\xaeb\\xe2\\x80\\x8bc\\xc2\\xa0d\\xef\\xbb\\xbf");
  expect(inertText("x\ud800y")).toBe("x\\xef\\xbf\\xbdy");
  // Ordinary text, spaces, accents, CJK and emoji are left alone.
  for (const plain of ["hello world", "é à ü", "日本語", "🙂 ok", "a:b:c {\"k\": 1}"]) expect(inertText(plain)).toBe(plain);
});

test("a_huge_string_is_cut", () => {
  // 64 MB of text: sliced to MAX_TEXT_CHARS units before anything reads it.
  const huge = "x".repeat(64 * 1024 * 1024);
  const [line] = formatReply(bulk(huge, { len: 536_870_912 }));
  expect(line).toBe(`"${"x".repeat(MAX_TEXT_CHARS)}"${S.bulkCut(536_870_912)}`);
  // The cut never splits an escape or a surrogate pair.
  const binary = formatReply(bulk(`${"a".repeat(MAX_TEXT_CHARS - 2)}\\xff`, { binary: true }));
  expect(binary[0].startsWith(`"${"a".repeat(MAX_TEXT_CHARS - 2)}"`)).toBe(true);
  const emoji = formatReply(bulk(`${"a".repeat(MAX_TEXT_CHARS - 1)}🙂`));
  expect(emoji[0].startsWith(`"${"a".repeat(MAX_TEXT_CHARS - 1)}"`)).toBe(true);
});

test("a_million_items_cost_what_the_first_lines_cost", () => {
  const item: RespReply = { t: "int", v: 1 };
  // Counts the items read: the loop must stop at the cap, not walk the million.
  let read = 0;
  const items = new Proxy(Array.from({ length: 1_000_000 }, () => item), {
    get(target, key, receiver) {
      if (typeof key === "string" && /^\d+$/.test(key)) read += 1;
      return Reflect.get(target, key, receiver);
    },
  });
  const lines = formatReply(array(items, { len: 1_000_000 }));
  expect(read).toBe(MAX_REPLY_LINES);
  expect(lines).toHaveLength(MAX_REPLY_LINES + 2);
  expect(lines[MAX_REPLY_LINES]).toBe(S.more(1_000_000 - MAX_REPLY_LINES));
  expect(lines[MAX_REPLY_LINES + 1]).toBe(S.replyCut);
  // Exactly at the cap nothing is cut, and nothing says so.
  expect(formatReply(array(Array.from({ length: MAX_REPLY_LINES }, () => item)))).toHaveLength(MAX_REPLY_LINES);
});

test("the_characters_of_a_reply_are_capped_too", () => {
  // 500 strings of 10 000 zero-width spaces: each would be 120 000 characters once escaped.
  const wide = array(Array.from({ length: 500 }, () => bulk("​".repeat(MAX_TEXT_CHARS))));
  const lines = formatReply(wide);
  const chars = lines.reduce((n, l) => n + l.length, 0);
  expect(chars).toBeLessThan(MAX_REPLY_CHARS + 1000);
  expect(last(lines)).toBe(S.replyCut);
  expect(lines.some((l) => l === S.more(500 - (lines.length - 2)))).toBe(true);
});

test("nesting_is_capped", () => {
  let deep: RespReply = { t: "int", v: 1 };
  for (let i = 0; i < 5000; i++) deep = array([deep]);
  const lines = formatReply(deep);
  expect(lines).toHaveLength(1);
  expect(lines[0].endsWith(S.tooDeep)).toBe(true);
  expect(lines[0]).toBe(`${"1) ".repeat(MAX_DEPTH)}${S.tooDeep}`);
});

test("a_reply_of_an_unknown_shape_is_named_not_rendered", () => {
  const odd = [{ t: "map", v: { a: 1 } }, { t: "push", v: [] }, null, "text", { t: "bulk", v: null }, { t: "array", v: 3 }];
  const lines = odd.map((r) => formatReply(r as unknown as RespReply));
  expect(lines.slice(0, 4)).toEqual([[S.unknown], [S.unknown], [S.unknown], [S.unknown]]);
  expect(lines[4]).toEqual(['""']);
  expect(lines[5]).toEqual([S.emptyArray]);
  expect(formatReply({ t: "int", v: Number.NaN })).toEqual(["(integer) NaN"]);
  expect(formatReply({ t: "bigInt", v: "12\u001b[31m" })).toEqual(["(integer) 12\\x1b[31m"]);
});

test("reply_type_names_the_type_and_the_size", () => {
  const T = strings.console.types;
  expect(replyType({ t: "nil" })).toBe(T.nil);
  expect(replyType({ t: "int", v: 1 })).toBe(T.int);
  expect(replyType({ t: "simple", v: "OK" })).toBe(T.simple);
  expect(replyType({ t: "error", v: "ERR" })).toBe(T.error);
  expect(replyType(bulk("abc", { len: 536_870_912 }))).toBe(`${T.bulk} · 536,870,912 bytes`);
  expect(replyType(array([bulk("a")], { len: 1_000_000 }))).toBe(`${T.array} · 1,000,000 items`);
  expect(replyType({ t: "map" } as unknown as RespReply)).toBe(T.unknown);
});
