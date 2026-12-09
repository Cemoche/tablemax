import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import { LABEL_MAX } from "../keys/keyLabel";
import { MAX_SHOWN_MESSAGE, inertSql, shownMessage, shownName } from "./shownText";

/** A character by its code point (some are invisible: never typed here). */
const ch = (code: number) => String.fromCodePoint(code);

test("inertSql leaves a statement as the backend wrote it", () => {
  const sql = `  ALTER TABLE "public"."t"\n\tADD COLUMN "café 日本" text DEFAULT ' x ' `;
  expect(inertSql(sql)).toBe(sql);
  expect(inertSql("")).toBe("");
});

test("inertSql writes out what hides or reorders the text, and nothing else", () => {
  const shown = (code: number) => inertSql(`a${ch(code)}b`);
  // Bidi override, isolate and mark; zero-width; NUL, carriage return, escape; C1; BOM; separators.
  expect(shown(0x202e)).toBe("a\\xe2\\x80\\xaeb");
  expect(shown(0x2066)).toBe("a\\xe2\\x81\\xa6b");
  expect(shown(0x200f)).toBe("a\\xe2\\x80\\x8fb");
  expect(shown(0x200b)).toBe("a\\xe2\\x80\\x8bb");
  expect(shown(0x00)).toBe("a\\x00b");
  expect(shown(0x0d)).toBe("a\\x0db");
  expect(shown(0x1b)).toBe("a\\x1bb");
  expect(shown(0x85)).toBe("a\\xc2\\x85b");
  expect(shown(0xfeff)).toBe("a\\xef\\xbb\\xbfb");
  expect(shown(0x2028)).toBe("a\\xe2\\x80\\xa8b");
  // Tab and line feed are the statement's own layout; an emoji is a character like another.
  expect(shown(0x09)).toBe(`a${ch(0x09)}b`);
  expect(shown(0x0a)).toBe(`a${ch(0x0a)}b`);
  expect(shown(0x1f600)).toBe(`a${ch(0x1f600)}b`);
  // Every hidden character of a megabyte of them, in one pass.
  expect(inertSql(ch(0x202e).repeat(1000))).toBe("\\xe2\\x80\\xae".repeat(1000));
});

test("shownMessage cuts a long message, never inside a character, and shows it inert", () => {
  expect(shownMessage("plain")).toBe("plain");
  const long = shownMessage("m".repeat(1 << 20));
  expect(long).toBe("m".repeat(MAX_SHOWN_MESSAGE) + strings.structureEdit.changes.ellipsis);
  // The cut falls in the middle of a surrogate pair: the pair is left out whole.
  const pair = shownMessage("m".repeat(MAX_SHOWN_MESSAGE - 1) + ch(0x1f600) + "tail");
  expect(pair).toBe("m".repeat(MAX_SHOWN_MESSAGE - 1) + strings.structureEdit.changes.ellipsis);
  expect(shownMessage(`column "a${ch(0x202e)}b" is used`)).toBe('column "a\\xe2\\x80\\xaeb" is used');
});

test("shownName is the shared label of an untrusted name", () => {
  expect(shownName("order_lines")).toBe("order_lines");
  expect(shownName(`a${ch(0x200b)}b`)).toBe("a\\xe2\\x80\\x8bb");
  const huge = shownName("n".repeat(1 << 20));
  expect(huge.startsWith("n".repeat(LABEL_MAX))).toBe(true);
  expect(huge.length).toBeLessThan(LABEL_MAX + 100);
  // Two long names with the same start still differ.
  expect(shownName(`${"n".repeat(1000)}a`)).not.toBe(shownName(`${"n".repeat(1000)}b`));
});
