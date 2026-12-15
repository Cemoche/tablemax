import { describe, expect, test } from "vitest";
import { CLICKHOUSE_RESERVED, ClickHouse, clickHouseUnformattable } from "./clickhouseDialect";
import { splitStatements } from "./splitStatements";
import { tokenize } from "./sqlLexer";

/** The names of the lezer nodes of `text` that are not the root. */
function nodes(text: string): { name: string; text: string }[] {
  const out: { name: string; text: string }[] = [];
  ClickHouse.language.parser.parse(text).iterate({
    enter: (n) => {
      if (n.name !== "Script" && n.name !== "Statement") out.push({ name: n.name, text: text.slice(n.from, n.to) });
    },
  });
  return out;
}

describe("ClickHouse dialect", () => {
  test("clickhouse_dialect_highlights_hash_comments_and_backslash_strings", () => {
    const n = nodes("select 'it\\'s' -- c\n# hash\n#! shebang\nfrom t");
    const names = n.map((x) => x.name);
    expect(n.find((x) => x.name === "String")?.text).toBe("'it\\'s'");
    expect(names.filter((x) => x === "LineComment")).toHaveLength(3);
    // A double quote opens an identifier, never a string; a backtick too.
    expect(nodes('select "a b", `c d`').filter((x) => x.name === "QuotedIdentifier")).toHaveLength(2);
    expect(nodes('select "a b"').some((x) => x.name === "String")).toBe(false);
    // `--` needs no space after it.
    expect(nodes("select 1 --c").some((x) => x.name === "LineComment")).toBe(true);
  });

  test("keywords, types and functions are known", () => {
    const text = "select uniqExact(x), toStartOfHour(t) from t prewhere a final sample 0.1 settings max_threads = 1 format JSON";
    const kinds = new Map(nodes(text).map((x) => [x.text.toLowerCase(), x.name]));
    expect(kinds.get("select"), "select").toBe("Keyword");
    expect(kinds.get("prewhere"), "prewhere").toBe("Keyword");
    expect(kinds.get("final"), "final").toBe("Keyword");
    expect(kinds.get("settings"), "settings").toBe("Keyword");
    expect(kinds.get("format"), "format").toBe("Keyword");
    expect(nodes("create table t (a UInt64, b Nullable(String), c DateTime64(3))").map((x) => x.name)).toContain("Type");
  });

  test("reserved words are the ones sqlIdent quotes", () => {
    expect(CLICKHOUSE_RESERVED.has("PREWHERE")).toBe(true);
    expect(CLICKHOUSE_RESERVED.has("EVENTS")).toBe(false);
  });
});

describe("the highlighter reads like the splitter (server rules)", () => {
  // Every text of the server corpus is checked in clickhouseCorpus.test.ts; these name the
  // cases where lang-sql alone read otherwise.
  const kinds = (text: string) => nodes(text).filter((x) => /Comment|String|QuotedIdentifier/.test(x.name));

  test("a nested block comment is one comment", () => {
    expect(kinds("select /* a /* b */ drop */ 2")).toEqual([{ name: "BlockComment", text: "/* a /* b */ drop */" }]);
  });

  test("a tagged heredoc is one string, never opened inside a word", () => {
    expect(kinds("select $tag$ a; drop $TAG$ b $tag$ x")).toEqual([{ name: "String", text: "$tag$ a; drop $TAG$ b $tag$" }]);
    expect(kinds("select $1$ a; b $1$")).toEqual([{ name: "String", text: "$1$ a; b $1$" }]);
    // `a$x$` is a word on the server: what follows is code.
    expect(kinds("select a$x$; drop table t; select $x$")).toEqual([{ name: "String", text: "$x$" }]);
    expect(nodes("select a$x$; drop").map((x) => x.name)).toContain("Keyword");
  });

  test("# is a comment only before a space or !, and // is one", () => {
    expect(kinds("select 1 #x; drop table t")).toEqual([]);
    expect(kinds("select 1 # x; drop\nselect 1 #!y\nselect 4 // z")).toEqual([
      { name: "LineComment", text: "# x; drop" },
      { name: "LineComment", text: "#!y" },
      { name: "LineComment", text: "// z" },
    ]);
  });

  test("backslash escapes in quoted names, hex strings, exponents and operators", () => {
    expect(kinds("select `a\\`; drop table t; --` from t")).toEqual([
      { name: "QuotedIdentifier", text: "`a\\`; drop table t; --`" },
    ]);
    expect(kinds('select "a\\"; drop" from t')).toEqual([{ name: "QuotedIdentifier", text: '"a\\"; drop"' }]);
    expect(kinds("select x'4g'; drop table t; select 'a")).toEqual([{ name: "String", text: "x'4g'; drop table t; select 'a" }]);
    // `1e-` is a number (the server takes the exponent's sign), `=--x` an operator and a comment.
    expect(kinds("select 1e--5; drop")).toEqual([]);
    expect(kinds("select 1 =--x; drop")).toEqual([{ name: "LineComment", text: "--x; drop" }]);
  });
});

describe("ClickHouse text handling", () => {
  test("backslash escapes and # comments are read by the lexer", () => {
    const kinds = tokenize("select 'a\\'b' # note\nfrom `t\\`x`", "clickHouse").map((t) => t.kind);
    expect(kinds).toEqual(["word", "string", "lineComment", "word", "qident"]);
    // `#` without a space is not a comment.
    expect(tokenize("select #x", "clickHouse").some((t) => t.kind === "lineComment")).toBe(false);
  });

  test("the splitter ignores ; inside strings with \\' and after #", () => {
    expect(splitStatements("select 'a\\';b'; select 2", "clickHouse").map((s) => s.text)).toEqual([
      "select 'a\\';b'",
      "select 2",
    ]);
    expect(splitStatements("select 1 # a;b\n; select 2", "clickHouse")).toHaveLength(2);
  });

  test("INSERT … FORMAT is followed by data: nothing is split after it", () => {
    const sql = "select 1; insert into t format CSV\n1,'a;b'\n2,c;\nselect 3";
    const out = splitStatements(sql, "clickHouse").map((s) => s.text);
    expect(out).toEqual(["select 1", "insert into t format CSV\n1,'a;b'\n2,c;\nselect 3"]);
    // A table or column named format is not the clause.
    expect(splitStatements("insert into format values (1); select 2", "clickHouse")).toHaveLength(2);
    expect(splitStatements("insert into db.format values (1); select 2", "clickHouse")).toHaveLength(2);
    expect(splitStatements("insert into t (a, format) values (1, 2); select 2", "clickHouse")).toHaveLength(2);
    // A SELECT's FORMAT clause ends at its own `;`.
    expect(splitStatements("select 1 format JSON; select 2", "clickHouse")).toHaveLength(2);
  });

  test("after the SELECT of an INSERT, FORMAT is the data clause only after an expression", () => {
    expect(splitStatements("insert into t select format from s; select 2", "clickHouse")).toHaveLength(2);
    expect(splitStatements("insert into t select x as format from s; select 2", "clickHouse")).toHaveLength(2);
    // The server reads (and, without input(), drops) data there: `; select 2` is data
    // (clickhouseCorpus.json, group insert).
    expect(splitStatements("with a as (select 1) insert into t select * from a format JSON; select 2", "clickHouse")).toHaveLength(1);
    expect(splitStatements("insert into t select 1 format CSV\nx; select 2", "clickHouse")).toHaveLength(1);
  });

  test("INSERT … FORMAT Values ends at its ; like VALUES", () => {
    expect(splitStatements("insert into t format Values (1); select 2", "clickHouse").map((s) => s.text)).toEqual([
      "insert into t format Values (1)",
      "select 2",
    ]);
    expect(splitStatements("insert into t format values (1),(2); select 2", "clickHouse")).toHaveLength(2);
  });

  test("block comments nest and heredocs are strings (server rules)", () => {
    const nested = "SELECT 1 /* /* */ ; DROP TABLE t; SELECT 2 /* */ */";
    expect(splitStatements(nested, "clickHouse")).toHaveLength(1);
    expect(tokenize("SELECT /* /* */ 1 */ 2", "clickHouse").map((t) => t.kind)).toEqual([
      "word",
      "blockComment",
      "number",
    ]);
    expect(splitStatements("SELECT $$; DROP TABLE t; $$", "clickHouse")).toHaveLength(1);
    expect(splitStatements("SELECT $tag$; DROP TABLE t; $TAG$ ; $tag$; SELECT 2", "clickHouse")).toHaveLength(2);
    // No escapes inside a heredoc.
    expect(splitStatements("SELECT $$a\\$$; SELECT 2", "clickHouse")).toHaveLength(2);
  });
});

describe("formatting", () => {
  test("format_uses_clickhouse_language", async () => {
    const { EditorView } = await import("@codemirror/view");
    const { EditorState } = await import("@codemirror/state");
    const { formatEditor } = await import("./SqlEditor");
    const view = new EditorView({
      state: EditorState.create({ doc: "select toStartOfHour(t), count() from ev prewhere a = 1 group by 1" }),
    });
    const notices: string[] = [];
    await formatEditor(view, "clickHouse", (m) => notices.push(m));
    expect(notices).toEqual([]);
    expect(view.state.doc.toString()).toContain("SELECT");
    expect(view.state.doc.toString()).toContain("PREWHERE");
    view.destroy();
  });

  test("formatting refuses INSERT data and nested block comments, with a notice", async () => {
    const { EditorView } = await import("@codemirror/view");
    const { EditorState } = await import("@codemirror/state");
    const { formatEditor } = await import("./SqlEditor");
    const { strings } = await import("../../lib/strings");
    for (const doc of [
      "INSERT INTO t FORMAT CSV\n1,a\n2,b",
      "insert into t format TSV\n1\ta",
      "insert into t values (1,'a'),(2,'b')",
      "select 1;\ninsert into t (a) format Values (1)",
      "SELECT /* a /* b */ c */ 2",
    ]) {
      const view = new EditorView({ state: EditorState.create({ doc }) });
      const notices: string[] = [];
      await formatEditor(view, "clickHouse", (m) => notices.push(m));
      expect(notices, doc).toEqual([strings.query.formatClickHouse]);
      expect(view.state.doc.toString(), doc).toBe(doc);
      view.destroy();
    }
    // INSERT … SELECT and plain comments are still formatted.
    expect(clickHouseUnformattable("insert into t select 1 from s")).toBe(false);
    expect(clickHouseUnformattable("select /* c */ 1")).toBe(false);
    expect(clickHouseUnformattable("select 'a /* b' -- /* c")).toBe(false);
  });
});

describe("Unicode quotes are highlighted as the server lexes them", () => {
  const kinds = (text: string) => nodes(text).filter((x) => /Comment|String|QuotedIdentifier/.test(x.name));

  test("‘…’ is a String and “…” a QuotedIdentifier, whatever they hold", () => {
    expect(kinds("select ‘a; b -- c’, “d; e /* f” from t")).toEqual([
      { name: "String", text: "‘a; b -- c’" },
      { name: "QuotedIdentifier", text: "“d; e /* f”" },
    ]);
    expect(kinds("select ‘a'; drop table t; ")).toEqual([{ name: "String", text: "‘a'; drop table t; " }]);
  });
});
