import { strings } from "../../lib/strings";

/**
 * How a key name (or a piece of one) is shown. Display only: what the label says is never
 * parsed back, every action takes the key from the data.
 *
 * A key reaches the interface in the escaped form of `driver/redis/key.rs`: UTF-8 text as
 * is, `\\` for a backslash, `\xHH` for a control byte or a byte that is not UTF-8. That form
 * still lets through characters nobody can see or that reorder the text around them
 * (zero-width and bidirectional controls, odd spaces, unassigned code points…): two different
 * keys would look the same, or a name would read as another one. They are shown with the same
 * `\xHH` escape, byte by byte. The label is then another escaped spelling of the same bytes
 * (the backend's `unescape` gives the same key for both), so two different names never get
 * the same label.
 *
 * Two spellings of the same letters also look alike: "é" in one code point (NFC) and "e"
 * followed by a combining accent (NFD, what macOS writes). A name that is not in NFC shows
 * what makes it differ as bytes: its combining marks, its conjoining Hangul jamo, and the
 * characters NFC replaces by another (the ångström sign for "Å").
 */

/** A name longer than this (UTF-16 units) is shown cut: megabyte names stay out of the DOM. */
export const LABEL_MAX = 256;

// Invisible, reordering or indistinguishable code points: controls (C1; C0 and DEL are
// already escaped), format characters (zero-width, bidi, soft hyphen, BOM, tags), line and
// paragraph separators, private use, unassigned, everything a font ignores by default
// (variation selectors, Hangul fillers…) and every space but U+0020.
const HIDDEN = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Co}\p{Cn}\p{Default_Ignorable_Code_Point}]|(?! )\p{Zs}/gu;
/** Spaces at the ends cannot be seen either (the rows keep inner spaces as typed). */
const EDGE_SPACES = /^ +| +$/g;

const encoder = new TextEncoder();
function bytesOf(char: string): string {
  let out = "";
  for (const b of encoder.encode(char)) out += `\\x${b.toString(16).padStart(2, "0")}`;
  return out;
}

// In a name that is not NFC: combining marks, conjoining jamo (they compose syllables).
const COMPOSING = /[\p{M}\u1100-\u11ff\ua960-\ua97f\ud7b0-\ud7ff]/gu;
const NOT_ASCII = /[^\x00-\x7f]/;

/** `text`, not in NFC, with what a normalization would change written `\xHH`. */
function denormalized(text: string): string {
  let out = "";
  for (const char of text.replace(COMPOSING, bytesOf)) {
    // A character NFC replaces by another one (escapes are ASCII: left alone).
    out += char.charCodeAt(0) > 0x7f && char.normalize("NFC") !== char ? bytesOf(char) : char;
  }
  return out;
}

/** `text` with every character that cannot be told apart on screen written `\xHH`. */
export function visibleText(text: string): string {
  const spelled = NOT_ASCII.test(text) && text.normalize("NFC") !== text ? denormalized(text) : text;
  return spelled.replace(HIDDEN, bytesOf).replace(EDGE_SPACES, (run) => "\\x20".repeat(run.length));
}

/**
 * Where to cut `text` at `max` units or less without splitting an escape (`\\`, `\xHH`) or
 * a surrogate pair. `text` starts on such a boundary (a whole name or a piece of the tree).
 */
function cutPoint(text: string, max: number): number {
  let i = 0;
  while (i < max) {
    const c = text.charCodeAt(i);
    const n = c === 0x5c ? (text[i + 1] === "x" ? 4 : 2) : c >= 0xd800 && c <= 0xdbff ? 2 : 1;
    if (i + n > max) break;
    i += n;
  }
  return i;
}

/** 64 bits of the whole name in hex (two FNV-1a style lanes; a mark, not a secure hash). */
export function fingerprint(text: string): string {
  let a = 0x811c9dc5;
  let b = 0x9e3779b9;
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i);
    a = Math.imul(a ^ c, 0x01000193);
    b = Math.imul(b ^ c, 0x85ebca6b);
    b ^= b >>> 13;
  }
  const hex = (n: number) => (n >>> 0).toString(16).padStart(8, "0");
  return hex(a) + hex(b);
}

/**
 * The label of a key name or of a piece of it: `visibleText`, and for a name over
 * `LABEL_MAX` its start, its length and a fingerprint of the whole name, so that long names
 * with the same start still differ.
 */
export function keyLabel(name: string): string {
  if (name.length <= LABEL_MAX) return visibleText(name);
  const head = name.slice(0, cutPoint(name, LABEL_MAX));
  return strings.keySidebar.longName(visibleText(head), name.length, fingerprint(name));
}
