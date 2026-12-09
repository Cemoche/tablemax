import { expect, test } from "vitest";
import { type HiddenChar, type TextPart, hasHidden, hiddenParts } from "./hiddenChars";

/** A character by its code point (some are invisible: never typed here). */
const ch = (code: number) => String.fromCodePoint(code);
/** The parts as one string, hidden characters as `<escape>`. */
const shown = (parts: TextPart[]) => parts.map((p) => (typeof p === "string" ? p : `<${p.escape}>`)).join("");
const only = (code: number): HiddenChar => {
  const parts = hiddenParts(`a${ch(code)}b`);
  expect(parts).toHaveLength(3);
  expect(parts[0]).toBe("a");
  expect(parts[2]).toBe("b");
  return parts[1] as HiddenChar;
};

test("a statement without hidden characters is one part, as it was written", () => {
  const sql = `  ALTER TABLE "public"."t"\n\tADD COLUMN "caf${ch(0xe9)} ${ch(0x65e5)}" text DEFAULT ' x ' `;
  expect(hiddenParts(sql)).toEqual([sql]);
  expect(hasHidden(sql)).toBe(false);
  expect(hiddenParts("")).toEqual([]);
  // Tab and line feed are the statement's own layout; an emoji is a character like another.
  expect(hiddenParts(`a${ch(0x09)}b${ch(0x0a)}c${ch(0x1f600)}`)).toHaveLength(1);
});

test("what hides or reorders the text is split out, with its code point and its bytes", () => {
  // Bidi override, isolate and mark; zero-width; NUL, carriage return, escape; C1; BOM; separators.
  expect(only(0x202e)).toEqual({ codePoint: "U+202E", escape: "\\xe2\\x80\\xae" });
  expect(only(0x2066).escape).toBe("\\xe2\\x81\\xa6");
  expect(only(0x200f).escape).toBe("\\xe2\\x80\\x8f");
  expect(only(0x200b)).toEqual({ codePoint: "U+200B", escape: "\\xe2\\x80\\x8b" });
  expect(only(0x00)).toEqual({ codePoint: "U+0000", escape: "\\x00" });
  expect(only(0x0d).escape).toBe("\\x0d");
  expect(only(0x1b).escape).toBe("\\x1b");
  expect(only(0x85).escape).toBe("\\xc2\\x85");
  expect(only(0xfeff).escape).toBe("\\xef\\xbb\\xbf");
  expect(only(0x2028).escape).toBe("\\xe2\\x80\\xa8");
  // A space that is not U+0020 looks like one; a tag character (astral) shows nothing.
  expect(only(0xa0)).toEqual({ codePoint: "U+00A0", escape: "\\xc2\\xa0" });
  expect(only(0xe0041)).toEqual({ codePoint: "U+E0041", escape: "\\xf3\\xa0\\x81\\x81" });
  // A lone surrogate has no bytes of its own.
  expect(hiddenParts(`a${String.fromCharCode(0xd800)}b`)[1]).toEqual({ codePoint: "U+D800", escape: "\\ud800" });
  for (const code of [0x202e, 0x200b, 0x00, 0x0d, 0xa0]) expect(hasHidden(`a${ch(code)}`)).toBe(true);
});

test("the parts are the text, in order, whatever its length", () => {
  const text = `${ch(0x202e)}DROP${ch(0x200b)}${ch(0x200b)} x${ch(0x202c)}`;
  expect(shown(hiddenParts(text))).toBe("<\\xe2\\x80\\xae>DROP<\\xe2\\x80\\x8b><\\xe2\\x80\\x8b> x<\\xe2\\x80\\xac>");
  // An escape typed as such in the SQL stays a plain run: only the parts tell them apart.
  expect(hiddenParts('"a\\xe2\\x80\\x8b"')).toEqual(['"a\\xe2\\x80\\x8b"']);
  const many = hiddenParts(`${ch(0x202e)}x`.repeat(50_000));
  expect(many).toHaveLength(100_000);
  // Called again, it starts from the beginning (the pattern keeps no position between calls).
  expect(hasHidden(`x${ch(0x202e)}`)).toBe(true);
  expect(hiddenParts(`${ch(0x202e)}`)).toHaveLength(1);
});
