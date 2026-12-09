import { tokenize } from "../editor/sqlLexer";

/** What the Index view shows beyond the index's name, columns and uniqueness. */
export interface IndexDetails {
  /** The access method (`USING btree` on PostgreSQL), else "". */
  type: string;
  /** The condition of a partial index (after its `WHERE`), else "". */
  condition: string;
}

/**
 * The access method and the condition read from an index's `CREATE INDEX` text (PostgreSQL,
 * SQLite and MySQL / MariaDB give one; SQLite's automatic indexes do not). A MySQL FULLTEXT or
 * SPATIAL index has no `USING`: its type stays empty (the definition names its kind). Only words outside
 * quotes, identifiers (also SQLite's `[…]`), parentheses and comments count, so a column,
 * expression or comment saying "where" is never taken for the clause.
 */
export function indexDetails(definition: string | null): IndexDetails {
  if (!definition) return { type: "", condition: "" };
  const skip = clickHouseSkipIndexType(definition);
  if (skip !== null) return { type: skip, condition: "" };
  // The definition with every quoted, bracketed, parenthesized or commented part blanked
  // (same length, so the positions found in it are the definition's).
  let masked = "";
  let depth = 0;
  /** The character that ends the current quote ('…', "…", `…`, SQLite's […]). */
  let quote: string | null = null;
  let comment: "line" | "block" | null = null;
  for (let i = 0; i < definition.length; i++) {
    const ch = definition[i];
    const next = definition[i + 1];
    if (comment === "line") {
      if (ch === "\n") comment = null;
      masked += " ";
    } else if (comment === "block") {
      if (ch === "*" && next === "/") {
        comment = null;
        masked += " ";
        i++;
      }
      masked += " ";
    } else if (quote) {
      if (ch === quote) quote = null;
      masked += " ";
    } else if (ch === "-" && next === "-") {
      comment = "line";
      masked += " ";
    } else if (ch === "/" && next === "*") {
      comment = "block";
      masked += "  ";
      i++;
    } else if (ch === "'" || ch === '"' || ch === "`" || ch === "[") {
      quote = ch === "[" ? "]" : ch;
      masked += " ";
    } else if (ch === "(") {
      depth++;
      masked += " ";
    } else if (ch === ")") {
      depth = Math.max(0, depth - 1);
      masked += " ";
    } else {
      masked += depth > 0 ? " " : ch;
    }
  }
  const using = /\bUSING\s+(\w+)/i.exec(masked);
  const where = /\bWHERE\b/i.exec(masked);
  return {
    type: using ? using[1] : "",
    condition: where ? definition.slice(where.index + where[0].length).trim() : "",
  };
}

/** How much of a ClickHouse definition is read: the text is server data, so the work is bounded. */
export const MAX_SCANNED_CHARS = 64 * 1024;
/** The longest type text kept (`ngrambf_v1(…)` and the like are short; the rest is cut with `…`). */
export const MAX_TYPE_CHARS = 1024;

/**
 * The type of a ClickHouse data skipping index, from the definition the backend writes
 * (`INDEX <name> <expr> TYPE <type> GRANULARITY <n>`), or null when the text is not one
 * (PostgreSQL, SQLite and MySQL definitions start with CREATE / ALTER, a primary key with
 * PRIMARY: they keep their own reading above). Words come from the ClickHouse lexer
 * (`tokenize(…, "clickHouse")`: strings, backticks, comments, nested comments), so a TYPE
 * inside a string, a quoted name, a comment or a parenthesized expression is never the clause.
 * The clause is the last TYPE word outside parentheses that is not the index's name (the word
 * right after INDEX) and is followed by a word other than GRANULARITY (a column named `type`);
 * its type is that word and, when a `(` follows, the balanced parentheses (`bloom_filter(0.01)`).
 * An unbalanced `(` gives the bare word. Never throws; "" when there is no clause.
 */
function clickHouseSkipIndexType(definition: string): string | null {
  const text = definition.length > MAX_SCANNED_CHARS ? definition.slice(0, MAX_SCANNED_CHARS) : definition;
  const tokens = tokenize(text, "clickHouse").filter((t) => t.kind !== "lineComment" && t.kind !== "blockComment");
  const word = (i: number) => (tokens[i]?.kind === "word" ? text.slice(tokens[i].from, tokens[i].to).toLowerCase() : "");
  if (word(0) !== "index") return null;
  let depth = 0;
  let at = -1;
  for (let i = 1; i < tokens.length; i++) {
    const t = tokens[i];
    if (t.kind === "punct") {
      const c = text[t.from];
      if (c === "(") depth++;
      else if (c === ")") depth = Math.max(0, depth - 1);
    } else if (depth === 0 && i >= 2 && word(i) === "type" && word(i + 1) !== "" && word(i + 1) !== "granularity") {
      at = i + 1;
    }
  }
  if (at < 0) return "";
  const start = tokens[at].from;
  let end = tokens[at].to;
  const open = tokens[at + 1];
  if (open?.kind === "punct" && text[open.from] === "(") {
    let d = 0;
    for (let i = at + 1; i < tokens.length; i++) {
      const t = tokens[i];
      if (t.kind !== "punct") continue;
      if (text[t.from] === "(") d++;
      else if (text[t.from] === ")" && --d === 0) {
        end = t.to;
        break;
      }
    }
  }
  const type = text.slice(start, end);
  return type.length > MAX_TYPE_CHARS ? `${type.slice(0, MAX_TYPE_CHARS)}…` : type;
}
