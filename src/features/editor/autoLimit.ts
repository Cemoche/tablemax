import type { Dialect } from "../../lib/types";
import { isComment, isPunct, tokenize, tsqlWork, wordOf } from "./sqlLexer";

/** Leading keywords of a `WITH …` statement whose main part is not a SELECT. */
const NOT_SELECT = new Set(["INSERT", "UPDATE", "DELETE", "MERGE", "VALUES", "TABLE"]);
/** Locking clauses that start with FOR (the words after it). */
const FOR_LOCKS = [["UPDATE"], ["SHARE"], ["NO", "KEY", "UPDATE"], ["KEY", "SHARE"]];

/**
 * Adds `LIMIT <limit>` to a top-level `SELECT` (or `WITH … SELECT`) that has no
 * `LIMIT`/`FETCH`/`TOP` of its own, and returns every other statement unchanged.
 *
 * - The clause goes after the last token of code, so trailing comments and a final `;`
 *   stay where they are; before `OFFSET <value>` and before a locking clause
 *   (`FOR UPDATE`, `FOR SHARE`, `FOR NO KEY UPDATE`, `FOR KEY SHARE`, MySQL
 *   `LOCK IN SHARE MODE`) when there is one. Words of a qualified name (`t.offset`) are
 *   identifiers; a bare `OFFSET` without a value, or a locking clause before OFFSET,
 *   leaves the statement unchanged rather than risk invalid SQL.
 * - Only depth-0 clauses count: a LIMIT inside a subquery or a CTE body does not.
 * - `SELECT … INTO` is left alone, as is anything the scanner cannot vouch for
 *   (unterminated quote or comment, unbalanced parenthesis, several statements, MySQL
 *   executable comments).
 * `LIMIT n` is valid in PostgreSQL, MySQL/MariaDB and SQLite alike; SQL Server: `applyAutoTop`.
 */
export function applyAutoLimit(sql: string, dialect: Dialect, limit: number): string {
  // T-SQL has no LIMIT: SQL Server gets `TOP (n)`.
  if (dialect === "sqlServer") return applyAutoTop(sql, limit);
  // ClickHouse (Task 11 places the LIMIT before FORMAT / SETTINGS): until then none is added,
  // so a clause after the last LIMIT is never cut and no subquery is touched.
  if (dialect === "clickHouse") return sql;
  const tokens = tokenize(sql, dialect);
  if (tokens.some((t) => !t.closed || t.executable)) return sql;
  const code = tokens.filter((t) => !isComment(t));
  let end = code.length;
  if (end > 0 && isPunct(sql, code[end - 1], ";")) end--;
  if (end === 0) return sql;

  const first = wordOf(sql, code[0]);
  if (first !== "SELECT" && first !== "WITH") return sql;

  /** Do the words after token `i` spell `seq`? */
  const followedBy = (i: number, seq: string[]) => seq.every((w, k) => wordOf(sql, code[i + 1 + k]) === w);
  /** Can token `i` start an OFFSET value (number, parameter, parenthesised expression)? */
  const isValue = (i: number) => {
    const t = code[i];
    if (!t || i >= end) return false;
    if (t.kind === "number") return true;
    if (t.kind === "word" && sql[t.from] === "$") return true; // $1
    if (isPunct(sql, t, "?") || isPunct(sql, t, "(")) return true;
    return isPunct(sql, t, ":") && code[i + 1]?.kind === "word" && code[i + 1].from === t.to; // :name
  };

  let depth = 0;
  let inMain = first === "SELECT";
  let offsetAt: number | null = null;
  let lockAt: number | null = null;
  for (let i = 0; i < end; i++) {
    const t = code[i];
    if (isPunct(sql, t, ";")) return sql;
    if (isPunct(sql, t, "(")) {
      depth++;
      continue;
    }
    if (isPunct(sql, t, ")")) {
      if (--depth < 0) return sql;
      continue;
    }
    if (depth !== 0 || t.kind !== "word") continue;
    // Part of a qualified name (`t.offset`, `limit.x`): an identifier, never a clause.
    if (isPunct(sql, code[i - 1], ".") || isPunct(sql, code[i + 1], ".")) continue;
    const w = wordOf(sql, t);
    if (!inMain) {
      // Still in the WITH list: CTE bodies are in parentheses, so the first depth-0
      // statement keyword is the main statement.
      if (w === "SELECT") inMain = true;
      else if (NOT_SELECT.has(w)) return sql;
      continue;
    }
    switch (w) {
      case "LIMIT":
      case "FETCH":
      case "TOP":
      case "INTO":
        return sql;
      case "OFFSET":
        // OFFSET is a plain identifier in MySQL and SQLite: without a value after it we
        // cannot tell a clause from a column, so leave the statement alone.
        if (!isValue(i + 1)) return sql;
        // A locking clause before OFFSET (`FOR UPDATE OFFSET 5`, PG): no single place
        // for LIMIT keeps both valid everywhere.
        if (lockAt !== null) return sql;
        offsetAt ??= i;
        break;
      case "FOR":
        if (FOR_LOCKS.some((seq) => followedBy(i, seq))) lockAt ??= i;
        break;
      case "LOCK":
        if (dialect === "mySql" && followedBy(i, ["IN", "SHARE", "MODE"])) lockAt ??= i;
        break;
    }
  }
  if (depth !== 0 || !inMain) return sql;

  const insertAt = offsetAt ?? lockAt;
  if (insertAt !== null) {
    const at = code[insertAt].from;
    return `${sql.slice(0, at)}LIMIT ${limit} ${sql.slice(at)}`;
  }
  const at = code[end - 1].to;
  return `${sql.slice(0, at)} LIMIT ${limit}${sql.slice(at)}`;
}

/**
 * T-SQL words that start a statement. Statements need no `;` between them (`select 1 drop
 * table t` is a batch of two), so one of these at depth 0 after the SELECT means the text is
 * not a single SELECT. The list is the safe-mode one (spec §4) plus the DML verbs, FETCH and
 * the Service Broker and signature statements (`SEND`, `RECEIVE`, `MOVE CONVERSATION`, `GET
 * CONVERSATION GROUP`, `ADD SIGNATURE`; `END CONVERSATION` is read in `applyAutoTop`), without
 * the rowset functions (`OPENQUERY`…: part of a FROM). Some are not reserved (`ENABLE`, `GO`,
 * `SEND`, `GET`, `MOVE`…): a column named so costs the automatic TOP, never a wrong rewrite.
 */
const TSQL_STATEMENT_WORDS = new Set(
  (
    "SELECT INSERT UPDATE DELETE MERGE ADD ALTER BACKUP BEGIN BREAK BULK CHECKPOINT CLOSE COMMIT CONTINUE CREATE " +
    "DBCC DEALLOCATE DECLARE DENY DISABLE DROP ENABLE EXEC EXECUTE FETCH GET GO GOTO GRANT IF KILL MOVE OPEN " +
    "PRINT RAISERROR READTEXT RECEIVE RECONFIGURE RESTORE RETURN REVERT REVOKE ROLLBACK SAVE SEND SET SETUSER " +
    "SHUTDOWN THROW TRUNCATE UPDATETEXT USE WAITFOR WHILE WRITETEXT"
  ).split(" "),
);
/** Clauses of the SELECT itself that rule the automatic TOP out (see `applyAutoTop`). */
const TSQL_NO_TOP = new Set(["TOP", "OFFSET", "INTO", "UNION", "EXCEPT", "INTERSECT", "FOR"]);
/** A character that is neither ASCII nor a letter. */
const NOT_ASCII_NOT_LETTER = /[^\u0000-\u007f\p{L}]/u;

/**
 * SQL Server: adds `TOP (<limit>)` after `SELECT [ALL | DISTINCT]` when the text is one plain
 * `SELECT` (or `WITH … SELECT`), and returns anything else unchanged:
 *
 * - a `TOP`, `OFFSET`, `INTO`, `UNION`, `EXCEPT` or `INTERSECT` at depth 0 (a TOP on the first
 *   branch of a UNION would limit that branch only), or a `FOR` (`FOR XML` / `FOR JSON` make
 *   one value of all the rows: a TOP would cut it without a trace);
 * - a second statement: a `;` before the end, or a statement word at depth 0 after the
 *   SELECT, since T-SQL statements need no `;` (`TSQL_STATEMENT_WORDS`);
 * - `SELECT @x = …` (an assignment returns no rows, and a TOP changes the value it leaves);
 * - a first word that is not SELECT or WITH (`INSERT … SELECT`, `(SELECT …)`, `DECLARE …`), a
 *   WITH whose statement is not a SELECT, an unbalanced parenthesis, or a string, name or
 *   comment that is not closed;
 * - outside strings, delimited names and comments, a character that is neither ASCII nor a
 *   letter: a currency sign starts a money constant on the server (`£1drop table t`), and how
 *   it reads U+00A0, U+200B and their like is not known here. Fail closed: no TOP.
 * Only depth-0 words count, and never the words of a comment, a string, a `[…]` or `"…"`
 * name or a qualified name (`t.top`): a TOP in a subquery or in a CTE body changes nothing.
 */
function applyAutoTop(sql: string, limit: number): string {
  const tokens = tokenize(sql, "sqlServer");
  if (tokens.some((t) => !t.closed)) return sql;
  let read = 0;
  for (const t of tokens) {
    tsqlWork.steps++;
    if (t.kind !== "string" && t.kind !== "qident" && !isComment(t)) continue;
    if (NOT_ASCII_NOT_LETTER.test(sql.slice(read, t.from))) return sql;
    read = t.to;
  }
  if (NOT_ASCII_NOT_LETTER.test(sql.slice(read))) return sql;
  const code = tokens.filter((t) => !isComment(t));
  let start = 0;
  let end = code.length;
  while (start < end && isPunct(sql, code[start], ";")) start++;
  while (end > start && isPunct(sql, code[end - 1], ";")) end--;
  const first = wordOf(sql, code[start]);
  if (first !== "SELECT" && first !== "WITH") return sql;

  /** Does an assignment operator start at token `i` (`=`, `+=`, `-=`…)? */
  const assigns = (i: number) =>
    isPunct(sql, code[i], "=") ||
    (code[i]?.kind === "punct" && "+-*/%&|^".includes(sql[code[i].from]) && isPunct(sql, code[i + 1], "="));

  let depth = 0;
  /** Index of the main SELECT, once found. */
  let select = first === "SELECT" ? start : -1;
  let fromSeen = false;
  for (let i = start; i < end; i++) {
    tsqlWork.steps++;
    const t = code[i];
    if (isPunct(sql, t, ";")) return sql;
    if (isPunct(sql, t, "(")) {
      depth++;
      continue;
    }
    if (isPunct(sql, t, ")")) {
      if (--depth < 0) return sql;
      continue;
    }
    if (depth !== 0 || t.kind !== "word" || i === select) continue;
    const w = wordOf(sql, t);
    // Part of a qualified name (`t.top`, `offset.x`): an identifier, never a clause. A
    // statement word before a dot still counts (`exec ..sp_who` is a call).
    if (isPunct(sql, code[i - 1], ".")) continue;
    if (isPunct(sql, code[i + 1], ".") && !TSQL_STATEMENT_WORDS.has(w)) continue;
    if (select < 0) {
      // Still in the WITH list (CTE bodies are in parentheses): the first statement word at
      // depth 0 is the main statement.
      if (w === "SELECT") select = i;
      else if (TSQL_STATEMENT_WORDS.has(w)) return sql;
      continue;
    }
    if (TSQL_NO_TOP.has(w) || TSQL_STATEMENT_WORDS.has(w)) return sql;
    // `END CONVERSATION` is a statement (a lone END closes a CASE of the select list).
    if (w === "END" && wordOf(sql, code[i + 1]) === "CONVERSATION") return sql;
    if (w === "FROM") fromSeen = true;
    else if (!fromSeen && w.startsWith("@") && assigns(i + 1)) return sql;
  }
  if (depth !== 0 || select < 0) return sql;

  const quantifier = wordOf(sql, code[select + 1]);
  const at = quantifier === "ALL" || quantifier === "DISTINCT" ? select + 1 : select;
  if (at + 1 >= end) return sql; // no select list
  const after = code[at];
  return `${sql.slice(0, after.to)} TOP (${limit})${sql.slice(after.to)}`;
}
