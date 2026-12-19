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
  const tokens = tokenize(sql, dialect).filter((t) => !isComment(t));
  if (dialect === "sqlServer") {
    // A T-SQL "statement" here is a whole GO batch, whose statements need no `;` between
    // them (`SET NOCOUNT ON CREATE TABLE …`): any CREATE, ALTER or DROP keyword of the
    // batch, a call of `sp_rename`, or `SELECT … INTO`. Strings, comments and [bracketed] names are not words.
    // `SELECT … INTO t` creates a table: an INTO not right after INSERT or MERGE (`OUTPUT …
    // INTO`, `FETCH … INTO` refresh for nothing, which is harmless).
    return tokens.some((t, i) => {
      const w = wordOf(sql, t);
      if (T_SQL_SCHEMA_WORDS.has(w)) return true;
      if (w !== "INTO") return false;
      const before = wordOf(sql, tokens[i - 1]);
      return before !== "INSERT" && before !== "MERGE";
    });
  }
  return SCHEMA_VERBS.has(wordOf(sql, tokens[0]));
}

/** SQL Server: words that change the schema wherever they stand in a batch. */
const T_SQL_SCHEMA_WORDS = new Set(["CREATE", "ALTER", "DROP", "SP_RENAME"]);
