import { hiddenParts } from "../../lib/hiddenChars";
import { strings } from "../../lib/strings";

/** A lone surrogate: no UTF-8 field name holds one, and no key text can stand for it. */
function hasLoneSurrogate(s: string): boolean {
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    if (c >= 0xd800 && c <= 0xdbff) {
      const d = s.charCodeAt(i + 1);
      if (d >= 0xdc00 && d <= 0xdfff) i++;
      else return true;
    } else if (c >= 0xdc00 && c <= 0xdfff) return true;
  }
  return false;
}

/**
 * Can the top-level field `name` be written as a key of a filter, a projection or a sort?
 * THE rule for every key the interface writes (a header's sort, a completion, Task 8's
 * value menu): the mirror of `needs_get_field` (src-tauri/src/driver/mongo/input.rs). A
 * name that is empty, holds a `.` or starts with `$` cannot: MongoDB would read the key as
 * a path (`a.b` is the field `b` of `a`) or an operator (`$where`), so writing it would
 * read or sort by something else than the field. Such a field is reached only through
 * `$getField`, which the backend writes (`documentsFilterWith`). A lone surrogate is no
 * name a server sends, and no key text stands for it.
 */
export function isKeyName(name: string): boolean {
  return name !== "" && !name.includes(".") && !name.startsWith("$") && !hasLoneSurrogate(name);
}

/**
 * `text` cut to at most `max` UTF-16 units (the cut mark added), never inside a surrogate
 * pair.
 */
export function cutText(text: string, max: number): string {
  if (text.length <= max) return text;
  let end = max;
  const c = text.charCodeAt(end - 1);
  if (c >= 0xd800 && c <= 0xdbff) end -= 1;
  return text.slice(0, end) + strings.documents.cutMark;
}

/**
 * A field name as it can be read on screen (grid headers, completion labels, the Columns
 * list): the characters that show nothing or reorder the text around them (bidi overrides,
 * zero-width…, `lib/hiddenChars.ts`) written as their escapes, and tab / line breaks as `\t`,
 * `\n`, `\r`. Display only: the name itself is what is sent, sorted and kept.
 */
export function visibleName(name: string): string {
  let out = "";
  for (const part of hiddenParts(name)) {
    out += typeof part === "string" ? part.replace(/\t/g, "\\t").replace(/\n/g, "\\n") : part.escape;
  }
  return out;
}
