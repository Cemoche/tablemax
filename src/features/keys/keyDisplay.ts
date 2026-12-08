import { strings } from "../../lib/strings";

// How a key name is SHOWN (header, delete dialog, tab title). Display only: nothing reads a
// label back, every action takes the key from the tab's `ObjectRef`.
//
// The same rules as `keyLabel.ts` of the key sidebar (plan redis-01 Task 8, PR #480), written
// here because that file is not merged yet: whichever of the two pull requests merges second
// replaces this file by that one (`keyLabel`, `visibleText`, `LABEL_MAX` have the same shape).
//
// A key reaches the interface in the escaped form of `driver/redis/key.rs`: UTF-8 text as
// is, `\\` for a backslash, `\xHH` for a control byte or a byte that is not UTF-8. That form
// still lets through characters nobody can see, or that reorder the text around them
// (zero-width and bidirectional controls, odd spaces, unassigned code points…): a name
// would read as another one. They are written with the same `\xHH` escape, byte by byte, so
// a label is another escaped spelling of the same bytes (the backend's `unescape`, and
// `redis-cli` between quotes, give the same key for both) and two names never share one.

/** A name longer than this (UTF-16 units) is shown cut: megabyte names stay out of the DOM. */
export const LABEL_MAX = 256;

// Invisible, reordering or indistinguishable code points: controls (C1; C0 and DEL are
// already escaped), format characters (zero-width, bidi, soft hyphen, BOM, tags), line and
// paragraph separators, private use, unassigned, everything a font ignores by default
// (variation selectors, fillers…) and every space but U+0020.
const HIDDEN = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Co}\p{Cn}\p{Default_Ignorable_Code_Point}]|(?! )\p{Zs}/gu;
/** Spaces at the ends cannot be seen either. */
const EDGE_SPACES = /^ +| +$/g;
/** Combining marks: escaped when the text is not composed (NFC), where "é" has two spellings. */
const MARKS = /\p{M}/gu;

const encoder = new TextEncoder();
function bytesOf(char: string): string {
  let out = "";
  for (const b of encoder.encode(char)) out += `\\x${b.toString(16).padStart(2, "0")}`;
  return out;
}

/** `text` with every character that cannot be told apart on screen written `\xHH`. */
export function visibleText(text: string): string {
  const shown = text.replace(HIDDEN, bytesOf).replace(EDGE_SPACES, (run) => "\\x20".repeat(run.length));
  return shown.normalize("NFC") === shown ? shown : shown.replace(MARKS, bytesOf);
}

/**
 * Where to cut `text` at `max` units or less without splitting an escape (`\\`, `\xHH`) or
 * a surrogate pair. `text` starts on such a boundary (a whole name).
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

/** The labels of the last long names: a megabyte name is read once, not at every render. */
const longLabels = new Map<string, string>();
const LONG_LABELS_KEPT = 32;

/**
 * The label of a key name: `visibleText`, and for a name over `LABEL_MAX` its start, its
 * length and a fingerprint of the whole name, so that long names with the same start still
 * differ. Never more than a few hundred characters, whatever the name.
 */
export function keyLabel(name: string): string {
  if (name.length <= LABEL_MAX) return visibleText(name);
  const known = longLabels.get(name);
  if (known !== undefined) return known;
  const head = name.slice(0, cutPoint(name, LABEL_MAX));
  const label = strings.keyTab.longName(visibleText(head), name.length, fingerprint(name));
  if (longLabels.size >= LONG_LABELS_KEPT) longLabels.delete(longLabels.keys().next().value as string);
  longLabels.set(name, label);
  return label;
}
