import { strings } from "../../lib/strings";
import { cutText, visibleName } from "./fieldNames";

// A lossless, lazy reader of the relaxed Extended JSON the backend sends for a document
// (`PageDoc.ejson`, `documentGet`). It never runs `JSON.parse` on a document: an Int64 past
// 2^53 is a bare number there, and a JavaScript number would round it. Values are spans
// (offsets) of the text; a number stays its digits, a string is decoded only for what is
// shown or copied. Each level is read when it is asked for (a tree node expanded), with a
// loop, not a recursion: a 16 MiB document or 200 levels of nesting cost one pass over the
// part that is opened, and nothing is read before.

/** Where a value sits in the text: `src.slice(start, end)` is its JSON. */
export interface Span {
  kind: "object" | "array" | "string" | "number" | "true" | "false" | "null";
  start: number;
  end: number;
}

/** A member of an object (its decoded name) or an element of an array (its index). */
export interface Child {
  key: string;
  value: Span;
}

/** Children shown at once under a node; "… N more" shows the next ones. */
export const CHILD_PAGE = 1000;
/** Characters of a string or a name drawn in a row (the rest is cut, the copy is whole). */
export const SHOWN_MAX = 200;
/** A value bigger than this (its JSON) is not sent as a filter: no one filters on a 1 MB array. */
export const FILTER_VALUE_MAX = 16 * 1024;

const isSpace = (c: number) => c === 0x20 || c === 0x0a || c === 0x0d || c === 0x09;

function skipSpace(src: string, i: number): number {
  while (i < src.length && isSpace(src.charCodeAt(i))) i++;
  return i;
}

/** The end of the string token opening at `i` (after its closing quote); -1 when unclosed. */
function stringEnd(src: string, i: number): number {
  for (let j = i + 1; j < src.length; j++) {
    const c = src.charCodeAt(j);
    if (c === 0x5c) j++;
    else if (c === 0x22) return j + 1;
  }
  return -1;
}

/** The value starting at (or after spaces from) `i`; null when the text is not JSON there. */
export function spanAt(src: string, i: number): Span | null {
  const start = skipSpace(src, i);
  if (start >= src.length) return null;
  const c = src[start];
  if (c === '"') {
    const end = stringEnd(src, start);
    return end < 0 ? null : { kind: "string", start, end };
  }
  if (c === "{" || c === "[") {
    // One loop over the container, strings skipped whole: no recursion, any depth.
    let depth = 0;
    for (let j = start; j < src.length; j++) {
      const d = src.charCodeAt(j);
      if (d === 0x22) {
        const e = stringEnd(src, j);
        if (e < 0) return null;
        j = e - 1;
      } else if (d === 0x7b || d === 0x5b) depth++;
      else if (d === 0x7d || d === 0x5d) {
        depth--;
        if (depth === 0) return { kind: c === "{" ? "object" : "array", start, end: j + 1 };
      }
    }
    return null;
  }
  for (const word of ["true", "false", "null"] as const) {
    if (src.startsWith(word, start)) return { kind: word, start, end: start + word.length };
  }
  const m = /-?\d+(\.\d+)?([eE][+-]?\d+)?/y;
  m.lastIndex = start;
  const n = m.exec(src);
  return n ? { kind: "number", start, end: start + n[0].length } : null;
}

/** The whole text as one value (a document: an object); null when it is not JSON. */
export function rootSpan(src: string): Span | null {
  const s = spanAt(src, 0);
  return s && skipSpace(src, s.end) === src.length ? s : null;
}

/** The decoded text of a string token, whole (for a copy). */
export function stringValue(src: string, span: Span): string {
  return JSON.parse(src.slice(span.start, span.end)) as string;
}

/**
 * At most `max` characters of a string token, decoded (for display): a 15 MB string costs
 * what is shown. `cut` says there is more.
 */
export function stringHead(src: string, span: Span, max: number): { text: string; cut: boolean } {
  let out = "";
  let j = span.start + 1;
  const last = span.end - 1;
  while (j < last && out.length < max) {
    const c = src[j];
    if (c !== "\\") {
      out += c;
      j++;
      continue;
    }
    const e = src[j + 1];
    if (e === "u") {
      out += String.fromCharCode(parseInt(src.slice(j + 2, j + 6), 16));
      j += 6;
    } else {
      out += e === "n" ? "\n" : e === "t" ? "\t" : e === "r" ? "\r" : e === "b" ? "\b" : e === "f" ? "\f" : e;
      j += 2;
    }
  }
  return { text: out, cut: j < last };
}

/**
 * The members (object) or elements (array) of `span`, the first `limit` of them, and how many
 * there are in all. One pass over the container.
 */
export function childrenOf(src: string, span: Span, limit = Infinity): { children: Child[]; total: number } {
  const children: Child[] = [];
  let total = 0;
  if (span.kind !== "object" && span.kind !== "array") return { children, total };
  let i = skipSpace(src, span.start + 1);
  if (src[i] === "}" || src[i] === "]") return { children, total };
  while (i < span.end - 1) {
    let key = String(total);
    if (span.kind === "object") {
      const keyEnd = stringEnd(src, i);
      if (keyEnd < 0) break;
      if (total < limit) key = JSON.parse(src.slice(i, keyEnd)) as string;
      i = skipSpace(src, keyEnd);
      i++; // the colon
    }
    const value = spanAt(src, i);
    if (!value) break;
    if (total < limit) children.push({ key, value });
    total++;
    i = skipSpace(src, value.end);
    if (src[i] !== ",") break;
    i = skipSpace(src, i + 1);
  }
  return { children, total };
}

/** The member `key` of an object span, or null. */
export function memberOf(src: string, span: Span, key: string): Span | null {
  if (span.kind !== "object") return null;
  return childrenOf(src, span).children.find((c) => c.key === key)?.value ?? null;
}

/** Text of `span` with the indentation of its first line taken off the next ones. */
export function dedented(src: string, span: Span): string {
  const text = src.slice(span.start, span.end);
  if (!text.includes("\n")) return text;
  const lineStart = src.lastIndexOf("\n", span.start - 1) + 1;
  let indent = 0;
  while (src.charCodeAt(lineStart + indent) === 0x20) indent++;
  if (indent === 0) return text;
  const pad = " ".repeat(indent);
  return text
    .split("\n")
    .map((l, n) => (n > 0 && l.startsWith(pad) ? l.slice(indent) : l))
    .join("\n");
}

/** The BSON types a relaxed Extended JSON value can be told to be. */
export type BsonType = keyof typeof strings.documents.types;

/** What a row shows and what the value menu can do with a value. */
export interface ValueInfo {
  type: BsonType;
  /** An object or an array that is not an Extended JSON wrapper: it opens. */
  container: boolean;
  /** One-line text for a row, escaped and cut (display only). */
  shown: string;
  /** Why "Filter by this value" is off for this value itself (its path aside). */
  filterOff: string | null;
}

/** The Extended JSON wrappers (`{"$oid": …}`), by their first key. */
const WRAPPERS: Record<string, BsonType> = {
  $oid: "objectId",
  $date: "date",
  $numberDecimal: "decimal128",
  $numberLong: "int64",
  $numberInt: "int32",
  $numberDouble: "double",
  $binary: "binary",
  $uuid: "uuid",
  $regularExpression: "regex",
  $timestamp: "timestamp",
  $code: "javascript",
  $symbol: "symbol",
  $minKey: "minKey",
  $maxKey: "maxKey",
  $dbPointer: "dbPointer",
  $undefined: "undefined",
};
/** A wrapper is a few dozen bytes: a bigger object is a document, whatever its first key. */
const WRAPPER_MAX = 4096;

/** Shown text of `s`: cut to SHOWN_MAX, hidden and bidi characters written as escapes. */
export const shownText = (s: string) => visibleName(cutText(s, SHOWN_MAX));

const INT32_MAX = 2n ** 31n - 1n;

/** The wrapper type of an object span, with its members; null for a plain document. */
function wrapperOf(src: string, span: Span): { type: BsonType; members: Child[] } | null {
  if (span.kind !== "object" || span.end - span.start > WRAPPER_MAX) return null;
  const { children } = childrenOf(src, span, 3);
  const first = children[0];
  if (!first) return null;
  const type = WRAPPERS[first.key];
  if (!type) return null;
  // {"$code", "$scope"} and {"$binary": "…", "$type": "…"} (legacy) have two members.
  if (children.length > (first.key === "$code" ? 2 : 1)) return null;
  return { type, members: children };
}

/** A short text for a wrapped value (`{"$oid": "…"}` → the hex). */
function wrapperText(src: string, type: BsonType, members: Child[]): { shown: string; copy: string } {
  const inner = members[0].value;
  const raw = src.slice(inner.start, inner.end);
  if (inner.kind === "string") {
    const v = stringHead(src, inner, SHOWN_MAX);
    const shown = shownText(v.text) + (v.cut ? strings.documents.cutMark : "");
    return { shown, copy: stringValue(src, inner) };
  }
  if (type === "date" || type === "int64") {
    // {"$date": {"$numberLong": "…"}}: a date out of the ISO range, in milliseconds.
    const n = inner.kind === "object" ? childrenOf(src, inner, 1).children[0] : null;
    if (n && n.value.kind === "string") {
      const ms = stringValue(src, n.value);
      return { shown: shownText(ms), copy: ms };
    }
  }
  if (type === "regex" && inner.kind === "object") {
    const p = memberOf(src, inner, "pattern");
    const o = memberOf(src, inner, "options");
    const pattern = p?.kind === "string" ? stringValue(src, p) : "";
    const options = o?.kind === "string" ? stringValue(src, o) : "";
    const text = `/${pattern}/${options}`;
    return { shown: shownText(text), copy: text };
  }
  if (type === "timestamp" && inner.kind === "object") {
    const t = memberOf(src, inner, "t");
    const i = memberOf(src, inner, "i");
    const text = `${t ? src.slice(t.start, t.end) : "?"}, ${i ? src.slice(i.start, i.end) : "?"}`;
    return { shown: text, copy: raw };
  }
  if (type === "binary" && inner.kind === "object") {
    const b = memberOf(src, inner, "base64");
    const text = b?.kind === "string" ? stringHead(src, b, SHOWN_MAX).text : "";
    return { shown: shownText(text), copy: b?.kind === "string" ? stringValue(src, b) : raw };
  }
  const text = src.slice(members[0].value.start, members[0].value.end);
  return { shown: shownText(text.replace(/\s+/g, " ")), copy: text };
}

/** The binary subtype of a `{"$binary": {…}}` value ("04": a UUID). */
function binarySubtype(src: string, members: Child[]): string | null {
  const inner = members[0].value;
  if (inner.kind !== "object") return null;
  const t = memberOf(src, inner, "subType");
  return t?.kind === "string" ? stringValue(src, t).toLowerCase() : null;
}

/** Types no filter can match by equality (deprecated or opaque). */
const NOT_FILTERABLE: Partial<Record<BsonType, true>> = { javascript: true, dbPointer: true, undefined: true, binary: true };

/** The BSON type, the row text and the filter status of a value. */
export function valueInfo(src: string, span: Span): ValueInfo {
  const S = strings.documents;
  const tooBig = span.end - span.start > FILTER_VALUE_MAX ? S.valueMenu.tooLarge : null;
  switch (span.kind) {
    case "string": {
      const v = stringHead(src, span, SHOWN_MAX);
      return { type: "string", container: false, shown: shownText(v.text) + (v.cut ? S.cutMark : ""), filterOff: tooBig };
    }
    case "number": {
      const raw = src.slice(span.start, span.end);
      const fraction = /[.eE]/.test(raw);
      // Relaxed JSON writes Int32 and Int64 alike: past the Int32 range it is an Int64.
      const big = !fraction && (BigInt(raw) > INT32_MAX || BigInt(raw) < -INT32_MAX - 1n);
      return { type: fraction ? "double" : big ? "int64" : "integer", container: false, shown: raw, filterOff: null };
    }
    case "true":
    case "false":
      return { type: "boolean", container: false, shown: span.kind, filterOff: null };
    case "null":
      return { type: "null", container: false, shown: "null", filterOff: null };
    case "array": {
      const n = childrenOf(src, span, 0).total;
      return { type: "array", container: true, shown: S.tree.elements(n), filterOff: tooBig };
    }
    case "object": {
      const w = wrapperOf(src, span);
      if (w) {
        let type = w.type;
        if (type === "binary") {
          const sub = binarySubtype(src, w.members);
          if (sub === "04" || sub === "4" || sub === "03" || sub === "3") type = "uuid";
        }
        const off = NOT_FILTERABLE[type] ? S.valueMenu.notFilterable(S.types[type]) : null;
        return { type, container: false, shown: wrapperText(src, type, w.members).shown, filterOff: off };
      }
      const n = childrenOf(src, span, 0).total;
      return { type: "document", container: true, shown: S.tree.fields(n), filterOff: tooBig };
    }
  }
}

/** What "Copy value" puts on the clipboard: a string's text, a wrapper's inner text, else JSON. */
export function copyValue(src: string, span: Span): string {
  if (span.kind === "string") return stringValue(src, span);
  if (span.kind === "object") {
    const w = wrapperOf(src, span);
    if (w) return wrapperText(src, w.type, w.members).copy;
  }
  return dedented(src, span);
}

/** A path segment MongoDB would not read as a name in a dotted path. */
const needsGetField = (segment: string) => segment === "" || segment.includes(".") || segment.startsWith("$");

/** What "Copy field path" copies: `a.b.0`, or a JSON array of the names when a dot would lie. */
export function fieldPath(path: readonly string[]): string {
  return path.some(needsGetField) ? JSON.stringify(path) : path.join(".");
}

/**
 * Why a value at `path` cannot be filtered on (null: it can). `inArray[i]`: segment `i` is
 * an array index. The backend reaches an odd name (empty, a dot, a leading `$`) with
 * `$getField`, which does not look inside arrays: such a path through an array would match
 * nothing, so it is refused here.
 */
export function pathFilterOff(path: readonly string[], inArray: readonly boolean[]): string | null {
  if (path.length === 0) return strings.documents.valueMenu.noField;
  if (path.some(needsGetField) && inArray.some(Boolean)) return strings.documents.valueMenu.oddNameInArray;
  return null;
}
