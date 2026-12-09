import type { Dialect } from "../../lib/types";

/*
 * A small SQL tokenizer shared by completion and auto-LIMIT. It follows the same rules as
 * `splitStatements` (quotes with doubling, MySQL backslash escapes and `#` comments,
 * nested block comments and dollar quotes in PostgreSQL) so that strings, quoted
 * identifiers and comments never confuse the callers. Whitespace is not a token.
 *
 * SQL Server has its own scanner (`tokenizeTsql`): the T-SQL splitter, the `GO` batches and
 * the automatic `TOP` all read its tokens.
 */

export type TokenKind =
  | "word" // bare identifier or keyword
  | "qident" // quoted identifier: "…" (PG, SQLite, SQL Server), `…` (MySQL, SQLite), […] (SQLite, SQL Server)
  | "string" // '…', E'…', $tag$…$tag$ (PG), "…" (MySQL), N'…' (SQL Server)
  | "number"
  | "lineComment"
  | "blockComment"
  | "punct"; // any other single character (`.`, `,`, `(`, `)`, `;`…)

export interface Token {
  kind: TokenKind;
  /** Offsets into the source; `to` is exclusive. */
  from: number;
  to: number;
  /**
   * False for a string, quoted identifier or block comment cut by the end of the text: the
   * token then runs to the end of the text (it is never closed for the user).
   */
  closed: boolean;
  /** MySQL `/*! … *\/` / `/*M! … *\/`: a comment the server executes. */
  executable?: boolean;
}

const isWs = (c: string) => c === " " || c === "\t" || c === "\n" || c === "\r" || c === "\f";
const isWordStart = (c: string) => /[A-Za-z_\u0080-\uffff]/.test(c);
const isWordChar = (c: string) => /[A-Za-z0-9_$\u0080-\uffff]/.test(c);
const isDigit = (c: string) => c >= "0" && c <= "9";

/*
 * T-SQL (Microsoft's Transact-SQL reference, "Comments", "Database identifiers", "Constants"):
 * - `[…]` and `"…"` are delimited identifiers (`]]` and `""` stand for the closing character);
 *   `'…'` and `N'…'` are strings with `''` doubling. A backslash escapes nothing and a
 *   backtick quotes nothing.
 * - `--` comments end at a line feed or a carriage return; block comments nest.
 * - A name may start with `@`, `@@`, `#` or `##` and hold `@`, `#` and `$`; `$action`-like
 *   pseudo columns start with `$`.
 * - A number ends where its digits end: `1FROM t` is a number then a keyword (T-SQL reads it
 *   so), `0x1F` is a binary constant, `$1.5` money.
 * - Control characters and Unicode spaces separate tokens, so a keyword next to one is seen.
 * A delimited identifier, string or block comment that is not closed runs to the end of the
 * text (`closed: false`). One pass, no backtracking: linear in the length of the text.
 */
export const isTsqlWs = (c: string) => c <= " " || (c >= "\u0080" && (c === "\u0085" || /\s/.test(c)));
const isAsciiLetter = (c: string) => (c >= "a" && c <= "z") || (c >= "A" && c <= "Z");
const isTsqlWordStart = (c: string) =>
  isAsciiLetter(c) || c === "_" || c === "@" || c === "#" || (c >= "\u0080" && !isTsqlWs(c));
const isTsqlWordChar = (c: string) => isTsqlWordStart(c) || isDigit(c) || c === "$";
const isHexDigit = (c: string) => isDigit(c) || (c >= "a" && c <= "f") || (c >= "A" && c <= "F");

/**
 * Loop steps taken by the T-SQL scanner, the T-SQL splitters and the automatic TOP since it
 * was last set to zero. Nothing in the app reads it: the tests check that the steps grow
 * with the length of the text and not with its square (a clock would depend on the machine).
 */
export const tsqlWork = { steps: 0 };

function tokenizeTsql(sql: string): Token[] {
  const out: Token[] = [];
  const n = sql.length;
  let i = 0;

  /** End of the run opened at `start` and closed by `close` (doubled: still inside). */
  const delimited = (start: number, close: string): [number, boolean] => {
    let j = start + 1;
    while (j < n) {
      tsqlWork.steps++;
      if (sql[j] !== close) j++;
      else if (sql[j + 1] === close) j += 2;
      else return [j + 1, true];
    }
    return [n, false];
  };
  /** End of the number starting at `start` (a digit, or the `.` of `.5`). */
  const number = (start: number): number => {
    let j = start;
    const run = (is: (c: string) => boolean) => {
      while (j < n && is(sql[j])) {
        tsqlWork.steps++;
        j++;
      }
    };
    if (sql[j] === "0" && (sql[j + 1] === "x" || sql[j + 1] === "X")) {
      j += 2;
      run(isHexDigit);
      return j;
    }
    run(isDigit);
    if (sql[j] === ".") {
      j++;
      run(isDigit);
    }
    if (sql[j] === "e" || sql[j] === "E") {
      const k = sql[j + 1] === "+" || sql[j + 1] === "-" ? j + 2 : j + 1;
      if (k < n && isDigit(sql[k])) {
        j = k;
        run(isDigit);
      }
    }
    return j;
  };

  while (i < n) {
    tsqlWork.steps++;
    const c = sql[i];
    const next = sql[i + 1] ?? "";
    let kind: TokenKind;
    let end: number;
    let closed = true;
    if (isTsqlWs(c)) {
      i++;
      continue;
    } else if (c === "-" && next === "-") {
      kind = "lineComment";
      end = i + 2;
      while (end < n && sql[end] !== "\n" && sql[end] !== "\r") {
        tsqlWork.steps++;
        end++;
      }
    } else if (c === "/" && next === "*") {
      kind = "blockComment";
      let depth = 1;
      end = i + 2;
      while (end < n && depth > 0) {
        tsqlWork.steps++;
        if (sql[end] === "*" && sql[end + 1] === "/") {
          depth--;
          end += 2;
        } else if (sql[end] === "/" && sql[end + 1] === "*") {
          depth++;
          end += 2;
        } else end++;
      }
      closed = depth === 0;
    } else if (c === "'") {
      kind = "string";
      [end, closed] = delimited(i, "'");
      // N'…': the prefix was read as a one-letter word.
      const prev = out[out.length - 1];
      if (prev?.kind === "word" && prev.to === i && prev.to - prev.from === 1 && /[nN]/.test(sql[prev.from])) {
        out.pop();
        i--;
      }
    } else if (c === '"') {
      kind = "qident";
      [end, closed] = delimited(i, '"');
    } else if (c === "[") {
      kind = "qident";
      [end, closed] = delimited(i, "]");
    } else if (isDigit(c) || ((c === "." || c === "$") && isDigit(next))) {
      kind = "number";
      end = number(c === "$" ? i + 1 : i);
    } else if (isTsqlWordStart(c) || (c === "$" && isTsqlWordStart(next))) {
      kind = "word";
      end = i + 1;
      while (end < n && isTsqlWordChar(sql[end])) {
        tsqlWork.steps++;
        end++;
      }
    } else {
      kind = "punct";
      end = i + 1;
    }
    out.push({ kind, from: i, to: Math.min(end, n), closed });
    i = Math.min(end, n);
  }
  return out;
}

export function tokenize(sql: string, dialect: Dialect): Token[] {
  if (dialect === "sqlServer") return tokenizeTsql(sql);
  const out: Token[] = [];
  const mysql = dialect === "mySql";
  const pg = dialect === "postgres";
  const sqlite = dialect === "sqlite";
  // ClickHouse: backslash escapes in every quote, `"` quotes an identifier, and `#` / `#!`
  // start a line comment (`# ` as well); block comments NEST and `$$…$$` / `$tag$…$tag$`
  // heredocs are strings, like PostgreSQL (the server nests: `SELECT /* /* */ 1 */ 2` is 2).
  const ch = dialect === "clickHouse";
  const n = sql.length;
  let i = 0;

  const push = (kind: TokenKind, from: number, to: number, closed = true) => {
    out.push({ kind, from, to: Math.min(to, n), closed });
  };

  /** Scans a quoted run opened at `start` by `q`; doubled quotes stay inside. */
  const quoted = (start: number, q: string, backslash: boolean): [number, boolean] => {
    let j = start + 1;
    while (j < n) {
      const c = sql[j];
      if (backslash && c === "\\") {
        j += 2;
      } else if (c === q) {
        if (sql[j + 1] === q) j += 2;
        else return [j + 1, true];
      } else j++;
    }
    return [n, false];
  };

  while (i < n) {
    const c = sql[i];
    const next = sql[i + 1];
    if (isWs(c)) {
      i++;
    } else if (c === "-" && next === "-" && (!mysql || i + 2 >= n || isWs(sql[i + 2]))) {
      let j = i + 2;
      while (j < n && sql[j] !== "\n") j++;
      push("lineComment", i, j);
      i = j;
    } else if (c === "#" && (mysql || (ch && (next === " " || next === "!" || i + 1 >= n)))) {
      let j = i + 1;
      while (j < n && sql[j] !== "\n") j++;
      push("lineComment", i, j);
      i = j;
    } else if (c === "/" && next === "*") {
      const executable = mysql && (sql[i + 2] === "!" || (sql[i + 2] === "M" && sql[i + 3] === "!"));
      let depth = 1;
      let j = i + 2;
      while (j < n && depth > 0) {
        if (sql[j] === "*" && sql[j + 1] === "/") {
          depth--;
          j += 2;
        } else if ((pg || ch) && sql[j] === "/" && sql[j + 1] === "*") {
          depth++;
          j += 2;
        } else j++;
      }
      push("blockComment", i, j, depth === 0);
      if (executable) out[out.length - 1].executable = true;
      i = j;
    } else if (c === "'") {
      // PostgreSQL E'…' strings take backslash escapes; the E was read as a word.
      const prev = out[out.length - 1];
      const eString =
        pg && prev?.kind === "word" && prev.to === i && prev.to - prev.from === 1 && /[eE]/.test(sql[prev.from]);
      const [end, closed] = quoted(i, "'", mysql || ch || eString);
      if (eString) {
        out.pop();
        push("string", i - 1, end, closed);
      } else push("string", i, end, closed);
      i = end;
    } else if (c === '"') {
      const [end, closed] = quoted(i, '"', mysql || ch);
      push(mysql ? "string" : "qident", i, end, closed);
      i = end;
    } else if (c === "`") {
      const [end, closed] = quoted(i, "`", ch);
      push("qident", i, end, closed);
      i = end;
    } else if (c === "[" && sqlite) {
      const close = sql.indexOf("]", i + 1);
      const end = close === -1 ? n : close + 1;
      push("qident", i, end, close !== -1);
      i = end;
    } else if (c === "$" && (pg || ch) && (i === 0 || (!isWordChar(sql[i - 1]) && sql[i - 1] !== "$"))) {
      let j = i + 1;
      if (j < n && isWordStart(sql[j])) {
        while (j < n && /[A-Za-z0-9_\u0080-\uffff]/.test(sql[j])) j++;
      }
      if (sql[j] === "$") {
        const tag = sql.slice(i, j + 1);
        const close = sql.indexOf(tag, j + 1);
        const end = close === -1 ? n : close + tag.length;
        push("string", i, end, close !== -1);
        i = end;
      } else {
        // `$1` parameter (or a stray `$`).
        let k = i + 1;
        while (k < n && isDigit(sql[k])) k++;
        push(k > i + 1 ? "word" : "punct", i, k > i + 1 ? k : i + 1);
        i = k > i + 1 ? k : i + 1;
      }
    } else if (isDigit(c) || (c === "." && isDigit(next ?? ""))) {
      let j = i + 1;
      while (j < n && /[0-9A-Za-z_.]/.test(sql[j])) j++;
      push("number", i, j);
      i = j;
    } else if (isWordStart(c)) {
      let j = i + 1;
      while (j < n && isWordChar(sql[j])) j++;
      push("word", i, j);
      i = j;
    } else {
      push("punct", i, i + 1);
      i++;
    }
  }
  return out;
}

export const isComment = (t: Token) => t.kind === "lineComment" || t.kind === "blockComment";

/** Upper-cased text of a word token, else "". */
export const wordOf = (sql: string, t: Token | undefined): string =>
  t && t.kind === "word" ? sql.slice(t.from, t.to).toUpperCase() : "";

export const isPunct = (sql: string, t: Token | undefined, ch: string): boolean =>
  !!t && t.kind === "punct" && sql[t.from] === ch;

/**
 * The name an identifier token designates: a quoted identifier is unquoted (doubled quotes
 * collapsed), a bare word is returned as written. `quoted` tells callers whether to compare
 * exactly (quoted) or case-insensitively (bare).
 */
export function identName(sql: string, t: Token): { name: string; quoted: boolean } | null {
  if (t.kind === "word") return { name: sql.slice(t.from, t.to), quoted: false };
  if (t.kind !== "qident") return null;
  const q = sql[t.from];
  const body = sql.slice(t.from + 1, t.closed ? t.to - 1 : t.to);
  // `[a]]b]` (SQL Server). SQLite's `[…]` never holds a `]`, so this changes nothing there.
  if (q === "[") return { name: body.split("]]").join("]"), quoted: true };
  return { name: body.split(q + q).join(q), quoted: true };
}
