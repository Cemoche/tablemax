import type { Dialect } from "../../lib/types";
import { clickHouseExprEdge, isComment, isPunct, tokenize, tsqlWork, wordOf } from "./sqlLexer";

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
  if (dialect === "clickHouse") return applyAutoLimitClickHouse(sql, limit);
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

/** Clauses that close a `SAMPLE k OFFSET m` (the OFFSET there is the sample's). */
const CH_AFTER_SAMPLE = new Set(["ARRAY", "JOIN", "PREWHERE", "WHERE", "GROUP", "HAVING", "WINDOW", "QUALIFY", "ORDER", "LIMIT"]);
/** The words the scan below looks at. */
const CH_CLAUSES = new Set(["LIMIT", "TOP", "FETCH", "UNION", "INTERSECT", "EXCEPT", "SAMPLE", "OFFSET", "SETTINGS", "FORMAT", "INTO"]);
/** Words that end a `LIMIT n [OFFSET m]` without a BY: it limits the statement. */
const CH_LIMIT_END = new Set(["LIMIT", "SETTINGS", "FORMAT", "INTO", "UNION", "EXCEPT", "INTERSECT", "WITH"]);

/**
 * ClickHouse: adds `LIMIT <limit>` to a top-level `SELECT` (or `WITH … SELECT`) that has none,
 * where the server accepts it (checked on ClickHouse 25.8: `clickhouseCorpus.json`):
 *
 * - before the statement's tail clauses, the first of `OFFSET m` (a bare OFFSET: `LIMIT n
 *   OFFSET m` is the same rows, capped), `SETTINGS …`, `INTO OUTFILE …` and `FORMAT <name>`
 *   (both orders FORMAT / SETTINGS are valid; a LIMIT after either is a syntax error); else
 *   after the last token of code, so trailing comments and a final `;` stay where they are;
 * - `LIMIT k BY …` (with its own `OFFSET`) is not a limit; any other depth-0 `LIMIT`, a `TOP`,
 *   a `FETCH` or `OFFSET m ROWS` keeps the statement unchanged;
 * - a `UNION`, `INTERSECT` or `EXCEPT` (not `* EXCEPT (…)`, a column list) keeps it unchanged:
 *   the server binds a trailing LIMIT to the LAST select only, which would not cap the result;
 * - `format`, `settings`, `offset` and `limit` can be names (`SELECT format FROM t`): such a
 *   word is a clause after the end of an expression (a name, number, string, `)`…) and, for
 *   FORMAT / SETTINGS, with the clause's shape after it (`FORMAT <name>` at the end or before
 *   SETTINGS, `SETTINGS <name> =`); it is a name after an operator, a `,` or a word that starts
 *   an expression (`BY`, `WHERE`, `+`…). When that cannot be told (`GROUP BY ALL offset`,
 *   `SELECT DISTINCT format JSON`) the statement is left alone. The OFFSET of `SAMPLE k
 *   OFFSET m` is the sample's.
 * Only depth-0 words count (a LIMIT, SETTINGS or FORMAT in a subquery changes nothing);
 * anything else not a SELECT (`EXPLAIN`, `SHOW`, `DESCRIBE`, `EXISTS`, `INSERT … SELECT`), an
 * unbalanced parenthesis, several statements or a string, name or comment not closed: unchanged.
 */
function applyAutoLimitClickHouse(sql: string, limit: number): string {
  const tokens = tokenize(sql, "clickHouse");
  if (tokens.some((t) => !t.closed)) return sql;
  const code = tokens.filter((t) => !isComment(t));
  let end = code.length;
  if (end > 0 && isPunct(sql, code[end - 1], ";")) end--;
  if (end === 0) return sql;
  const w = (i: number) => (i >= 0 && i < end ? wordOf(sql, code[i]) : "");
  const p = (i: number, ch: string) => i >= 0 && i < end && isPunct(sql, code[i], ch);
  const first = w(0);
  if (first !== "SELECT" && first !== "WITH") return sql;

  const depth: number[] = [];
  let d = 0;
  for (let i = 0; i < end; i++) {
    if (p(i, ";")) return sql;
    if (p(i, ")") && --d < 0) return sql;
    depth[i] = d;
    if (p(i, "(")) d++;
  }
  if (d !== 0) return sql;
  const top = (i: number) => i >= 0 && i < end && depth[i] === 0;
  const isName = (i: number) => i < end && (code[i].kind === "word" || code[i].kind === "qident");
  /** `SETTINGS <name> =` starts at `i` (the server reads the name as a compound identifier: a quoted name is one). */
  const settingsAt = (i: number) => w(i) === "SETTINGS" && (code[i + 1]?.kind === "word" || code[i + 1]?.kind === "qident") && p(i + 2, "=");

  let select = first === "SELECT" ? 0 : -1;
  let insertAt: number | null = null;
  let inSample = false;
  /** Clause keywords read as names (`ORDER BY format`): they end an expression. */
  const names = new Set<number>();
  for (let i = 0; i < end; i++) {
    if (!top(i) || code[i].kind !== "word") continue;
    // A qualified name (`t.format`) or an alias (`AS settings`): a name, never a clause.
    if (p(i - 1, ".") || p(i + 1, ".") || w(i - 1) === "AS") {
      names.add(i);
      continue;
    }
    const word = w(i);
    if (select < 0) {
      // Still in the WITH list: CTE bodies are in parentheses, so the first depth-0 SELECT is
      // the main statement.
      if (word === "SELECT") select = i;
      else if (NOT_SELECT.has(word)) return sql;
      continue;
    }
    if (i === select) continue;
    if (CH_AFTER_SAMPLE.has(word)) inSample = false;
    if (!CH_CLAUSES.has(word)) continue;
    const prev = names.has(i - 1) ? "ends" : clickHouseExprEdge(sql, code[i - 1], code[i - 2]);
    switch (word) {
      case "LIMIT": {
        if (prev === "starts") {
          names.add(i); // a name: `SELECT limit FROM t`, `x + limit`
          break;
        }
        // `LIMIT k [OFFSET m | , m] BY cols` limits rows per group: skip to its BY.
        let by = -1;
        for (let j = i + 1; j < end && by < 0; j++) {
          if (!top(j) || code[j].kind !== "word") continue;
          if (w(j) === "BY") by = j;
          else if (CH_LIMIT_END.has(w(j))) break;
        }
        if (by < 0) return sql;
        i = by;
        break;
      }
      case "TOP":
      case "FETCH":
      case "UNION":
      case "INTERSECT":
        return sql;
      case "EXCEPT":
        if (!p(i - 1, "*")) return sql;
        break;
      case "SAMPLE":
        inSample = true;
        break;
      case "OFFSET": {
        if (inSample) break; // the sample's offset
        if (prev === "starts") {
          names.add(i);
          break;
        }
        const v = code[i + 1];
        if (prev === "either" || i + 1 >= end || !(v.kind === "number" || v.kind === "param" || p(i + 1, "("))) return sql;
        for (let j = i + 1; j < end; j++) if (top(j) && ["ROW", "ROWS", "FETCH"].includes(w(j))) return sql;
        insertAt ??= i;
        break;
      }
      case "SETTINGS":
        if (!settingsAt(i)) {
          names.add(i);
          break;
        }
        if (prev !== "ends") return sql;
        insertAt ??= i;
        break;
      case "FORMAT":
        // The clause is `FORMAT <name>`, then the end or a SETTINGS clause.
        if (!isName(i + 1) || !(i + 2 === end || settingsAt(i + 2))) {
          names.add(i); // a name, `format(…)`
          break;
        }
        if (prev !== "ends") return sql;
        insertAt ??= i;
        break;
      case "INTO":
        if (w(i + 1) !== "OUTFILE" || prev !== "ends") return sql;
        insertAt ??= i;
        break;
    }
  }
  if (select < 0) return sql;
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
