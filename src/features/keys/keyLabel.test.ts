import { expect, test } from "vitest";
import { LABEL_MAX, fingerprint, keyLabel, visibleText } from "./keyLabel";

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
  for (const name of ["user:1", "é", "日本語", "a b", "a  b", "emoji 🙂", "a\\x00b", "back\\\\slash", "\\xff\\xfe", "<b>x</b>"]) {
    expect(visibleText(name)).toBe(name);
    expect(keyLabel(name)).toBe(name);
  }
});

test("invisible_and_bidi_characters_are_shown_as_bytes: nothing the eye cannot see stays in a label", () => {
  expect(visibleText("a​b")).toBe("a\\xe2\\x80\\x8bb"); // zero-width space
  expect(visibleText("a‍b")).toBe("a\\xe2\\x80\\x8db"); // zero-width joiner
  expect(visibleText("abc‮dcba")).toBe("abc\\xe2\\x80\\xaedcba"); // right-to-left override
  expect(visibleText("⁦x⁩")).toBe("\\xe2\\x81\\xa6x\\xe2\\x81\\xa9"); // isolates
  expect(visibleText("a b")).toBe("a\\xc2\\xa0b"); // no-break space
  expect(visibleText("﻿key")).toBe("\\xef\\xbb\\xbfkey"); // byte order mark
  expect(visibleText("a b")).toBe("a\\xe2\\x80\\xa8b"); // line separator
  expect(visibleText("a­b")).toBe("a\\xc2\\xadb"); // soft hyphen
  expect(visibleText("a\u0085b")).toBe("a\\xc2\\x85b"); // C1 control
  expect(visibleText("a️b")).toBe("a\\xef\\xb8\\x8fb"); // variation selector
  expect(visibleText("aㅤb")).toBe("a\\xe3\\x85\\xa4b"); // Hangul filler (a letter no font draws)
  expect(visibleText("a\u{e0041}b")).toBe("a\\xf3\\xa0\\x81\\x81b"); // tag character
  expect(visibleText(" a ")).toBe("\\x20a\\x20"); // spaces at the ends
  expect(visibleText("  ")).toBe("\\x20\\x20");
});

test("display_is_never_lossy: two different names never get the same label", () => {
  const pairs: [string, string][] = [
    ["ab", "a​b"],
    ["a", "a "],
    ["a", " a"],
    ["a b", "a b"],
    ["abc", "abc‮"],
    ["a​b", "a\\\\xe2\\\\x80\\\\x8bb"], // the real character, and a key that spells its escape
    ["a ", "a\\\\x20"],
    ["a‌b", "a‍b"],
  ];
  for (const [a, b] of pairs) expect(keyLabel(a), `${JSON.stringify(a)} / ${JSON.stringify(b)}`).not.toBe(keyLabel(b));
});

test("display_is_never_lossy: a label is another escaped spelling of the same bytes (random names)", () => {
  // Pieces an escaped key is made of, with the characters the label rewrites.
  const pieces = ["a", "B", ":", " ", "é", "日", "🙂", "\\\\", "\\x00", "\\xff", "\\x0a", "x", "0", "​", "‍", "‮", " ", "﻿", " ", "­", "️", "\u{e0041}", "\u0301", "\u212b", "\u1161"];
  let seed = 303;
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

test("nfc_and_nfd_names_differ: the same letters spelled with other code points do not look the same", () => {
  const nfc = "caf\u00e9";
  const nfd = "cafe\u0301";
  expect(nfd.normalize("NFC")).toBe(nfc);
  // The composed form is shown as it is; the decomposed one shows its accent as bytes.
  expect(keyLabel(nfc)).toBe("café");
  expect(keyLabel(nfd)).toBe("cafe\\xcc\\x81");
  expect(keyLabel(nfd)).not.toBe(keyLabel(nfc));
  const pairs: [string, string][] = [
    ["\u00c5", "A\u030a"], // Å, and A with a combining ring
    ["\u00c5", "\u212b"], // Å, and the ångström sign (NFC replaces it: no mark to show)
    ["\uac00", "\u1100\u1161"], // a Hangul syllable, and its two jamo
    ["\u1ea1\u0301", "a\u0301\u0323"], // marks in another order
    ["\u03a9", "\u2126"], // omega, and the ohm sign
    ["\u0915\u093c", "\u0958"], // two code points in NFC, and the single letter NFC never keeps
  ];
  for (const [a, b] of pairs) {
    expect(a.normalize("NFC"), a).toBe(b.normalize("NFC"));
    expect(keyLabel(a), `${a} / ${b}`).not.toBe(keyLabel(b));
    // What is left to read in the two labels is not the same text either.
    expect(keyLabel(b)).toContain("\\x");
  }
  // Text in NFC keeps its marks: Arabic vowel signs, a Devanagari vowel sign, Vietnamese.
  for (const name of ["\u0645\u064f", "\u0915\u093f", "Vi\u1ec7t", "\u1ea1\u0301"]) {
    expect(name.normalize("NFC")).toBe(name);
    expect(keyLabel(name)).toBe(name);
  }
});

test("megabyte_name_is_cut: a bounded label with the length and a fingerprint of the whole name", () => {
  const a = `${"k".repeat(600_000)}A${"k".repeat(448_576)}`;
  const b = `${"k".repeat(600_000)}B${"k".repeat(448_576)}`;
  const label = keyLabel(a);
  expect(label.length).toBeLessThan(LABEL_MAX + 80);
  expect(label.startsWith("k".repeat(LABEL_MAX))).toBe(true);
  expect(label).toContain("1,048,577 characters");
  expect(label).toContain(`#${fingerprint(a)}`);
  // Same start, same length, another name: another label.
  expect(keyLabel(b)).not.toBe(label);
  // Hidden characters stay escaped in a cut label, which stays bounded.
  const hidden = keyLabel("​".repeat(5000));
  expect(hidden).not.toContain("​");
  expect(hidden.length).toBeLessThan(LABEL_MAX * 12 + 80);
});

test("a cut never splits an escape or a surrogate pair", () => {
  // The cut would fall inside "\\xff", inside "\\\\", and inside an emoji.
  const inEscape = keyLabel(`${"a".repeat(LABEL_MAX - 2)}\\xff${"b".repeat(100)}`);
  expect(inEscape.startsWith(`${"a".repeat(LABEL_MAX - 2)}…`)).toBe(true);
  const inBackslash = keyLabel(`${"a".repeat(LABEL_MAX - 1)}\\\\${"b".repeat(100)}`);
  expect(inBackslash.startsWith(`${"a".repeat(LABEL_MAX - 1)}…`)).toBe(true);
  const inEmoji = keyLabel(`${"a".repeat(LABEL_MAX - 1)}🙂${"b".repeat(100)}`);
  expect(inEmoji.startsWith(`${"a".repeat(LABEL_MAX - 1)}…`)).toBe(true);
  // An escape that ends exactly at the limit is kept whole.
  const fits = keyLabel(`${"a".repeat(LABEL_MAX - 4)}\\xff${"b".repeat(100)}`);
  expect(fits.startsWith(`${"a".repeat(LABEL_MAX - 4)}\\xff…`)).toBe(true);
});
