// How the structure changes panel shows text it did not write: table, column, index and type
// names come from the database server, reasons and SQL from the backend. They are data: shown
// as text nodes, never as markup, with the characters that hide or reorder what is on screen
// written out, and names cut so that a huge one costs nothing. Names and messages use the
// label helper shared with the key sidebar (`features/keys/keyLabel.ts`); the SQL is drawn
// by `features/safety/InertSql`.
import { strings } from "../../lib/strings";
import { keyLabel, visibleText } from "../keys/keyLabel";

/** Characters kept of a reason or an error message. */
export const MAX_SHOWN_MESSAGE = 600;

/**
 * A server-given name (or a typed type or default) as the panel shows it: its backslashes
 * doubled, then the shared label (invisible and reordering characters written `\xHH`, and
 * past `LABEL_MAX` its start, its length and a fingerprint). `keyLabel` expects a text whose
 * own backslashes are already written `\\` (Redis keys come so); a name does not, and
 * without the doubling the name `a\x20` typed as such and the name "a " would read alike. Two
 * different names never get the same label; the length a cut label gives is the label's own.
 */
export const shownName = (name: string): string => keyLabel(String(name).replace(/\\/g, "\\\\"));

/** A reason or message from the backend: cut (never half a surrogate pair), then inert. */
export function shownMessage(message: string): string {
  const text = String(message);
  if (text.length <= MAX_SHOWN_MESSAGE) return visibleText(text);
  const head = text.slice(0, MAX_SHOWN_MESSAGE);
  const whole = /[\uD800-\uDBFF]$/.test(head) ? head.slice(0, -1) : head;
  return visibleText(whole) + strings.structureEdit.changes.ellipsis;
}
