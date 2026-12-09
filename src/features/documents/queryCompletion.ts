import type { Completion, CompletionContext, CompletionResult } from "@codemirror/autocomplete";
import type { EditorView } from "@codemirror/view";
import { cutText, isKeyName, visibleName } from "./fieldNames";

/**
 * The query operators the filter completes (spec §3 of the MongoDB step 1 plan, Task 7).
 * `$where`, `$function` and `$accumulator` run JavaScript on the server: the backend refuses
 * them and they are never offered.
 */
export const QUERY_OPERATORS: readonly string[] = [
  "$eq",
  "$ne",
  "$gt",
  "$gte",
  "$lt",
  "$lte",
  "$in",
  "$nin",
  "$exists",
  "$type",
  "$regex",
  "$and",
  "$or",
  "$nor",
  "$not",
  "$all",
  "$elemMatch",
  "$size",
  "$expr",
  "$getField",
  "$text",
  "$mod",
];

/** Operators that run code on the server: refused by the backend, never suggested. */
export const REFUSED_OPERATORS: readonly string[] = ["$where", "$function", "$accumulator"];

/** A completion label longer than this is shown cut (the whole name is still inserted). */
export const LABEL_MAX = 80;

/** Words a bare JSON5 key could be mistaken for by a reader: always quoted. */
const RESERVED = new Set(["true", "false", "null", "Infinity", "NaN", "undefined"]);

/**
 * The key text a suggestion inserts for field `name`: bare when it is a plain identifier,
 * else a JSON string (quotes, backslashes, spaces, line breaks… escaped), which the
 * backend's JSON5 reader takes as that exact name. Null for a name no key can stand for
 * (`isKeyName`: empty, with a dot, starting with `$`): MongoDB would read a path or an
 * operator, so such a field is never offered.
 */
export function fieldKey(name: string): string | null {
  if (!isKeyName(name)) return null;
  return /^[A-Za-z_][A-Za-z0-9_]*$/.test(name) && !RESERVED.has(name) ? name : JSON.stringify(name);
}

/** Where a key may start: after `{`, `,`, or at the start (whitespace skipped). */
function atKeyPosition(text: string): boolean {
  for (let i = text.length - 1; i >= 0; i--) {
    const c = text[i];
    if (c === " " || c === "\t" || c === "\n" || c === "\r") continue;
    return c === "{" || c === ",";
  }
  return true;
}

/**
 * The string the cursor is in on its line, if any: its quote and its text so far. A scan of
 * the line (escapes and both quote kinds), not a match from the end, so a closing quote is
 * never read as an opening one.
 */
function openString(line: string): { quote: string; text: string } | null {
  let quote: string | null = null;
  let from = 0;
  for (let i = 0; i < line.length; i++) {
    const c = line[i];
    if (quote) {
      if (c === "\\") i++;
      else if (c === quote) quote = null;
    } else if (c === '"' || c === "'") {
      quote = c;
      from = i + 1;
    }
  }
  return quote ? { quote, text: line.slice(from) } : null;
}

export interface QueryCompletionOptions {
  /** The field names known now: the sampled fields and the columns seen (deduplicated here). */
  fields: () => readonly string[];
  /** Offer the query operators (the filter only). */
  operators: boolean;
  /** Called when a completion is asked for: the field sample is fetched then, once. */
  onAsk?: () => void;
}

/**
 * The completion of a query input (filter, project, sort): field names and, in the filter,
 * query operators, where a key starts. Names come from the server: each is a plain label
 * (CodeMirror draws it as text), shown cut past LABEL_MAX, and inserted as `fieldKey` gives
 * it, quoted when needed. A key the user started with a quote is completed inside it.
 */
export function queryCompletionSource(opts: QueryCompletionOptions) {
  return (ctx: CompletionContext): CompletionResult | null => {
    const line = ctx.state.doc.lineAt(ctx.pos);
    const before = line.text.slice(0, ctx.pos - line.from);
    const inString = openString(before);
    const word = inString ? inString.text : (/[A-Za-z0-9_$]*$/.exec(before)?.[0] ?? "");
    const start = ctx.pos - word.length - (inString ? 1 : 0);
    if (!atKeyPosition(ctx.state.sliceDoc(Math.max(0, start - 4096), start))) return null;
    if (!inString && word === "" && !ctx.explicit) return null;
    opts.onAsk?.();
    const names = [...new Set(opts.fields())];
    const quote = inString?.quote ?? null;
    /** Replaces the typed key (its opening quote, and a closing one right after, included). */
    const insert = (text: string) => (view: EditorView, _c: Completion, from: number, to: number) => {
      const replaceFrom = quote ? from - 1 : from;
      const replaceTo = quote && view.state.sliceDoc(to, to + 1) === quote ? to + 1 : to;
      view.dispatch({
        changes: { from: replaceFrom, to: replaceTo, insert: text },
        selection: { anchor: replaceFrom + text.length },
        userEvent: "input.complete",
      });
    };
    const options: Completion[] = [];
    for (const name of names) {
      const key = fieldKey(name);
      if (key === null) continue;
      // Hidden and reordering characters shown as escapes, a long name cut: display only.
      const shown = cutText(visibleName(name), LABEL_MAX);
      options.push({
        label: name,
        ...(shown !== name ? { displayLabel: shown } : {}),
        type: "property",
        apply: insert(quote ? JSON.stringify(name) : key),
      });
    }
    if (opts.operators && (quote ? word.startsWith("$") || word === "" : word === "" || word.startsWith("$"))) {
      for (const op of QUERY_OPERATORS) {
        options.push({ label: op, type: "keyword", apply: insert(quote ? JSON.stringify(op) : op) });
      }
    }
    return { from: ctx.pos - word.length, options, validFor: quote ? /^(?:[^"'\\]|\\.)*$/ : /^[A-Za-z0-9_$]*$/ };
  };
}
