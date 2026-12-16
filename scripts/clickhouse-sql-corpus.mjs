#!/usr/bin/env node
// Regenerates src/features/editor/clickhouseCorpus.json: how a ClickHouse server reads each
// text below — where it sees the end of a statement, which token it fails on, what an INSERT
// stores, how it decodes a quoted name or a string, and what an automatic LIMIT does to a
// SELECT. The editor's tests replay that file without a server (clickhouseCorpus.test.ts).
//
//   eval "$(scripts/test-dbs.sh env)"            # a running test stack (pnpm test:rust starts one)
//   node scripts/clickhouse-sql-corpus.mjs        # Node 22+; writes the JSON file
//
// Every text is read by the `readonly = 1` user (TABLEMAX_TEST_CLICKHOUSE_READER_URL): only
// SELECTs of constants and of numbers() run. The INSERT cases write into a TEMPORARY table of
// one server session of the first TABLEMAX_TEST_CLICKHOUSE_URLS user, dropped at the end:
// nothing outlives the run. Add a case to a list below, run the script, commit both files.
import { writeFileSync } from "node:fs";

const OUT = new URL("../src/features/editor/clickhouseCorpus.json", import.meta.url);
const HIDDEN = "SELECT 'HIDDEN'";

/** [group, text]: texts whose statement ends and failing tokens are recorded. */
const STATEMENTS = [
  // Strings: backslash escapes, doubled quotes, hex / binary strings.
  ["string", `SELECT 'a;b'; ${HIDDEN}`],
  ["string", `SELECT 'a\\';b'; ${HIDDEN}`],
  ["string", `SELECT 'a'';b'; ${HIDDEN}`],
  ["string", `SELECT 'a\\\\'; ${HIDDEN}`],
  ["string", `SELECT 'a\\\\\\';b'; ${HIDDEN}`],
  ["string", `SELECT '\\x41;\\n\\t\\0\\e\\a\\v\\N\\q\\%'; ${HIDDEN}`],
  ["string", `SELECT 'multi\nline;'; ${HIDDEN}`],
  ["string", `SELECT 'é;ü'; ${HIDDEN}`],
  ["string", `SELECT x'41', X'4142'; ${HIDDEN}`],
  ["string", `SELECT b'01000001'; ${HIDDEN}`],
  ["string", `SELECT e'a\\';b'; ${HIDDEN}`],
  ["string", `SELECT 1 FROM (SELECT 1) AS max'41'; ${HIDDEN}`],
  // Quoted names.
  ["name", `SELECT 1 AS \`a;b\`; ${HIDDEN}`],
  ["name", `SELECT 1 AS \`a\\\`;b\`; ${HIDDEN}`],
  ["name", `SELECT 1 AS \`a\`\`;b\`; ${HIDDEN}`],
  ["name", `SELECT 1 AS "a;b"; ${HIDDEN}`],
  ["name", `SELECT 1 AS "a\\";b"; ${HIDDEN}`],
  ["name", `SELECT 1 AS "a"";b"; ${HIDDEN}`],
  ["name", `SELECT 1 AS \`a\\\\\`; ${HIDDEN}`],
  ["name", `SELECT 1 AS \`x\\\`; ${HIDDEN}; --\`; SELECT 2`],
  ["name", `SELECT 1 AS "x\\"; ${HIDDEN}; --"; SELECT 2`],
  // Comments.
  ["comment", `SELECT 1 -- ; ${HIDDEN}\n; SELECT 2`],
  ["comment", `SELECT 1 --; ${HIDDEN}\n; SELECT 2`],
  ["comment", `SELECT 1 # ; ${HIDDEN}\n; SELECT 2`],
  ["comment", `SELECT 1 #!; ${HIDDEN}\n; SELECT 2`],
  ["comment", `SELECT 1 // ; ${HIDDEN}\n; SELECT 2`],
  ["comment", `SELECT 4 //2\n; SELECT 2`],
  ["comment", `SELECT 1 -- a\r; ${HIDDEN}\n; SELECT 2`],
  ["comment", `SELECT 1 # a\r; ${HIDDEN}\n; SELECT 2`],
  ["comment", `SELECT 1 /* ; ${HIDDEN} */; SELECT 2`],
  ["comment", `SELECT 1 /* a /* b /* c ; */ ; */ ; */; SELECT 2`],
  ["comment", `SELECT 1 /* /* */ ; ${HIDDEN}; SELECT 2 /* */ */; SELECT 3`],
  ["comment", `SELECT 1 /*/ ; */; SELECT 2`],
  ["comment", `SELECT 1 /**/; SELECT 2`],
  ["comment", `SELECT 1 #x; SELECT 2`],
  ["comment", `SELECT 1 #\tx; SELECT 2`],
  ["comment", `SELECT 1 =--; ${HIDDEN}\n; SELECT 2`],
  // Heredocs.
  ["heredoc", `SELECT $$; ${HIDDEN}; $$; SELECT 2`],
  ["heredoc", `SELECT $tag$; ${HIDDEN}; $tag$; SELECT 2`],
  ["heredoc", `SELECT $a$x;y$A$z;$a$; SELECT 2`],
  ["heredoc", `SELECT $x$a$$b;$x$; SELECT 2`],
  ["heredoc", `SELECT $1$x;y$1$; SELECT 2`],
  ["heredoc", `SELECT $_a1$x;y$_a1$; SELECT 2`],
  ["heredoc", `SELECT $$a\\$$; SELECT 2`],
  ["heredoc", `SELECT $x$a;b$x$x; SELECT 2`],
  ["heredoc", `SELECT $a b$x; SELECT 2`],
  ["heredoc", `SELECT a$x$; SELECT 2`],
  ["heredoc", `SELECT 1$x$; ${HIDDEN}; $x$`],
  ["heredoc", `SELECT 1abc$x$; ${HIDDEN}; $x$`],
  ["heredoc", `SELECT 0x1F$x$; ${HIDDEN}; $x$`],
  ["heredoc", `SELECT 'a'$x$; ${HIDDEN}; $x$`],
  ["heredoc", `SELECT (1)$x$; ${HIDDEN}; $x$`],
  ["heredoc", `SELECT é$x$; ${HIDDEN}; $x$`],
  ["heredoc", `SELECT $ $x$; ${HIDDEN}; $x$`],
  // Query parameters.
  ["param", `SELECT {p:String}; SELECT 2`],
  ["param", `SELECT {p:Enum8('a}' = 1)}; SELECT 2`],
  ["param", `SELECT {p:Enum8('a;b' = 1)}; SELECT 2`],
  ["param", `SELECT { p /* } ; */ : UInt8 }; SELECT 2`],
  ["param", `SELECT {p:Map(String, Array(Tuple(a UInt8, b String)))}; SELECT 2`],
  ["param", `SELECT {p:UInt8; SELECT 2}`],
  ["param", `SELECT {'a': 1}; SELECT 2`],
  // Numbers and dots.
  ["number", `SELECT 1e--5\n; SELECT 2`],
  ["number", `SELECT 1.5e3, 0x1F, 0b101, 1_000; SELECT 2`],
  ["number", `SELECT tupleElement(tuple(tuple(1)), 1).1; SELECT 2`],
  ["number", `SELECT 0x1p--3\n; SELECT 2`],
  ["number", `SELECT tuple(tuple(1)) AS t, t.1 .1e--5\n; SELECT 2`],
  ["number", `SELECT (.5e--5\n); SELECT 2`],
  // Whitespace.
  ["space", "SELECT 1　;\u000bSELECT 2"],
  ["space", "SELECT 1\f;\tSELECT 2;\r\nSELECT 3"],
  ["space", "SELECT 1;"],
  ["space", "SELECT 1;;"],
  ["space", "SELECT 1; -- note"],
  ["space", "SELECT 1 ; SELECT 2 ; SELECT 3"],
  // Not closed: everything after stays in one statement.
  ["unclosed", "SELECT 1; SELECT 'a; SELECT 2"],
  ["unclosed", "SELECT 1; SELECT `a; SELECT 2"],
  ["unclosed", 'SELECT 1; SELECT "a; SELECT 2'],
  ["unclosed", "SELECT 1; SELECT 'a\\'; SELECT 2"],
  ["unclosed", "SELECT 1; SELECT 'abc\\"],
  ["unclosed", "SELECT 1; SELECT 1 /* a /* b */ ; SELECT 2"],
  ["unclosed", "SELECT 1; SELECT x'41; SELECT 2"],
  ["unclosed", "SELECT 1; SELECT x'4g'; SELECT 2"],
  ["unclosed", "SELECT 1; SELECT $x$a; SELECT 2"],
  ["unclosed", "SELECT 1; SELECT $$a; SELECT 2"],
];

/** [group, text]: run by the writer into `corpus_t` (a String column); the rows are recorded. */
const INSERTS = [
  ["insert", `INSERT INTO corpus_t FORMAT CSV\nx\n'y;z';\n${HIDDEN}`],
  ["insert", "INSERT INTO corpus_t FORMAT TSV\n$$a;b$$\n/* x\n#y"],
  ["insert", `INSERT INTO corpus_t FORMAT \`CSV\` q;${HIDDEN}`],
  ["insert", `INSERT INTO corpus_t FORMAT "CSV"\n'a;b';${HIDDEN}`],
  ["insert", `INSERT INTO corpus_t FORMAT -- c\nCSV x;${HIDDEN}`],
  ["insert", `INSERT INTO corpus_t SETTINGS async_insert = 0 FORMAT CSV\nx;${HIDDEN}`],
  ["insert", `INSERT INTO corpus_t (a) FORMAT CSV x SETTINGS max_threads = 1;${HIDDEN}`],
  ["insert", `INSERT INTO corpus_t FORMAT JSONEachRow {"a": "x;y"}\n`],
  ["insert", `INSERT INTO corpus_t SELECT 'sel' FORMAT CSV; ${HIDDEN}`],
  ["insert", `INSERT INTO corpus_t SELECT 'sel' FORMAT CSV\nx; ${HIDDEN}`],
  ["insert", `INSERT INTO corpus_t SELECT a FROM input('a String') FORMAT CSV\nx;y\n${HIDDEN}`],
  ["insert", `INSERT INTO corpus_t SELECT x FROM (SELECT 'g' AS x) format CSV\n; ${HIDDEN}`],
  ["insert", `WITH 'w' AS x INSERT INTO corpus_t SELECT x FORMAT TSV\nzz; ${HIDDEN}`],
  ["insert", `INSERT INTO corpus_t WITH 'w' AS x SELECT x FORMAT TSV\nzz; ${HIDDEN}`],
  ["insert", `INSERT INTO corpus_t SELECT format FROM (SELECT 'f' AS format); ${HIDDEN}`],
  ["insert", `INSERT INTO corpus_t SELECT x AS format FROM (SELECT 'f' AS x); ${HIDDEN}`],
  ["values", `INSERT INTO corpus_t VALUES ('a;b'), ($$c;d$$); ${HIDDEN}`],
  ["values", `INSERT INTO corpus_t VALUES ('a'), /* ; */ ('b'); ${HIDDEN}`],
  ["values", `INSERT INTO corpus_t FORMAT Values ('v'); ${HIDDEN}`],
  ["values", `insert into corpus_t format values ('v'); ${HIDDEN}`],
];

/** Quoted names: the name the server reads (an alias's column name). */
const NAMES = [
  "`a\\x41`",
  '"a\\x41"',
  "`a\\Nb`",
  "`a``b`",
  '"a""b"',
  "`a\\`b`",
  "`a\\q\\%`",
  "`a\\tb\\0c\\ed\\ff\\bg\\rh\\vi\\aj\\nk`",
  "`\\xC3\\xA9t\\xC3\\xA9`",
  "`a\\\\b`",
  "`a\\\"b`",
  "`a\\/b\\=c`",
  "`é\\é`",
  "`a;b`",
];

/** String literals: the bytes the server reads. */
const LITERALS = [
  "'\\x41\\xZZ\\xz1'",
  "'a\\Nb'",
  "'\\q\\b\\f\\r\\e\\a\\v\\0\\/\\=\\%'",
  "'a''b\\''",
  "'\\\\\\u0041'",
  "'\\xFF\\x00'",
];

/**
 * [text, expected text after `applyAutoLimit(text, "clickHouse", 3)`, "totals"?]: written by hand,
 * checked here — the server accepts the rewritten text whenever it accepts the original, and a
 * rewritten SELECT returns the first rows of the original (plus the totals row, "totals").
 */
const AUTO_LIMIT = [
  ["SELECT number FROM numbers(10)", "SELECT number FROM numbers(10) LIMIT 3"],
  ["SELECT number FROM numbers(10);", "SELECT number FROM numbers(10) LIMIT 3;"],
  ["SELECT number FROM numbers(10) -- note", "SELECT number FROM numbers(10) LIMIT 3 -- note"],
  ["SELECT number FROM numbers(10) /* a */ ; -- b", "SELECT number FROM numbers(10) LIMIT 3 /* a */ ; -- b"],
  ["SELECT number FROM numbers(10) SETTINGS max_block_size = 5", "SELECT number FROM numbers(10) LIMIT 3 SETTINGS max_block_size = 5"],
  ["SELECT number FROM numbers(10) FORMAT CSV", "SELECT number FROM numbers(10) LIMIT 3 FORMAT CSV"],
  ["SELECT number FROM numbers(10)\nFORMAT TSV;", "SELECT number FROM numbers(10)\nLIMIT 3 FORMAT TSV;"],
  ["SELECT number FROM numbers(10) FORMAT `CSV`", "SELECT number FROM numbers(10) LIMIT 3 FORMAT `CSV`"],
  ["SELECT number FROM numbers(10) FORMAT CSV SETTINGS max_block_size = 5", "SELECT number FROM numbers(10) LIMIT 3 FORMAT CSV SETTINGS max_block_size = 5"],
  ["SELECT number FROM numbers(10) SETTINGS max_block_size = 5 FORMAT CSV", "SELECT number FROM numbers(10) LIMIT 3 SETTINGS max_block_size = 5 FORMAT CSV"],
  ["SELECT number FROM numbers(10) ORDER BY number DESC FORMAT CSV", "SELECT number FROM numbers(10) ORDER BY number DESC LIMIT 3 FORMAT CSV"],
  ["SELECT number FROM numbers(10) INTO OUTFILE 'x' FORMAT CSV", "SELECT number FROM numbers(10) LIMIT 3 INTO OUTFILE 'x' FORMAT CSV"],
  ["SELECT number FROM numbers(10) OFFSET 4", "SELECT number FROM numbers(10) LIMIT 3 OFFSET 4"],
  ["SELECT number FROM numbers(10) OFFSET 4 ROWS", "SELECT number FROM numbers(10) OFFSET 4 ROWS"],
  ["SELECT number FROM numbers(10) ORDER BY number OFFSET 2 ROWS FETCH FIRST 5 ROWS ONLY", "SELECT number FROM numbers(10) ORDER BY number OFFSET 2 ROWS FETCH FIRST 5 ROWS ONLY"],
  ["SELECT number FROM numbers(10) LIMIT 5", "SELECT number FROM numbers(10) LIMIT 5"],
  ["SELECT number FROM numbers(10) LIMIT 2, 5", "SELECT number FROM numbers(10) LIMIT 2, 5"],
  ["SELECT number FROM numbers(10) LIMIT 5 OFFSET 2", "SELECT number FROM numbers(10) LIMIT 5 OFFSET 2"],
  ["SELECT number FROM numbers(10) ORDER BY number % 2 LIMIT 2 WITH TIES", "SELECT number FROM numbers(10) ORDER BY number % 2 LIMIT 2 WITH TIES"],
  ["SELECT number FROM numbers(10) LIMIT 5 FORMAT CSV", "SELECT number FROM numbers(10) LIMIT 5 FORMAT CSV"],
  ["SELECT TOP 5 number FROM numbers(10)", "SELECT TOP 5 number FROM numbers(10)"],
  ["SELECT number FROM numbers(10) LIMIT 2 BY number % 3", "SELECT number FROM numbers(10) LIMIT 2 BY number % 3 LIMIT 3"],
  ["SELECT number FROM numbers(10) ORDER BY number LIMIT 1 OFFSET 1 BY number % 3", "SELECT number FROM numbers(10) ORDER BY number LIMIT 1 OFFSET 1 BY number % 3 LIMIT 3"],
  ["SELECT number FROM numbers(10) LIMIT 2 BY number % 3 FORMAT CSV", "SELECT number FROM numbers(10) LIMIT 2 BY number % 3 LIMIT 3 FORMAT CSV"],
  ["SELECT number FROM numbers(10) LIMIT 2 BY number % 3 LIMIT 4", "SELECT number FROM numbers(10) LIMIT 2 BY number % 3 LIMIT 4"],
  ["SELECT * FROM (SELECT number FROM numbers(10) LIMIT 5)", "SELECT * FROM (SELECT number FROM numbers(10) LIMIT 5) LIMIT 3"],
  ["SELECT * FROM (SELECT number FROM numbers(10) SETTINGS max_block_size = 5)", "SELECT * FROM (SELECT number FROM numbers(10) SETTINGS max_block_size = 5) LIMIT 3"],
  ["WITH 2 AS k SELECT number * k FROM numbers(10)", "WITH 2 AS k SELECT number * k FROM numbers(10) LIMIT 3"],
  ["WITH x AS (SELECT number FROM numbers(10) LIMIT 8) SELECT * FROM x", "WITH x AS (SELECT number FROM numbers(10) LIMIT 8) SELECT * FROM x LIMIT 3"],
  ["WITH 1 AS limit SELECT number + limit FROM numbers(10)", "WITH 1 AS limit SELECT number + limit FROM numbers(10) LIMIT 3"],
  ["SELECT number FROM numbers(5) UNION ALL SELECT number FROM numbers(5)", "SELECT number FROM numbers(5) UNION ALL SELECT number FROM numbers(5)"],
  ["SELECT number FROM numbers(5) EXCEPT SELECT number FROM numbers(2)", "SELECT number FROM numbers(5) EXCEPT SELECT number FROM numbers(2)"],
  ["SELECT * EXCEPT (b) FROM (SELECT number AS a, 1 AS b FROM numbers(10))", "SELECT * EXCEPT (b) FROM (SELECT number AS a, 1 AS b FROM numbers(10)) LIMIT 3"],
  ["SELECT format FROM (SELECT number AS format FROM numbers(10))", "SELECT format FROM (SELECT number AS format FROM numbers(10)) LIMIT 3"],
  ["SELECT format FROM (SELECT number AS format FROM numbers(10)) ORDER BY format", "SELECT format FROM (SELECT number AS format FROM numbers(10)) ORDER BY format LIMIT 3"],
  ["SELECT format FROM (SELECT number AS format FROM numbers(10)) ORDER BY format FORMAT CSV", "SELECT format FROM (SELECT number AS format FROM numbers(10)) ORDER BY format LIMIT 3 FORMAT CSV"],
  ["SELECT format JSON FROM (SELECT number AS format FROM numbers(10))", "SELECT format JSON FROM (SELECT number AS format FROM numbers(10)) LIMIT 3"],
  ["SELECT DISTINCT format JSON FROM (SELECT number AS format FROM numbers(10))", "SELECT DISTINCT format JSON FROM (SELECT number AS format FROM numbers(10)) LIMIT 3"],
  ["SELECT number AS format FROM numbers(10) FORMAT CSV", "SELECT number AS format FROM numbers(10) LIMIT 3 FORMAT CSV"],
  ["SELECT format('{}', toString(number)) FROM numbers(10)", "SELECT format('{}', toString(number)) FROM numbers(10) LIMIT 3"],
  ["SELECT number FROM numbers(10) format CSV", "SELECT number FROM numbers(10) LIMIT 3 format CSV"],
  ["SELECT settings FROM (SELECT number AS settings FROM numbers(10)) WHERE settings = 1 OR settings > 4", "SELECT settings FROM (SELECT number AS settings FROM numbers(10)) WHERE settings = 1 OR settings > 4 LIMIT 3"],
  ["SELECT settings FROM (SELECT number AS settings FROM numbers(10)) ORDER BY settings", "SELECT settings FROM (SELECT number AS settings FROM numbers(10)) ORDER BY settings LIMIT 3"],
  ["SELECT limit FROM (SELECT number AS limit FROM numbers(10))", "SELECT limit FROM (SELECT number AS limit FROM numbers(10)) LIMIT 3"],
  ["SELECT number % 4 AS k FROM numbers(10) GROUP BY ALL OFFSET 1", "SELECT number % 4 AS k FROM numbers(10) GROUP BY ALL OFFSET 1"],
  ["SELECT offset FROM (SELECT number AS offset FROM numbers(10)) ORDER BY offset", "SELECT offset FROM (SELECT number AS offset FROM numbers(10)) ORDER BY offset LIMIT 3"],
  ["SELECT t.format FROM (SELECT number AS format FROM numbers(10)) AS t", "SELECT t.format FROM (SELECT number AS format FROM numbers(10)) AS t LIMIT 3"],
  ["SELECT number % 4 AS k, count() FROM numbers(10) GROUP BY k WITH TOTALS ORDER BY k", "SELECT number % 4 AS k, count() FROM numbers(10) GROUP BY k WITH TOTALS ORDER BY k LIMIT 3", "totals"],
  ["SELECT number % 4 AS k FROM numbers(10) GROUP BY ALL ORDER BY ALL", "SELECT number % 4 AS k FROM numbers(10) GROUP BY ALL ORDER BY ALL LIMIT 3"],
  ["SELECT number % 4 AS k FROM numbers(10) GROUP BY ALL LIMIT 2", "SELECT number % 4 AS k FROM numbers(10) GROUP BY ALL LIMIT 2"],
  ["SELECT number FROM numbers(10) WHERE number IN (SELECT number FROM numbers(5) LIMIT 4)", "SELECT number FROM numbers(10) WHERE number IN (SELECT number FROM numbers(5) LIMIT 4) LIMIT 3"],
  ["SELECT {n:UInt8} + number FROM numbers(10)", "SELECT {n:UInt8} + number FROM numbers(10) LIMIT 3"],
  ["SELECT number FROM numbers(10) LIMIT {n:UInt8}", "SELECT number FROM numbers(10) LIMIT {n:UInt8}"],
  ["SELECT number FROM numbers(10) OFFSET {n:UInt8}", "SELECT number FROM numbers(10) LIMIT 3 OFFSET {n:UInt8}"],
  ["SELECT 'limit 1' AS s, $$ FORMAT JSON $$ FROM numbers(10)", "SELECT 'limit 1' AS s, $$ FORMAT JSON $$ FROM numbers(10) LIMIT 3"],
  ["SELECT 1 /* LIMIT 1 */ # FORMAT JSON\nFROM numbers(10)", "SELECT 1 /* LIMIT 1 */ # FORMAT JSON\nFROM numbers(10) LIMIT 3"],
  ["SELECT number FROM numbers(10) SAMPLE 1 / 2 OFFSET 1 / 2", "SELECT number FROM numbers(10) SAMPLE 1 / 2 OFFSET 1 / 2 LIMIT 3"],
  ["EXPLAIN SELECT number FROM numbers(10)", "EXPLAIN SELECT number FROM numbers(10)"],
  ["SHOW DATABASES", "SHOW DATABASES"],
  ["DESCRIBE TABLE numbers(10)", "DESCRIBE TABLE numbers(10)"],
  ["EXISTS TABLE system.one", "EXISTS TABLE system.one"],
  ["SELECT 1; SELECT 2", "SELECT 1; SELECT 2"],
  ["SELECT 'unclosed", "SELECT 'unclosed"],
];

// ---------------------------------------------------------------------------------------------

/** @param {string | undefined} raw @param {string} what */
function endpoint(raw, what) {
  if (!raw) throw new Error(`${what} is not set: eval "$(scripts/test-dbs.sh env)" first`);
  const u = new URL(raw);
  const user = decodeURIComponent(u.username);
  const key = decodeURIComponent(u.password);
  const database = u.pathname.replace(/^\//, "") || "default";
  return { base: `${u.protocol}//${u.host}/`, user, key, database };
}
const reader = endpoint(process.env.TABLEMAX_TEST_CLICKHOUSE_READER_URL, "TABLEMAX_TEST_CLICKHOUSE_READER_URL");
const writer = endpoint((process.env.TABLEMAX_TEST_CLICKHOUSE_URLS ?? "").split(",")[0], "TABLEMAX_TEST_CLICKHOUSE_URLS");
const session = `corpus-${process.pid}-${Date.now()}`;

/**
 * @typedef {ReturnType<typeof endpoint>} Endpoint
 * @param {Endpoint} ep @param {string} body @param {Record<string, string>} [params]
 */
async function send(ep, body, params = {}) {
  const qs = new URLSearchParams({ database: ep.database, ...params });
  const res = await fetch(`${ep.base}?${qs}`, {
    method: "POST",
    headers: { "X-ClickHouse-User": ep.user, "X-ClickHouse-Key": ep.key },
    body,
  });
  return { ok: res.ok, text: await res.text() };
}

/** Character offset of the 1-based UTF-8 byte position `pos` of `text`. @param {string} text @param {number} pos */
const charAt = (text, pos) => Buffer.from(text, "utf8").subarray(0, pos - 1).toString("utf8").length;

/** Reads a server error: its code, and for a syntax error where it failed and on what. @param {string} text @param {string} sent */
function readError(text, sent) {
  const code = Number(/^Code: (\d+)\./.exec(text)?.[1] ?? NaN);
  const m = /DB::Exception: (.*?)Syntax error( \(Multi-statements are not allowed\))?: failed at position (\d+) \(/s.exec(text);
  if (!m) return { code, reason: text.replace(/\(version [^)]*\)\)?/, "").trim().slice(0, 160) };
  const at = charAt(sent, Number(m[3]));
  // The failing token, as the server prints it: up to `)` before ` (line …` or `: <the rest>`.
  const after = text.slice(m.index + m[0].length);
  const rest = sent.slice(at, at + 12);
  let cut = after.indexOf(`): ${rest}`);
  const line = after.indexOf(") (line ");
  if (line >= 0 && (cut < 0 || line < cut)) cut = line;
  const token = cut >= 0 ? after.slice(0, cut) : null;
  return { code, at, multi: !!m[2], token: token === "end of query" ? null : token, reason: m[1].replace(/: $/, "") };
}

/**
 * Where the server ends each statement of `sql`: it parses the whole text; "Multi-statements
 * are not allowed" at a `;` means a statement ended there, and the rest is sent again.
 * @param {Endpoint} ep @param {string} sql @param {Record<string, string>} [params]
 */
async function serverParts(ep, sql, params) {
  /** @type {{ from: number, to: number, error?: { code: number, reason: string } }[]} */
  const parts = [];
  for (let from = 0; ; ) {
    const sent = sql.slice(from);
    const res = await send(ep, sent, params);
    const err = res.ok ? null : readError(res.text, sent);
    if (err?.multi) {
      const semi = from + err.at;
      if (sql[semi] !== ";") throw new Error(`multi-statement error not at a ';': ${JSON.stringify(sql)} @${semi}`);
      parts.push({ from, to: semi });
      from = semi + 1;
      continue;
    }
    /** @type {(typeof parts)[number]} */
    const last = { from, to: sql.length };
    if (err) {
      last.error = { code: err.code, reason: err.reason };
      if (err.at !== undefined) Object.assign(last.error, { at: from + err.at, token: err.token });
    }
    parts.push(last);
    return parts;
  }
}

/** @typedef {{ rows?: string[], error?: number }} Run */

const version = (await send(reader, "SELECT version()")).text.trim();
const out = {
  _: [
    "How ClickHouse reads the texts of scripts/clickhouse-sql-corpus.mjs (generated by it: do not edit).",
    'Regenerate: eval "$(scripts/test-dbs.sh env)" && node scripts/clickhouse-sql-corpus.mjs',
    "statements[].parts: the statements the server reads ([from, to) offsets, to = the ';' that ends one);",
    "  error.at / error.token: where the server failed on the last one and the token it names (null: ';' or the end).",
    "statements[].rows: what an INSERT stored. names / literals: what the server decodes.",
    "autoLimit: the expected applyAutoLimit text (limit 3), with what the server returned for both texts.",
  ],
  server: version,
  /** @type {{ group: string, sql: string, parts: Awaited<ReturnType<typeof serverParts>>, rows?: string[] }[]} */
  statements: [],
  /** @type {{ quoted: string, name: string }[]} */
  names: [],
  /** @type {{ literal: string, hex: string }[]} */
  literals: [],
  /** @type {{ sql: string, rewritten: string, original: Run, result?: Run }[]} */
  autoLimit: [],
};

for (const [group, sql] of STATEMENTS) {
  out.statements.push({ group, sql, parts: await serverParts(reader, sql) });
}

const params = { session_id: session, session_timeout: "60" };
const setup = await send(writer, "CREATE TEMPORARY TABLE corpus_t (a String)", params);
if (!setup.ok) throw new Error(setup.text);
try {
  for (const [group, sql] of INSERTS) {
    await send(writer, "TRUNCATE TABLE corpus_t", params);
    const parts = await serverParts(writer, sql, params);
    const rows = JSON.parse((await send(writer, "SELECT groupArray(a) FROM corpus_t FORMAT JSONCompact", params)).text).data[0][0];
    out.statements.push({ group, sql, parts, rows });
  }
} finally {
  await send(writer, "DROP TEMPORARY TABLE IF EXISTS corpus_t", params);
}

for (const quoted of NAMES) {
  const res = await send(reader, `SELECT 1 AS ${quoted} FORMAT JSONCompact`);
  if (!res.ok) throw new Error(`${quoted}: ${res.text}`);
  out.names.push({ quoted, name: JSON.parse(res.text).meta[0].name });
}
for (const literal of LITERALS) {
  const res = await send(reader, `SELECT hex(${literal})`);
  if (!res.ok) throw new Error(`${literal}: ${res.text}`);
  out.literals.push({ literal, hex: res.text.trim() });
}

/** @param {string} sql @returns {Promise<Run>} */
const run = async (sql) => {
  const res = await send(reader, sql, { param_n: "4" });
  return res.ok ? { rows: res.text.split("\n").filter((l) => l !== "") } : { error: readError(res.text, sql).code };
};
for (const [sql, rewritten, totals] of AUTO_LIMIT) {
  const original = await run(sql);
  /** @type {(typeof out.autoLimit)[number]} */
  const entry = { sql, rewritten, original };
  if (rewritten !== sql) {
    entry.result = await run(rewritten);
    const accepted = (/** @type {Run} */ r) => r.error !== 62;
    if (accepted(original) && !accepted(entry.result)) throw new Error(`the server refuses ${JSON.stringify(rewritten)}`);
    const expected = original.rows && [...original.rows.slice(0, 3), ...(totals ? original.rows.slice(-1) : [])];
    if (expected && JSON.stringify(entry.result.rows) !== JSON.stringify(expected)) {
      throw new Error(`${JSON.stringify(rewritten)} is not the first rows of the original`);
    }
  }
  out.autoLimit.push(entry);
}

// ASCII only: the corpus holds invisible spaces (U+00A0, U+3000) that must stay visible in a diff.
const ascii = JSON.stringify(out, null, 2).replace(/[\u007f-\uffff]/g, (c) => `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`);
writeFileSync(OUT, `${ascii}\n`);
console.log(`wrote ${OUT.pathname}: ${out.statements.length} texts, ClickHouse ${version}`);
