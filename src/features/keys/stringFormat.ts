// A Redis string is any byte string (spec R5): it comes in base64 and the interface chooses
// how to show it (Text, JSON or Hex). A key comes in the escaped form of
// src-tauri/src/driver/redis/key.rs: UTF-8 text as is, "\\" for a backslash, "\xHH" for a
// control byte or a byte that is not UTF-8. Pure functions, no DOM.
import { prettyJson } from "../grid/prettyJson";

export type StringFormat = "json" | "text" | "hex";

/** What `keyStringValue` loads first, and at most with `full` (value.rs MAX_EDIT_BYTES). */
export const PREVIEW_BYTES = 1024 * 1024;
export const WHOLE_BYTES = 16 * 1024 * 1024;
/** The hex view draws 16 bytes a line in the page: it stops here (4,096 lines). */
export const HEX_VIEW_BYTES = 64 * 1024;
/**
 * JSON is looked for, and indented, up to this size only: parsing and re-indenting run on
 * the main thread, and megabytes of them would freeze the window. A longer value is text.
 */
export const JSON_VIEW_BYTES = PREVIEW_BYTES;
/** The bytes of the grid's binary preview (value.rs BYTES_PREVIEW). */
export const HEX_PREVIEW_BYTES = 64;

/**
 * The bytes of a base64 text, at most `maxBytes` of them (the rest is not even decoded).
 * Throws on text that is not base64.
 */
export function decodeBase64(s: string, maxBytes = Number.POSITIVE_INFINITY): Uint8Array {
  // Whole groups of four characters only: three bytes each.
  const chars = Number.isFinite(maxBytes) ? Math.ceil(Math.max(0, maxBytes) / 3) * 4 : s.length;
  const binary = atob(chars < s.length ? s.slice(0, chars) : s);
  const n = Math.min(binary.length, maxBytes);
  const out = new Uint8Array(n);
  for (let i = 0; i < n; i++) out[i] = binary.charCodeAt(i);
  return out;
}

const HEX = "0123456789abcdef";
const hex2 = (b: number) => HEX[b >> 4] + HEX[b & 15];

/**
 * The length of the well-formed UTF-8 sequence at `i` (1 to 4), or 0 when the byte there
 * starts none (Unicode table 3-7: no overlong form, no surrogate, nothing above U+10FFFF).
 */
function sequenceAt(b: Uint8Array, i: number): number {
  const b0 = b[i];
  if (b0 < 0x80) return 1;
  const cont = (j: number, lo = 0x80, hi = 0xbf) => j < b.length && b[j] >= lo && b[j] <= hi;
  if (b0 >= 0xc2 && b0 <= 0xdf) return cont(i + 1) ? 2 : 0;
  if (b0 >= 0xe0 && b0 <= 0xef) {
    const ok = b0 === 0xe0 ? cont(i + 1, 0xa0) : b0 === 0xed ? cont(i + 1, 0x80, 0x9f) : cont(i + 1);
    return ok && cont(i + 2) ? 3 : 0;
  }
  if (b0 >= 0xf0 && b0 <= 0xf4) {
    const ok = b0 === 0xf0 ? cont(i + 1, 0x90) : b0 === 0xf4 ? cont(i + 1, 0x80, 0x8f) : cont(i + 1);
    return ok && cont(i + 2) && cont(i + 3) ? 4 : 0;
  }
  return 0;
}

/** The text of `bytes` when they are valid UTF-8 (kept exactly, a leading BOM included); else null. */
export function utf8Text(bytes: Uint8Array): string | null {
  try {
    return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
  } catch {
    return null;
  }
}

/**
 * `bytes` without a multi-byte character cut at their end: the first part of a longer value
 * may stop in the middle of one, which does not make the value binary.
 */
export function completeUtf8(bytes: Uint8Array): Uint8Array {
  // The last character starts at most three bytes before the end.
  for (let back = 1; back <= 3 && back <= bytes.length; back++) {
    const b = bytes[bytes.length - back];
    if (b < 0x80) return bytes;
    if (b >= 0xc0) {
      // Not a lead byte of UTF-8 at all: the value is binary, nothing to repair.
      if (b < 0xc2 || b > 0xf4) return bytes;
      const need = b >= 0xf0 ? 4 : b >= 0xe0 ? 3 : 2;
      return need > back ? bytes.subarray(0, bytes.length - back) : bytes;
    }
  }
  return bytes;
}

/**
 * The escaped form of `bytes` (mirror of `driver::redis::key::escape`): UTF-8 text as is,
 * `\\` for a backslash, `\xHH` (lower-case) for a control byte or a byte that is not UTF-8.
 */
export function escapeBytes(bytes: Uint8Array): string {
  const parts: string[] = [];
  let chunk = "";
  const flush = () => {
    parts.push(chunk);
    chunk = "";
  };
  const decoder = new TextDecoder("utf-8", { ignoreBOM: true });
  let i = 0;
  while (i < bytes.length) {
    const n = sequenceAt(bytes, i);
    const b = bytes[i];
    if (n === 0) chunk += "\\x" + hex2(b);
    else if (n > 1) chunk += decoder.decode(bytes.subarray(i, i + n));
    else if (b === 0x5c) chunk += "\\\\";
    else if (b < 0x20 || b === 0x7f) chunk += "\\x" + hex2(b);
    else chunk += String.fromCharCode(b);
    i += n || 1;
    if (chunk.length >= 8192) flush();
  }
  flush();
  return parts.join("");
}

/** `bytes` as text: strict UTF-8 as is, else their escaped form (`escapeBytes`). */
export function asText(bytes: Uint8Array): string {
  return utf8Text(bytes) ?? escapeBytes(bytes);
}

/**
 * `text` indented when it is a JSON object or array (numbers, key order and string contents
 * as written: `prettyJson`); null for anything else, a JSON scalar included (a counter
 * "42" reads as text, like the cells of the collections), and for a text over
 * JSON_VIEW_BYTES, which is not even parsed.
 */
export function asJson(text: string): string | null {
  // A character is at least one byte: a longer text is over the limit whatever it holds.
  if (text.length > JSON_VIEW_BYTES) return null;
  const start = text.trimStart()[0];
  if (start !== "{" && start !== "[") return null;
  try {
    JSON.parse(text);
  } catch {
    return null;
  }
  return prettyJson(text);
}

/** The view a value opens in: a JSON object or array, else UTF-8 text, else bytes. */
export function detectFormat(bytes: Uint8Array): StringFormat {
  const text = utf8Text(bytes);
  if (text === null) return "hex";
  return bytes.length > JSON_VIEW_BYTES || asJson(text) === null ? "text" : "json";
}

/** `bytes` in lower-case hex, no separator: the grid's binary preview (`hexPreview`). */
export function hexOf(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i++) out += hex2(bytes[i]);
  return out;
}

/**
 * A hex dump, 16 bytes a line: the offset (8 hex digits), the bytes in two groups of
 * eight, then their printable ASCII between bars (a dot for anything else).
 */
export function hexDump(bytes: Uint8Array): string[] {
  const lines: string[] = [];
  for (let at = 0; at < bytes.length; at += 16) {
    let hex = "";
    let ascii = "";
    for (let j = 0; j < 16; j++) {
      if (j === 8) hex += " ";
      if (at + j < bytes.length) {
        const b = bytes[at + j];
        hex += " " + hex2(b);
        ascii += b >= 0x20 && b < 0x7f ? String.fromCharCode(b) : ".";
      } else hex += "   ";
    }
    lines.push(`${at.toString(16).padStart(8, "0")} ${hex}  |${ascii}|`);
  }
  return lines;
}

/** One unit of an escaped key: a character, or a byte written `\\` or `\xHH`. */
const ESCAPED_UNIT = /\\x[0-9a-fA-F]{2}|\\\\|[\s\S]/gu;

/** What `redis-cli` reads bare: no space, quote, backslash, control character or comment mark. */
const BARE = /^[^\s"'\\#\p{Cc}]+$/u;

/**
 * The escaped key `key` as `redis-cli` takes it as one argument: bare when that is safe,
 * else between double quotes with `\"`, `\\`, `\n`, `\r`, `\t` and `\xHH` (same cases as the
 * backend's `quote_arg`). Other text, accents included, stays as written.
 */
export function quoteArg(key: string): string {
  if (BARE.test(key)) return key;
  let out = '"';
  for (const unit of key.match(ESCAPED_UNIT) ?? []) {
    if (unit === '"') out += '\\"';
    else if (unit.length === 4 && unit[0] === "\\") {
      const b = unit.slice(2).toLowerCase();
      out += b === "0a" ? "\\n" : b === "0d" ? "\\r" : b === "09" ? "\\t" : "\\x" + b;
    } else if (unit === "\\") out += "\\\\";
    else out += unit;
  }
  return out + '"';
}

/**
 * Characters that draw nothing, or reorder what is drawn around them: format controls
 * (bidi overrides and isolates, marks, zero-width characters, the BOM, soft hyphen), the C1
 * controls, line and paragraph separators, and every space but the ASCII one.
 */
const UNSEEN = /[\p{Cf}\p{Cc}\p{Zl}\p{Zp}\u00a0\u1680\u2000-\u200a\u202f\u205f\u3000]/gu;
const utf8Encoder = new TextEncoder();

/**
 * An escaped key as it is DRAWN: the characters of `UNSEEN` are written as their UTF-8
 * bytes (`\xe2\x80\xae` for U+202E), so a name cannot hide a character nor be reordered on
 * screen, and two keys that differ by one never look the same. Still the key's exact bytes
 * (the backend reads `\xHH` back to them, and so does `redis-cli` between quotes); the key
 * itself, as sent and copied, is never changed.
 */
export function visibleKey(name: string): string {
  return name.replace(UNSEEN, (ch) => {
    let out = "";
    for (const b of utf8Encoder.encode(ch)) out += "\\x" + hex2(b);
    return out;
  });
}

/** `visibleKey` cut to `max` characters (`cutEscaped`); only the start of a huge name is read. */
export function shownKey(name: string, max: number): string {
  // Past `max` nothing is kept: the few characters more only tell the cut that there is more.
  return cutEscaped(visibleKey(name.length > max ? name.slice(0, max + 8) : name), max);
}

/**
 * At most `max` characters of an escaped key for display, then "…": never half an escape
 * sequence (`\xHH`, `\\`) nor half a surrogate pair. The key itself is never changed.
 */
export function cutEscaped(name: string, max: number): string {
  if (name.length <= max) return name;
  let out = "";
  ESCAPED_UNIT.lastIndex = 0;
  for (let m = ESCAPED_UNIT.exec(name); m && out.length + m[0].length <= max; m = ESCAPED_UNIT.exec(name)) {
    out += m[0];
  }
  ESCAPED_UNIT.lastIndex = 0;
  return out + "…";
}
