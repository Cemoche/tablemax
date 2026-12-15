/**
 * Line ends of a text edited in a `<textarea>` (#438). A textarea reports its value with
 * every line end ("\r\n", a lone "\r") turned into "\n", so what it hands back is not
 * what was stored. The text the field shows is `normalizeLineEnds(stored)`; what is written
 * back is `restoreLineEnds(stored, edited)`.
 */

const BREAK = /\r\n|\r|\n/g;

/** `text` as a textarea holds it: every line end is "\n". */
export const normalizeLineEnds = (text: string): string => (text.includes("\r") ? text.replace(BREAK, "\n") : text);

/** Number of lines of `text`, whatever its line ends. */
export const lineCount = (text: string): number => text.split(BREAK).length;

/**
 * `edited` (a textarea's value, line ends all "\n") with the line ends of `original` put
 * back, so that only what the user changed differs from the stored text:
 * - a line end that is in the part of the text the edit did not touch (the common start
 *   and end of the two texts) keeps exactly the ending it had in `original`;
 * - a line end the user typed gets the ending `original` mostly uses ("\n" when it has no
 *   line end at all; the first of the most frequent ones on a tie).
 * An unedited text comes back as `original` itself.
 */
export function restoreLineEnds(original: string, edited: string): string {
  const ends = original.match(BREAK) ?? [];
  if (ends.length === 0 || !edited.includes("\n")) return edited;
  const base = normalizeLineEnds(original);
  if (base === edited) return original;

  let p = 0;
  const max = Math.min(base.length, edited.length);
  while (p < max && base[p] === edited[p]) p++;
  let s = 0;
  while (s < max - p && base[base.length - 1 - s] === edited[edited.length - 1 - s]) s++;

  const count = new Map<string, number>();
  for (const e of ends) count.set(e, (count.get(e) ?? 0) + 1);
  let typed: string = ends[0] ?? "\n";
  for (const [e, n] of count) if (n > (count.get(typed) ?? 0)) typed = e;

  const total = edited.split("\n").length - 1;
  let out = "";
  let seen = 0;
  for (let i = 0; i < edited.length; i++) {
    if (edited[i] !== "\n") {
      out += edited[i];
      continue;
    }
    if (i < p) out += ends[seen];
    else if (i >= edited.length - s) out += ends[ends.length - (total - seen)];
    else out += typed;
    seen++;
  }
  return out;
}
