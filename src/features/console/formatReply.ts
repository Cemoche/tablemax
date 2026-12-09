import { strings } from "../../lib/strings";
import type { RespReply } from "../../lib/types";

/**
 * A console reply as lines of text, in the style of `redis-cli`.
 *
 * A reply is data from the server, never markup and never trusted:
 *
 * - It only ever becomes plain strings (the log puts them in text nodes).
 * - Nothing in it can act on the screen: control characters (ESC and the ANSI sequences it
 *   starts, line breaks, NUL…), characters nobody can see and characters that reorder the
 *   text around them are written as escapes (`\n`, `\x1b`, `\xe2\x80\xae`). The character
 *   classes are those of the key labels (`HIDDEN` in `features/keys/keyLabel.ts`) plus C0,
 *   DEL and lone surrogates. `inertText` stays local on purpose: `visibleText` there also
 *   escapes what Unicode normalization (NFC) would change and the spaces at the ends, rules
 *   made to tell two key names apart, which would only garble a value that is shown, not
 *   identified.
 * - Its size is bounded whatever the server (or a future backend) sends: lines, characters,
 *   nesting. What is left out is said in the lines themselves, with the real sizes when the
 *   reply gives them.
 */

/** Lines kept of one reply (the backend sends 10 000 elements at most: spec, « Console »). */
export const MAX_REPLY_LINES = 10_000;
/** Characters kept of one reply, escapes included. */
export const MAX_REPLY_CHARS = 1_000_000;
/** UTF-16 units read of one string before it is cut (the backend's own cut is 10 000 characters). */
export const MAX_TEXT_CHARS = 10_000;
/** Levels of arrays shown; a deeper one is replaced by a note. */
export const MAX_DEPTH = 16;

const S = strings.console.reply;

// What cannot be shown as itself: controls (C0, DEL, C1), format characters (zero-width,
// bidirectional, soft hyphen, BOM, tags), line and paragraph separators, private use,
// unassigned, lone surrogates, everything a font ignores by default, and every space but
// U+0020. The classes of the key labels' `HIDDEN`, plus C0 / DEL and lone surrogates: a reply
// holds them raw, a key name reaches the interface already escaped.
const HIDDEN = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Co}\p{Cn}\p{Cs}\p{Default_Ignorable_Code_Point}]|(?! )\p{Zs}/gu;

const NAMED: Record<string, string> = { "\n": "\\n", "\r": "\\r", "\t": "\\t", "\u0007": "\\a", "\b": "\\b" };

const encoder = new TextEncoder();
/** `char` the way `redis-cli` writes a byte it cannot print: `\n`…, else `\xHH` per UTF-8 byte. */
function escapeChar(char: string): string {
  const named = NAMED[char];
  if (named) return named;
  let out = "";
  for (const b of encoder.encode(char)) out += `\\x${b.toString(16).padStart(2, "0")}`;
  return out;
}

/**
 * `text` with nothing that acts on the screen or hides: plain text for a text node.
 * Backslashes are left alone (see `quoted` for a string shown between quotes).
 */
export function inertText(text: string): string {
  return text.replace(HIDDEN, escapeChar);
}

/**
 * Where to cut `text` at `max` units or less without splitting an escape (`\\`, `\"`, `\n`,
 * `\xHH`) or a surrogate pair.
 */
function cutPoint(text: string, max: number): number {
  let i = 0;
  while (i < max && i < text.length) {
    const c = text.charCodeAt(i);
    const n = c === 0x5c ? (text[i + 1] === "x" ? 4 : 2) : c >= 0xd800 && c <= 0xdbff ? 2 : 1;
    if (i + n > max) break;
    i += n;
  }
  return i;
}

/** What is left to write of one reply. */
interface Budget {
  lines: number;
  chars: number;
  /** Something was left out because the budget ran out (not because the backend cut it). */
  spent: boolean;
}

/**
 * At most `MAX_TEXT_CHARS` units of `text`, made inert by `escape`, cut again to what the
 * budget still allows. `cut` says whether anything was left out here.
 */
function bounded(text: string, budget: Budget, escape: (raw: string) => string): { shown: string; cut: boolean } {
  // Slice before any regular expression: the whole value may be hundreds of megabytes.
  const raw = text.length > MAX_TEXT_CHARS ? text.slice(0, cutPoint(text, MAX_TEXT_CHARS)) : text;
  const escaped = escape(raw);
  const room = Math.max(budget.chars, 0);
  const shown = escaped.length > room ? escaped.slice(0, cutPoint(escaped, room)) : escaped;
  budget.chars -= shown.length;
  if (shown.length < escaped.length) budget.spent = true;
  return { shown, cut: raw.length < text.length || shown.length < escaped.length };
}

/**
 * A bulk string between double quotes, as `redis-cli` prints it. `binary`: the text is
 * already the backend's escaped form (`\\`, `\xHH`), so its backslashes are not doubled.
 */
function quoted(raw: string, binary: boolean): string {
  const text = binary ? raw : raw.replace(/\\/g, "\\\\");
  return inertText(text.replace(/"/g, '\\"'));
}

const count = (n: unknown): number | null => (typeof n === "number" && Number.isFinite(n) && n >= 0 ? n : null);

function line(budget: Budget, text: string): string[] {
  budget.lines -= 1;
  return [text];
}

function format(reply: RespReply, depth: number, budget: Budget): string[] {
  // The wire type says this cannot happen; a reply is still checked like any outside data.
  const r = reply as { t?: unknown; v?: unknown } | null;
  if (typeof r !== "object" || r === null) return line(budget, S.unknown);
  switch (r.t) {
    case "nil":
      return line(budget, S.nil);
    case "int":
      return line(budget, S.integer(Number.isSafeInteger(r.v) ? String(r.v) : inertText(String(r.v).slice(0, 40))));
    case "bigInt":
      return line(budget, S.integer(inertText(String(r.v).slice(0, 40))));
    case "simple": {
      const { shown, cut } = bounded(String(r.v), budget, inertText);
      return line(budget, cut ? shown + S.textCut : shown);
    }
    case "error": {
      const { shown, cut } = bounded(String(r.v), budget, inertText);
      return line(budget, S.error(cut ? shown + S.textCut : shown));
    }
    case "bulk": {
      const v = (typeof r.v === "object" && r.v !== null ? r.v : {}) as Partial<Extract<RespReply, { t: "bulk" }>["v"]>;
      const binary = v.binary === true;
      const { shown, cut } = bounded(String(v.text ?? ""), budget, (raw) => quoted(raw, binary));
      const len = count(v.len);
      const note = cut || v.truncated === true ? (len === null ? S.textCut : S.bulkCut(len)) : "";
      return line(budget, `"${shown}"${note}`);
    }
    case "array": {
      const v = (typeof r.v === "object" && r.v !== null ? r.v : {}) as Partial<Extract<RespReply, { t: "array" }>["v"]>;
      const items = Array.isArray(v.items) ? v.items : [];
      const total = Math.max(count(v.len) ?? 0, items.length);
      if (total === 0 && v.truncated !== true) return line(budget, S.emptyArray);
      if (depth >= MAX_DEPTH) return line(budget, S.tooDeep);
      const out: string[] = [];
      const width = String(items.length).length;
      let shown = 0;
      // Stops as soon as the budget is spent: a million items cost what the first lines cost.
      for (; shown < items.length && budget.lines > 0 && budget.chars > 0; shown++) {
        const prefix = `${String(shown + 1).padStart(width)}) `;
        const pad = " ".repeat(prefix.length);
        const sub = format(items[shown], depth + 1, budget);
        for (let j = 0; j < sub.length; j++) out.push((j === 0 ? prefix : pad) + sub[j]);
        budget.chars -= prefix.length * sub.length;
      }
      if (shown < items.length) budget.spent = true;
      if (total > shown) out.push(...line(budget, S.more(total - shown)));
      else if (v.truncated === true) out.push(...line(budget, S.moreUnknown));
      return out;
    }
    default:
      return line(budget, S.unknown);
  }
}

/**
 * The lines of `reply`, like `redis-cli` prints it: `(nil)`, `(integer) 5`, `"text"`,
 * `(error) …`, numbered arrays with nested ones indented, `(empty array)`, and « … N more »
 * where the reply was cut (by the backend or here).
 */
export function formatReply(reply: RespReply): string[] {
  const budget: Budget = { lines: MAX_REPLY_LINES, chars: MAX_REPLY_CHARS, spent: false };
  const out = format(reply, 0, budget);
  if (budget.spent) out.push(S.replyCut);
  return out;
}

/** The reply's type and size, shown beside it (`array · 3 items`, `bulk string · 12 bytes`). */
export function replyType(reply: RespReply): string {
  const T = strings.console.types;
  const r = reply as { t?: unknown; v?: unknown } | null;
  const v = (typeof r?.v === "object" && r.v !== null ? r.v : {}) as { len?: unknown; items?: unknown };
  const sized = (name: string, size: string | null) => (size === null ? name : strings.console.typeWithSize(name, size));
  switch (r?.t) {
    case "nil":
      return T.nil;
    case "int":
    case "bigInt":
      return T.int;
    case "simple":
      return T.simple;
    case "error":
      return T.error;
    case "bulk": {
      const len = count(v.len);
      return sized(T.bulk, len === null ? null : strings.console.bulkSize(len));
    }
    case "array": {
      const len = count(v.len) ?? (Array.isArray(v.items) ? v.items.length : null);
      return sized(T.array, len === null ? null : strings.console.arraySize(len));
    }
    default:
      return T.unknown;
  }
}
