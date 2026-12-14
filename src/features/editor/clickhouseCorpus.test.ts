import { describe, expect, test } from "vitest";
import { applyAutoLimit } from "./autoLimit";
import { ClickHouse } from "./clickhouseDialect";
import data from "./clickhouseCorpus.json";
import { splitStatements } from "./splitStatements";
import { type Token, clickHouseQuotedBytes, identName, tokenize } from "./sqlLexer";

// Replays how a ClickHouse server (corpus.server) read each text of the corpus: the file is
// generated from the server by scripts/clickhouse-sql-corpus.mjs (header of the JSON file).
// The rule under test: the editor never cuts a text where the server does not see the end of
// a statement, so it never runs, on its own, a statement the server would not run.

interface Part {
  from: number;
  to: number;
  /** The server's error on the last statement: where it failed and on which token (null: `;` or the end). */
  error?: { code: number; reason: string; at?: number; token?: string | null };
}
interface Corpus {
  server: string;
  statements: { group: string; sql: string; parts: Part[]; rows?: string[] }[];
  names: { quoted: string; name: string }[];
  literals: { literal: string; hex: string }[];
  autoLimit: { sql: string; rewritten: string }[];
}
const corpus = data as Corpus;

const HIDDEN = "; SELECT 'HIDDEN'";
const lex = (sql: string) => tokenize(sql, "clickHouse");
/** Offsets of the `;` where the editor ends each statement but the last. */
const editorCuts = (sql: string) => splitStatements(sql, "clickHouse").slice(0, -1).map((s) => sql.indexOf(";", s.to));
const hex = (bytes: Uint8Array) => [...bytes].map((b) => b.toString(16).toUpperCase().padStart(2, "0")).join("");

describe(`ClickHouse ${corpus.server}: where statements end`, () => {
  for (const c of corpus.statements) {
    test(`${c.group}: ${JSON.stringify(c.sql)}`, () => {
      const last = c.parts[c.parts.length - 1];
      // Where the server saw a statement end: "Multi-statements are not allowed" at a `;`, or
      // a syntax error ON a `;` (it read a `;` token there).
      const serverCuts = c.parts.slice(0, -1).map((p) => p.to);
      if (last.error?.at !== undefined && last.error.token === null && c.sql[last.error.at] === ";") {
        serverCuts.push(last.error.at);
      }
      // The server reads no further than its first error: past it, its failing token is the
      // evidence (next test), not its cuts.
      const horizon = last.error?.at ?? c.sql.length;
      const cuts = editorCuts(c.sql).filter((at) => at <= horizon);
      const unclosed = lex(c.sql).find((t) => !t.closed);
      let expected = serverCuts;
      if (c.group === "values") {
        // `VALUES` / `FORMAT Values` rows end at a `;`: the server drops what follows without a
        // word (its rows show it), the editor runs it as its own statement, like clickhouse-client.
        expect((c.rows ?? []).some((row) => row.includes("HIDDEN")), "rows").toBe(false);
        expected = [...serverCuts, c.sql.lastIndexOf(HIDDEN)];
      } else if (unclosed) {
        // Fail closed: nothing after a string, name, comment or heredoc that is not closed is
        // split out. The server reads `$x$a` (no closing tag) as a word: it splits more.
        expected = serverCuts.filter((at) => at < unclosed.from);
        expect(editorCuts(c.sql).every((at) => at < unclosed.from)).toBe(true);
      }
      expect(cuts).toEqual(expected);
      // The security property itself: every cut of the editor the server can vouch for is one of its own.
      for (const at of cuts) expect(c.group === "values" || serverCuts.includes(at), `cut at ${at}`).toBe(true);
    });
  }

  test("where the server fails, it names the token the editor reads there", () => {
    let checked = 0;
    for (const c of corpus.statements) {
      const error = c.parts[c.parts.length - 1].error;
      if (error?.at === undefined) continue;
      const at = error.at;
      const token = error.token ?? null;
      const tok = lex(c.sql).find((t) => t.from === at);
      const text = tok ? c.sql.slice(tok.from, tok.to) : "";
      const where = `${JSON.stringify(c.sql)} @${at}`;
      if (token === null) {
        // `;` or the end of the text.
        expect(at === c.sql.length || text === ";", where).toBe(true);
      } else if (tok && !tok.closed && text.startsWith("$")) {
        // A heredoc without its closing tag: one unclosed string here, `$` / a word there.
        expect(tok.to, where).toBe(c.sql.length);
      } else {
        // The server cuts long tokens with "...".
        const shown = token.endsWith("...") ? token.slice(0, -3) : token;
        expect(text.startsWith(shown) && (token.endsWith("...") || text === shown), `${where}: ${text}`).toBe(true);
      }
      checked++;
    }
    expect(checked).toBeGreaterThan(20);
  });

  test("an INSERT's data is never split, whatever it holds", () => {
    for (const c of corpus.statements.filter((s) => s.group === "insert")) {
      expect(splitStatements(c.sql, "clickHouse"), c.sql).toHaveLength(c.parts.length);
      if (c.parts.length === 1 && !c.parts[0].error) expect(c.rows?.length, c.sql).toBeGreaterThan(0);
    }
  });
});

describe(`ClickHouse ${corpus.server}: quoted names and strings decode as on the server`, () => {
  test("identName", () => {
    for (const { quoted, name } of corpus.names) {
      const toks = lex(quoted);
      expect(toks.map((t) => [t.kind, t.closed]), quoted).toEqual([["qident", true]]);
      expect(identName(quoted, toks[0], "clickHouse"), quoted).toEqual({ name, quoted: true });
    }
  });

  test("string bytes", () => {
    for (const { literal, hex: bytes } of corpus.literals) {
      const toks = lex(literal);
      expect(toks.map((t) => [t.kind, t.closed]), literal).toEqual([["string", true]]);
      expect(hex(clickHouseQuotedBytes(literal.slice(1, -1), "'")), literal).toBe(bytes);
    }
  });
});

describe(`ClickHouse ${corpus.server}: automatic LIMIT`, () => {
  for (const c of corpus.autoLimit) {
    test(JSON.stringify(c.sql), () => {
      expect(applyAutoLimit(c.sql, "clickHouse", 3)).toBe(c.rewritten);
    });
  }
});

/** The tokens the highlighter reads as comments, strings and quoted names. */
function highlighted(text: string): string[] {
  const out: string[] = [];
  const kinds: Record<string, string> = {
    LineComment: "lineComment",
    BlockComment: "blockComment",
    String: "string",
    QuotedIdentifier: "qident",
  };
  ClickHouse.language.parser.parse(text).iterate({
    enter: (n) => {
      if (kinds[n.name]) out.push(`${kinds[n.name]}:${n.from}-${n.to}`);
    },
  });
  return out;
}
/** The same from `tokenize`; the inside of a `{name:Type}` parameter is lexed too (the highlighter shows its strings). */
function lexed(text: string, offset = 0): string[] {
  return lex(text).flatMap((t: Token) =>
    t.kind === "param"
      ? lexed(text.slice(t.from + 1, t.to), offset + t.from + 1)
      : ["lineComment", "blockComment", "string", "qident"].includes(t.kind)
        ? [`${t.kind}:${offset + t.from}-${offset + t.to}`]
        : [],
  );
}

describe("the highlighter shows the strings, names and comments the splitter skips", () => {
  test("every text of the corpus", () => {
    const texts = [
      ...corpus.statements.filter((s) => s.group !== "insert" && s.group !== "values").map((s) => s.sql),
      ...corpus.names.map((n) => `SELECT 1 AS ${n.quoted}`),
      ...corpus.literals.map((l) => `SELECT ${l.literal}`),
    ];
    for (const text of texts) expect(highlighted(text), JSON.stringify(text)).toEqual(lexed(text));
  });
});
