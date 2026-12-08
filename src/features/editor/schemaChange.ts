import type { Dialect } from "../../lib/types";
import { isComment, tokenize, wordOf } from "./sqlLexer";

/** Statements that add, change or remove a table, view, function or procedure. */
const SCHEMA_VERBS = new Set(["CREATE", "ALTER", "DROP", "RENAME"]);

/**
 * True when the statement `sql` (one statement, as sent) changes the schema: its first word,
 * past any comment, is CREATE, ALTER, DROP or RENAME. Used to refresh the sidebar after a
 * SQL tab created a function or dropped a table (#40).
 */
export function changesSchema(sql: string, dialect: Dialect): boolean {
  const first = tokenize(sql, dialect).find((t) => !isComment(t));
  return SCHEMA_VERBS.has(wordOf(sql, first));
}
