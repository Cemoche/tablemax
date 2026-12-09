import { expect, test } from "vitest";
import { keyClipboardText, unescapeKey } from "./keyName";

const bytes = (escaped: string) => {
  const b = unescapeKey(escaped);
  return b === null ? null : [...b];
};

test("unescape_mirrors_the_backend: text as is, \\\\ a backslash, \\xHH a byte, anything else refused", () => {
  expect(bytes("a:b")).toEqual([0x61, 0x3a, 0x62]);
  expect(bytes("é")).toEqual([0xc3, 0xa9]);
  expect(bytes("🙂")).toEqual([0xf0, 0x9f, 0x99, 0x82]);
  expect(bytes("a\\\\b")).toEqual([0x61, 0x5c, 0x62]);
  expect(bytes("\\x00\\xff\\x0A")).toEqual([0x00, 0xff, 0x0a]);
  // An escaped backslash, then a plain x41.
  expect(bytes("\\\\x41")).toEqual([0x5c, 0x78, 0x34, 0x31]);
  expect(bytes("")).toEqual([]);
  for (const bad of ["\\q", "\\x4", "\\x4g", "a\\", "\\\\\\"]) expect(bytes(bad), bad).toBeNull();
});

test("copy_text_is_the_name: text keys are copied as their real text", () => {
  expect(keyClipboardText("user:1")).toEqual({ text: "user:1", exact: true });
  expect(keyClipboardText("café 🙂")).toEqual({ text: "café 🙂", exact: true });
  // The key a\b travels as a\\b: the name has one backslash.
  expect(keyClipboardText("a\\\\b")).toEqual({ text: "a\\b", exact: true });
  expect(keyClipboardText("C:\\\\dir\\\\x41")).toEqual({ text: "C:\\dir\\x41", exact: true });
  // Control characters are text: a line break, a tab, an escape character.
  expect(keyClipboardText("line\\x0abreak\\x09tab\\x1b")).toEqual({ text: "line\nbreak\ttab\u001b", exact: true });
  // Invisible characters and a byte order mark stay in the name.
  expect(keyClipboardText("\ufeffpay\u200bload")).toEqual({ text: "\ufeffpay\u200bload", exact: true });
  // Bytes written as escapes that are UTF-8 after all.
  expect(keyClipboardText("caf\\xc3\\xa9")).toEqual({ text: "café", exact: true });
  expect(keyClipboardText("")).toEqual({ text: "", exact: true });
});

test("copy_text_falls_back_on_the_escaped_form: bytes that are not UTF-8, a NUL, a broken escape", () => {
  for (const escaped of ["bin\\xff", "\\xc3", "caf\\xe9", "a\\x00b", "\\x00", "\\xed\\xa0\\x80", "bad\\q", "end\\"]) {
    expect(keyClipboardText(escaped), escaped).toEqual({ text: escaped, exact: false });
  }
});

test("a megabyte name is decoded in one pass", () => {
  const escaped = "é\\\\\\x0a🙂".repeat(100_000);
  const { text, exact } = keyClipboardText(escaped);
  expect(exact).toBe(true);
  expect(text).toBe("é\\\n🙂".repeat(100_000));
});
