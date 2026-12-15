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
  | "qident" // quoted identifier: "…" (PG, SQLite, SQL Server, ClickHouse), `…` (MySQL, SQLite, ClickHouse), […] (SQLite, SQL Server)
  | "string" // '…', E'…', $tag$…$tag$ (PG, ClickHouse), "…" (MySQL), N'…' (SQL Server), x'…' / b'…' (ClickHouse)
  | "number"
  | "lineComment"
  | "blockComment"
  | "param" // ClickHouse query parameter `{name:Type}`, as one token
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

/*
 * ClickHouse: the token rules of the server's lexer (checked on ClickHouse 25.8 over HTTP;
 * `clickhouseCorpus.json` holds the evidence and `clickhouseCorpus.test.ts` replays it):
 * - whitespace: ` \t\n\r\f\v` and the Unicode spaces (U+00A0, U+3000…);
 * - line comments: `--` (no space needed), `//`, and `#` only before a space or `!` (`# x`,
 *   `#!x`); they end at a line feed only (`\r` does not end them). Another `#` is an error token;
 * - block comments NEST (`SELECT /* /* *\/ 1 *\/ 2` is 2);
 * - `'…'` strings and `"…"` / `` `…` `` names: a backslash takes the next character with it
 *   and a doubled quote stands for itself; `x'…'` / `b'…'` hold hex / binary digits only, and
 *   any other character makes the rest of the text one error token;
 * - heredocs `$tag$…$tag$`, tag `[A-Za-z0-9_]*`, case-sensitive, no escapes, at any token start:
 *   right after a number (`1$x$…$x$`), a quote or a parenthesis too, never inside a word;
 * - words are ASCII: `[A-Za-z_$][A-Za-z0-9_$]*` (`a$x$` is one word, `é` an error token);
 * - `‘…’` is a string and `“…”` a quoted name (Lexer.cpp, `quotedStringWithUnicodeQuotes`): no escape,
 *   the first matching closer ends it, an unterminated one runs to the end;
 * - numbers: `0x…`, `0b…`, digits, a `.`, an exponent that takes its sign (`1e-` then `-5`: no
 *   `--` comment there), then any word characters glued to them (`1abc`), never a `$`; after a
 *   dot, digits only (`t.1.2`); a `.` after a word, number, quoted name, `)` or `]` is a dot;
 * - a query parameter `{name:Type}` is one `param` token: the type may hold strings, comments
 *   and parentheses (`{p:Enum8('a}' = 1)}`), it ends at the first `}` token; a `;` or a `{`
 *   before it means no parameter (the `{` is then a plain character).
 * What is not closed runs to the end of the text (`closed: false`). The server reads a heredoc
 * whose closing tag is missing as a word or a `$`; here it runs to the end too (fail closed: the
 * editor then sends more in one statement than the server would split, never less).
 */

/** What the significant token before a ClickHouse token was, as far as `.` and digits care. */
export type ClickHousePrev = "start" | "operand" | "dot" | "other";

export interface ClickHouseToken {
  kind: TokenKind;
  len: number;
  closed: boolean;
  /** A word, number, quoted name, `)` or `]`: a `.` right after it is a dot, not a number. */
  operand: boolean;
}

const isChLetter = (c: string) => (c >= "a" && c <= "z") || (c >= "A" && c <= "Z") || c === "_";
const isChWordChar = (c: string) => isChLetter(c) || (c >= "0" && c <= "9" && c.length === 1);
const isChWs = (c: string) =>
  c === " " || c === "\t" || c === "\n" || c === "\r" || c === "\f" || c === "\v" || (c >= "\u0080" && /\s/.test(c));

/**
 * Reads the ClickHouse token that starts at offset 0 of `at` (`at(k)` is the character at
 * offset `k`, "" past the end) the way the server's lexer does: null for whitespace, else its
 * kind and length. `tokenize` and the CodeMirror grammar (`clickhouseDialect.ts`) both read
 * with it, so the highlighting shows the strings and comments the splitter skips. `prev`: the
 * significant token before (`start` at the start of the text). `{` is a plain character here:
 * `tokenize` reads the query parameters.
 */
export function readClickHouseToken(at: (k: number) => string, prev: ClickHousePrev): ClickHouseToken | null {
  const c = at(0);
  const c1 = at(1);
  const tok = (kind: TokenKind, len: number, closed = true, operand = false): ClickHouseToken => ({
    kind,
    len,
    closed,
    operand,
  });
  const toEnd = (k: number) => {
    while (at(k) !== "") k++;
    return k;
  };
  if (c === "" || isChWs(c)) return null;
  if ((c === "-" && c1 === "-") || (c === "/" && c1 === "/") || (c === "#" && (c1 === " " || c1 === "!"))) {
    let k = 2;
    while (at(k) !== "" && at(k) !== "\n") k++;
    return tok("lineComment", k);
  }
  if (c === "/" && c1 === "*") {
    let depth = 1;
    let k = 2;
    while (depth > 0 && at(k) !== "") {
      if (at(k) === "/" && at(k + 1) === "*") {
        depth++;
        k += 2;
      } else if (at(k) === "*" && at(k + 1) === "/") {
        depth--;
        k += 2;
      } else k++;
    }
    return tok("blockComment", k, depth === 0);
  }
  if (c === "'" || c === '"' || c === "`") {
    const kind = c === "'" ? "string" : "qident";
    for (let k = 1; ; ) {
      const d = at(k);
      if (d === "") return tok(kind, k, false);
      if (d === "\\") {
        if (at(k + 1) === "") return tok(kind, k + 1, false);
        k += 2;
      } else if (d === c) {
        if (at(k + 1) !== c) return tok(kind, k + 1, true, kind === "qident");
        k += 2;
      } else k++;
    }
  }
  if (c === "\u2018" || c === "\u201c") {
    // `‘…’` is a string and `“…”` a quoted name: no escape, the first matching closer ends it
    // (an ASCII quote, the other kind's closer or a doubled one does not). The server needs 3
    // bytes after the opener to read one (`pos + 5 < end`): fewer, and the character is not a
    // quote at all (an error token), so it is a plain character here.
    let bytes = 0;
    for (let k = 1; k <= 3 && bytes < 3; k++) {
      const d = at(k);
      if (d === "") break;
      bytes += d < "\u0080" ? 1 : d < "\u0800" ? 2 : 3;
    }
    if (bytes >= 3) {
      const kind = c === "\u2018" ? "string" : "qident";
      const close = c === "\u2018" ? "\u2019" : "\u201d";
      let k = 1;
      while (at(k) !== "" && at(k) !== close) k++;
      return at(k) === "" ? tok(kind, k, false) : tok(kind, k + 1, true, kind === "qident");
    }
  }
  if ((c === "x" || c === "X" || c === "b" || c === "B") && c1 === "'") {
    const digit = c === "x" || c === "X" ? isHexDigit : (d: string) => d === "0" || d === "1";
    let k = 2;
    while (at(k) !== "" && digit(at(k))) k++;
    return at(k) === "'" ? tok("string", k + 1) : tok("string", toEnd(k), false);
  }
  if (c === "$") {
    let k = 1;
    while (isChWordChar(at(k))) k++;
    if (at(k) === "$") {
      const tagLen = k + 1;
      let p = tagLen;
      for (; at(p) !== ""; p++) {
        let m = 0;
        while (m < tagLen && at(p + m) === at(m)) m++;
        if (m === tagLen) return tok("string", p + tagLen);
      }
      return tok("string", p, false);
    }
    if (!isChWordChar(c1)) return tok("punct", 1);
    let e = 1;
    while (isChWordChar(at(e)) || at(e) === "$") e++;
    return tok("word", e, true, true);
  }
  if (c === ".") {
    if (prev !== "start" && (!isDigit(c1) || prev === "operand")) return tok("punct", 1);
    let k = 1;
    while (isDigit(at(k))) k++;
    if (at(k + 1) !== "" && (at(k) === "e" || at(k) === "E")) {
      k++;
      if (at(k + 1) !== "" && (at(k) === "-" || at(k) === "+")) k++;
      while (isDigit(at(k))) k++;
    }
    return tok("number", k, true, true);
  }
  if (isDigit(c)) {
    let k = 1;
    if (prev === "dot") {
      while (isDigit(at(k))) k++;
    } else {
      let hex = false;
      if (c === "0" && at(2) !== "" && "xXbB".includes(c1)) {
        if (c1 === "x" || c1 === "X") hex = isHexDigit(at(2));
        if (hex || at(2) === "0" || at(2) === "1") k = 2;
      }
      const digit = hex ? isHexDigit : isDigit;
      while (at(k) !== "" && digit(at(k))) k++;
      if (at(k) === ".") {
        k++;
        while (at(k) !== "" && digit(at(k))) k++;
      }
      const exp = hex ? at(k) === "p" || at(k) === "P" : at(k) === "e" || at(k) === "E";
      if (exp && at(k + 1) !== "") {
        k++;
        if (at(k + 1) !== "" && (at(k) === "-" || at(k) === "+")) k++;
        while (isDigit(at(k))) k++;
      }
    }
    // `1abc` is one word; `1.5abc` one (bad) number: either way the token runs on.
    if (!isChWordChar(at(k))) return tok("number", k, true, true);
    let wordLike = true;
    for (let j = 0; j < k; j++) if (!isChWordChar(at(j))) wordLike = false;
    while (isChWordChar(at(k))) k++;
    return wordLike ? tok("word", k, true, true) : tok("number", k);
  }
  if (isChLetter(c)) {
    let k = 1;
    while (isChWordChar(at(k)) || at(k) === "$") k++;
    return tok("word", k, true, true);
  }
  return tok("punct", 1, true, c === ")" || c === "]");
}

function tokenizeClickHouse(sql: string): Token[] {
  const n = sql.length;
  const out: Token[] = [];
  const read = (i: number, prev: ClickHousePrev) => readClickHouseToken((k) => sql[i + k] ?? "", prev);
  const prevOf = (r: ClickHouseToken, i: number): ClickHousePrev =>
    r.operand ? "operand" : r.kind === "punct" && sql[i] === "." ? "dot" : "other";

  /** End of the query parameter whose `{` is at `open`, or -1 when it is not one. */
  const paramEnd = (open: number): number => {
    let state: "name" | "colon" | "type" | "more" = "name";
    let prev: ClickHousePrev = "other";
    for (let i = open + 1; i < n; ) {
      const r = read(i, prev);
      if (!r) {
        i++;
        continue;
      }
      if (!r.closed) return -1;
      const c = sql[i];
      i += r.len;
      if (r.kind === "lineComment" || r.kind === "blockComment") continue;
      if (state === "name") {
        if (r.kind !== "word") return -1;
        state = "colon";
      } else if (state === "colon") {
        if (r.kind !== "punct" || c !== ":") return -1;
        state = "type";
      } else if (r.kind === "punct" && (c === ";" || c === "{" || (c === "}" && state === "type"))) {
        return -1;
      } else if (r.kind === "punct" && c === "}") {
        return i;
      } else state = "more";
      prev = prevOf(r, i - r.len);
    }
    return -1;
  };

  let prev: ClickHousePrev = "start";
  for (let i = 0; i < n; ) {
    const r = read(i, prev);
    if (!r) {
      i++;
      continue;
    }
    const end = r.kind === "punct" && sql[i] === "{" ? paramEnd(i) : -1;
    if (end > 0) {
      out.push({ kind: "param", from: i, to: end, closed: true });
      prev = "other";
      i = end;
      continue;
    }
    out.push({ kind: r.kind, from: i, to: i + r.len, closed: r.closed });
    if (r.kind !== "lineComment" && r.kind !== "blockComment") prev = prevOf(r, i);
    i += r.len;
  }
  return out;
}

export function tokenize(sql: string, dialect: Dialect): Token[] {
  if (dialect === "sqlServer") return tokenizeTsql(sql);
  if (dialect === "clickHouse") return tokenizeClickHouse(sql);
  const out: Token[] = [];
  const mysql = dialect === "mySql";
  const pg = dialect === "postgres";
  const sqlite = dialect === "sqlite";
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
    } else if (c === "#" && mysql) {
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
        } else if (pg && sql[j] === "/" && sql[j + 1] === "*") {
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
      const [end, closed] = quoted(i, "'", mysql || eString);
      if (eString) {
        out.pop();
        push("string", i - 1, end, closed);
      } else push("string", i, end, closed);
      i = end;
    } else if (c === '"') {
      const [end, closed] = quoted(i, '"', mysql);
      push(mysql ? "string" : "qident", i, end, closed);
      i = end;
    } else if (c === "`") {
      const [end, closed] = quoted(i, "`", false);
      push("qident", i, end, closed);
      i = end;
    } else if (c === "[" && sqlite) {
      const close = sql.indexOf("]", i + 1);
      const end = close === -1 ? n : close + 1;
      push("qident", i, end, close !== -1);
      i = end;
    } else if (c === "$" && pg && (i === 0 || (!isWordChar(sql[i - 1]) && sql[i - 1] !== "$"))) {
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

/**
 * ClickHouse words after which an expression starts: a `format`, `settings`, `offset` or
 * `limit` right after one of them is a name (`ORDER BY format`), not a clause.
 */
const CH_EXPR_INTRO = new Set(
  (
    "SELECT DISTINCT ANY SOME BY WHERE PREWHERE HAVING QUALIFY ON AND OR NOT XOR AS FROM JOIN USING WHEN THEN " +
    "ELSE CASE IN LIKE ILIKE REGEXP IS BETWEEN INTERVAL EXISTS ARRAY SAMPLE OVER PARTITION GLOBAL INNER LEFT " +
    "RIGHT FULL CROSS OUTER SEMI ANTI ASOF PASTE STEP TO"
  ).split(" "),
);
/**
 * Words that may end a clause as well as start an expression (`GROUP BY ALL LIMIT 5`), or be a
 * name spelled like a clause keyword (`ORDER BY format FORMAT CSV`): what follows them is not told.
 */
const CH_EITHER = new Set(["ALL", "INTERPOLATE", "FORMAT", "SETTINGS", "INTO", "LIMIT", "OFFSET", "TOP", "WINDOW", "WITH"]);

/**
 * ClickHouse: does the code token `t` end an expression (a clause such as `FORMAT CSV` may
 * follow it), start one (what follows is a name: `SELECT format FROM t`), or may it do either
 * (`GROUP BY ALL`)? `before` is the code token before `t` (`SELECT *` is an asterisk, `2 *` a
 * product). No token (the start of the statement) starts one.
 */
export function clickHouseExprEdge(sql: string, t: Token | undefined, before: Token | undefined): "ends" | "starts" | "either" {
  if (!t) return "starts";
  if (t.kind === "number" || t.kind === "string" || t.kind === "qident" || t.kind === "param") return "ends";
  if (t.kind === "word") {
    const w = wordOf(sql, t);
    return CH_EITHER.has(w) ? "either" : CH_EXPR_INTRO.has(w) ? "starts" : "ends";
  }
  if (isPunct(sql, t, ")") || isPunct(sql, t, "]")) return "ends";
  const w = wordOf(sql, before);
  const asterisk = w === "SELECT" || w === "DISTINCT" || isPunct(sql, before, ",") || isPunct(sql, before, ".");
  return isPunct(sql, t, "*") && asterisk ? "ends" : "starts";
}

export const isComment = (t: Token) => t.kind === "lineComment" || t.kind === "blockComment";

/** Upper-cased text of a word token, else "". */
export const wordOf = (sql: string, t: Token | undefined): string =>
  t && t.kind === "word" ? sql.slice(t.from, t.to).toUpperCase() : "";

export const isPunct = (sql: string, t: Token | undefined, ch: string): boolean =>
  !!t && t.kind === "punct" && sql[t.from] === ch;

/** ClickHouse escapes (`parseEscapeSequence` of the server): the byte each letter stands for. */
const CH_ESCAPES: Record<string, number> = { a: 7, b: 8, e: 0x1b, f: 12, n: 10, r: 13, t: 9, v: 11, "0": 0 };
/** Escaped characters that lose their backslash besides control characters (else it stays: `\%`). */
const CH_BARE_ESCAPES = new Set(["\\", "'", '"', "`", "/", "="]);
const hexValue = (c: string | undefined) => (c !== undefined && isHexDigit(c) ? parseInt(c, 16) : 0xff);

/**
 * The text of a ClickHouse quoted string or name, decoded like the server does (25.8): `\xHH`
 * is a byte (a non-hex digit counts as 0xFF, as the server's table has it), `\N` is nothing,
 * `\0 \a \b \e \f \n \r \t \v` are control characters, any other escaped character stands
 * for itself and keeps its backslash unless it is a control character or one of `\ ' " \` / =`
 * (`'100\%'` is `100\%`), and a doubled quote is one quote. The bytes are read as UTF-8.
 */
export function decodeClickHouseQuoted(body: string, quote: string): string {
  return new TextDecoder().decode(clickHouseQuotedBytes(body, quote));
}

/** The bytes of a ClickHouse quoted string or name (`decodeClickHouseQuoted`). */
export function clickHouseQuotedBytes(body: string, quote: string): Uint8Array {
  const bytes: number[] = [];
  const enc = new TextEncoder();
  const push = (s: string) => {
    for (const b of enc.encode(s)) bytes.push(b);
  };
  for (let i = 0; i < body.length; ) {
    const c = body[i];
    if (c === "\\" && i + 1 < body.length) {
      const e = String.fromCodePoint(body.codePointAt(i + 1) as number);
      i += 1 + e.length;
      if (e === "x") {
        bytes.push((hexValue(body[i]) * 16 + hexValue(body[i + 1])) & 0xff);
        i += 2;
      } else if (e !== "N") {
        const code = CH_ESCAPES[e];
        if (code !== undefined) bytes.push(code);
        else {
          const control = e.length === 1 && e.charCodeAt(0) < 0x20;
          if (!control && !CH_BARE_ESCAPES.has(e)) bytes.push(0x5c);
          push(e);
        }
      }
    } else if (c === quote && body[i + 1] === quote) {
      push(quote);
      i += 2;
    } else {
      const ch = String.fromCodePoint(body.codePointAt(i) as number);
      push(ch);
      i += ch.length;
    }
  }
  return new Uint8Array(bytes);
}

/**
 * The name an identifier token designates: a quoted identifier is unquoted (doubled quotes
 * collapsed; ClickHouse: its backslash escapes decoded too, `decodeClickHouseQuoted`), a bare
 * word is returned as written. `quoted` tells callers whether to compare exactly (quoted) or
 * case-insensitively (bare).
 */
export function identName(sql: string, t: Token, dialect?: Dialect): { name: string; quoted: boolean } | null {
  if (t.kind === "word") return { name: sql.slice(t.from, t.to), quoted: false };
  if (t.kind !== "qident") return null;
  const q = sql[t.from];
  const body = sql.slice(t.from + 1, t.closed ? t.to - 1 : t.to);
  if (dialect === "clickHouse") return { name: decodeClickHouseQuoted(body, q), quoted: true };
  // `[a]]b]` (SQL Server). SQLite's `[…]` never holds a `]`, so this changes nothing there.
  if (q === "[") return { name: body.split("]]").join("]"), quoted: true };
  return { name: body.split(q + q).join(q), quoted: true };
}
