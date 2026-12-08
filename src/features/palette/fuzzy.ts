/** A query's space, `_` or `-` matches any run of them in the text (`user acc` → `user_account`). */
const SEPARATOR = /[\s_-]/;
const LETTER_OR_DIGIT = /[\p{L}\p{N}]/u;
const DIGIT = /\p{N}/u;
const LOWER = /\p{Ll}/u;
const UPPER = /\p{Lu}/u;

interface Prepared {
  /** Lowercased characters, each run of separators one space (none at the ends). */
  chars: string[];
  /** Where a word starts: first character, after a separator or punctuation, a camelCase hump, a letter / digit change. */
  starts: boolean[];
}

function prepare(text: string): Prepared {
  const chars: string[] = [];
  const starts: boolean[] = [];
  let prev = "";
  let gap = false;
  for (const ch of text) {
    if (SEPARATOR.test(ch)) {
      gap = chars.length > 0;
      prev = ch;
      continue;
    }
    if (gap) {
      chars.push(" ");
      starts.push(false);
      gap = false;
    }
    starts.push(
      prev === "" ||
        !LETTER_OR_DIGIT.test(prev) ||
        (LOWER.test(prev) && UPPER.test(ch)) ||
        DIGIT.test(prev) !== DIGIT.test(ch),
    );
    chars.push(ch.toLowerCase());
    prev = ch;
  }
  return { chars, starts };
}

/** Where `q` first occurs in `s` as a run, or -1. */
function indexOf(s: readonly string[], q: readonly string[]): number {
  outer: for (let i = 0; i + q.length <= s.length; i++) {
    for (let j = 0; j < q.length; j++) if (s[i + j] !== q[j]) continue outer;
    return i;
  }
  return -1;
}

/**
 * `q`'s characters in order in `s`: 0 when one is missing, else 1000 plus 30 for each one at a
 * word start, less the gaps between them, where the first sits and a little of the length.
 * With `words`, a character goes to the next word start that has it, when there is one
 * (`ua` → u-ser a-ccount, not us-u-a-l).
 */
function inOrder(q: readonly string[], s: Prepared, words: boolean): number {
  const { chars, starts } = s;
  let from = 0;
  let first = -1;
  let last = -1;
  let hits = 0;
  for (const ch of q) {
    let i = chars.indexOf(ch, from);
    if (i < 0) return 0;
    if (words && !starts[i]) {
      for (let j = i + 1; j < chars.length; j++) {
        if (starts[j] && chars[j] === ch) {
          i = j;
          break;
        }
      }
    }
    if (first < 0) first = i;
    if (starts[i]) hits++;
    last = i;
    from = i + 1;
  }
  return Math.max(1, 1000 + hits * 30 - (last - first + 1 - q.length) * 10 - first - chars.length * 0.1);
}

/** Exact, prefix, substring, then in-order tiers of prepared `q` in `s`. */
function score(q: readonly string[], s: Prepared): number {
  const n = s.chars.length;
  const at = indexOf(s.chars, q);
  if (at === 0) return n === q.length ? 3000 : 2000 - n;
  if (at > 0) return (s.starts[at] ? 1800 : 1500) - at * 10 - n;
  return Math.max(inOrder(q, s, true), inOrder(q, s, false));
}

/** `p` without its spaces: the character after one starts a word anyway. */
function joined(p: Prepared): Prepared {
  const out: Prepared = { chars: [], starts: [] };
  p.chars.forEach((c, i) => {
    if (c === " ") return;
    out.chars.push(c);
    out.starts.push(p.starts[i]);
  });
  return out;
}

/**
 * Fuzzy score of `query` against `text`: 0 = no match, higher is better. Case aside, and a
 * space, `_` or `-` matching any run of them, or a word start or nothing (`user acc` finds
 * user_account, userAccount and useraccount, #41). Exact beats prefix beats substring (at a
 * word start first) beats in-order characters (those at word starts first); shorter text wins
 * within a tier. A query of separators only (`_`) finds the names holding it as typed. Cheap
 * enough to score thousands of names per keystroke.
 */
export function fuzzyScore(query: string, text: string): number {
  const typed = query.trim().toLowerCase();
  if (!typed) return 1;
  const q = prepare(query).chars;
  if (q.length === 0) {
    const at = text.toLowerCase().indexOf(typed);
    return at < 0 ? 0 : Math.max(1, 1500 - at * 10 - text.length);
  }
  const s = prepare(text);
  const best = score(q, s);
  return q.includes(" ") ? Math.max(best, score(q.filter((c) => c !== " "), joined(s))) : best;
}

/** The best `limit` items scoring above 0, best first (stable for ties). */
export function rank<T>(items: readonly T[], query: string, text: (item: T) => string, limit: number) {
  const scored: { item: T; score: number; index: number }[] = [];
  for (let index = 0; index < items.length; index++) {
    const score = fuzzyScore(query, text(items[index]));
    if (score > 0) scored.push({ item: items[index], score, index });
  }
  scored.sort((a, b) => b.score - a.score || a.index - b.index);
  return { items: scored.slice(0, limit).map((x) => x.item), total: scored.length };
}
