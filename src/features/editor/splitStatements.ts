import { strings } from "../../lib/strings";
import type { Dialect } from "../../lib/types";
import { type Token, clickHouseExprEdge, isComment, isTsqlWs, tokenize, tsqlWork } from "./sqlLexer";

export type Statement = { text: string; from: number; to: number };

export interface SplitOptions {
  /** Delimiter in effect at the start of `sql` (MySQL `DELIMITER`); default `;`. */
  delimiter?: string;
}

/*
 * Compound statements and DELIMITER (Plan 4 Task 8):
 * - MySQL/MariaDB: a line `DELIMITER <x>` (case-insensitive, at the start of a line and
 *   of a statement) changes the delimiter like the mysql client does; the line itself is
 *   never sent. With a delimiter other than `;`, statements end at that delimiter only.
 * - With `;`, the body of a compound statement is kept whole: MySQL `CREATE PROCEDURE/
 *   FUNCTION/TRIGGER/EVENT` whose body is BEGIN … END, IF, CASE, LOOP, WHILE or REPEAT,
 *   MariaDB `BEGIN NOT ATOMIC … END`, SQLite `CREATE TRIGGER … BEGIN … END`, PostgreSQL
 *   `BEGIN ATOMIC … END`. For MySQL the `Compound` tracker below follows the same model
 *   as `Compound` in `src-tauri/src/driver/mysql.rs`, but the splitter only decides where
 *   statements end: the driver checks each one again and refuses more than it does. It
 *   does not track compound bodies inside executable comments (mysqldump wraps its
 *   triggers in `/*!50003 … ` comments), and refuses dollar-quoted bodies and every statement
 *   while the client character set is big5/cp932/gb18030/gbk/sjis. Such input splits
 *   fine here and is then refused by the driver (fail closed).
 * Dollar-quoted bodies in PostgreSQL are supported.
 */

const isWs = (c: string) => c === " " || c === "\t" || c === "\n" || c === "\r" || c === "\f";
const isTagStart = (c: string) => /[A-Za-z_\u0080-￿]/.test(c);
const isTagChar = (c: string) => /[A-Za-z0-9_\u0080-￿]/.test(c);
const isWordStart = (c: string) => /[A-Za-z0-9_\u0080-￿]/.test(c);
const isWordChar = (c: string) => /[A-Za-z0-9_$\u0080-￿]/.test(c);

type Tok = { kind: "word"; up: string } | { kind: "punct"; ch: string } | { kind: "lit" };
type Frame = "block" | "if" | "caseStmt" | "loop" | "while" | "repeat";
type Until = "then" | "do" | "when" | "endRepeat";
type Mode =
  | { m: "stmtStart" }
  | { m: "afterBegin" }
  | { m: "expectAtomic" }
  | { m: "pendingWord" }
  | { m: "label" }
  | { m: "ordinary" }
  | { m: "expr"; until: Until; depth: number }
  | { m: "endPending" }
  | { m: "endRepeatPending" }
  | { m: "afterClose"; labelAllowed: boolean }
  | { m: "declareStart" }
  | { m: "declareKind" }
  | { m: "declareFor" }
  | { m: "cond" }
  | { m: "condSqlstate"; valueSeen: boolean }
  | { m: "condNot" }
  | { m: "condDone" };
type Hdr =
  | { h: "name" }
  | { h: "params"; depth: number }
  | { h: "chars" }
  | { h: "returns" }
  | { h: "typeAfterName" }
  | { h: "typeParen"; depth: number }
  | { h: "typeName" }
  | { h: "characterSet" }
  | { h: "expectLit" }
  | { h: "expect"; now: string[]; then: string[] | null };
type Phase =
  | { p: "start" }
  | { p: "afterCreate" }
  | { p: "routine"; hdr: Hdr }
  | { p: "trigger"; seen: number } // MySQL: scanning for FOR EACH ROW (seen 3 = after ROW)
  | { p: "triggerOrder" } // after FOLLOWS / PRECEDES
  | { p: "triggerBodyNext" }
  | { p: "event"; afterDo: boolean }
  | { p: "pgHeader"; depth: number; paramsSeen: boolean; pendingBegin: boolean }
  | { p: "sqliteTrigger"; pendingBegin: boolean }
  | { p: "beginNot" }
  | { p: "beginAtomic" }
  | { p: "body" }
  | { p: "plain" };

const PLAIN_CREATE = new Set([
  "TABLE",
  "VIEW",
  "INDEX",
  "DATABASE",
  "SCHEMA",
  "USER",
  "ROLE",
  "SERVER",
  "TABLESPACE",
  "LOGFILE",
  "SEQUENCE",
  "PACKAGE",
  "RESOURCE",
]);
const TYPE_MODS = ["UNSIGNED", "SIGNED", "ZEROFILL", "BINARY", "ASCII", "UNICODE", "BYTE"];
/** Words that never start a plain statement of a body (`DO` does: the `DO expr` statement). */
const CONTROL = ["END", "ELSE", "ELSEIF", "WHEN", "UNTIL", "THEN", "DECLARE"];
/** Statements a SQLite trigger body may start with. */
const SQLITE_TRIGGER_STMT = ["INSERT", "UPDATE", "DELETE", "REPLACE", "SELECT", "WITH"];

const isWord = (t: Tok | null, ...kws: string[]) => t?.kind === "word" && kws.includes(t.up);
const isPunct = (t: Tok, ch: string) => t.kind === "punct" && t.ch === ch;

/**
 * Follows the compound statement the tokens belong to, so that the `;` inside its body
 * are not statement ends. Same model as `Compound` in `src-tauri/src/driver/mysql.rs`
 * (keep them in step): a body starts at a defined position (after the routine
 * characteristics, `FOR EACH ROW [FOLLOWS|PRECEDES x]`, the event's `DO`); a construct
 * opens only at a statement start (BEGIN and END are not reserved: `select begin` is a
 * column) and only an END at a statement start closes the innermost one; words after
 * `.`, `@` or `@@` are identifiers. What the model does not understand stops the
 * tracking (`plain`): the remaining `;` split as usual, so a hidden statement is never
 * glued to a CREATE. PostgreSQL `BEGIN ATOMIC` and SQLite trigger bodies are simple:
 * plain statements up to an END at a statement start.
 */
class Compound {
  private phase: Phase = { p: "start" };
  private mode: Mode = { m: "stmtStart" };
  private stack: Frame[] = [];
  private afterIdentMarker = false;
  /** PostgreSQL / SQLite body: only END at a statement start matters. */
  private simple = false;

  constructor(private readonly dialect: Dialect) {}

  private refuse() {
    this.phase = { p: "plain" };
    this.stack = [];
  }

  private top(): Frame | undefined {
    return this.stack[this.stack.length - 1];
  }

  feed(tok: Tok) {
    const ident = this.afterIdentMarker;
    this.afterIdentMarker = tok.kind === "punct" && (tok.ch === "." || tok.ch === "@");
    this.step(tok, ident);
  }

  private step(tok: Tok, ident: boolean) {
    const ph = this.phase;
    switch (ph.p) {
      case "start":
        if (isWord(tok, "CREATE")) this.phase = { p: "afterCreate" };
        else if (isWord(tok, "BEGIN") && this.dialect === "mySql") this.phase = { p: "beginNot" };
        else this.phase = { p: "plain" };
        return;
      case "beginNot":
        this.phase = isWord(tok, "NOT") ? { p: "beginAtomic" } : { p: "plain" };
        return;
      case "beginAtomic":
        if (isWord(tok, "ATOMIC")) {
          this.phase = { p: "body" };
          this.stack.push("block");
          this.mode = { m: "stmtStart" };
        } else this.phase = { p: "plain" };
        return;
      case "afterCreate":
        if (isWord(tok, "PROCEDURE", "FUNCTION")) {
          if (this.dialect === "mySql") this.phase = { p: "routine", hdr: { h: "name" } };
          else if (this.dialect === "postgres")
            this.phase = { p: "pgHeader", depth: 0, paramsSeen: false, pendingBegin: false };
          else this.phase = { p: "plain" };
        } else if (isWord(tok, "TRIGGER")) {
          if (this.dialect === "mySql") this.phase = { p: "trigger", seen: 0 };
          else if (this.dialect === "sqlite") this.phase = { p: "sqliteTrigger", pendingBegin: false };
          else this.phase = { p: "plain" };
        } else if (isWord(tok, "EVENT")) {
          this.phase = this.dialect === "mySql" ? { p: "event", afterDo: false } : { p: "plain" };
        } else if (tok.kind === "word" && PLAIN_CREATE.has(tok.up)) this.phase = { p: "plain" };
        return;
      case "routine":
        return this.routine(ph.hdr, tok);
      case "trigger":
        if (ph.seen === 3) {
          if (isWord(tok, "FOLLOWS", "PRECEDES")) this.phase = { p: "triggerOrder" };
          else this.startBody(tok);
        } else if (isWord(tok, ["FOR", "EACH", "ROW"][ph.seen])) this.phase = { p: "trigger", seen: ph.seen + 1 };
        else this.phase = { p: "trigger", seen: isWord(tok, "FOR") ? 1 : 0 };
        return;
      case "triggerOrder":
        if (tok.kind === "word" || tok.kind === "lit") this.phase = { p: "triggerBodyNext" };
        else this.refuse();
        return;
      case "triggerBodyNext":
        return this.startBody(tok);
      case "event":
        if (ph.afterDo) this.startBody(tok);
        else if (isWord(tok, "DO")) this.phase = { p: "event", afterDo: true };
        return;
      case "pgHeader":
        if (ph.pendingBegin && isWord(tok, "ATOMIC")) {
          this.simple = true;
          this.phase = { p: "body" };
          this.stack.push("block");
          this.mode = { m: "stmtStart" };
          return;
        }
        ph.pendingBegin = false;
        if (isPunct(tok, "(")) ph.depth++;
        else if (isPunct(tok, ")")) {
          ph.depth--;
          if (ph.depth === 0) ph.paramsSeen = true;
        } else if (ph.paramsSeen && ph.depth === 0 && !ident && isWord(tok, "BEGIN")) ph.pendingBegin = true;
        return;
      case "sqliteTrigger":
        if (ph.pendingBegin && isWord(tok, ...SQLITE_TRIGGER_STMT)) {
          this.simple = true;
          this.phase = { p: "body" };
          this.stack.push("block");
          this.mode = { m: "ordinary" };
          return;
        }
        ph.pendingBegin = !ident && isWord(tok, "BEGIN");
        return;
      case "body":
        return this.body(tok, ident);
      case "plain":
        return;
    }
  }

  private startBody(tok: Tok) {
    this.phase = { p: "body" };
    this.mode = { m: "stmtStart" };
    this.stmtStart(tok);
  }

  private routine(hdr: Hdr, tok: Tok) {
    const set = (h: Hdr) => (this.phase = { p: "routine", hdr: h });
    switch (hdr.h) {
      case "name":
        if (isPunct(tok, "(")) set({ h: "params", depth: 1 });
        return;
      case "params":
        if (isPunct(tok, "(")) set({ h: "params", depth: hdr.depth + 1 });
        else if (isPunct(tok, ")")) set(hdr.depth === 1 ? { h: "chars" } : { h: "params", depth: hdr.depth - 1 });
        return;
      case "returns":
        if (tok.kind === "word") set({ h: "typeAfterName" });
        else this.refuse();
        return;
      case "typeAfterName":
        if (isPunct(tok, "(")) set({ h: "typeParen", depth: 1 });
        else if (isWord(tok, "CHARSET", "COLLATE")) set({ h: "typeName" });
        else if (isWord(tok, "CHARACTER")) set({ h: "characterSet" });
        else if (!isWord(tok, ...TYPE_MODS)) this.chars(tok);
        return;
      case "typeParen":
        if (isPunct(tok, "(")) set({ h: "typeParen", depth: hdr.depth + 1 });
        else if (isPunct(tok, ")"))
          set(hdr.depth === 1 ? { h: "typeAfterName" } : { h: "typeParen", depth: hdr.depth - 1 });
        return;
      case "typeName":
        if (tok.kind === "word" || tok.kind === "lit") set({ h: "typeAfterName" });
        else this.refuse();
        return;
      case "characterSet":
        if (isWord(tok, "SET")) set({ h: "typeName" });
        else this.refuse();
        return;
      case "expectLit":
        if (tok.kind === "lit") set({ h: "chars" });
        else this.refuse();
        return;
      case "expect":
        if (!isWord(tok, ...hdr.now)) this.refuse();
        else set(hdr.then ? { h: "expect", now: hdr.then, then: null } : { h: "chars" });
        return;
      case "chars":
        return this.chars(tok);
    }
  }

  /** Routine characteristics; the first other token starts the body. */
  private chars(tok: Tok) {
    let next: Hdr;
    if (isWord(tok, "RETURNS")) next = { h: "returns" };
    else if (isWord(tok, "COMMENT")) next = { h: "expectLit" };
    else if (isWord(tok, "LANGUAGE", "CONTAINS", "NO")) next = { h: "expect", now: ["SQL"], then: null };
    else if (isWord(tok, "NOT")) next = { h: "expect", now: ["DETERMINISTIC"], then: null };
    else if (isWord(tok, "DETERMINISTIC")) next = { h: "chars" };
    else if (isWord(tok, "READS", "MODIFIES")) next = { h: "expect", now: ["SQL"], then: ["DATA"] };
    else if (isWord(tok, "SQL")) next = { h: "expect", now: ["SECURITY"], then: ["DEFINER", "INVOKER"] };
    else return this.startBody(tok);
    this.phase = { p: "routine", hdr: next };
  }

  /** A token at a statement start (an empty stack: the routine body itself). */
  private stmtStart(tok: Tok) {
    const root = this.stack.length === 0;
    if (tok.kind !== "word") {
      if (root) this.phase = { p: "plain" };
      else if (this.simple) this.mode = { m: "ordinary" };
      else this.refuse();
      return;
    }
    if (this.simple) {
      this.mode = tok.up === "END" ? { m: "endPending" } : { m: "ordinary" };
      return;
    }
    const top = this.top();
    const push = (f: Frame, mode: Mode) => {
      this.stack.push(f);
      this.mode = mode;
    };
    switch (tok.up) {
      case "BEGIN":
        return push("block", { m: "afterBegin" });
      case "IF":
        return push("if", { m: "expr", until: "then", depth: 0 });
      case "CASE":
        return push("caseStmt", { m: "expr", until: "when", depth: 0 });
      case "LOOP":
        return push("loop", { m: "stmtStart" });
      case "WHILE":
        return push("while", { m: "expr", until: "do", depth: 0 });
      case "REPEAT":
        return push("repeat", { m: "stmtStart" });
    }
    if (root) {
      // The body is a plain statement (or `label:` before a compound one).
      if (CONTROL.includes(tok.up)) this.phase = { p: "plain" };
      else this.mode = { m: "pendingWord" };
      return;
    }
    if (tok.up === "DECLARE") this.mode = { m: "declareStart" };
    else if (tok.up === "END") this.mode = { m: "endPending" };
    else if (tok.up === "ELSEIF" && top === "if") this.mode = { m: "expr", until: "then", depth: 0 };
    else if (tok.up === "ELSE" && (top === "if" || top === "caseStmt")) this.mode = { m: "stmtStart" };
    else if (tok.up === "WHEN" && top === "caseStmt") this.mode = { m: "expr", until: "then", depth: 0 };
    else if (tok.up === "UNTIL" && top === "repeat") this.mode = { m: "expr", until: "endRepeat", depth: 0 };
    else if (CONTROL.includes(tok.up)) this.refuse();
    else this.mode = { m: "pendingWord" };
  }

  private close(labelAllowed: boolean) {
    this.stack.pop();
    this.mode = { m: "afterClose", labelAllowed };
  }

  private body(tok: Tok, ident: boolean) {
    const md = this.mode;
    switch (md.m) {
      case "stmtStart":
        return this.stmtStart(tok);
      case "afterBegin":
        if (isPunct(tok, ":")) this.refuse();
        else if (isWord(tok, "NOT")) this.mode = { m: "expectAtomic" };
        else {
          this.mode = { m: "stmtStart" };
          this.stmtStart(tok);
        }
        return;
      case "expectAtomic":
        if (isWord(tok, "ATOMIC")) this.mode = { m: "stmtStart" };
        else this.refuse();
        return;
      case "pendingWord":
        if (isPunct(tok, ":")) this.mode = { m: "label" };
        else if (this.stack.length === 0) this.phase = { p: "plain" };
        else this.mode = { m: "ordinary" };
        return;
      case "label":
        if (isWord(tok, "BEGIN", "LOOP", "WHILE", "REPEAT")) this.stmtStart(tok);
        else this.refuse();
        return;
      case "ordinary":
        return;
      case "expr": {
        if (ident || tok.kind !== "word") return;
        const { until, depth } = md;
        if (tok.up === "CASE") this.mode = { m: "expr", until, depth: depth + 1 };
        else if (tok.up === "END") {
          if (depth > 0) this.mode = { m: "expr", until, depth: depth - 1 };
          else if (until === "endRepeat") this.mode = { m: "endRepeatPending" };
          else this.refuse();
        } else if (depth > 0) {
          // THEN / WHEN / ELSE of a CASE expression.
        } else if (tok.up === "THEN" && until === "then") this.mode = { m: "stmtStart" };
        else if (tok.up === "WHEN" && until === "when") this.mode = { m: "expr", until: "then", depth: 0 };
        else if (tok.up === "DO" && until === "do") this.mode = { m: "stmtStart" };
        else if (tok.up === "THEN" || tok.up === "WHEN" || tok.up === "DO") this.refuse();
        return;
      }
      case "endRepeatPending":
        if (isWord(tok, "REPEAT") && this.top() === "repeat") this.close(true);
        else this.refuse();
        return;
      case "endPending": {
        const top = this.top();
        if (this.simple) return this.refuse(); // PostgreSQL / SQLite: END ;
        const ok =
          top === "block"
            ? !isWord(tok, "IF", "CASE", "LOOP", "WHILE", "REPEAT")
            : top === "if"
              ? isWord(tok, "IF")
              : top === "caseStmt"
                ? isWord(tok, "CASE")
                : top === "loop"
                  ? isWord(tok, "LOOP")
                  : top === "while"
                    ? isWord(tok, "WHILE")
                    : false;
        if (!ok) return this.refuse();
        if (top === "block") {
          this.close(true);
          this.body(tok, ident); // `END label`
        } else this.close(top === "loop" || top === "while");
        return;
      }
      case "afterClose":
        if (md.labelAllowed && tok.kind === "word") this.mode = { m: "afterClose", labelAllowed: false };
        else this.refuse();
        return;
      case "declareStart":
        this.mode = isWord(tok, "CONTINUE", "EXIT", "UNDO") ? { m: "declareKind" } : { m: "ordinary" };
        return;
      case "declareKind":
        this.mode = isWord(tok, "HANDLER") ? { m: "declareFor" } : { m: "ordinary" };
        return;
      case "declareFor":
        if (isWord(tok, "FOR")) this.mode = { m: "cond" };
        else this.refuse();
        return;
      case "cond":
        if (isWord(tok, "SQLSTATE")) this.mode = { m: "condSqlstate", valueSeen: false };
        else if (isWord(tok, "NOT")) this.mode = { m: "condNot" };
        else if (tok.kind === "word") this.mode = { m: "condDone" };
        else this.refuse();
        return;
      case "condSqlstate":
        if (!md.valueSeen && isWord(tok, "VALUE")) this.mode = { m: "condSqlstate", valueSeen: true };
        else if (tok.kind === "lit") this.mode = { m: "condDone" };
        else this.refuse();
        return;
      case "condNot":
        if (isWord(tok, "FOUND")) this.mode = { m: "condDone" };
        else this.refuse();
        return;
      case "condDone":
        if (isPunct(tok, ",")) this.mode = { m: "cond" };
        else {
          this.mode = { m: "stmtStart" };
          this.stmtStart(tok); // the handler's statement
        }
        return;
    }
  }

  /** A `;`: true when it is inside the compound body (not a statement end). */
  semi(): boolean {
    if (this.phase.p !== "body") return false;
    this.afterIdentMarker = false;
    const empty = () => this.stack.length === 0;
    let inside: boolean;
    switch (this.mode.m) {
      case "stmtStart":
      case "afterBegin":
      case "afterClose":
        inside = !empty();
        break;
      case "pendingWord":
        if (empty()) {
          this.phase = { p: "plain" };
          return false;
        }
        inside = true;
        break;
      case "ordinary":
        inside = true;
        break;
      case "endPending":
        if (this.top() !== "block") {
          this.refuse();
          return false;
        }
        this.stack.pop();
        inside = !empty();
        break;
      default:
        this.refuse();
        return false;
    }
    this.mode = inside ? { m: "stmtStart" } : { m: "afterClose", labelAllowed: false };
    return inside;
  }
}

const DELIMITER_LINE = /^delimiter[ \t]+(\S+)[^\n]*/i;

interface ScanResult {
  statements: Statement[];
  /** Delimiter in effect at the end of the scanned text. */
  delimiter: string;
}

function scan(sql: string, dialect: Dialect, initialDelimiter: string): ScanResult {
  const out: Statement[] = [];
  const mysql = dialect === "mySql";
  const pg = dialect === "postgres";
  const n = sql.length;
  let delimiter = mysql ? initialDelimiter : ";";
  let segStart = 0;
  let hasCode = false;
  let compound = new Compound(dialect);
  let i = 0;

  const flush = (end: number) => {
    if (hasCode) {
      let a = segStart;
      let b = end;
      while (a < b && isWs(sql[a])) a++;
      while (b > a && isWs(sql[b - 1])) b--;
      if (b > a) out.push({ text: sql.slice(a, b), from: a, to: b });
    }
    hasCode = false;
    compound = new Compound(dialect);
  };

  const skipLine = (from: number) => {
    let j = from;
    while (j < n && sql[j] !== "\n") j++;
    return j;
  };

  /** Only whitespace between the previous newline (or the start) and `pos`. */
  const atLineStart = (pos: number) => {
    let j = pos - 1;
    while (j >= 0 && sql[j] !== "\n") {
      if (!isWs(sql[j])) return false;
      j--;
    }
    return true;
  };

  const feed = (tok: Tok) => {
    if (delimiter === ";") compound.feed(tok);
  };

  while (i < n) {
    const c = sql[i];
    const next = sql[i + 1];
    if (isWs(c)) {
      i++;
    } else if (delimiter !== ";" && sql.startsWith(delimiter, i)) {
      flush(i);
      i += delimiter.length;
      segStart = i;
    } else if (mysql && !hasCode && (c === "d" || c === "D") && atLineStart(i) && DELIMITER_LINE.test(sql.slice(i, skipLine(i)))) {
      const line = sql.slice(i, skipLine(i));
      const m = DELIMITER_LINE.exec(line) as RegExpExecArray;
      flush(i); // drops a comment-only segment before the command
      delimiter = m[1];
      i += line.length;
      segStart = i;
    } else if (c === ";") {
      if (delimiter === ";" && !compound.semi()) {
        flush(i);
        i++;
        segStart = i;
      } else {
        // Inside a compound body, or a plain character under another delimiter.
        hasCode = true;
        i++;
      }
    } else if (c === "-" && next === "-" && (!mysql || i + 2 >= n || isWs(sql[i + 2]))) {
      i = skipLine(i + 2);
    } else if (c === "#" && mysql) {
      i = skipLine(i + 1);
    } else if (c === "/" && next === "*") {
      // MySQL runs the body of `/*! ... */` and `/*M! ... */`: they are code.
      if (mysql && (sql[i + 2] === "!" || (sql[i + 2] === "M" && sql[i + 3] === "!"))) {
        hasCode = true;
      }
      let depth = 1;
      i += 2;
      while (i < n && depth > 0) {
        if (sql[i] === "*" && sql[i + 1] === "/") {
          depth--;
          i += 2;
        } else if (pg && sql[i] === "/" && sql[i + 1] === "*") {
          depth++;
          i += 2;
        } else i++;
      }
    } else if (c === "'" || c === '"' || c === "`") {
      hasCode = true;
      i++;
      // Doubled quotes ('' "" ``) close and reopen, so they need no special case.
      while (i < n && sql[i] !== c) {
        i += mysql && sql[i] === "\\" && c !== "`" ? 2 : 1;
      }
      i++;
      feed({ kind: "lit" });
    } else if (c === "$" && pg && (i === 0 || (!isTagChar(sql[i - 1]) && sql[i - 1] !== "$"))) {
      hasCode = true;
      let j = i + 1;
      if (j < n && isTagStart(sql[j])) {
        while (j < n && isTagChar(sql[j])) j++;
      }
      if (sql[j] === "$") {
        const tag = sql.slice(i, j + 1);
        const close = sql.indexOf(tag, j + 1);
        i = close === -1 ? n : close + tag.length;
        feed({ kind: "lit" });
      } else {
        i++;
        feed({ kind: "punct", ch: "$" });
      }
    } else if (isWordStart(c)) {
      hasCode = true;
      let j = i + 1;
      while (j < n && isWordChar(sql[j]) && !(delimiter !== ";" && sql.startsWith(delimiter, j))) j++;
      feed({ kind: "word", up: sql.slice(i, j).toUpperCase() });
      i = j;
    } else {
      hasCode = true;
      feed({ kind: "punct", ch: c });
      i++;
    }
  }
  flush(n);
  return { statements: out, delimiter };
}

/*
 * SQL Server (SQL Server step 1, Task 6). Everything below reads the tokens of `tokenize(sql,
 * "sqlServer")`, so a `GO`, a `;` or a keyword inside a string, a bracketed or quoted name or
 * a (nested) comment is never seen.
 *
 * - A batch is the text between two `GO` lines (`splitBatches`). Run All and Run Selection
 *   send each batch as ONE text: T-SQL statements need no `;` between them, and variables and
 *   `#temp` names live for a batch. The backend classifies and runs that whole text.
 * - Run Current sends one statement (`splitStatements`): a batch is cut at the `;` outside
 *   parentheses and outside `BEGIN … END` / `BEGIN TRY … END TRY` / `BEGIN CATCH … END CATCH`.
 *   Nothing else cuts: `select 1 drop table t` is one text here, and the backend must read it
 *   as the two statements it is. Cutting at statement words would take an IF or a WHILE away
 *   from its body; the editor's current-statement band shows the whole text that will run.
 */

/** A batch may be repeated at most this many times (`GO 1000`). */
const GO_MAX_COUNT = 1000;
/** Upper bound of the batches one run sends (many `GO 1000` lines in a long script). */
const MAX_BATCH_RUNS = 100_000;
/**
 * Upper bound, in characters, of what one run sends once a `GO n` repeats a batch: a batch of
 * one megabyte under `GO 1000` would be a gigabyte through the call to the backend.
 */
const MAX_REPEATED_CHARS = 16 * 1024 * 1024;

const isEol = (c: string | undefined) => c === undefined || c === "\n" || c === "\r";
/** White space inside a line, as the lexer reads it (what it skips is never left on a GO line). */
const isBlank = (c: string) => isTsqlWs(c) && !isEol(c);
const upper = (sql: string, t: Token | undefined) => (t?.kind === "word" ? sql.slice(t.from, t.to).toUpperCase() : "");

/**
 * Is token `k` the `GO` of a batch separator line? `GO` (any case) is the first thing on its
 * line; after it come an optional count and comments only: block comments that end on the
 * line, then a `--` comment (sqlcmd and SSMS: "a Transact-SQL statement cannot occupy the
 * same line as a GO command; the line can contain comments"). Returns the count as typed
 * (null: none) and the index of the first token after the line.
 */
function goLine(sql: string, tokens: Token[], k: number): { count: string | null; next: number } | null {
  const t = tokens[k];
  if (t.kind !== "word" || t.to - t.from !== 2 || upper(sql, t) !== "GO") return null;
  // Tokens never end with a line break, so a line break before the blanks is outside them all.
  let j = t.from - 1;
  while (j >= 0 && isBlank(sql[j])) {
    tsqlWork.steps++;
    j--;
  }
  if (j >= 0 && !isEol(sql[j])) return null;
  /** End of what was read on the line; `blanksTo(x)`: only blanks from there to `x`. */
  let p = t.to;
  const blanksTo = (x: number) => {
    while (p < x && isBlank(sql[p])) {
      tsqlWork.steps++;
      p++;
    }
    return p === x;
  };
  /** Does `sql[a, b)` satisfy `ok` everywhere? */
  const all = (a: number, b: number, ok: (c: string) => boolean) => {
    for (let i = a; i < b; i++) {
      tsqlWork.steps++;
      if (!ok(sql[i])) return false;
    }
    return true;
  };
  let next = k + 1;
  let count: string | null = null;
  const c = tokens[next];
  // A count is a number of digits only, on the line (`GO 2x`, `GO 1.5`, `GO 0x2`: no GO line).
  if (c?.kind === "number" && all(c.from, c.to, (d) => d >= "0" && d <= "9") && blanksTo(c.from)) {
    count = sql.slice(c.from, c.to);
    p = c.to;
    next++;
  }
  for (; next < tokens.length && isComment(tokens[next]); next++) {
    const comment = tokens[next];
    if (!blanksTo(comment.from)) break; // on a later line, or p was left before a line break
    // A block comment that goes on past the line would leave its end alone on the next one.
    if (comment.kind === "blockComment" && !(comment.closed && all(comment.from, comment.to, (d) => !isEol(d)))) return null;
    p = comment.to;
  }
  blanksTo(sql.length);
  return isEol(sql[p]) ? { count, next } : null;
}

/** How many times a `GO <count>` line runs its batch; null when the count is out of range. */
function goCount(count: string | null): number | null {
  if (count === null) return 1;
  const digits = count.replace(/^0+/, "");
  const value = digits.length > 4 ? Number.POSITIVE_INFINITY : Number(digits || "0");
  return value >= 1 && value <= GO_MAX_COUNT ? value : null;
}

/** Token ranges `[from, to)` of the batches of `sql`, with the count typed on their `GO` line. */
function tsqlBatchRanges(sql: string, tokens: Token[]): { from: number; to: number; count: string | null }[] {
  const out: { from: number; to: number; count: string | null }[] = [];
  let from = 0;
  let k = 0;
  while (k < tokens.length) {
    tsqlWork.steps++;
    const go = goLine(sql, tokens, k);
    if (!go) {
      k++;
      continue;
    }
    out.push({ from, to: k, count: go.count });
    from = k = go.next;
  }
  out.push({ from, to: tokens.length, count: null });
  return out;
}

type Span = { from: number; to: number };
const statementOf = (sql: string, s: Span): Statement => ({ text: sql.slice(s.from, s.to), from: s.from, to: s.to });

/**
 * The text offsets of the tokens `[from, to)`, comments included; null when they hold no
 * code (nothing, comments, or only `;`).
 */
function tokenSpan(sql: string, tokens: Token[], from: number, to: number): Span | null {
  let code = false;
  for (let k = from; k < to && !code; k++) {
    tsqlWork.steps++;
    code = !isComment(tokens[k]) && sql[tokens[k].from] !== ";";
  }
  return code ? { from: tokens[from].from, to: tokens[to - 1].to } : null;
}

/**
 * The batches of a T-SQL script, in the order they run: a batch is the text between two `GO`
 * lines, trimmed (`from` / `to` are offsets into `sql`). `GO n` repeats the batch before it
 * `n` times (the same object `n` times); batches without code (empty, or comments only) are
 * dropped. A `GO` line is not part of any batch and is never sent. `error` (a string of
 * `strings.sqlServer.editor`) comes with no batch at all: a count outside 1…1000, more than
 * 100 000 batch runs, or repeated batches that add up to more than 16 million characters.
 */
export function splitBatches(sql: string): { batches: Statement[]; error: string | null } {
  const tokens = tokenize(sql, "sqlServer");
  const batches: Statement[] = [];
  const none = (error: string) => ({ batches: [], error });
  let chars = 0;
  let repeated = false;
  for (const range of tsqlBatchRanges(sql, tokens)) {
    const times = goCount(range.count);
    if (times === null) return none(strings.sqlServer.editor.goCountTooLarge);
    const span = tokenSpan(sql, tokens, range.from, range.to);
    if (!span) continue;
    if (batches.length + times > MAX_BATCH_RUNS) return none(strings.sqlServer.editor.tooManyBatches);
    chars += (span.to - span.from) * times;
    repeated ||= times > 1;
    const batch = statementOf(sql, span);
    for (let i = 0; i < times; i++) batches.push(batch);
  }
  // A script without `GO n` is sent as it is written, whatever its size (as for the other dialects).
  if (repeated && chars > MAX_REPEATED_CHARS) return none(strings.sqlServer.editor.batchesTooLarge);
  return { batches, error: null };
}

/** Second word of a `BEGIN …` that is a statement, not the start of a block. */
const BEGIN_STATEMENT = new Set(["TRAN", "TRANSACTION", "DISTRIBUTED", "DIALOG", "CONVERSATION"]);
/** Modules: their definition is the rest of the batch (it must be alone in its batch). */
const MODULE_KIND = new Set(["PROC", "PROCEDURE", "FUNCTION", "TRIGGER", "VIEW"]);
type TsqlFrame = "block" | "try" | "catch" | "case";

/**
 * Adds the statements of the batch `tokens[from, to)` to `out`.
 *
 * A statement must never be cut out of the block it is written in (Run Current would run it
 * without its `IF` or its `TRY`), so a block ends only at the END that fits it: `END TRY` for
 * `BEGIN TRY`, `END CATCH` for `BEGIN CATCH`, a plain END for a plain BEGIN, and the END of a
 * CASE closes that CASE and nothing else. Inside a block nothing else closes anything: text
 * that is not well formed (a CASE without END, an `END TRY` before the END of an inner BEGIN)
 * keeps its block open to the end of the batch, and the server refuses it whole.
 */
function tsqlStatements(sql: string, tokens: Token[], from: number, to: number, out: Span[]) {
  const firstOfBatch = out.length;
  /** Open `BEGIN` blocks and `CASE` expressions, innermost last. */
  const frames: TsqlFrame[] = [];
  /** Frames that are not `case`: a `;` inside one does not end the statement. */
  let blocks = 0;
  let paren = 0;
  let module = false;
  let start = from;
  let firstWord: string | null = null;

  const push = (f: TsqlFrame) => {
    frames.push(f);
    if (f !== "case") blocks++;
  };
  const pop = () => {
    if (frames.pop() !== "case") blocks--;
  };
  /** The next token of code after `k` in the batch. */
  const codeAfter = (k: number): number => {
    let j = k + 1;
    while (j < to && isComment(tokens[j])) {
      tsqlWork.steps++;
      j++;
    }
    return j;
  };
  const wordAfter = (k: number): string => {
    const j = codeAfter(k);
    return j < to ? upper(sql, tokens[j]) : "";
  };
  const flush = (end: number) => {
    const stmt = start < end ? tokenSpan(sql, tokens, start, end) : null;
    if (stmt) {
      // `IF … <statement>; ELSE <statement>`: the ELSE cannot run without its IF.
      if (firstWord === "ELSE" && out.length > firstOfBatch) out[out.length - 1].to = stmt.to;
      else out.push(stmt);
    }
    firstWord = null;
  };

  for (let k = from; k < to; k++) {
    tsqlWork.steps++;
    const t = tokens[k];
    if (isComment(t)) continue;
    const word = upper(sql, t);
    if (t.kind === "punct") {
      const ch = sql[t.from];
      if (ch === "(") paren++;
      else if (ch === ")") paren = Math.max(0, paren - 1);
      else if (ch === ";" && !module && paren === 0 && blocks === 0) {
        flush(k);
        start = k + 1;
        frames.length = 0; // outside every block: a CASE left open ends with its statement
        continue;
      }
    }
    if (firstWord === null) {
      firstWord = word;
      if (word === "CREATE" || word === "ALTER") {
        let j = codeAfter(k);
        if (word === "CREATE" && j < to && upper(sql, tokens[j]) === "OR" && wordAfter(j) === "ALTER") {
          j = codeAfter(codeAfter(j));
        }
        module = j < to && MODULE_KIND.has(upper(sql, tokens[j]));
      }
    }
    if (word === "BEGIN") {
      const then = wordAfter(k);
      if (then === "TRY") push("try");
      else if (then === "CATCH") push("catch");
      else if (!BEGIN_STATEMENT.has(then)) push("block");
    } else if (word === "CASE") {
      push("case");
    } else if (word === "END") {
      const top = frames[frames.length - 1];
      const then = wordAfter(k);
      // The END of the innermost CASE, whatever follows it (`CASE … END catch` is an alias).
      if (top === "case") pop();
      else if (then === "TRY" || then === "CATCH") {
        if (top === (then === "TRY" ? "try" : "catch")) pop();
      } else if (then !== "CONVERSATION" && top === "block") {
        // `END CONVERSATION` is a statement; a plain END closes a plain BEGIN only.
        pop();
      }
    }
  }
  flush(to);
}

function splitTsql(sql: string): Statement[] {
  const tokens = tokenize(sql, "sqlServer");
  const out: Span[] = [];
  for (const range of tsqlBatchRanges(sql, tokens)) tsqlStatements(sql, tokens, range.from, range.to, out);
  return out.map((span) => statementOf(sql, span));
}

/**
 * Splits a script into single statements on top-level delimiters (`;`, or the one set
 * by a MySQL `DELIMITER` line), skipping quoted strings/identifiers, comments,
 * (PostgreSQL) dollar-quoted bodies and the body of compound statements. Statements are
 * trimmed, lack their final delimiter, and empty or comment-only ones are dropped.
 * `from`/`to` are offsets into `sql` (to exclusive).
 *
 * SQL Server: the script is first cut into batches at its `GO` lines, then each batch at the
 * `;` outside parentheses and outside `BEGIN … END` blocks (TRY / CATCH included; `BEGIN
 * TRAN[SACTION]`, `BEGIN DISTRIBUTED`, `BEGIN DIALOG` and `BEGIN CONVERSATION` open nothing).
 * A statement that starts with `CREATE [OR ALTER]` / `ALTER` + `PROC[EDURE]`, `FUNCTION`,
 * `TRIGGER` or `VIEW` runs to the end of its batch, and one that starts with `ELSE` is joined
 * to the statement before it. Statements written without `;` stay together.
 */
/** Words after which `FORMAT` is a name (`INSERT INTO format`, `TABLE format`), not the clause. */
const NAME_BEFORE_FORMAT = new Set(["INTO", "TABLE", "FUNCTION"]);

/**
 * ClickHouse: the text is cut at the `;` tokens of `tokenize(sql, "clickHouse")`, which reads
 * strings, quoted names, comments, heredocs and query parameters as the server does, so a `;`
 * the server does not see as one never cuts (`clickhouseCorpus.test.ts` replays the server's
 * own reading of a corpus). What is not closed runs to the end of the text: nothing after it
 * is ever split out.
 *
 * An INSERT (`INSERT …` or `WITH … INSERT …`) whose `FORMAT <name>` clause is outside
 * parentheses is followed by DATA: everything after the name, `;` included, up to the end of
 * the text, as the server reads it — `INSERT INTO t FORMAT CSV …`, and also after a SELECT
 * (`INSERT INTO t SELECT … FORMAT CSV …`: the server reads the data for `input()` and silently
 * drops it otherwise). The FORMAT is that clause before the SELECT unless it names the table
 * (`INTO format`, `db.format`); after the SELECT when it follows the end of an expression or
 * `ALL` (`SELECT format FROM s` is a column). After `VALUES` there is no FORMAT clause, and
 * `FORMAT Values` is no data clause either: the server stops reading rows at the `;` and
 * silently drops what follows, so the text is cut there and what follows runs as its own
 * statement, as clickhouse-client does.
 */
function splitClickHouse(sql: string): Statement[] {
  const tokens = tokenize(sql, "clickHouse");
  const out: Statement[] = [];
  let first = -1; // first token of the statement, comments included
  let last = -1; // last token before the `;`
  let hasCode = false;
  let code: Token[] = []; // code tokens of the statement so far
  let insert = false; // an INSERT outside parentheses was seen
  let phase: "start" | "insert" | "query" | "values" = "start";
  let parens = 0;
  let formatAt = false; // the previous code token is a FORMAT clause keyword
  const push = (from: number, to: number) => out.push({ text: sql.slice(from, to), from, to });
  const flush = () => {
    if (hasCode) push(tokens[first].from, tokens[last].to);
    first = last = -1;
    hasCode = formatAt = insert = false;
    code = [];
    phase = "start";
    parens = 0;
  };
  for (let k = 0; k < tokens.length; k++) {
    const t = tokens[k];
    if (t.kind === "punct" && sql[t.from] === ";") {
      flush();
      continue;
    }
    if (first < 0) first = k;
    last = k;
    if (isComment(t)) continue;
    hasCode = true;
    if (formatAt && (t.kind === "word" || t.kind === "qident")) {
      const name = sql.slice(t.from, t.to).replace(/^[`"]|[`"]$/g, "");
      if (name.toUpperCase() !== "VALUES") {
        // The rest of the text is the data of this INSERT.
        let end = sql.length;
        while (end > t.to && isWs(sql[end - 1])) end--;
        push(tokens[first].from, end);
        return out;
      }
    }
    formatAt = false;
    const prev = code[code.length - 1];
    code.push(t);
    if (t.kind === "punct" && sql[t.from] === "(") parens++;
    else if (t.kind === "punct" && sql[t.from] === ")" && parens > 0) parens--;
    if (t.kind !== "word" || parens > 0) continue;
    const up = sql.slice(t.from, t.to).toUpperCase();
    const lead = wordOfUp(sql, code[0]);
    // `EXPLAIN [kind] INSERT …` follows the INSERT's rule: not shown to read no data, so the
    // safe reading is that the rest is data (splitting inside it could run a piece of it).
    const afterExplain = lead === "EXPLAIN" && prev?.kind === "word";
    if (up === "INSERT" && (code.length === 1 || lead === "WITH" || afterExplain) && !insert) {
      insert = true;
      phase = "insert";
    } else if (!insert) continue;
    else if (up === "VALUES" && phase === "insert") phase = "values";
    else if ((up === "SELECT" || up === "WITH") && phase === "insert") phase = "query";
    else if (up === "FORMAT") {
      if (phase === "insert") {
        const name = prev?.kind === "word" ? NAME_BEFORE_FORMAT.has(wordOfUp(sql, prev)) : prev !== undefined && sql[prev.from] === ".";
        formatAt = !name;
      } else if (phase === "query") {
        formatAt = clickHouseExprEdge(sql, prev, code[code.length - 3]) !== "starts" && !(prev && sql[prev.from] === ".");
      }
    }
  }
  flush();
  return out;
}

const wordOfUp = (sql: string, t: Token) => (t.kind === "word" ? sql.slice(t.from, t.to).toUpperCase() : "");

export function splitStatements(sql: string, dialect: Dialect, opts: SplitOptions = {}): Statement[] {
  if (dialect === "sqlServer") return splitTsql(sql);
  if (dialect === "clickHouse") return splitClickHouse(sql);
  return scan(sql, dialect, opts.delimiter ?? ";").statements;
}

/** The delimiter in effect at `pos` (MySQL `DELIMITER`; always `;` elsewhere). */
export function delimiterAt(sql: string, pos: number, dialect: Dialect): string {
  if (dialect !== "mySql") return ";";
  return scan(sql.slice(0, pos), dialect, ";").delimiter;
}

/** The statement containing `cursor`, else the closest preceding one, else null. */
export function statementAt(stmts: Statement[], cursor: number): Statement | null {
  let prev: Statement | null = null;
  for (const s of stmts) {
    if (cursor >= s.from && cursor <= s.to) return s;
    if (s.to < cursor) prev = s;
  }
  return prev;
}
