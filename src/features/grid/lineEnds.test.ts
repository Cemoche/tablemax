import { expect, test } from "vitest";
import { lineCount, normalizeLineEnds, restoreLineEnds } from "./lineEnds";

test("normalizeLineEnds turns CRLF and lone CR into LF", () => {
  expect(normalizeLineEnds("a\r\nb\rc\nd")).toBe("a\nb\nc\nd");
  expect(normalizeLineEnds("plain")).toBe("plain");
});

test("lineCount counts lines whatever their ends", () => {
  expect(lineCount("a\r\nb\rc\nd")).toBe(4);
  expect(lineCount("")).toBe(1);
});

test("an unedited text comes back as the original", () => {
  for (const o of ["a\r\nb", "a\rb", "a\r\nb\nc\rd", "a\nb", "ab"]) {
    expect(restoreLineEnds(o, normalizeLineEnds(o))).toBe(o);
  }
});

test("a consistent style is kept through an edit", () => {
  expect(restoreLineEnds("a\r\nb", "a\nbc")).toBe("a\r\nbc");
  expect(restoreLineEnds("a\rb\rc", "aX\nb\nc")).toBe("aX\rb\rc");
});

test("mixed ends: untouched lines keep theirs, a new line end takes the most frequent style", () => {
  expect(restoreLineEnds("a\r\nb\nc\r\nd", "a\nbX\nc\nd")).toBe("a\r\nbX\nc\r\nd");
  expect(restoreLineEnds("a\r\nb\nc\r\nd", "a\nb\n\nc\nd")).toBe("a\r\nb\n\r\nc\r\nd");
});

test("deleting a line end drops that one only", () => {
  expect(restoreLineEnds("a\r\nb\nc", "ab\nc")).toBe("ab\nc");
  expect(restoreLineEnds("a\r\nb\nc", "a\nbc")).toBe("a\r\nbc");
});

test("a text with no line end gets the typed LF; emptying works", () => {
  expect(restoreLineEnds("abc", "a\nbc")).toBe("a\nbc");
  expect(restoreLineEnds("a\r\nb", "")).toBe("");
});
