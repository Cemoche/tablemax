// Characters of a text that cannot be read as themselves on screen: those that show nothing
// and those that reorder what is around them. Text that is shown to be approved (the SQL of
// a commit, the statements of a confirmation) is split around them, so that each one can be
// drawn as a marked escape instead of acting on what the user reads. Display only: what
// runs, and what is copied, is the text itself.

/**
 * Controls (C0 but tab and line feed, which are a statement's own layout; DEL; C1), format
 * characters (zero-width, bidirectional marks, embeddings, overrides and isolates, soft
 * hyphen, BOM, tags), line and paragraph separators, private use, unassigned, lone
 * surrogates, everything a font ignores by default (variation selectors, fillers) and every
 * space but U+0020. The classes of the key labels (`features/keys/keyLabel.ts`).
 */
const HIDDEN = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Co}\p{Cn}\p{Cs}\p{Default_Ignorable_Code_Point}]|(?! )\p{Zs}/gu;
const TAB = 0x09;
const LINE_FEED = 0x0a;

/** A hidden or reordering character of a text, and how it is written out. */
export interface HiddenChar {
  /** `U+202E`. */
  codePoint: string;
  /** Its UTF-8 bytes, `\xHH` each (the spelling of the key labels); `\uHHHH` for a lone surrogate. */
  escape: string;
}

/** A piece of a text: a run shown as it is, or one hidden character. */
export type TextPart = string | HiddenChar;

const encoder = new TextEncoder();

function hiddenChar(char: string): HiddenChar {
  const code = char.codePointAt(0) ?? 0;
  const hex = code.toString(16).toUpperCase().padStart(4, "0");
  // A lone surrogate has no UTF-8 bytes of its own.
  if (code >= 0xd800 && code <= 0xdfff) return { codePoint: `U+${hex}`, escape: `\\u${hex.toLowerCase()}` };
  let escape = "";
  for (const b of encoder.encode(char)) escape += `\\x${b.toString(16).padStart(2, "0")}`;
  return { codePoint: `U+${hex}`, escape };
}

/** Does `text` hold a character that `hiddenParts` would write out? */
export function hasHidden(text: string): boolean {
  HIDDEN.lastIndex = 0;
  for (let m = HIDDEN.exec(text); m !== null; m = HIDDEN.exec(text)) {
    const code = m[0].codePointAt(0);
    if (code !== TAB && code !== LINE_FEED) return true;
  }
  return false;
}

/**
 * `text` as runs shown as they are and hidden characters, in order: joined back (each hidden
 * character by its own text), the parts are `text`. One pass, whatever the text.
 */
export function hiddenParts(text: string): TextPart[] {
  const parts: TextPart[] = [];
  let from = 0;
  HIDDEN.lastIndex = 0;
  for (let m = HIDDEN.exec(text); m !== null; m = HIDDEN.exec(text)) {
    const code = m[0].codePointAt(0);
    if (code === TAB || code === LINE_FEED) continue;
    if (m.index > from) parts.push(text.slice(from, m.index));
    parts.push(hiddenChar(m[0]));
    from = m.index + m[0].length;
  }
  if (from < text.length) parts.push(text.slice(from));
  return parts;
}
