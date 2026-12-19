import { readFileSync, writeFileSync } from "node:fs";
import { describe, expect, test } from "vitest";
import fixture from "../../src-tauri/tests/fixtures/transfer/formats.json";
import type { CellValue, Dialect, ObjectRef } from "./types";
import { toCsv, toInsert, toJson, toMarkdown, toTsv } from "./copyFormats";
import { qualifiedObject, quoteIdent } from "./sqlIdent";

const T = (v: string): CellValue => ({ t: "text", v });
const N: CellValue = { t: "null" };
const cols = ["id", "name"];

describe("toCsv", () => {
  test("header, CRLF, quoting of comma, quote and newline, NULL empty", () => {
    const out = toCsv(cols, [
      [{ t: "int", v: 1 }, T('a,b "c"')],
      [{ t: "int", v: 2 }, T("l1\nl2")],
      [{ t: "int", v: 3 }, N],
      [{ t: "int", v: 4 }, T("cr\rx")],
    ]);
    expect(out).toBe('id,name\r\n1,"a,b ""c"""\r\n2,"l1\nl2"\r\n3,\r\n4,"cr\rx"');
  });
  test("quotes header names when needed", () => {
    expect(toCsv(["a,b", 'q"'], [])).toBe('"a,b","q"""');
  });
  test("empty rows give the header only", () => {
    expect(toCsv(cols, [])).toBe("id,name");
  });
  test("empty string is an empty field, same as NULL", () => {
    expect(toCsv(["a"], [[T("")]])).toBe("a\r\n");
  });
  test("truncated values use their preview", () => {
    expect(
      toCsv(["a", "b"], [
        [
          { t: "longText", v: { preview: "abc", len: 9999 } },
          { t: "bytes", v: { len: 4, hexPreview: "dead" } },
        ],
      ]),
    ).toBe("a,b\r\nabc,0xdead");
  });
  test("bool, bigInt, decimal, json, temporal", () => {
    expect(
      toCsv(["a", "b", "c", "d", "e"], [
        [
          { t: "bool", v: true },
          { t: "bigInt", v: "9007199254740993" },
          { t: "decimal", v: "1.50" },
          { t: "json", v: '{"a":1,"b":2}' },
          { t: "temporal", v: "2025-01-01" },
        ],
      ]),
    ).toBe('a,b,c,d,e\r\ntrue,9007199254740993,1.50,"{""a"":1,""b"":2}",2025-01-01');
  });
});

describe("toTsv", () => {
  test("tabs between fields, LF between lines, header first", () => {
    expect(toTsv(cols, [[{ t: "int", v: 1 }, T("x")], [{ t: "int", v: 2 }, N]])).toBe(
      "id\tname\n1\tx\n2\t",
    );
  });
  test("fields with tab, newline or quote are quoted Excel-style", () => {
    expect(toTsv(["a"], [[T("a\tb")], [T("l1\nl2")], [T('q"')]])).toBe(
      'a\n"a\tb"\n"l1\nl2"\n"q"""',
    );
  });
  test("short rows pad with empty fields", () => {
    expect(toTsv(["a", "b", "c"], [[T("1")]])).toBe("a\tb\tc\n1\t\t");
    expect(toCsv(["a", "b"], [[T("1")]])).toBe("a,b\r\n1,");
  });
  test("formula-looking values are copied as is", () => {
    expect(toCsv(["a"], [[T("=1+1")], [T("@x")]])).toBe("a\r\n=1+1\r\n@x");
  });
  test("commas are not special", () => {
    expect(toTsv(["a"], [[T("a,b")]])).toBe("a\na,b");
  });
  test("empty rows give the header only", () => {
    expect(toTsv(cols, [])).toBe("id\tname");
  });
});

describe("toJson", () => {
  test("array of objects with typed values", () => {
    const out = toJson(
      ["i", "f", "b", "big", "dec", "j", "n", "t", "ts"],
      [
        [
          { t: "int", v: 1 },
          { t: "float", v: 1.5 },
          { t: "bool", v: false },
          { t: "bigInt", v: "9007199254740993" },
          { t: "decimal", v: "1.10" },
          { t: "json", v: '{"a":[1,{"b":null}]}' },
          N,
          T("x"),
          { t: "temporal", v: "2025-01-01T00:00:00Z" },
        ],
      ],
    );
    expect(JSON.parse(out)).toEqual([
      {
        i: 1,
        f: 1.5,
        b: false,
        big: "9007199254740993",
        dec: "1.10",
        j: { a: [1, { b: null }] },
        n: null,
        t: "x",
        ts: "2025-01-01T00:00:00Z",
      },
    ]);
    expect(out).toContain('\n  {\n    "i": 1');
  });
  test("json cells keep their exact number text", () => {
    const out = toJson(["j"], [[{ t: "json", v: '{ "id": 9007199254740993,\n "d": 1.10, "s": "a b" }' }]]);
    expect(out).toBe('[\n  {\n    "j": {"id":9007199254740993,"d":1.10,"s":"a b"}\n  }\n]');
    expect(JSON.parse(out)).toHaveLength(1);
  });
  test("a __proto__ column is a normal key", () => {
    const out = toJson(["__proto__", "x"], [[T("p"), { t: "int", v: 1 }]]);
    expect(out).toBe('[\n  {\n    "__proto__": "p",\n    "x": 1\n  }\n]');
  });
  test("an absent document field is left out, unlike NULL", () => {
    const out = toJson(["a", "b", "c"], [[{ t: "absent" }, N, { t: "int", v: 1 }]]);
    expect(out).toBe('[\n  {\n    "b": null,\n    "c": 1\n  }\n]');
    expect(toJson(["a"], [[{ t: "absent" }]])).toBe("[\n  {}\n]");
  });
  test("duplicate column names: last value wins", () => {
    expect(JSON.parse(toJson(["a", "a"], [[T("1"), T("2")]]))).toEqual([{ a: "2" }]);
  });
  test("empty rows give []", () => {
    expect(toJson(cols, [])).toBe("[]");
  });
  test("invalid json text falls back to the string", () => {
    expect(JSON.parse(toJson(["j"], [[{ t: "json", v: "{oops" }]]))).toEqual([{ j: "{oops" }]);
  });
  test("truncated values use their preview", () => {
    expect(
      JSON.parse(toJson(["a", "b"], [[{ t: "longText", v: { preview: "ab", len: 50 } }, { t: "bytes", v: { len: 2, hexPreview: "0a0b" } }]])),
    ).toEqual([{ a: "ab", b: "0x0a0b" }]);
  });
  test("non-finite floats become strings, not null", () => {
    expect(JSON.parse(toJson(["f"], [[{ t: "float", v: NaN }]]))).toEqual([{ f: "NaN" }]);
  });
});

describe("toInsert", () => {
  const obj = { schema: "public", name: "t" };
  test("PostgreSQL: quoting, quote in value, NULL, bool, numbers", () => {
    const out = toInsert("postgres", obj, ['a"b', "n", "ok", "x"], [
      [T("it's"), N, { t: "bool", v: true }, { t: "int", v: -3 }],
      [T("2"), N, { t: "bool", v: false }, { t: "float", v: 1.5 }],
    ]);
    expect(out).toBe(
      `INSERT INTO "public"."t" ("a""b", "n", "ok", "x") VALUES ('it''s', NULL, TRUE, -3);\n` +
        `INSERT INTO "public"."t" ("a""b", "n", "ok", "x") VALUES ('2', NULL, FALSE, 1.5);`,
    );
  });
  test("MySQL: backticks and backslash doubling, hex bytes", () => {
    const out = toInsert("mySql", { schema: null, name: "we`ird" }, ["a`b", "c"], [
      [T("a\\b'c"), { t: "bytes", v: { len: 2, hexPreview: "00ff" } }],
    ]);
    expect(out).toBe("INSERT INTO `we``ird` (`a``b`, `c`) VALUES ('a\\\\b''c', X'00ff');");
  });
  test("SQLite: double quotes, bool as 1/0, X'' bytes", () => {
    const out = toInsert("sqlite", { schema: null, name: "t" }, ["a", "b", "c"], [
      [T("it's"), { t: "bool", v: true }, { t: "bytes", v: { len: 1, hexPreview: "ab" } }],
    ]);
    expect(out).toBe(`INSERT INTO "t" ("a", "b", "c") VALUES ('it''s', 1, X'ab');`);
  });
  test("insert_copy_in_t_sql", () => {
    const out = toInsert("sqlServer", { schema: "dbo", name: "we]ird" }, ["a]b", "n", "ok", "x", "bin", "at"], [
      [
        T("it's \\ here"),
        N,
        { t: "bool", v: true },
        { t: "int", v: -3 },
        { t: "bytes", v: { len: 2, hexPreview: "0aff" } },
        { t: "temporal", v: "2026-12-08 10:00:00" },
      ],
      [T(""), N, { t: "bool", v: false }, { t: "decimal", v: "1.50" }, N, N],
    ]);
    expect(out).toBe(
      "INSERT INTO [dbo].[we]]ird] ([a]]b], [n], [ok], [x], [bin], [at]) VALUES " +
        "(N'it''s \\ here', NULL, 1, -3, 0x0aff, N'2026-12-08 10:00:00');\n" +
        "INSERT INTO [dbo].[we]]ird] ([a]]b], [n], [ok], [x], [bin], [at]) VALUES " +
        "(N'', NULL, 0, N'1.50', NULL, NULL);",
    );
    // A truncated value still skips its row.
    const skipped = toInsert("sqlServer", { schema: null, name: "t" }, ["big"], [
      [{ t: "longText", v: { preview: "abc", len: 9000 } }],
    ]);
    expect(skipped).not.toContain("INSERT");
    expect(skipped).toContain("row 1 skipped");
  });
  test("SQLite keeps the main schema, like the backend", () => {
    const out = toInsert("sqlite", { schema: "main", name: "t" }, ["a"], [[T("x")]]);
    expect(out).toBe(`INSERT INTO "main"."t" ("a") VALUES ('x');`);
  });
  test("PostgreSQL bytes use the \\x form", () => {
    expect(toInsert("postgres", { schema: null, name: "t" }, ["b"], [[{ t: "bytes", v: { len: 1, hexPreview: "ab" } }]])).toBe(
      `INSERT INTO "t" ("b") VALUES (E'\\\\xab');`,
    );
  });
  test("bigInt, decimal, json and temporal are quoted strings", () => {
    expect(
      toInsert("postgres", { schema: null, name: "t" }, ["a", "b", "c", "d"], [
        [{ t: "bigInt", v: "1" }, { t: "decimal", v: "2.5" }, { t: "json", v: '{"a":"x\'y"}' }, { t: "temporal", v: "2025-01-01" }],
      ]),
    ).toBe(`INSERT INTO "t" ("a", "b", "c", "d") VALUES ('1', '2.5', '{"a":"x''y"}', '2025-01-01');`);
  });
  test("a row with a truncated value is commented out, never partially emitted", () => {
    const out = toInsert("postgres", { schema: null, name: "t" }, ["a", "big"], [
      [T("1"), { t: "longText", v: { preview: "abc", len: 100 } }],
      [T("2"), { t: "bytes", v: { len: 4, hexPreview: "dead" } }],
      [T("3"), { t: "bytes", v: { len: 2, hexPreview: "dead" } }],
    ]);
    const lines = out.split("\n");
    expect(lines[0]).toBe('-- truncated value in column "big": row 1 skipped');
    expect(lines[1]).toBe('-- truncated value in column "big": row 2 skipped');
    expect(lines[2]).toBe(`INSERT INTO "t" ("a", "big") VALUES ('3', E'\\\\xdead');`);
    expect(out).not.toContain("abc");
  });
  test("newlines in a column name cannot escape the comment", () => {
    const out = toInsert("sqlite", { schema: null, name: "t" }, ["a\nDROP TABLE t;--"], [
      [{ t: "longText", v: { preview: "x", len: 9 } }],
    ]);
    expect(out.split("\n")).toHaveLength(1);
    expect(out.startsWith("--")).toBe(true);
  });
  test("non-finite floats are quoted strings", () => {
    expect(toInsert("postgres", { schema: null, name: "t" }, ["f"], [[{ t: "float", v: Infinity }]])).toBe(
      `INSERT INTO "t" ("f") VALUES ('Infinity');`,
    );
  });
  test("empty rows give an empty string", () => {
    expect(toInsert("postgres", { schema: null, name: "t" }, cols, [])).toBe("");
  });
});

describe("copy rows without a header", () => {
  test("TSV and CSV can leave the header row out", () => {
    const rows: CellValue[][] = [[{ t: "int", v: 1 }, T("a,b")], [{ t: "int", v: 2 }, N]];
    expect(toTsv(cols, rows, { header: false })).toBe("1\ta,b\n2\t");
    expect(toCsv(cols, rows, { header: false })).toBe('1,"a,b"\r\n2,');
    expect(toCsv(cols, [], { header: false })).toBe("");
    // The header stays the default.
    expect(toCsv(cols, rows)).toBe('id,name\r\n1,"a,b"\r\n2,');
  });
});

describe("toMarkdown", () => {
  test("a header, a separator line and one line per row; pipes escaped, newlines as <br>", () => {
    expect(
      toMarkdown(["id", "a|b"], [
        [{ t: "int", v: 1 }, T("x|y")],
        [{ t: "int", v: 2 }, T("l1\nl2")],
        [{ t: "int", v: 3 }, N],
        [{ t: "int", v: 4 }, T("")],
      ]),
    ).toBe(
      "| id | a\\|b |\n| --- | --- |\n| 1 | x\\|y |\n| 2 | l1<br>l2 |\n| 3 | NULL |\n| 4 |  |",
    );
  });
  test("no columns give an empty string", () => {
    expect(toMarkdown([], [])).toBe("");
  });
  test("a backslash is escaped before a pipe (fix 9)", () => {
    // x\|y must not end as x\\|y, where the pipe would split the cell.
    expect(toMarkdown(["a"], [[T("x\\|y")], [T("a\\b")]])).toBe("| a |\n| --- |\n| x\\\\\\|y |\n| a\\\\b |");
  });
});

describe("INSERT quoting per engine (Copy rows as INSERT)", () => {
  const obj = { schema: "public", name: 'we"ird`t' };
  const row: CellValue[] = [T("O'Brien \\ x"), { t: "bool", v: false }, N];
  const names = ["na\"me", "fl`ag", "n"];
  test("PostgreSQL: double-quoted identifiers, E'' for a backslash", () => {
    expect(toInsert("postgres", obj, names, [row])).toBe(
      'INSERT INTO "public"."we""ird`t" ("na""me", "fl`ag", "n") VALUES (E\'O\'\'Brien \\\\ x\', FALSE, NULL);',
    );
  });
  test("MySQL / MariaDB: backticks doubled, backslash doubled", () => {
    expect(toInsert("mySql", obj, names, [row])).toBe(
      "INSERT INTO `public`.`we\"ird``t` (`na\"me`, `fl``ag`, `n`) VALUES ('O''Brien \\\\ x', FALSE, NULL);",
    );
  });
  test("SQLite: double quotes, no escapes, booleans as 0/1", () => {
    expect(toInsert("sqlite", { schema: "main", name: "t" }, names, [row])).toBe(
      'INSERT INTO "main"."t" ("na""me", "fl`ag", "n") VALUES (\'O\'\'Brien \\ x\', 0, NULL);',
    );
  });
});

describe("clickhouse", () => {
  test("insert_copy_clickhouse", () => {
    const out = toInsert("clickHouse", { schema: "db", name: "we`ird" }, ["a", "b", "c", "d", "e", "f", "g", "h"], [
      [
        T("it's \\ here"),
        { t: "bigInt", v: "340282366920938463463374607431768211455" },
        { t: "bytes", v: { len: 2, hexPreview: "0aff" } },
        N,
        { t: "temporal", v: "2026-12-08 10:00:00.123" },
        { t: "decimal", v: "1.10" },
        { t: "bool", v: true },
        T("-Infinity"), // what the backend sends for -inf: the server accepts it quoted
      ],
      [T("[1,2]"), { t: "bigInt", v: "-5" }, N, N, N, N, { t: "bool", v: false }, T("NaN")],
    ]);
    expect(out).toBe(
      "INSERT INTO `db`.`we\\`ird` (`a`, `b`, `c`, `d`, `e`, `f`, `g`, `h`) VALUES " +
        "('it\\'s \\\\ here', 340282366920938463463374607431768211455, unhex('0aff'), NULL, " +
        "'2026-12-08 10:00:00.123', '1.10', TRUE, '-Infinity');\n" +
        "INSERT INTO `db`.`we\\`ird` (`a`, `b`, `c`, `d`, `e`, `f`, `g`, `h`) VALUES " +
        "('[1,2]', -5, NULL, NULL, NULL, NULL, FALSE, 'NaN');",
    );
  });
  test("a bigInt that is not digits stays a string; a truncated row is skipped", () => {
    expect(toInsert("clickHouse", { schema: null, name: "t" }, ["a"], [[{ t: "bigInt", v: "1e5" }]])).toBe(
      "INSERT INTO `t` (`a`) VALUES ('1e5');",
    );
    expect(
      toInsert("clickHouse", { schema: null, name: "t" }, ["a"], [[{ t: "longText", v: { preview: "x", len: 9 } }]]),
    ).toContain("row 1 skipped");
  });
});

/**
 * One case of `src-tauri/tests/fixtures/transfer/formats.json`, the file the export
 * writers of the backend are tested against too (`formats_match_the_shared_fixture` in
 * `src-tauri/src/transfer/formats.rs`): `copy` is what the copies of this file give,
 * `file` what an export writes.
 */
interface FormatCase {
  name: string;
  dialect: Dialect;
  object: ObjectRef;
  columns: string[];
  rows: CellValue[][];
  copy: { csv: string; csvHeader: string; tsv: string; json: string; insert: string };
  /**
   * `csv`: default options; `tsv`: tab and LF; `insert`: one row per statement, `insert3`:
   * three; `null` when the SQL export refuses the rows.
   */
  file: { csv: string; tsv: string; json: string; insert: string | null; insert3: string | null };
}

const FIXTURE = "src-tauri/tests/fixtures/transfer/formats.json";

describe("copy formats and export files (shared fixture)", () => {
  const cases = fixture as unknown as FormatCase[];

  // An exported file is the copy plus the differences a file needs, and nothing else. Each
  // is rebuilt here from the copy functions, so the fixture cannot hold anything else.
  // 1. Every record ends with a line break, the last one too. 2. A record made of one
  // empty field is written `""` (CSV readers skip an empty line).
  const fileDelimited = (c: FormatCase, to: typeof toCsv, eol: string) =>
    [to(c.columns, []), ...c.rows.map((row) => to(c.columns, [row], { header: false }))]
      .map((record) => (record === "" ? '""' : record) + eol)
      .join("");

  // SQL files are replayed elsewhere, by tools that read them as text:
  // 3. MySQL / MariaDB: the file starts with a header that keeps the replaying session's
  // sql_mode, time zone and client character sets (the export puts them back at the end),
  // says the file is UTF-8 and its TIMESTAMPs UTC, and takes NO_BACKSLASH_ESCAPES out of the
  // sql_mode (the literals double `\`, as the copy). Two comment lines first say that a
  // replay stopped halfway leaves those settings changed.
  const MYSQL_HEADER =
    "-- These statements change the sql_mode, time zone and character sets of the session,\n" +
    "-- the end of the file puts them back. A replay that stops before the end leaves them changed.\n" +
    "SET @__tablemax_sql_mode = @@SESSION.sql_mode, @__tablemax_time_zone = @@SESSION.time_zone, " +
    "@__tablemax_character_set_client = @@SESSION.character_set_client, " +
    "@__tablemax_character_set_results = @@SESSION.character_set_results, " +
    "@__tablemax_collation_connection = @@SESSION.collation_connection;\n" +
    "SET NAMES utf8mb4;\nSET SESSION time_zone = '+00:00';\n" +
    "SET SESSION sql_mode = TRIM(BOTH ',' FROM REPLACE(CONCAT(',', @@SESSION.sql_mode, ','), ',NO_BACKSLASH_ESCAPES,', ','));\n\n";
  // 4. A NUL character is never written raw (it ends the statement for the sqlite3 shell
  // and the mysql client): it goes between the pieces of the literal, by the engine's own
  // means. PostgreSQL cannot store one: the export refuses the rows.
  // ClickHouse writes NUL as `\0` inside the literal, so no raw NUL ever reaches this table.
  const NUL_IN_SQL: Record<Exclude<Dialect, "postgres" | "clickHouse">, string> = {
    sqlite: "' || char(0) || '",
    mySql: "' '\\0' '",
    sqlServer: "' + NCHAR(0) + N'",
  };
  // 5. SQLite: an integer above 2^53 that fits 64 bits is written bare, so it stays an
  // INTEGER in a column without a type (the copy quotes it).
  const fitsI64 = (digits: string) =>
    /^(0|-?[1-9]\d*)$/.test(digits) && BigInt(digits) >= -(2n ** 63n) && BigInt(digits) < 2n ** 63n;
  // 6. Several rows per INSERT: the tuples of the copy's statements, one per line.
  const fileInsertBy = (c: FormatCase, n: number): string | null => {
    const head = `INSERT INTO ${qualifiedObject(c.dialect, c.object)} (${c.columns
      .map((name) => quoteIdent(c.dialect, name))
      .join(", ")}) VALUES`;
    const tuples: string[] = [];
    for (const row of c.rows) {
      const bare: string[] = [];
      const cells =
        c.dialect !== "sqlite"
          ? row
          : row.map((v): CellValue =>
              v.t === "bigInt" && fitsI64(v.v) ? { t: "text", v: `\u0001${bare.push(v.v) - 1}\u0001` } : v,
            );
      let statement = toInsert(c.dialect, c.object, c.columns, [cells]);
      bare.forEach((digits, i) => {
        statement = statement.replace(`'\u0001${i}\u0001'`, digits);
      });
      if (statement.includes("\0")) {
        if (c.dialect === "postgres") return null;
        if (c.dialect === "clickHouse") throw new Error(`raw NUL in a ClickHouse statement: ${c.name}`);
        statement = statement.split("\0").join(NUL_IN_SQL[c.dialect]);
      }
      expect(statement.startsWith(`${head} (`) && statement.endsWith(");"), c.name).toBe(true);
      tuples.push(statement.slice(head.length + 1, -1));
    }
    let out = c.dialect === "mySql" && tuples.length > 0 ? MYSQL_HEADER : "";
    for (let i = 0; i < tuples.length; i += n) {
      out += n === 1 ? `${head} ${tuples[i]};\n` : `${head}\n${tuples.slice(i, i + n).join(",\n")};\n`;
    }
    return out;
  };

  /** What the fixture must hold for a case: the copies, and the files rebuilt from them. */
  const expected = (c: FormatCase): Pick<FormatCase, "copy" | "file"> => {
    const copy = {
      csv: toCsv(c.columns, c.rows, { header: false }),
      csvHeader: toCsv(c.columns, c.rows),
      tsv: toTsv(c.columns, c.rows),
      json: toJson(c.columns, c.rows),
      insert: toInsert(c.dialect, c.object, c.columns, c.rows),
    };
    const file = {
      csv: fileDelimited(c, toCsv, "\r\n"),
      tsv: fileDelimited(c, toTsv, "\n"),
      json: `${copy.json}\n`,
      insert: fileInsertBy(c, 1),
      insert3: fileInsertBy(c, 3),
    };
    return { copy, file };
  };

  /**
   * The fixture's text, one row per line. A float is written so that every JSON parser
   * reads it exactly (serde_json's default float parsing is not exact beyond 15 digits):
   * keep new float cases short.
   */
  const fixtureText = (all: FormatCase[]): string => {
    const cell = (v: CellValue): string => {
      if (v.t !== "float") return JSON.stringify(v);
      let text = String(v.v);
      if (Object.is(v.v, -0)) text = "-0.0";
      else if (Number.isInteger(v.v)) text = Math.abs(v.v) < 1e15 ? `${v.v}.0` : v.v.toExponential().replace("e+", "e");
      return `{"t":"float","v":${text}}`;
    };
    const texts = (o: Record<string, string | null>) =>
      `{\n${Object.entries(o)
        .map(([k, v]) => `      ${JSON.stringify(k)}: ${JSON.stringify(v)}`)
        .join(",\n")}\n    }`;
    const blocks = all.map((c) => {
      const rows = c.rows.length
        ? `[\n${c.rows.map((row) => `      [${row.map(cell).join(", ")}]`).join(",\n")}\n    ]`
        : "[]";
      return [
        "  {",
        `    "name": ${JSON.stringify(c.name)},`,
        `    "dialect": ${JSON.stringify(c.dialect)},`,
        `    "object": ${JSON.stringify(c.object)},`,
        `    "columns": ${JSON.stringify(c.columns)},`,
        `    "rows": ${rows},`,
        `    "copy": ${texts(c.copy)},`,
        `    "file": ${texts(c.file)}`,
        "  }",
      ].join("\n");
    });
    // Characters an editor does not show are written as escapes.
    return `[\n${blocks.join(",\n")}\n]\n`.replace(
      /[\u007f-\u009f\u2028\u2029\ufeff]/g,
      (ch) => `\\u${ch.charCodeAt(0).toString(16).padStart(4, "0")}`,
    );
  };

  // To add or change a case: edit its name, dialect, object, columns and rows in the
  // fixture (leave `copy` and `file` as they are, `{}` for a new case), then run
  // `TABLEMAX_UPDATE_FIXTURE=1 pnpm exec vitest run src/lib/copyFormats.test.ts` and read
  // the diff: the Rust test must agree with every line of it.
  const update = process.env.TABLEMAX_UPDATE_FIXTURE === "1";
  test.runIf(update)("rewrites the fixture's texts", () => {
    writeFileSync(FIXTURE, fixtureText(cases.map((c) => ({ ...c, ...expected(c) }))));
  });

  test.skipIf(update)("copy_formats_match_the_shared_fixture", () => {
    expect(cases.length).toBeGreaterThanOrEqual(40);
    expect(new Set(cases.map((c) => c.name)).size).toBe(cases.length);
    let sameAsCopy = 0;
    for (const c of cases) {
      const want = expected(c);
      // The copies give the fixture's text…
      expect(c.copy, c.name).toEqual(want.copy);
      // … and the files are those copies with the differences above, nothing else.
      expect(c.file, c.name).toEqual(want.file);
      if (c.copy.insert !== "" && c.file.insert === `${c.copy.insert}\n`) sameAsCopy += 1;
    }
    // Most SQL files are the copy and a line break: the rules above are the exceptions.
    expect(sameAsCopy).toBeGreaterThanOrEqual(25);
    // Every SQL difference has a case, and no SQL file holds a raw NUL.
    const inserts = cases.flatMap((c) => (c.file.insert === null ? [] : [c.file.insert]));
    expect(cases.some((c) => c.file.insert === null && c.dialect === "postgres")).toBe(true);
    expect(inserts.some((f) => f.includes("|| char(0) ||"))).toBe(true);
    expect(inserts.some((f) => f.includes("' '\\0' '"))).toBe(true);
    expect(inserts.some((f) => f.includes("+ NCHAR(0) +"))).toBe(true);
    expect(inserts.some((f) => f.startsWith(MYSQL_HEADER))).toBe(true);
    expect(inserts.some((f) => /VALUES \(9007199254740993, /.test(f))).toBe(true);
    expect(inserts.filter((f) => f.includes("\0"))).toEqual([]);
  });

  test.skipIf(update)("the fixture's layout is the one the update writes", () => {
    expect(readFileSync(FIXTURE, "utf8")).toBe(fixtureText(cases));
  });

  test("the fixture covers every dialect and holds no truncated value", () => {
    for (const dialect of ["postgres", "mySql", "sqlite", "sqlServer"] as const) {
      expect(cases.some((c) => c.dialect === dialect), dialect).toBe(true);
    }
    // A truncated value is copied as its preview but refused by an export: no case has one.
    const truncated = (v: CellValue) =>
      v.t === "longText" || (v.t === "bytes" && v.v.hexPreview.length !== v.v.len * 2);
    expect(cases.flatMap((c) => c.rows.flat()).filter(truncated)).toEqual([]);
    // Every row has one cell per column (a copy pads a short row, an export refuses it).
    expect(cases.filter((c) => c.rows.some((row) => row.length !== c.columns.length))).toEqual([]);
  });
});
