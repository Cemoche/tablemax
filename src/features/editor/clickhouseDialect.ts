import { SQLDialect } from "@codemirror/lang-sql";
import { CLICKHOUSE_RESERVED } from "../../lib/sqlIdent";
import { splitStatements } from "./splitStatements";
import { isComment, tokenize, wordOf } from "./sqlLexer";

// ClickHouse for CodeMirror (highlighting and the keyword part of completion). What the
// language accepts, by the ClickHouse SQL reference ("Syntax"):
// - strings: single quotes only, with backslash escapes (`\'`, `\\`) and doubled quotes;
//   a double quote opens an IDENTIFIER, never a string (`doubleQuotedStrings` stays off);
// - identifiers: bare, "double quoted" or `backticked`, with the same backslash escapes;
// - comments: `-- …` (no space needed after the dashes), `# …` and `#! …` to the end of the
//   line, `/* … */`, which the server NESTS (`SELECT /* /* */ 1 */ 2` is 2); the CodeMirror
//   grammar cannot nest them, so the highlighting of a nested comment is approximate;
// - heredocs: `$$…$$` and `$tag$…$tag$` (tag case-sensitive, no escapes inside);
// - keywords are not reserved except where a clause would read them (see CLICKHOUSE_RESERVED).

export { CLICKHOUSE_RESERVED };

const words = (s: string) => s.trim().split(/\s+/).join(" ");

const KEYWORDS = words(`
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

/** The types of the spec's table 6.3 and the aliases ClickHouse accepts for them. */
const TYPES = words(`
  int8 int16 int32 int64 int128 int256 uint8 uint16 uint32 uint64 uint128 uint256
  float32 float64 bfloat16 decimal decimal32 decimal64 decimal128 decimal256 bool boolean
  string fixedstring date date32 datetime datetime64 time time64 uuid ipv4 ipv6 enum enum8
  enum16 array tuple map nested nullable lowcardinality json object variant dynamic
  aggregatefunction simpleaggregatefunction interval point ring polygon multipolygon
  linestring multilinestring nothing
  tinyint smallint int integer bigint unsigned signed byte tinytext mediumtext longtext text
  varchar char blob binary varbinary float double single
`);

/** Common functions, offered as built-ins. */
const FUNCTIONS = words(`
  count sum avg min max any anylast anyheavy argmin argmax uniq uniqexact uniqcombined uniqhll12
  quantile quantiles quantileexact quantiletiming median grouparray groupuniqarray groupconcat
  grouparraysample topk sumif countif avgif minif maxif uniqif if multiif coalesce ifnull
  nullif assumenotnull tonullable isnull isnotnull arrayjoin arraymap arrayfilter arrayexists
  arrayall arraysum arraysort arrayreverse arrayconcat arrayelement arraystringconcat length
  empty notempty has hasall hasany indexof range tuple tupleelement map mapkeys mapvalues
  todate todate32 todatetime todatetime64 toint8 toint16 toint32 toint64 touint8 touint16
  touint32 touint64 tofloat32 tofloat64 todecimal32 todecimal64 todecimal128 tostring
  tofixedstring touuid parsedatetimebesteffort tostartofminute tostartofhour tostartofday
  tostartofweek tostartofmonth tostartofquarter tostartofyear tostartofinterval toyear
  toquarter tomonth todayofweek todayofmonth tohour tominute tosecond tounixtimestamp
  fromunixtimestamp datediff datetrunc dateadd datesub formatdatetime now now64 today
  yesterday timezone totimezone lower upper lowerutf8 upperutf8 substring substringutf8 concat
  concatws trim trimleft trimright replaceone replaceall replaceregexpone replaceregexpall
  position positioncaseinsensitive like match extract extractall splitbychar splitbystring
  startswith endswith reverse repeat hex unhex base64encode base64decode md5 sha256
  siphash64 cityhash64 xxhash64 formatreadablesize formatreadablequantity formatreadabletimedelta
  round floor ceil abs sqrt exp log pow intdiv modulo greatest least rand rand64 generateuuidv4
  jsonextract jsonextractstring jsonextractint jsonextractfloat jsonextractbool jsonhas
  jsonlength visitparamextractstring currentdatabase currentuser version uptime hostname
  rownumberinblock rownumberinallblocks neighbor runningdifference sleep throwif
  row_number rank dense_rank lag lead first_value last_value
`);

export const ClickHouse: SQLDialect = SQLDialect.define({
  // `\'` and `\\` in strings and quoted identifiers.
  backslashEscapes: true,
  // `$$…$$` heredocs (tagged `$tag$…$tag$` ones are not known to the grammar: Task 11).
  doubleDollarQuotedStrings: true,
  hashComments: true,
  // ClickHouse starts a `--` comment without a space after the dashes.
  spaceAfterDashes: false,
  // "x" and `x` quote identifiers; a double quote never opens a string.
  identifierQuotes: '`"',
  doubleQuotedStrings: false,
  operatorChars: "*+-%<>!=&|^/:?~",
  // `{name:Type}` query parameters.
  specialVar: "",
  caseInsensitiveIdentifiers: false,
  keywords: KEYWORDS,
  types: TYPES,
  builtin: FUNCTIONS,
});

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
