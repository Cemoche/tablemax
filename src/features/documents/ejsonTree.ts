import { strings } from "../../lib/strings";
import { cutText, visibleName } from "./fieldNames";

// A lossless, lazy reader of the relaxed Extended JSON the backend sends for a document
// (`PageDoc.ejson`, `documentGet`). It never runs `JSON.parse` on a document: an Int64 past
// 2^53 is a bare number there, and a JavaScript number would round it. Values are spans
// (offsets) of the text; a number stays its digits, a string is decoded only for what is
// shown or copied. Each level is read when it is asked for (a tree node expanded), with a
// loop, not a recursion: a 16 MiB document or 200 levels of nesting cost one pass over the
// part that is opened, and nothing is read before.
//
// A document's text is checked once (`readText`): one loop over it, strict JSON, at most
// MAX_DEPTH levels. Malformed or too deep text is refused with its reason (the tree says it in
// place) instead of being shown as a partial tree. The same loop records where each container
// and each long string ends (`TokenIndex`), so a level is listed by stepping over its members,
// never by scanning them again: opening every level costs a few passes over the text in all,
// whatever its depth (#616). Names are only ever strings in arrays (`Child`): no object is
// built from a document's keys, so `__proto__` or `constructor` is a name like any other.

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

/**
 * A work counter a test hands to a reader: the characters it stepped over, for tests that
 * measure cost in characters read, not in time (a string inside a container may be counted
 * twice: an upper bound). The reader keeps no counter of its own: without a meter nothing
 * is counted.
 */
export interface WorkMeter {
  chars: number;
}

const isSpace = (c: number) => c === 0x20 || c === 0x0a || c === 0x0d || c === 0x09;

function skipSpace(src: string, i: number): number {
  while (i < src.length && isSpace(src.charCodeAt(i))) i++;
  return i;
}

/** The end of the string token opening at `i` (after its closing quote); -1 when unclosed. */
function stringEnd(src: string, i: number, meter?: WorkMeter): number {
  for (let j = i + 1; j < src.length; j++) {
    const c = src.charCodeAt(j);
    if (c === 0x5c) j++;
    else if (c === 0x22) {
      if (meter) meter.chars += j + 1 - i;
      return j + 1;
    }
  }
  return -1;
}

/** Levels of nesting a document may have (MongoDB stores at most 100). */
export const MAX_DEPTH = 1000;
/** Strings longer than this get their end recorded; shorter ones are re-read, cheaply. */
const LONG_STRING = 64;

/**
 * Where the containers and long strings of a checked text end: `ends[k]` for the token
 * starting at `starts[k]` (sorted). Stepping over such a value is a lookup, not a scan.
 */
export class TokenIndex {
  private starts = new Int32Array(64);
  private ends = new Int32Array(64);
  private n = 0;
  /** The test's work counter, when it gave one (`readText`); spans read with this index feed it. */
  meter?: WorkMeter;
  /** Records a token start; its end is set later (`close`). Returns its slot. */
  open(start: number): number {
    if (this.n === this.starts.length) {
      const grow = (a: Int32Array) => {
        const b = new Int32Array(a.length * 2);
        b.set(a);
        return b;
      };
      this.starts = grow(this.starts);
      this.ends = grow(this.ends);
    }
    this.starts[this.n] = start;
    return this.n++;
  }
  close(slot: number, end: number) {
    this.ends[slot] = end;
  }
  /** The end of the token starting at `start`, or -1 when it is not recorded. */
  endOf(start: number): number {
    let lo = 0;
    let hi = this.n - 1;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      const v = this.starts[mid];
      if (v === start) return this.ends[mid];
      if (v < start) lo = mid + 1;
      else hi = mid - 1;
    }
    return -1;
  }
}

/** A checked text: its root value and index, or why it cannot be read. */
export interface CheckedText {
  root: Span | null;
  index: TokenIndex | null;
  /** Why the text is refused (a sentence part for `strings.documents.tree.unreadable`). */
  problem: string | null;
}

const NUMBER = /-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?/y;
const HEX4 = /[0-9a-fA-F]{4}/y;

/**
 * Checks `src` as strict JSON (RFC 8259) in one loop, without recursion, and indexes it.
 * Refused: anything malformed (with the one-based position of the first fault), and more
 * than MAX_DEPTH levels of nesting.
 */
export function readText(src: string, meter?: WorkMeter): CheckedText {
  const index = new TokenIndex();
  index.meter = meter;
  // Open containers: their slot in the index, and whether each is an object.
  const slots: number[] = [];
  const isObj: boolean[] = [];
  const bad = (at: number): CheckedText => ({
    root: null,
    index: null,
    problem: strings.documents.tree.notJson(Math.min(at, src.length) + 1),
  });
  const len = src.length;
  if (meter) meter.chars += len;
  let i = skipSpace(src, 0);
  const rootStart = i;
  // Expect a value at i, then what may follow it.
  for (;;) {
    if (i >= len) return bad(i);
    const c = src.charCodeAt(i);
    if (c === 0x7b || c === 0x5b) {
      if (slots.length >= MAX_DEPTH) {
        return { root: null, index: null, problem: strings.documents.tree.tooDeep(MAX_DEPTH) };
      }
      slots.push(index.open(i));
      isObj.push(c === 0x7b);
      i = skipSpace(src, i + 1);
      const close = c === 0x7b ? 0x7d : 0x5d;
      if (src.charCodeAt(i) === close) {
        index.close(slots.pop()!, i + 1);
        isObj.pop();
        i++;
      } else {
        if (c === 0x7b) {
          // The first name.
          const k = checkString(src, i, index);
          if (k < 0) return bad(-k - 1);
          i = skipSpace(src, k);
          if (src.charCodeAt(i) !== 0x3a) return bad(i);
          i = skipSpace(src, i + 1);
        }
        continue;
      }
    } else if (c === 0x22) {
      const e = checkString(src, i, index);
      if (e < 0) return bad(-e - 1);
      i = e;
    } else if (c === 0x74 || c === 0x66 || c === 0x6e) {
      const word = c === 0x74 ? "true" : c === 0x66 ? "false" : "null";
      if (!src.startsWith(word, i)) return bad(i);
      i += word.length;
    } else {
      NUMBER.lastIndex = i;
      const m = NUMBER.exec(src);
      if (!m) return bad(i);
      i += m[0].length;
    }
    // After a value: a comma and the next member, a closing bracket, or the end of the text.
    for (;;) {
      i = skipSpace(src, i);
      const top = slots.length - 1;
      if (top < 0) {
        if (i !== len) return bad(i);
        return { root: spanAt(src, rootStart, index), index, problem: null };
      }
      const d = src.charCodeAt(i);
      if (d === 0x2c) {
        i = skipSpace(src, i + 1);
        if (isObj[top]) {
          const k = checkString(src, i, index);
          if (k < 0) return bad(-k - 1);
          i = skipSpace(src, k);
          if (src.charCodeAt(i) !== 0x3a) return bad(i);
          i = skipSpace(src, i + 1);
        }
        break;
      }
      if (d === (isObj[top] ? 0x7d : 0x5d)) {
        index.close(slots.pop()!, i + 1);
        isObj.pop();
        i++;
        continue;
      }
      return bad(i);
    }
  }
}

/**
 * Checks the string token at `i` (escapes, no raw control character); returns its end, or
 * `-(fault + 1)`. A long string's end is recorded in `index`.
 */
function checkString(src: string, i: number, index: TokenIndex): number {
  if (src.charCodeAt(i) !== 0x22) return -(i + 1);
  for (let j = i + 1; j < src.length; j++) {
    const c = src.charCodeAt(j);
    if (c === 0x22) {
      if (j + 1 - i > LONG_STRING) index.close(index.open(i), j + 1);
      return j + 1;
    }
    if (c < 0x20) return -(j + 1);
    if (c === 0x5c) {
      const e = src.charCodeAt(j + 1);
      if (e === 0x75) {
        HEX4.lastIndex = j + 2;
        if (!HEX4.test(src)) return -(j + 1);
        j += 5;
      } else if (e === 0x22 || e === 0x5c || e === 0x2f || e === 0x62 || e === 0x66 || e === 0x6e || e === 0x72 || e === 0x74) {
        j++;
      } else return -(j + 1);
    }
  }
  return -(src.length + 1);
}

/**
 * The value starting at (or after spaces from) `i`; null when the text is not JSON there.
 * With the text's `index`, a container or a long string is a lookup, not a scan.
 */
export function spanAt(src: string, i: number, index?: TokenIndex | null): Span | null {
  const start = skipSpace(src, i);
  if (start >= src.length) return null;
  const c = src[start];
  const known = index ? index.endOf(start) : -1;
  if (c === '"') {
    const end = known >= 0 ? known : stringEnd(src, start, index?.meter);
    return end < 0 ? null : { kind: "string", start, end };
  }
  if ((c === "{" || c === "[") && known >= 0) return { kind: c === "{" ? "object" : "array", start, end: known };
  if (c === "{" || c === "[") {
    // One loop over the container, strings skipped whole: no recursion, any depth.
    let depth = 0;
    for (let j = start; j < src.length; j++) {
      const d = src.charCodeAt(j);
      if (d === 0x22) {
        const e = stringEnd(src, j, index?.meter);
        if (e < 0) return null;
        j = e - 1;
      } else if (d === 0x7b || d === 0x5b) depth++;
      else if (d === 0x7d || d === 0x5d) {
        depth--;
        if (depth === 0) {
          if (index?.meter) index.meter.chars += j + 1 - start;
          return { kind: c === "{" ? "object" : "array", start, end: j + 1 };
        }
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

/** The whole text as one value (a document: an object); null when it is not (strict) JSON. */
export function rootSpan(src: string): Span | null {
  return readText(src).root;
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
  const cut = j < last;
  // A cut must not leave half of a surrogate pair (it would draw as a replacement character).
  const end = out.charCodeAt(out.length - 1);
  if (cut && end >= 0xd800 && end <= 0xdbff) out = out.slice(0, -1);
  return { text: out, cut };
}

/** A listing of a container's children: the first ones, how many in all, where the next starts. */
interface Listing {
  children: Child[];
  total: number;
  /** Where the child after the listed ones starts (-1: none, or not known). */
  next: number;
}

/**
 * Lists the children of `span` from the member at `pos` (child number `first`): those before
 * `limit`, then counts the rest when `count` (else stops there). Steps over each value through
 * `index` when it has it: the cost is the level's own tokens, not its subtree.
 */
function listChildren(
  src: string,
  span: Span,
  pos: number,
  first: number,
  limit: number,
  count: boolean,
  index?: TokenIndex | null,
): Listing {
  const children: Child[] = [];
  let total = first;
  let next = -1;
  let i = pos;
  while (i < span.end - 1) {
    if (!count && total >= limit) {
      next = i;
      break;
    }
    if (total === limit) next = i;
    let key = String(total);
    if (span.kind === "object") {
      const k = spanAt(src, i, index);
      if (!k || k.kind !== "string") break;
      if (total < limit) key = JSON.parse(src.slice(k.start, k.end)) as string;
      i = skipSpace(src, k.end);
      i++; // the colon
    }
    const value = spanAt(src, i, index);
    if (!value) break;
    if (total < limit) children.push({ key, value });
    total++;
    i = skipSpace(src, value.end);
    if (src[i] !== ",") break;
    i = skipSpace(src, i + 1);
  }
  return { children, total, next };
}

/** Where the first member of a container span starts; -1 when it is empty or not a container. */
function firstMember(src: string, span: Span): number {
  if (span.kind !== "object" && span.kind !== "array") return -1;
  const i = skipSpace(src, span.start + 1);
  return src[i] === "}" || src[i] === "]" ? -1 : i;
}

/**
 * The members (object) or elements (array) of `span`, the first `limit` of them, and how many
 * there are in all. One pass over the container's own members (a lookup for each container
 * value when `index` is given, a scan of it otherwise).
 */
export function childrenOf(
  src: string,
  span: Span,
  limit = Infinity,
  index?: TokenIndex | null,
): { children: Child[]; total: number } {
  const pos = firstMember(src, span);
  if (pos < 0) return { children: [], total: 0 };
  const { children, total } = listChildren(src, span, pos, 0, limit, true, index);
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
const INT64_MAX = 2n ** 63n - 1n;

/**
 * The BSON type of a relaxed JSON number. Relaxed JSON writes Int32 and Int64 alike: past the
 * Int32 range it is an Int64, past the Int64 range no integer type holds it (a double). Only
 * a number of at most 20 characters reaches BigInt: a 200,000-digit one costs nothing.
 */
function numberType(raw: string): BsonType {
  if (/[.eE]/.test(raw)) return "double";
  if (raw.length > 20) return "double";
  if (raw === "-0") return "double"; // no integer type holds a negative zero
  const n = BigInt(raw);
  if (n > INT64_MAX || n < -INT64_MAX - 1n) return "double";
  return n > INT32_MAX || n < -INT32_MAX - 1n ? "int64" : "integer";
}

const HEX24 = /^[0-9a-fA-F]{24}$/;
const ISO_DATE = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,9})?(?:Z|[+-]\d{2}:?\d{2})$/;
const INTEGER = /^-?\d{1,20}$/;
const DECIMAL = /^(?:-?Infinity|NaN|-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?)$/;
const BASE64 = /^[A-Za-z0-9+/]*={0,2}$/;
const SUBTYPE = /^[0-9a-fA-F]{1,2}$/;
const UUID = /^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$/;
const UINT32 = /^\d{1,10}$/;

const INT32_MIN = -(2n ** 31n);
const INT64_MIN = -(2n ** 63n);
const inRange = (s: string, lo: bigint, hi: bigint) => INTEGER.test(s) && BigInt(s) >= lo && BigInt(s) <= hi;

/** The decoded text of a string span; null for any other kind. The caller's span is within WRAPPER_MAX. */
const textOf = (src: string, v: Span | null | undefined) => (v && v.kind === "string" ? stringValue(src, v) : null);

/** The members of an object span when its keys are exactly `keys` (any order), else null. */
function exactMembers(src: string, span: Span, keys: readonly string[]): Record<string, Span> | null {
  if (span.kind !== "object") return null;
  const { children, total } = childrenOf(src, span, keys.length + 1);
  if (total !== keys.length) return null;
  const out: Record<string, Span> = Object.create(null);
  for (const c of children) {
    if (!keys.includes(c.key) || c.key in out) return null;
    out[c.key] = c.value;
  }
  return out;
}

const rawOf = (src: string, v: Span) => src.slice(v.start, v.end);

/**
 * Whether `members` (the object's first members, at most 3) are exactly the wrapper `key` with
 * the shape MongoDB Extended JSON v2 gives it. Every check reads at most the wrapper's own text
 * (an object over WRAPPER_MAX never gets here), so the work per value stays bounded (#616).
 */
function shapeIsValid(src: string, key: string, members: Child[]): boolean {
  const v = members[0].value;
  if (key === "$code") {
    if (members.length === 2) {
      if (members[1].key !== "$scope" || members[1].value.kind !== "object") return false;
    } else if (members.length !== 1) return false;
    return v.kind === "string";
  }
  if (members.length !== 1) return false;
  switch (key) {
    case "$oid":
      return HEX24.test(textOf(src, v) ?? "");
    case "$date": {
      if (v.kind === "string") return ISO_DATE.test(stringValue(src, v));
      const m = exactMembers(src, v, ["$numberLong"]);
      return !!m && inRange(textOf(src, m.$numberLong) ?? "", INT64_MIN, INT64_MAX);
    }
    case "$numberLong":
      return inRange(textOf(src, v) ?? "", INT64_MIN, INT64_MAX);
    case "$numberInt":
      return inRange(textOf(src, v) ?? "", INT32_MIN, INT32_MAX);
    case "$numberDouble":
    case "$numberDecimal":
      return DECIMAL.test(textOf(src, v) ?? "");
    case "$uuid":
      return UUID.test(textOf(src, v) ?? "");
    case "$symbol":
      return v.kind === "string";
    case "$minKey":
    case "$maxKey":
      return v.kind === "number" && rawOf(src, v) === "1";
    case "$undefined":
      return v.kind === "true";
    case "$timestamp": {
      const m = exactMembers(src, v, ["t", "i"]);
      if (!m) return false;
      return [m.t, m.i].every((n) => n.kind === "number" && UINT32.test(rawOf(src, n)) && Number(rawOf(src, n)) <= 0xffffffff);
    }
    case "$binary": {
      const m = exactMembers(src, v, ["base64", "subType"]);
      return !!m && BASE64.test(textOf(src, m.base64) ?? "\0") && SUBTYPE.test(textOf(src, m.subType) ?? "");
    }
    case "$regularExpression": {
      const m = exactMembers(src, v, ["pattern", "options"]);
      return !!m && m.pattern.kind === "string" && m.options.kind === "string";
    }
    case "$dbPointer": {
      const m = exactMembers(src, v, ["$ref", "$id"]);
      if (!m || m.$ref.kind !== "string") return false;
      const id = exactMembers(src, m.$id, ["$oid"]);
      return !!id && HEX24.test(textOf(src, id.$oid) ?? "");
    }
  }
  return false;
}

/**
 * The wrapper type of an object span, with its members; null for a plain document: one that
 * is not exactly a wrapper's keys with the value shapes of MongoDB Extended JSON v2 (`{"$oid": 5}`
 * is a document with a field named `$oid`). A wrapper is told by its first key. The legacy
 * `{"$binary": "…", "$type": "…"}` form is not read: it is a plain document too.
 */
function wrapperOf(src: string, span: Span): { type: BsonType; members: Child[] } | null {
  if (span.kind !== "object" || span.end - span.start > WRAPPER_MAX) return null;
  const { children } = childrenOf(src, span, 3);
  const first = children[0];
  if (!first) return null;
  // An own key only: "constructor" or "__proto__" is a field, not Object.prototype's.
  const type = Object.prototype.hasOwnProperty.call(WRAPPERS, first.key) ? WRAPPERS[first.key] : undefined;
  if (!type || !shapeIsValid(src, first.key, children)) return null;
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
    return { shown: shownText(text), copy: raw };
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
export function valueInfo(src: string, span: Span, index?: TokenIndex | null): ValueInfo {
  const S = strings.documents;
  const tooBig = span.end - span.start > FILTER_VALUE_MAX ? S.valueMenu.tooLarge : null;
  switch (span.kind) {
    case "string": {
      const v = stringHead(src, span, SHOWN_MAX);
      return { type: "string", container: false, shown: shownText(v.text) + (v.cut ? S.cutMark : ""), filterOff: tooBig };
    }
    case "number": {
      const raw = src.slice(span.start, span.end);
      return { type: numberType(raw), container: false, shown: raw.length > SHOWN_MAX ? raw.slice(0, SHOWN_MAX) + S.cutMark : raw, filterOff: tooBig };
    }
    case "true":
    case "false":
      return { type: "boolean", container: false, shown: span.kind, filterOff: null };
    case "null":
      return { type: "null", container: false, shown: "null", filterOff: null };
    case "array": {
      const n = childrenOf(src, span, 0, index).total;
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
        return { type, container: false, shown: wrapperText(src, w.type, w.members).shown, filterOff: off };
      }
      const n = childrenOf(src, span, 0, index).total;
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

/** A name dot notation cannot write exactly (an index reads like a number: it is exact). */
const notDottable = (segment: string, isIndex: boolean) =>
  !isIndex && (needsGetField(segment) || segment.startsWith("[") || /^\d+$/.test(segment));

/**
 * What "Copy field path" copies, and in which form. Dot notation (`a.b.0`) when it names
 * exactly this value; otherwise a JSON array of the segments, names as strings and array
 * indexes as numbers (`["a.b", 0]`): a name holding a dot, starting with `$` or `[`, empty,
 * or made of digits (dot notation would read it as an index), cannot be written dotted.
 */
export function fieldPath(path: readonly string[], inArray: readonly boolean[]): { text: string; dotted: boolean } {
  if (!path.some((p, i) => notDottable(p, inArray[i] ?? false))) return { text: path.join("."), dotted: true };
  return { text: JSON.stringify(path.map((p, i) => (inArray[i] ? Number(p) : p))), dotted: false };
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

/**
 * A document's text read lazily for the tree: checked and indexed once, then each level's
 * children (grown page by page, never re-listed from the start) and each value's info,
 * computed once.
 */
export class DocReader {
  readonly root: Span | null;
  /** Why the text is refused (null: it is read). */
  readonly problem: string | null;
  private readonly index: TokenIndex | null;
  private kids = new Map<number, Listing>();
  private infos = new Map<number, ValueInfo>();
  constructor(
    readonly src: string,
    meter?: WorkMeter,
  ) {
    const r = readText(src, meter);
    this.root = r.root;
    this.index = r.index;
    this.problem = r.problem;
  }
  children(span: Span, limit: number): { children: Child[]; total: number } {
    let c = this.kids.get(span.start);
    if (!c) {
      const pos = firstMember(this.src, span);
      c = pos < 0 ? { children: [], total: 0, next: -1 } : listChildren(this.src, span, pos, 0, limit, true, this.index);
      this.kids.set(span.start, c);
    } else if (c.children.length < Math.min(limit, c.total) && c.next >= 0) {
      // "… N more": the next page from where the last one stopped; one listing per span.
      const more = listChildren(this.src, span, c.next, c.children.length, limit, false, this.index);
      for (const k of more.children) c.children.push(k);
      c.next = more.next;
    }
    return c.children.length > limit ? { children: c.children.slice(0, limit), total: c.total } : c;
  }
  info(span: Span): ValueInfo {
    let i = this.infos.get(span.start);
    if (!i) {
      i = valueInfo(this.src, span, this.index);
      this.infos.set(span.start, i);
    }
    return i;
  }
}
