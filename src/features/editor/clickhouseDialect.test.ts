import { describe, expect, test } from "vitest";
import { applyAutoLimit } from "./autoLimit";
import { CLICKHOUSE_RESERVED, ClickHouse } from "./clickhouseDialect";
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

describe("ClickHouse text handling (minimal; Task 11 completes it)", () => {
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

  test("no LIMIT is added until Task 11 places it", () => {
    for (const q of ["select * from t", "select * from t format JSON", "select * from (select 1) settings a = 1"]) {
      expect(applyAutoLimit(q, "clickHouse", 100), q).toBe(q);
    }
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
});
