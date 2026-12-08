import { expect, test } from "vitest";
import { LABEL_MAX, fingerprint, keyLabel, visibleText } from "./keyDisplay";
import { quoteArg } from "./stringFormat";

/** Mirror of `unescape` in `src-tauri/src/driver/redis/key.rs`: the bytes of an escaped key. */
function unescape(s: string): number[] {
  const out: number[] = [];
  const chars = [...s];
  for (let i = 0; i < chars.length; i++) {
    if (chars[i] !== "\\") {
      out.push(...new TextEncoder().encode(chars[i]));
      continue;
    }
    const next = chars[++i];
    if (next === "\\") out.push(0x5c);
    else if (next === "x" && /^[0-9a-fA-F]{2}$/.test(chars.slice(i + 1, i + 3).join(""))) {
      out.push(Number.parseInt(chars.slice(i + 1, i + 3).join(""), 16));
      i += 2;
    } else throw new Error(`invalid escape in ${JSON.stringify(s)}`);
  }
  return out;
}

test("plain_text_is_unchanged: printable text and the backend's escapes are shown as they are", () => {
  for (const name of ["user:1", "café", "日本語", "a b", "a  b", "emoji \u{1f642}", "a\\x00b", "back\\\\slash", "\\xff\\xfe", "<b>x</b>", ""]) {
    expect(visibleText(name)).toBe(name);
    expect(keyLabel(name)).toBe(name);
  }
});

test("invisible_and_bidi_characters_are_shown_as_bytes: nothing the eye cannot see stays in a label", () => {
  expect(visibleText("a\u200bb")).toBe("a\\xe2\\x80\\x8bb"); // zero-width space
  expect(visibleText("a\u200db")).toBe("a\\xe2\\x80\\x8db"); // zero-width joiner
  expect(visibleText("abc\u202edcba")).toBe("abc\\xe2\\x80\\xaedcba"); // right-to-left override
  expect(visibleText("\u2066x\u2069")).toBe("\\xe2\\x81\\xa6x\\xe2\\x81\\xa9"); // isolates
  expect(visibleText("a\u200eb\u200fc")).toBe("a\\xe2\\x80\\x8eb\\xe2\\x80\\x8fc"); // marks
  expect(visibleText("a\u00a0b")).toBe("a\\xc2\\xa0b"); // no-break space
  expect(visibleText("\ufeffkey")).toBe("\\xef\\xbb\\xbfkey"); // byte order mark
  expect(visibleText("a\u2028b")).toBe("a\\xe2\\x80\\xa8b"); // line separator
  expect(visibleText("a\u00adb")).toBe("a\\xc2\\xadb"); // soft hyphen
  expect(visibleText("a\u0085b")).toBe("a\\xc2\\x85b"); // C1 control
  expect(visibleText("a\ufe0fb")).toBe("a\\xef\\xb8\\x8fb"); // variation selector
  expect(visibleText("a\u{e0041}b")).toBe("a\\xf3\\xa0\\x81\\x81b"); // tag character
  expect(visibleText(" a ")).toBe("\\x20a\\x20"); // spaces at the ends
  // A decomposed accent (not NFC) shows its combining mark; the composed letter stays.
  expect(visibleText("cafe\u0301")).toBe("cafe\\xcc\\x81");
  expect(visibleText("café")).toBe("café");
});

test("display_is_never_lossy: two different names never get the same label", () => {
  const pairs: [string, string][] = [
    ["ab", "a\u200bb"],
    ["a", "a "],
    ["a", " a"],
    ["a b", "a\u00a0b"],
    ["abc", "abc\u202e"],
    ["invoice\u202efdp.exe", "invoicefdp.exe"],
    ["a\u200bb", "a\\\\xe2\\\\x80\\\\x8bb"], // the real character, and a key that spells its escape
    ["a ", "a\\\\x20"],
    ["a\u200cb", "a\u200db"],
    ["café", "cafe\u0301"],
    ["cart\u2066:1", "cart\u2069:1"],
  ];
  for (const [a, b] of pairs) {
    expect(keyLabel(a), `${JSON.stringify(a)} / ${JSON.stringify(b)}`).not.toBe(keyLabel(b));
    for (const label of [keyLabel(a), keyLabel(b)]) {
      expect(label).not.toMatch(/[\u200b-\u200f\u202a-\u202e\u2066-\u2069\u00a0]/);
    }
  }
});

test("display_is_never_lossy: a label is another escaped spelling of the same bytes (random names)", () => {
  const pieces = ["a", "B", ":", " ", "é", "e\u0301", "日", "\u{1f642}", "\\\\", "\\x00", "\\xff", "\\x0a", "x", "0", "\u200b", "\u200d", "\u202e", "\u00a0", "\ufeff", "\u2028", "\u00ad", "\ufe0f", "\u{e0041}"];
  let seed = 304;
  const rand = (n: number) => {
    seed = (Math.imul(seed, 1103515245) + 12345) >>> 0;
    return seed % n;
  };
  const seen = new Map<string, string>();
  for (let i = 0; i < 3000; i++) {
    let name = "";
    for (let n = rand(12); n > 0; n--) name += pieces[rand(pieces.length)];
    const label = keyLabel(name);
    expect(unescape(label), JSON.stringify(name)).toEqual(unescape(name));
    // And so: one label, one name.
    const other = seen.get(label);
    if (other !== undefined) expect(other).toBe(name);
    seen.set(label, name);
  }
});

test("a label goes through redis-cli quoting to the same bytes (the delete dialog's command)", () => {
  expect(quoteArg(visibleText("a\u202eb"))).toBe('"a\\xe2\\x80\\xaeb"');
  expect(quoteArg(visibleText(" a"))).toBe('"\\x20a"');
});

test("long_names_are_cut: megabytes stay out of the page, the length and a fingerprint tell them apart", () => {
  const at = "k".repeat(LABEL_MAX);
  expect(keyLabel(at)).toBe(at);
  const long = "k".repeat(LABEL_MAX + 1);
  expect(keyLabel(long)).toBe(`${at}… (257 characters, #${fingerprint(long)})`);
  // The cut never splits an escape or a surrogate pair.
  const escapes = "k" + "\\xff".repeat(200);
  expect(keyLabel(escapes).startsWith("k" + "\\xff".repeat(63) + "… (801 characters")).toBe(true);
  const pairs = "k" + "\u{1f642}".repeat(200);
  expect(keyLabel(pairs).startsWith("k" + "\u{1f642}".repeat(127) + "… (")).toBe(true);
  // A megabyte of hidden characters: a few hundred visible ones, none of them raw. The head
  // is cut before its characters are spelled out (256 of them, 12 characters each).
  const huge = "k:" + "\u202e".repeat(1_000_000);
  expect(keyLabel(huge).length).toBeLessThan(LABEL_MAX * 12 + 64);
  expect(keyLabel(huge).includes("\u202e")).toBe(false);
  const big = "user:" + "a".repeat(1_000_000);
  expect(keyLabel(big).length).toBeLessThan(300);
  // The same start and the same length, another key: another label.
  const twin = big.slice(0, -1) + "b";
  expect(keyLabel(twin)).not.toBe(keyLabel(big));
  // Asked again (every render of the tab bar): the same label.
  expect(keyLabel(big)).toBe(keyLabel(big));
});
