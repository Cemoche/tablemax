import { expect, test } from "vitest";
import { ERROR_TEXT_MAX_CHARS, boundedErrorText } from "./errorPanel";

test("bounded_error_text: an Error's message, any value's text, nothing for none, cut when long", () => {
  expect(boundedErrorText(new Error("boom"))).toBe("boom");
  expect(boundedErrorText("plain")).toBe("plain");
  expect(boundedErrorText(undefined)).toBe("");
  expect(boundedErrorText(null)).toBe("");
  expect(boundedErrorText(new Error("   "))).toBe("");
  const cut = boundedErrorText("x".repeat(ERROR_TEXT_MAX_CHARS + 50));
  expect(cut).toHaveLength(ERROR_TEXT_MAX_CHARS);
  expect(cut.endsWith("…")).toBe(true);
});

test("bounded_error_text_never_throws: a value whose text cannot be taken gives nothing", () => {
  expect(boundedErrorText(Object.create(null))).toBe("");
  const hostile = {
    toString() {
      throw new Error("no");
    },
  };
  expect(boundedErrorText(hostile)).toBe("");
});

test("bounded_error_text_strips: direction and control characters are removed, tab and newline stay", () => {
  expect(boundedErrorText(new Error("a\u202Eb\u0007c\u0000d\te\nf"))).toBe("abcd\te\nf");
});

test("bounded_error_text_cuts_by_code_point: a pair on the cut is never split", () => {
  const text = "x".repeat(ERROR_TEXT_MAX_CHARS - 2) + "😀😀😀";
  const cut = boundedErrorText(text);
  expect([...cut]).toHaveLength(ERROR_TEXT_MAX_CHARS);
  expect(cut.endsWith("😀…")).toBe(true);
  expect(cut).not.toMatch(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/);
});
