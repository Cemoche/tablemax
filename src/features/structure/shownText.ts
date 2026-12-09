// How the structure changes panel shows text it did not write: table, column, index and type
// names come from the database server, reasons and SQL from the backend. They are data: shown
// as text nodes, never as markup, with the characters that hide or reorder what is on screen
// written out, and names cut so a huge one costs nothing.
import { strings } from "../../lib/strings";

/** Characters kept of a name or typed fragment (PostgreSQL and MySQL names end at 63 / 64). */
export const MAX_SHOWN_NAME = 80;
/** Characters kept of a reason or an error message. */
export const MAX_SHOWN_MESSAGE = 600;

/**
 * Characters that show nothing or change the reading order of their neighbours: C0 and C1
 * controls, DEL, soft hyphen, the Arabic letter mark, zero-width and bidi marks, embeddings,
 * overrides and isolates, line and paragraph separators, word joiner and invisible
 * operators, deprecated format characters, the byte order mark, interlinear annotation marks.
 */
const HIDDEN = /[\u0009\u000A\u0000-\u0008\u000B-\u001F\u007F-\u009F\u00AD\u061C\u200B-\u200F\u2028-\u202E\u2060-\u206F\uFEFF\uFFF9-\uFFFB]/g;
/** The same, less tab and line feed: SQL is shown on its own lines, as the backend wrote it. */
const HIDDEN_IN_SQL = /[\u0000-\u0008\u000B-\u001F\u007F-\u009F\u00AD\u061C\u200B-\u200F\u2028-\u202E\u2060-\u206F\uFEFF\uFFF9-\uFFFB]/g;

/** `\u{202E}`: the character by its code point, as inert text. */
const escaped = (ch: string) => `\\u{${ch.charCodeAt(0).toString(16).toUpperCase().padStart(4, "0")}}`;

/** `text` with its hidden and reordering characters written out. */
export function inert(text: string): string {
  return text.replace(HIDDEN, escaped);
}

/**
 * A SQL statement for display: every character as the backend returned it, except the
 * hidden and reordering ones, which are written out so that what is read is what would run.
 * (Copy takes the statement itself, not this text.)
 */
export function inertSql(sql: string): string {
  return sql.replace(HIDDEN_IN_SQL, escaped);
}

/** At most `max` characters of `text` (never half a surrogate pair), then an ellipsis. */
function cut(text: string, max: number): string {
  if (text.length <= max) return text;
  const head = text.slice(0, max);
  return (/[\uD800-\uDBFF]$/.test(head) ? head.slice(0, -1) : head) + strings.structureEdit.changes.ellipsis;
}

/**
 * A server-given name (or a typed type or default) as the panel shows it: cut first, so the
 * work is bounded whatever its length, then made inert.
 */
export function shownName(name: string, max = MAX_SHOWN_NAME): string {
  return inert(cut(String(name), max));
}

/** A reason or message from the backend, cut and inert. */
export function shownMessage(message: string): string {
  return inert(cut(String(message), MAX_SHOWN_MESSAGE));
}
