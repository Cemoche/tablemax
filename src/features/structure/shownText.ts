// How the structure changes panel shows text it did not write: table, column, index and type
// names come from the database server, reasons and SQL from the backend. They are data: shown
// as text nodes, never as markup, with the characters that hide or reorder what is on screen
// written out, and names cut so that a huge one costs nothing. Names and messages use the
// label helper shared with the key sidebar (`features/keys/keyLabel.ts`).
import { strings } from "../../lib/strings";
import { keyLabel, visibleText } from "../keys/keyLabel";

/** Characters kept of a reason or an error message. */
export const MAX_SHOWN_MESSAGE = 600;

/**
 * A server-given name (or a typed type or default) as the panel shows it: invisible and
 * reordering characters written `\xHH`, and past `LABEL_MAX` its start, its length and a
 * fingerprint, so that two long names still differ.
 */
export const shownName = (name: string): string => keyLabel(String(name));

/** A reason or message from the backend: cut (never half a surrogate pair), then inert. */
export function shownMessage(message: string): string {
  const text = String(message);
  if (text.length <= MAX_SHOWN_MESSAGE) return visibleText(text);
  const head = text.slice(0, MAX_SHOWN_MESSAGE);
  const whole = /[\uD800-\uDBFF]$/.test(head) ? head.slice(0, -1) : head;
  return visibleText(whole) + strings.structureEdit.changes.ellipsis;
}

/**
 * In SQL: C0 controls but tab and line feed (the backend writes a statement on several
 * lines), DEL and C1, soft hyphen, the Arabic letter mark, zero-width and bidi marks,
 * embeddings, overrides and isolates, line and paragraph separators, word joiner and
 * invisible operators, deprecated format characters, the byte order mark, interlinear marks.
 */
const HIDDEN_IN_SQL = /[\u0000-\u0008\u000B-\u001F\u007F-\u009F\u00AD\u061C\u200B-\u200F\u2028-\u202E\u2060-\u206F\uFEFF\uFFF9-\uFFFB]/g;

const encoder = new TextEncoder();
/** The character as its UTF-8 bytes, `\xHH` each: the spelling `visibleText` uses. */
function bytesOf(char: string): string {
  let out = "";
  for (const b of encoder.encode(char)) out += `\\x${b.toString(16).padStart(2, "0")}`;
  return out;
}

/**
 * A SQL statement for display: every character as the backend returned it (spaces, line
 * breaks and all), except the hidden and reordering ones, which are written out so that what
 * is read is what would run. Copy and the commit take the statement itself, not this text.
 */
export function inertSql(sql: string): string {
  return sql.replace(HIDDEN_IN_SQL, bytesOf);
}
