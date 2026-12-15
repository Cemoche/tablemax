import { SQLDialect } from "@codemirror/lang-sql";
import { CLICKHOUSE_RESERVED } from "../../lib/sqlIdent";
import { splitStatements } from "./splitStatements";
import { type ClickHousePrev, isComment, readClickHouseToken, tokenize, wordOf } from "./sqlLexer";

// ClickHouse for CodeMirror (highlighting and the keyword part of completion). The strings,
// quoted names, comments, heredocs and numbers are read by `readClickHouseToken`, the scanner
// `tokenize` and the statement splitter use, so what is shown as a comment or a string is
// what the splitter skips (see the rules in `sqlLexer.ts`, checked against ClickHouse 25.8:
// `#` only before a space or `!`, `//` comments, nested block comments, backslash escapes in
// `"…"` and `` `…` `` names, `x'…'` / `b'…'`, `$tag$…$tag$` heredocs never inside a word, the
// sign of an exponent). Keywords, operators and brackets are lang-sql's.
// - keywords are not reserved except where a clause would read them (see CLICKHOUSE_RESERVED).

export { CLICKHOUSE_RESERVED };

const words = (s: string) => s.trim().split(/\s+/);

/** Keywords, case-insensitive (offered upper-cased). */
export const CLICKHOUSE_KEYWORDS = words(`
  add after alias all alter and anti any array as asc asof async attach basic between both by
  case cast check clear cluster codec collate column columns comment commit constraint create
  cross cube current database databases default delete deny describe detach dictionary
  disk distinct distributed drop else empty end engine ephemeral except exchange exists explain
  expression extract false fetch final first following for format from full function global
  grant group grouping having hierarchical id if ignore ilike in index inf infile inject inner
  insert interpolate intersect interval into is join key kill lambda last layout lazy leading
  left level lifetime like limit live local materialized merge modify move mutation nan natural
  no not null nulls offset on optimize option or order outer outfile over overlay partition
  populate preceding prewhere primary projection query quota range refresh regexp rename
  replace replica replicated respect restrict revoke right role rollup row rows sample select
  semi sends set settings show shutdown source start stop sync synonyms system table tables
  temporary test then ties timeout to top totals trailing transaction tree trim truncate ttl
  type unbounded undrop union unfreeze update use user using uuid values varying view volume
  watch week when where window with without
`);

/**
 * The types of the spec's table 6.3, spelled as the server lists them (`system.data_type_families`
 * of 25.8: most names are case-sensitive), then the SQL aliases it accepts in any case.
 */
export const CLICKHOUSE_TYPES = words(`
  Int8 Int16 Int32 Int64 Int128 Int256 UInt8 UInt16 UInt32 UInt64 UInt128 UInt256
  Float32 Float64 BFloat16 Decimal Decimal32 Decimal64 Decimal128 Decimal256 Bool
  String FixedString Date Date32 DateTime DateTime64 Time Time64 UUID IPv4 IPv6 Enum Enum8
  Enum16 Array Tuple Map Nested Nullable LowCardinality JSON Object Variant Dynamic
  AggregateFunction SimpleAggregateFunction Point Ring Polygon MultiPolygon
  LineString MultiLineString Nothing
  TINYINT SMALLINT INT INTEGER BIGINT UNSIGNED SIGNED BYTE TINYTEXT MEDIUMTEXT LONGTEXT TEXT
  VARCHAR CHAR BLOB BINARY VARBINARY FLOAT DOUBLE SINGLE
`);

/** Common functions, spelled as the server lists them (`system.functions` of 25.8: case-sensitive). */
export const CLICKHOUSE_FUNCTIONS = words(`
  count sum avg min max any anyLast anyHeavy argMin argMax uniq uniqExact uniqCombined uniqHLL12
  quantile quantiles quantileExact quantileTiming median groupArray groupUniqArray groupConcat
  groupArraySample topK sumIf countIf avgIf minIf maxIf uniqIf if multiIf coalesce ifNull
  nullIf assumeNotNull toNullable isNull isNotNull arrayJoin arrayMap arrayFilter arrayExists
  arrayAll arraySum arraySort arrayReverse arrayConcat arrayElement arrayStringConcat length
  empty notEmpty has hasAll hasAny indexOf range tuple tupleElement map mapKeys mapValues
  toDate toDate32 toDateTime toDateTime64 toInt8 toInt16 toInt32 toInt64 toUInt8 toUInt16
  toUInt32 toUInt64 toFloat32 toFloat64 toDecimal32 toDecimal64 toDecimal128 toString
  toFixedString toUUID parseDateTimeBestEffort toStartOfMinute toStartOfHour toStartOfDay
  toStartOfWeek toStartOfMonth toStartOfQuarter toStartOfYear toStartOfInterval toYear
  toQuarter toMonth toDayOfWeek toDayOfMonth toHour toMinute toSecond toUnixTimestamp
  fromUnixTimestamp dateDiff dateTrunc dateAdd dateSub formatDateTime now now64 today
  yesterday timezone toTimezone lower upper lowerUTF8 upperUTF8 substring substringUTF8 concat
  concatWithSeparator trim trimLeft trimRight replaceOne replaceAll replaceRegexpOne
  replaceRegexpAll position positionCaseInsensitive like match extract extractAll splitByChar
  splitByString startsWith endsWith reverse repeat hex unhex base64Encode base64Decode MD5
  SHA256 sipHash64 cityHash64 xxHash64 formatReadableSize formatReadableQuantity
  formatReadableTimeDelta round floor ceil abs sqrt exp log pow intDiv modulo greatest least
  rand rand64 generateUUIDv4 JSONExtract JSONExtractString JSONExtractInt JSONExtractFloat
  JSONExtractBool JSONHas JSONLength visitParamExtractString currentDatabase currentUser
  version uptime hostName rowNumberInBlock rowNumberInAllBlocks neighbor runningDifference
  sleep throwIf row_number rank dense_rank lag lead first_value last_value
`);

const lower = (list: string[]) => list.map((w) => w.toLowerCase()).join(" ");

const LangSqlClickHouse = SQLDialect.define({
  // `\'` and `\\` in strings (the quoted names are read below).
  backslashEscapes: true,
  doubleDollarQuotedStrings: true,
  // `#` starts a comment only before a space or `!`: read below.
  hashComments: false,
  slashComments: true,
  // ClickHouse starts a `--` comment without a space after the dashes.
  spaceAfterDashes: false,
  // "x" and `x` quote identifiers; a double quote never opens a string.
  identifierQuotes: '`"',
  doubleQuotedStrings: false,
  operatorChars: "*+-%<>!=&|^/:?~",
  // `{name:Type}` query parameters are braces, a name, a colon and a type.
  specialVar: "",
  caseInsensitiveIdentifiers: false,
  // The word lists are looked up lower-cased.
  keywords: lower(CLICKHOUSE_KEYWORDS),
  types: lower(CLICKHOUSE_TYPES),
  builtin: lower(CLICKHOUSE_FUNCTIONS),
});

/** The bits of `@lezer/lr` used below (not a direct dependency: reached through the parser). */
interface LezerInput {
  next: number;
  peek(offset: number): number;
  acceptToken(term: number, endOffset?: number): void;
}
interface LezerTokenizer {
  token(input: LezerInput, stack: unknown): void;
}
interface LezerParser {
  tokenizers?: readonly unknown[];
  nodeSet: { types: readonly { id: number; name: string }[] };
}

const OPERATOR_CHARS = "*+-%<>!=&|^/:?~";

/**
 * What came before a token, as `readClickHouseToken` needs it for `.` and digits: a word,
 * number, quoted name, `)` or `]` makes a `.` a dot, and a dot makes digits an integer. It
 * looks back over spaces and tabs only, 16 characters at most (lezer tracks 25 characters
 * behind a token); when unsure it answers "other": a full number, which never starts a `--`
 * comment the server would not see (`x.5e--1` reads a comment where `(.5e--1` does not).
 */
function prevOf(input: LezerInput): ClickHousePrev {
  let k = -1;
  let c = input.peek(k);
  while ((c === 32 || c === 9) && k > -16) c = input.peek(--k);
  if (c < 0) return k === -1 ? "start" : "other";
  const ch = String.fromCharCode(c);
  if (/[A-Za-z0-9_`")\]]/.test(ch)) return "operand";
  if (ch === "." && !/[0-9]/.test(String.fromCharCode(Math.max(0, input.peek(k - 1))))) return "dot";
  return "other";
}

/**
 * `dialect` with ClickHouse's own reading of strings, quoted names, comments, heredocs and
 * numbers: lang-sql's tokenizer is kept for keywords, operators and brackets. Without the
 * parser shape this needs (a later lang-sql or lezer), `dialect` comes back unchanged and
 * the tests of `clickhouseCorpus.test.ts` fail.
 */
function withClickHouseTokens(dialect: SQLDialect): SQLDialect {
  const parser = dialect.language.parser as unknown as LezerParser;
  const original = parser.tokenizers?.find(
    (t): t is LezerTokenizer => typeof t === "object" && t !== null && Object.prototype.hasOwnProperty.call(t, "token"),
  );
  const term = (name: string) => parser.nodeSet.types.find((t) => t.name === name)?.id;
  const ids = {
    lineComment: term("LineComment"),
    blockComment: term("BlockComment"),
    string: term("String"),
    qident: term("QuotedIdentifier"),
    number: term("Number"),
    identifier: term("Identifier"),
    operator: term("Operator"),
    dot: term("."),
  };
  if (!original || Object.values(ids).some((id) => id === undefined)) return dialect;
  const id = ids as Record<keyof typeof ids, number>;
  const Tokenizer = (original as object).constructor as new (token: LezerTokenizer["token"]) => object;
  const tokenizer = new Tokenizer((input, stack) => {
    const c = input.next;
    // Whitespace and the end: lang-sql's.
    if (c < 0 || c === 32 || c === 9 || c === 10 || c === 13) return original.token(input, stack);
    const at = (k: number) => {
      const x = input.peek(k);
      return x < 0 ? "" : String.fromCharCode(x);
    };
    const r = readClickHouseToken(at, prevOf(input));
    if (!r) return original.token(input, stack);
    switch (r.kind) {
      case "lineComment":
        return input.acceptToken(id.lineComment, r.len);
      case "blockComment":
        return input.acceptToken(id.blockComment, r.len);
      case "string":
        return input.acceptToken(id.string, r.len);
      case "qident":
        return input.acceptToken(id.qident, r.len);
      case "number":
        return input.acceptToken(id.number, r.len);
      case "word": {
        // lang-sql reads `[A-Za-z][A-Za-z0-9_]*` and looks the word up; ours when it would
        // read otherwise: a `$` in it, a leading `_`, `$` or digit, a quote right after (`b"…"`).
        let plain = /[A-Za-z]/.test(at(0)) && !"'\"`".includes(at(r.len) || "-");
        for (let k = 1; k < r.len && plain; k++) plain = /[A-Za-z0-9_]/.test(at(k));
        return plain ? original.token(input, stack) : input.acceptToken(id.identifier, r.len);
      }
      default: {
        if (at(0) === ".") return input.acceptToken(id.dot, 1);
        // An operator run stops where a comment starts (`=--x` is `=` and a comment).
        let k = 0;
        while (at(k) !== "" && OPERATOR_CHARS.includes(at(k)) && !["--", "//", "/*"].includes(at(k) + at(k + 1))) k++;
        return k > 0 ? input.acceptToken(id.operator, k) : original.token(input, stack);
      }
    }
  });
  type Config = Parameters<SQLDialect["configureLanguage"]>[0];
  return dialect.configureLanguage({ tokenizers: [{ from: original, to: tokenizer }] } as unknown as Config);
}

export const ClickHouse: SQLDialect = withClickHouseTokens(LangSqlClickHouse);

/**
 * Text sql-formatter would damage, so Format Document leaves it alone: the data of an
 * `INSERT … FORMAT <name>` (rows, tabs, commas), an `INSERT … VALUES` (not shown to come back
 * byte-identical) and a block comment holding another one (it comes back as invalid SQL).
 */
export function clickHouseUnformattable(sql: string): boolean {
  const tokens = tokenize(sql, "clickHouse");
  const nested = tokens.some(
    (t) => t.kind === "blockComment" && sql.slice(t.from + 2, Math.max(t.from + 2, t.to - 2)).includes("/*"),
  );
  if (nested) return true;
  return splitStatements(sql, "clickHouse").some((s) => {
    const code = tokenize(s.text, "clickHouse").filter((t) => !isComment(t));
    if (wordOf(s.text, code[0]) !== "INSERT") return false;
    return code.some((t) => ["FORMAT", "VALUES"].includes(wordOf(s.text, t)));
  });
}
