//! Safe mode for ClickHouse: whether one statement only reads, and where its output
//! `FORMAT` clause is or would go ([`clickhouse_output`]).
//!
//! # What is classified
//!
//! One statement, as the SQL editor sends it over HTTP (the server refuses a second one:
//! "Multi-statements are not allowed"). It may start with comments (and, for a query,
//! with `(`) and end with comments and `;`.
//!
//! # The rule
//!
//! Nothing asks the server "would this only read?" without running it, and the grammar
//! is too large to parse here, so the rule is a strict one over tokens. A text is a
//! `Read` only when, under **every** reading of [`READINGS`]:
//!
//! 1. it reads to its end ([`lex`]): every string, quoted name, comment and heredoc
//!    closed, and nothing in it this reader is not sure about (listed below);
//! 2. only `;` follows the first `;`; parentheses balance, at most [`MAX_DEPTH`] deep;
//! 3. it is `SELECT …` or `WITH …` (possibly after opening parentheses), `SHOW …`,
//!    `DESCRIBE …` / `DESC …`, `EXISTS …`, or `EXPLAIN [AST | SYNTAX | QUERY TREE | PLAN
//!    | PIPELINE | ESTIMATE] [option = value, …]` of a `SELECT` / `WITH` query;
//! 4. nothing in it, at any depth:
//!    - is the word `INSERT`, `INTO` (`INTO OUTFILE`; `WITH … INSERT INTO` is an
//!      `INSERT` for 25.8), `INFILE` or `OUTFILE`, or `PARALLEL WITH`;
//!    - is an `EXPLAIN` other than the statement's first word: `(EXPLAIN …)` in a
//!      query is the `viewExplain` table function, which `readonly = 1` refuses (25.8);
//!    - sets a setting outside [`HARMLESS_SETTINGS`] (see Settings);
//!    - calls a table function that is not in [`LOCAL_TABLE_FUNCTIONS`] (see Table
//!      functions);
//!    - calls a scalar function listed in [`side_effects`] (`file`, `hasColumnInTable`,
//!      `catboostEvaluate`, `generateSerialID`), directly or through `APPLY f` /
//!      `APPLY(f)` (25.8 calls `f` on every column there);
//!    - calls a query parameter (`{f:Identifier}(…)`: the name comes with the request).
//!
//! Everything else is a `Write`: `USE`, `SET`, `KILL`, `SYSTEM`, `OPTIMIZE`, `CHECK`,
//! `WATCH`, every DDL and DCL statement, `EXPLAIN` of anything but a query (also
//! `EXPLAIN AST INSERT …`, which only prints a tree), `EXPLAIN TABLE OVERRIDE` (its object
//! is a table function that connects to MySQL or PostgreSQL) and `EXPLAIN CURRENT
//! TRANSACTION`. Being wrong in that direction costs a confirmation on a protected
//! connection; being wrong in the other one sends a write, or a request to another
//! system, without one.
//!
//! # The readings
//!
//! Verified on ClickHouse 25.8 over HTTP (the reviews of plan tasks 3 and 10, issue
//! #356): block comments nest (`SELECT /* /* */ 1 */ 2` returns 2); `$tag$…$tag$` and
//! `$$…$$` are strings (tag `[A-Za-z0-9_]*`, case-sensitive, no escape; an unclosed one
//! is a name). Other versions, and other readers of the same text, may read these
//! differently, so each is read both ways and the strictest answer wins:
//!
//! - comments nested (25.8), and ending at the first `*/`;
//! - heredocs as strings (25.8), and `$` as punctuation (their content is then code).
//!
//! Read the same way by every reading, as 25.8 does: `'…'`, `` `…` `` and `"…"` take
//! backslash escapes and doubled quotes; `--` and `//` need no space and end at a line
//! feed only; `#` starts a comment only before a space or `!`; `{name:Type}` is one query
//! parameter whose type may hold strings and parentheses (a `}` in a string does not end
//! it), and is only a parameter outside quotes (`` `{p1:String}` `` is a name).
//!
//! # The invariant of the lexer
//!
//! For every text, [`lex`] under the first reading either reads exactly what the server
//! reads (code, comments, strings and quoted names at the same bytes, the same words),
//! or stops (the text is then a `Write`), or the server refuses the text (a lexical
//! error: nothing of it runs). The tests hold a port of the server's own lexer
//! (`clickhouse/server_lexer.rs`, from ClickHouse's `src/Parsers/Lexer.cpp`, branch
//! 25.8) and check the invariant on generated texts
//! (`clickhouse_lexer_agrees_with_the_servers`) and on the corpus shared with the
//! frontend (`tests/fixtures/clickhouse-lexer-cases.json`).
//! A token class the server has and this reader does not is a stop, never a guess.
//!
//! # Where this reader is stricter than the server (on purpose)
//!
//! Each of these is a `Write` ("25.8" is what the test server answered):
//!
//! - a character that is not ASCII outside a string, a quoted name or a comment. 25.8
//!   reads U+00A0 as a space, `‘…’` as a string and `“…”` as a name, and refuses `é`;
//! - a control character other than tab, LF, CR, VT and FF outside strings and
//!   comments, a CR not followed by LF inside a `--`, `//` or `#` comment (25.8: the
//!   comment goes on; a reader that ends it there sees code), a NUL anywhere;
//! - a number glued to a letter or `_` (`1into`, `1e5x`: 25.8 reads one name), an
//!   exponent without digits (`1e--5`: 25.8 reads the number `1e-`, then `-5`);
//! - a heredoc that is not closed (25.8: a name, `SELECT 1 AS $a$` works), `\` outside
//!   a string (also the `\G` delimiter), `#` that is not a comment;
//! - a `SETTINGS` clause that names a quoted or compound setting.
//!
//! # Table functions
//!
//! `readonly = 2` does not stop them, and `readonly = 1` stops only the ones that need
//! `CREATE TEMPORARY TABLE` (verified on 25.8: `cluster(…)` runs, and `DESCRIBE
//! url('http://…')` makes the server connect out to infer the structure). A query that
//! calls `url`, `remote`, `s3`, `mysql`, `file`… makes the *server* connect to another
//! system or read its own files: one unconfirmed "read" would be enough for a request
//! to an internal address or for copying data out. So a table function is a `Write`
//! unless it is in [`LOCAL_TABLE_FUNCTIONS`]: the functions of `system.table_functions`
//! on 25.8.33 (`SELECT name, allow_readonly FROM system.table_functions`) that a
//! `readonly = 1` user may call and that only compute or read this server's own tables
//! (documentation: "Table Functions" reference). A call is a name before a `(`
//! ([`call_is_allowed`]):
//!
//! - a name of [`OTHER_TABLE_FUNCTIONS`] (every other function of that list, and older
//!   or newer ones from the documentation) is a `Write` **anywhere**: in `FROM` and
//!   `JOIN`, in a subquery, in `IN (SELECT …)`, in a CTE, after the `ELSE` of
//!   `viewIfPermitted`, in `DESCRIBE`. Only `format` is not looked for outside a table
//!   position, because it is also the scalar `format('{}', x)`;
//! - **any** name that is not in [`LOCAL_TABLE_FUNCTIONS`] in a table position is a
//!   `Write`: a table function this list does not know (a newer server's) fails closed.
//!   A table position is the place after `FROM` (not the end of `a IS [NOT] DISTINCT
//!   FROM` after an operand, of `WITH FILL FROM` in an `ORDER BY` of the same level, nor
//!   `EXTRACT(… FROM …)`: `SELECT 1 AS distinct FROM f()` is one, #624), after `JOIN`
//!   (`ARRAY JOIN` too, and `IN`: 25.8 refuses a table function there, a newer server
//!   might not, so `x IN tuple(1, 2)` and `ARRAY JOIN range(3)` cost a confirmation),
//!   right inside parentheses opened in a table position (`FROM (f(1))`, but not the
//!   list of `IN (…)`), after a `,` of a `FROM` list (also inside such parentheses),
//!   after `DESCRIBE` / `DESC` [`TABLE`], after the `ELSE` of `viewIfPermitted(…)` (also
//!   a `CASE … ELSE` at that level: closed), for the whole qualified name.
//!
//! Dictionaries are reads: `dictGet…` and `joinGet` read objects whose source their
//! owner chose (`CREATE DICTIONARY`), like a table with a `URL` or `MySQL` engine; the
//! query cannot choose where the server connects. The `dictionary(…)` table function is
//! a `Write` like every table function outside the list (`readonly = 1` refuses it).
//!
//! # Settings
//!
//! The editor sends a read with `readonly = 2` for a user who may write (spec, K5),
//! which lets a `SETTINGS` clause change any setting but `readonly`. Some settings widen
//! what a query does (`stream_like_engine_allow_direct_select = 1` makes a `SELECT`
//! consume Kafka or RabbitMQ messages; the `allow_…` family, `query_cache_share_…`,
//! parallel replicas reach other servers), so: a `SETTINGS` clause is a read only when
//! every name it sets is in [`HARMLESS_SETTINGS`] (limits, threads, timeouts, join and
//! read-order choices, `DESCRIBE` columns: the same rows or fewer, or an error), written
//! unquoted, each set to a number, a string, `true`, `false`, `NULL` or `DEFAULT`; a
//! `max_…` limit only to a number of at least 1 (#624: `0` lifts it, `DEFAULT` may, and
//! the other literals may convert to 0). Any other name (unknown, quoted, compound) is a
//! `Write`. A large limit still raises the one a profile set, within the profile's
//! constraints: more work for the server, never another kind of work. `SHOW [CHANGED] SETTINGS LIKE
//! '…'` is a statement, not a clause, and a `SETTINGS` followed by a clause word (`FROM`,
//! `AS`…) is a column (`SELECT Settings FROM system.processes`).
//!
//! # Limits
//!
//! - A text longer than [`MAX_READ_BYTES`] is a `Write` without being read (#624): the
//!   classifier runs on the async runtime.
//! - User-defined functions (SQL and executable) are reads, as for the other engines
//!   ([`side_effects`]): an executable UDF runs a program on the server.
//! - Tables whose engine reaches outside (`URL`, `S3`, `MySQL`…; dictionaries with such
//!   a source) are read like any table. A `SELECT` from a `Kafka`, `RabbitMQ`, `NATS` or
//!   `FileLog` table consumes messages when a profile sets
//!   `stream_like_engine_allow_direct_select`: classification cannot see a table's
//!   engine.
//! - The table position is found from words, not from a parse: an unknown function
//!   called where this reader does not see a table position (`FROM a JOIN b ON …, f()` is
//!   one it sees; a construct newer than 25.8 may not be) is caught only when it is in
//!   [`OTHER_TABLE_FUNCTIONS`].
//! - `tests/clickhouse_safety_fuzz.rs` checks every `Read` against a real 25.8 server
//!   (a user with `readonly = 1`); what that user lets through on its own (`cluster`,
//!   `DESCRIBE url(…)`, `KILL`, `USE`, the listed scalar functions) is checked here only.

use super::StatementClass;
use super::side_effects;
use crate::driver::Dialect;

#[cfg(test)]
mod server_lexer;

/// Where a statement's output format comes from (see [`clickhouse_output`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputClause {
    /// The statement writes its own `FORMAT` clause (or is an `INSERT … FORMAT`, an
    /// `EXPLAIN AST`, ends with a comma, or cannot be read to its end): leave it as it is.
    Own,
    /// No `FORMAT` clause: one may be written at byte `at` (a character boundary), just
    /// after the last token that is not a `;`, on a line of its own (a `--` comment may
    /// follow).
    Append { at: usize },
}

/// One way of reading the text (see the module docs).
#[derive(Debug, Clone, Copy)]
struct Reading {
    /// `/* /* */ */` is one comment (25.8); otherwise a comment ends at the first `*/`.
    nested_comments: bool,
    /// `$tag$…$tag$` is a string (25.8); otherwise `$` is punctuation.
    heredocs: bool,
}

/// Every reading a text must be a read under. The first is ClickHouse 25.8's.
const READINGS: [Reading; 4] = [
    Reading {
        nested_comments: true,
        heredocs: true,
    },
    Reading {
        nested_comments: false,
        heredocs: true,
    },
    Reading {
        nested_comments: true,
        heredocs: false,
    },
    Reading {
        nested_comments: false,
        heredocs: false,
    },
];

/// Deepest nesting of parentheses a read may have (25.8's default `max_parser_depth` is
/// 1000; nobody writes 256 by hand).
const MAX_DEPTH: usize = 256;

/// Longest text read as a possible read (#624): the classifier runs on the async runtime,
/// once per statement before a batch and once more when it is sent, and reads a text four
/// ways; a debug build took 1.3 s for a 5 MiB `SELECT` and 4 to 10 s for adversarial
/// shapes. A longer statement is a `Write` (a confirmation on a protected connection),
/// never read. A quarter of a MiB is far beyond a statement typed or pasted by hand.
pub const MAX_READ_BYTES: usize = 256 * 1024;

/// Longest quoted name kept as a possible function or setting name.
const MAX_NAME_BYTES: usize = 128;

/// Table functions that only compute rows or read this server's own tables, and that a
/// `readonly = 1` user may call (`allow_readonly = 1` in `system.table_functions` on
/// 25.8.33): `view` and `viewIfPermitted` hold a query that is checked like the rest of
/// the text, `merge` reads the local tables whose names match. Not here although
/// `allow_readonly = 1`: `cluster` and `clusterAllReplicas` (they query other servers),
/// `fuzzJSON` and `fuzzQuery` (not needed; closed). Compared without case.
pub const LOCAL_TABLE_FUNCTIONS: &[&str] = &[
    "generateRandom",
    "generateSeries",
    "generate_series",
    "merge",
    "mergeTreeIndex",
    "mergeTreeProjection",
    "null",
    "numbers",
    "numbers_mt",
    "values",
    "view",
    "viewIfPermitted",
];

/// Every other table function: those of 25.8.33 (`SELECT name FROM
/// system.table_functions`) minus [`LOCAL_TABLE_FUNCTIONS`] and `format` (a scalar too:
/// see the module docs), and the ones the documentation names for other versions
/// (`paimon…`, `meilisearch`, `icebergCluster`). A call of one of these anywhere is a
/// `Write`. Compared without case.
pub const OTHER_TABLE_FUNCTIONS: &[&str] = &[
    // Other servers and remote storage.
    "arrowFlight",
    "azureBlobStorage",
    "azureBlobStorageCluster",
    "cluster",
    "clusterAllReplicas",
    "cosn",
    "deltaLake",
    "deltaLakeAzure",
    "deltaLakeCluster",
    "deltaLakeLocal",
    "deltaLakeS3",
    "gcs",
    "hdfs",
    "hdfsCluster",
    "hive",
    "hudi",
    "hudiCluster",
    "iceberg",
    "icebergAzure",
    "icebergAzureCluster",
    "icebergCluster",
    "icebergHDFS",
    "icebergHDFSCluster",
    "icebergLocal",
    "icebergS3",
    "icebergS3Cluster",
    "jdbc",
    "meilisearch",
    "mongodb",
    "mysql",
    "odbc",
    "oss",
    "paimon",
    "paimonAzure",
    "paimonHDFS",
    "paimonLocal",
    "paimonS3",
    "postgresql",
    "prometheusQuery",
    "prometheusQueryRange",
    "redis",
    "remote",
    "remoteSecure",
    "s3",
    "s3Cluster",
    "sqlite",
    "url",
    "urlCluster",
    "ytsaurus",
    // The server's files and programs, the data of an INSERT.
    "executable",
    "file",
    "fileCluster",
    "input",
    // Not allowed to a `readonly = 1` user (closed; local as far as the documentation
    // says, but a read never needs them).
    "dictionary",
    "fuzzJSON",
    "fuzzQuery",
    "loop",
    "timeSeriesData",
    "timeSeriesMetrics",
    "timeSeriesSelector",
    "timeSeriesTags",
    "viewExplain",
    "zeros",
    "zeros_mt",
];

/// Settings a `SETTINGS` clause of a read may set: they bound, tune or describe a query
/// without letting it do anything more (limits and what happens at a limit, threads,
/// timeouts, sizes of the parsed query, index use, join and read-order choices, `FINAL`
/// on every table, `DESCRIBE` columns, the comment in `system.query_log`). Each exists on
/// 25.8.33 (`tests/clickhouse_safety_fuzz.rs` checks it). Compared exactly, as written.
pub const HARMLESS_SETTINGS: &[&str] = &[
    "describe_compact_output",
    "describe_include_subcolumns",
    "describe_include_virtual_columns",
    "distinct_overflow_mode",
    "do_not_merge_across_partitions_select_final",
    "enable_analyzer",
    "final",
    "force_index_by_date",
    "force_primary_key",
    "group_by_overflow_mode",
    "join_algorithm",
    "join_overflow_mode",
    "join_use_nulls",
    "limit",
    "log_comment",
    "max_ast_depth",
    "max_ast_elements",
    "max_block_size",
    "max_bytes_in_distinct",
    "max_bytes_in_join",
    "max_bytes_in_set",
    "max_bytes_to_read",
    "max_bytes_to_read_leaf",
    "max_bytes_to_sort",
    "max_bytes_to_transfer",
    "max_columns_to_read",
    "max_execution_time",
    "max_expanded_ast_elements",
    "max_final_threads",
    "max_memory_usage",
    "max_partitions_to_read",
    "max_query_size",
    "max_result_bytes",
    "max_result_rows",
    "max_rows_in_distinct",
    "max_rows_in_join",
    "max_rows_in_set",
    "max_rows_to_group_by",
    "max_rows_to_read",
    "max_rows_to_read_leaf",
    "max_rows_to_sort",
    "max_rows_to_transfer",
    "max_subquery_depth",
    "max_temporary_columns",
    "max_temporary_non_const_columns",
    "max_threads",
    "offset",
    "optimize_aggregation_in_order",
    "optimize_move_to_prewhere",
    "optimize_read_in_order",
    "optimize_use_projections",
    "read_overflow_mode",
    "read_overflow_mode_leaf",
    "result_overflow_mode",
    "set_overflow_mode",
    "sort_overflow_mode",
    "timeout_overflow_mode",
    "transfer_overflow_mode",
    "use_skip_indexes",
];

/// The options `EXPLAIN` takes before its query on 25.8.33 (the union over its kinds:
/// the server names them in its "Unknown setting … for EXPLAIN" error). None is a server
/// setting; another name is a `Write` (a version could read it as one). Compared exactly.
const EXPLAIN_OPTIONS: &[&str] = &[
    "actions",
    "compact",
    "description",
    "distributed",
    "dump_ast",
    "dump_passes",
    "dump_tree",
    "graph",
    "header",
    "indexes",
    "json",
    "keep_logical_steps",
    "oneline",
    "optimize",
    "passes",
    "projections",
    "query_tree_passes",
    "run_passes",
    "run_query_tree_passes",
    "sorting",
];

/// Words after which a `SETTINGS` is a name (a column) rather than a clause, unless an
/// `=` follows them (`SETTINGS limit = 5`).
const CLAUSE_WORDS: &[&str] = &[
    "ALL",
    "AND",
    "ANTI",
    "ANY",
    "ARRAY",
    "AS",
    "ASC",
    "ASCENDING",
    "ASOF",
    "BETWEEN",
    "COLLATE",
    "CROSS",
    "DESC",
    "DESCENDING",
    "ELSE",
    "END",
    "EXCEPT",
    "FILTER",
    "FINAL",
    "FORMAT",
    "FROM",
    "FULL",
    "GLOBAL",
    "GROUP",
    "HAVING",
    "ILIKE",
    "IN",
    "INNER",
    "INTERSECT",
    "IS",
    "JOIN",
    "LEFT",
    "LIKE",
    "LIMIT",
    "NOT",
    "NULLS",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OUTER",
    "OVER",
    "PASTE",
    "PREWHERE",
    "QUALIFY",
    "RIGHT",
    "SAMPLE",
    "SEMI",
    "SETTINGS",
    "THEN",
    "UNION",
    "USING",
    "WHEN",
    "WHERE",
    "WINDOW",
    "WITH",
];

/// Words that end the table list of a `FROM` at their depth (a `,` after them is not
/// followed by a table). Not `ON` / `USING`: a `,` after a join condition starts another
/// table.
const END_OF_FROM_LIST: &[&str] = &[
    "ARRAY",
    "EXCEPT",
    "FORMAT",
    "GROUP",
    "HAVING",
    "INTERSECT",
    "LIMIT",
    "OFFSET",
    "ORDER",
    "PREWHERE",
    "QUALIFY",
    "SELECT",
    "SETTINGS",
    "UNION",
    "WHERE",
    "WINDOW",
];

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    /// A bare word, as written (keyword or name).
    Word(String),
    /// `` `…` `` or `"…"`: a name, never a keyword; its text when short enough to be a
    /// function name (escapes left as written: a listed name has none).
    Name(Option<String>),
    /// `'…'` or a heredoc.
    Str,
    /// A number.
    Num,
    /// A query parameter `{name:Type}` (built from the tokens by [`params`]).
    Param,
    Open,
    Close,
    Semi,
    /// Any other character the server takes outside a string: an operator or a
    /// separator.
    Punct(u8),
}

#[derive(Debug, Clone, PartialEq)]
struct Tok {
    kind: Kind,
    /// Byte range of the token in the text.
    start: usize,
    end: usize,
}

/// The tokens of a text under one reading.
struct Lexed {
    toks: Vec<Tok>,
    /// False when the lexer stopped at something it cannot read (`toks` then holds what
    /// came before it).
    complete: bool,
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Index just past the `quote` closing a string or a quoted name whose content starts at
/// `i`: backslash escapes and doubled quotes. `None` when not closed.
fn skip_quoted(b: &[u8], mut i: usize, quote: u8, work: &mut u64) -> Option<usize> {
    while i < b.len() {
        *work += 1;
        match b[i] {
            b'\\' => i += 2,
            c if c == quote => {
                if b.get(i + 1) == Some(&quote) {
                    i += 2;
                } else {
                    return Some(i + 1);
                }
            }
            _ => i += 1,
        }
    }
    None
}

/// Index just past a `--`, `//` or `#` comment whose content starts at `i` (to a line feed);
/// `None` for a CR that no LF follows (see the module docs).
fn skip_line_comment(b: &[u8], mut i: usize, work: &mut u64) -> Option<usize> {
    while i < b.len() && b[i] != b'\n' {
        *work += 1;
        if b[i] == b'\r' && b.get(i + 1) != Some(&b'\n') {
            return None;
        }
        i += 1;
    }
    Some(i)
}

/// Index just past a block comment whose `/*` is at `i`; `None` when not closed.
fn skip_block_comment(b: &[u8], i: usize, nested: bool, work: &mut u64) -> Option<usize> {
    // The same scan as 25.8's lexer: pairs are taken left to right, so `/*/` opens a
    // comment and `*/*` closes one.
    let mut depth = 1usize;
    let mut j = i + 2;
    while j + 2 <= b.len() {
        *work += 1;
        match (b[j], b[j + 1]) {
            (b'/', b'*') if nested => {
                depth += 1;
                j += 2;
            }
            (b'*', b'/') => {
                depth -= 1;
                j += 2;
                if depth == 0 {
                    return Some(j);
                }
            }
            _ => j += 1,
        }
    }
    None
}

/// Index just past a number starting at `i`, read as 25.8's lexer reads it: a digit, or
/// the `.` of `.5` (see [`lex`]); `after_dot`: the token before is a `.` (`t.1.1`: 25.8
/// reads integers only there). `None` where 25.8 reads something this reader does not
/// follow: a letter or `_` glued to the number (25.8: one name, two tokens or an error),
/// an exponent without digits (`1e--5`: the number `1e-`), a hex or binary number with
/// a fraction (`0x1.8p1`).
fn skip_number(b: &[u8], mut i: usize, after_dot: bool, work: &mut u64) -> Option<usize> {
    let n = b.len();
    let digit = |c: u8, hex: bool| {
        if hex {
            c.is_ascii_hexdigit()
        } else {
            c.is_ascii_digit()
        }
    };
    // A block of digits; `_` only between two digits (25.8's `isNumberSeparator`).
    let block = |mut i: usize, hex: bool, work: &mut u64| {
        let mut start = true;
        while i < n
            && (digit(b[i], hex)
                || (b[i] == b'_' && !start && b.get(i + 1).is_some_and(|&c| digit(c, hex))))
        {
            *work += 1;
            i += 1;
            start = false;
        }
        i
    };
    let exponent = |i: usize, work: &mut u64| {
        if !matches!(b.get(i), Some(b'e' | b'E')) {
            return Some(i);
        }
        let sign = usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
        b.get(i + 1 + sign)
            .is_some_and(u8::is_ascii_digit)
            .then(|| block(i + 1 + sign, false, work))
    };
    let prefix = b.get(i + 1).map(u8::to_ascii_lowercase);
    if b[i] == b'.' {
        i = exponent(block(i + 1, false, work), work)?;
    } else if after_dot {
        i = block(i, false, work);
    } else if b[i] == b'0'
        && prefix == Some(b'x')
        && b.get(i + 2).is_some_and(u8::is_ascii_hexdigit)
    {
        i = block(i + 2, true, work);
        if b.get(i) == Some(&b'.') {
            return None;
        }
    } else if b[i] == b'0' && prefix == Some(b'b') && matches!(b.get(i + 2), Some(b'0' | b'1')) {
        // 25.8 takes decimal digits after `0b`.
        i = block(i + 2, false, work);
        if b.get(i) == Some(&b'.') {
            return None;
        }
    } else {
        i = block(i, false, work);
        if b.get(i) == Some(&b'.') {
            i = block(i + 1, false, work);
        }
        i = exponent(i, work)?;
    }
    if b.get(i).copied().is_some_and(is_word_byte) {
        return None;
    }
    Some(i)
}

/// The text's tokens under `reading`, comments dropped (see the module docs for what
/// stops it). `work` counts the steps: about one per byte looked at.
fn lex(text: &str, reading: Reading, work: &mut u64) -> Lexed {
    let b = text.as_bytes();
    let n = b.len();
    let mut toks = Vec::new();
    let mut i = 0;
    macro_rules! stop {
        () => {
            return Lexed {
                toks,
                complete: false,
            }
        };
    }
    while i < n {
        *work += 1;
        let c = b[i];
        let next = b.get(i + 1).copied();
        let start = i;
        let kind = match c {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => {
                i += 1;
                continue;
            }
            // `--` and `//` (25.8's lexer: `case '/'`) run to the end of the line.
            b'-' | b'/' if next == Some(c) => {
                match skip_line_comment(b, i + 2, work) {
                    Some(end) => i = end,
                    None => stop!(),
                }
                continue;
            }
            b'#' if matches!(next, Some(b' ' | b'!')) => {
                match skip_line_comment(b, i + 2, work) {
                    Some(end) => i = end,
                    None => stop!(),
                }
                continue;
            }
            b'/' if next == Some(b'*') => {
                match skip_block_comment(b, i, reading.nested_comments, work) {
                    Some(end) => i = end,
                    None => stop!(),
                }
                continue;
            }
            b'\'' => {
                let Some(end) = skip_quoted(b, i + 1, b'\'', work) else {
                    stop!()
                };
                i = end;
                Kind::Str
            }
            b'"' | b'`' => {
                let Some(end) = skip_quoted(b, i + 1, c, work) else {
                    stop!()
                };
                i = end;
                let content = &text[start + 1..end - 1];
                // A backslash may hide any name (the server takes `\l` for `l`): such
                // a name, or a long one, is not compared ([`call_is_allowed`]).
                let plain = content.len() <= MAX_NAME_BYTES && !content.contains('\\');
                Kind::Name(plain.then(|| content.to_string()))
            }
            b'$' if reading.heredocs => {
                let mut j = i + 1;
                while j < n && is_word_byte(b[j]) {
                    *work += 1;
                    j += 1;
                }
                if j < n && b[j] == b'$' {
                    // `$tag$`: a heredoc, closed by the same delimiter (a linear search).
                    let delim = &text[i..=j];
                    match text[j + 1..].find(delim) {
                        Some(k) => {
                            *work += (k + delim.len()) as u64;
                            i = j + 1 + k + delim.len();
                            Kind::Str
                        }
                        None => {
                            *work += (n - j) as u64;
                            stop!()
                        }
                    }
                } else if j == i + 1 {
                    i += 1;
                    Kind::Punct(b'$')
                } else {
                    // A name that starts with `$` (`$x`, `$1`), `$` included after.
                    while j < n && (is_word_byte(b[j]) || b[j] == b'$') {
                        *work += 1;
                        j += 1;
                    }
                    i = j;
                    Kind::Word(text[start..i].to_string())
                }
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                while i < n && (is_word_byte(b[i]) || (b[i] == b'$' && reading.heredocs)) {
                    *work += 1;
                    i += 1;
                }
                Kind::Word(text[start..i].to_string())
            }
            c if c.is_ascii_digit() => {
                let after_dot = toks.last().map(|t: &Tok| &t.kind) == Some(&Kind::Punct(b'.'));
                let Some(end) = skip_number(b, i, after_dot, work) else {
                    stop!()
                };
                i = end;
                Kind::Num
            }
            // 25.8: a `.` is a dot after an operand or before anything but a digit, and
            // starts a number (`.5`, `(.5)`, a text's first byte) otherwise.
            b'.' if i == 0
                || (next.is_some_and(|c| c.is_ascii_digit())
                    && !matches!(
                        toks.last().map(|t: &Tok| &t.kind),
                        Some(
                            Kind::Word(_)
                                | Kind::Name(_)
                                | Kind::Num
                                | Kind::Close
                                | Kind::Punct(b']')
                        )
                    )) =>
            {
                let Some(end) = skip_number(b, i, false, work) else {
                    stop!()
                };
                i = end;
                Kind::Num
            }
            b'(' => {
                i += 1;
                Kind::Open
            }
            b')' => {
                i += 1;
                Kind::Close
            }
            b';' => {
                i += 1;
                Kind::Semi
            }
            b',' | b'.' | b'=' | b'<' | b'>' | b'!' | b'+' | b'-' | b'*' | b'/' | b'%' | b'&'
            | b'|' | b'^' | b'~' | b':' | b'?' | b'[' | b']' | b'{' | b'}' | b'@' | b'$' => {
                i += 1;
                Kind::Punct(c)
            }
            // Not ASCII, a control character, `\`, a `#` that is not a comment.
            _ => stop!(),
        };
        toks.push(Tok {
            kind,
            start,
            end: i,
        });
    }
    Lexed {
        toks,
        complete: true,
    }
}

/// `toks` with every query parameter `{name:Type}` made one [`Kind::Param`]: a `{`, a
/// name, a `:`, then tokens to the `}` outside the type's parentheses (strings are
/// already tokens: a `}` in one does not end it). Anything else is left as it is.
fn params(toks: Vec<Tok>, work: &mut u64) -> Vec<Tok> {
    if !toks.iter().any(|t| t.kind == Kind::Punct(b'{')) {
        return toks;
    }
    let mut out = Vec::with_capacity(toks.len());
    let mut i = 0;
    while i < toks.len() {
        *work += 1;
        let opens = toks[i].kind == Kind::Punct(b'{')
            && matches!(
                toks.get(i + 1).map(|t| &t.kind),
                Some(Kind::Word(_) | Kind::Name(_))
            )
            && toks.get(i + 2).map(|t| &t.kind) == Some(&Kind::Punct(b':'));
        if opens {
            let mut depth = 0usize;
            let mut close = None;
            // Stops at the next `{`, so every token is looked at a bounded number of
            // times.
            for (j, t) in toks.iter().enumerate().skip(i + 3) {
                *work += 1;
                match t.kind {
                    Kind::Open => depth += 1,
                    Kind::Close if depth == 0 => break,
                    Kind::Close => depth -= 1,
                    Kind::Punct(b'}') if depth == 0 => {
                        close = Some(j);
                        break;
                    }
                    Kind::Semi | Kind::Punct(b'{') => break,
                    _ => {}
                }
            }
            if let Some(close) = close.filter(|&c| c > i + 3) {
                out.push(Tok {
                    kind: Kind::Param,
                    start: toks[i].start,
                    end: toks[close].end,
                });
                i = close + 1;
                continue;
            }
        }
        out.push(toks[i].clone());
        i += 1;
    }
    out
}

fn word(t: Option<&Tok>) -> Option<&str> {
    match t.map(|t| &t.kind) {
        Some(Kind::Word(w)) => Some(w),
        _ => None,
    }
}

fn is_word(t: Option<&Tok>, words: &[&str]) -> bool {
    word(t).is_some_and(|w| words.iter().any(|k| w.eq_ignore_ascii_case(k)))
}

/// The name a token gives a call or a setting: a bare word, or a short quoted name.
fn name_of(t: Option<&Tok>) -> Option<&str> {
    match t.map(|t| &t.kind) {
        Some(Kind::Word(w)) => Some(w),
        Some(Kind::Name(n)) => n.as_deref(),
        _ => None,
    }
}

fn is_name(t: Option<&Tok>) -> bool {
    matches!(t.map(|t| &t.kind), Some(Kind::Word(_) | Kind::Name(_)))
}

fn listed(names: &[&str], name: &str) -> bool {
    names.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// What a level of parentheses holds, for the table positions.
#[derive(Clone, Copy)]
struct Frame {
    /// A query (the statement itself, a subquery): a `FROM` here is followed by tables.
    /// False in a call's arguments (`EXTRACT(YEAR FROM d)`).
    query: bool,
    /// Inside the table list of a `FROM` (a `,` here is followed by a table).
    from_list: bool,
    /// The arguments of `viewIfPermitted(SELECT … ELSE f(…))`: a table follows `ELSE`.
    view_if_permitted: bool,
    /// Parentheses opened in a table position (`FROM (f(1))`): a name called right after
    /// the `(` is in a table position too.
    table: bool,
    /// After `ORDER BY` at this level (until a word of [`END_OF_FROM_LIST`]): the only
    /// place where `WITH FILL FROM` is not followed by a table.
    order_by: bool,
}

/// Words that cannot end the operand before `IS [NOT] DISTINCT FROM` (a keyword there
/// makes `is` and `distinct` names: `SELECT a AS is distinct FROM f()`).
const NOT_AN_OPERAND: &[&str] = &["BY", "CASE", "DISTINCT", "INTERVAL", "SELECT", "TOP"];

/// Whether `t` may end an operand: a literal, a name that is not a keyword, a closing
/// parenthesis or bracket, a query parameter.
fn ends_operand(t: Option<&Tok>) -> bool {
    match t.map(|t| &t.kind) {
        Some(
            Kind::Num | Kind::Str | Kind::Name(_) | Kind::Param | Kind::Close | Kind::Punct(b']'),
        ) => true,
        Some(Kind::Word(w)) => !listed(CLAUSE_WORDS, w) && !listed(NOT_AN_OPERAND, w),
        _ => false,
    }
}

/// Whether the `FROM` at `toks[i]` ends an operator rather than starting a table list:
/// `a IS [NOT] DISTINCT FROM b` after an operand, `ORDER BY a WITH FILL FROM b` after an
/// `ORDER BY` of the same level. Any other `FROM` (`SELECT 1 AS distinct FROM f()`, `SELECT
/// with fill FROM f()`) is followed by tables (#624).
fn from_is_operator(toks: &[Tok], i: usize, frame: Frame) -> bool {
    let at = |k: usize| i.checked_sub(k).and_then(|p| toks.get(p));
    if is_word(at(1), &["DISTINCT"]) {
        let is = if is_word(at(2), &["IS"]) {
            2
        } else if is_word(at(2), &["NOT"]) && is_word(at(3), &["IS"]) {
            3
        } else {
            return false;
        };
        return ends_operand(at(is + 1));
    }
    is_word(at(1), &["FILL"]) && is_word(at(2), &["WITH"]) && frame.order_by
}

/// True when the name ending at `toks[k]` (with its qualifiers before it) is where a
/// table goes ([`call_is_allowed`]).
fn table_position(toks: &[Tok], k: usize, frame: Frame) -> bool {
    // The whole qualified name: `a.b.f(` is in a table position when `a` is.
    let mut s = k;
    while s >= 2 && toks[s - 1].kind == Kind::Punct(b'.') && is_name(toks.get(s - 2)) {
        s -= 2;
    }
    let Some(prev) = s.checked_sub(1).map(|p| &toks[p]) else {
        return false;
    };
    let before = s.checked_sub(2).map(|p| &toks[p]);
    match &prev.kind {
        Kind::Word(w) if w.eq_ignore_ascii_case("FROM") => {
            frame.query && !from_is_operator(toks, s - 1, frame)
        }
        // `ARRAY JOIN f()` and `x IN f()`: 25.8 refuses a table function there, a newer
        // server might not (#624).
        Kind::Word(w) if w.eq_ignore_ascii_case("JOIN") || w.eq_ignore_ascii_case("IN") => true,
        Kind::Open => frame.table,
        Kind::Word(w) if w.eq_ignore_ascii_case("DESCRIBE") || w.eq_ignore_ascii_case("DESC") => {
            true
        }
        Kind::Word(w) if w.eq_ignore_ascii_case("TABLE") => is_word(before, &["DESCRIBE", "DESC"]),
        Kind::Word(w) if w.eq_ignore_ascii_case("ELSE") => frame.view_if_permitted,
        Kind::Punct(b',') => frame.from_list,
        _ => false,
    }
}

/// Whether the call whose `(` is `toks[i]` may be part of a read (see Table functions in
/// the module docs): not a listed scalar function, not a table function outside
/// [`LOCAL_TABLE_FUNCTIONS`] (anywhere for the known ones, in a table position for any).
fn call_is_allowed(toks: &[Tok], i: usize, frame: Frame) -> bool {
    let k = i - 1;
    let table = table_position(toks, k, frame);
    match name_of(toks.get(k)) {
        // A quoted name too long to be a known function: unknown.
        // A quoted name with an escape or too long to compare: closed.
        None => false,
        Some(name) => {
            !side_effects::is_listed(Dialect::ClickHouse, name)
                && !listed(OTHER_TABLE_FUNCTIONS, name)
                && (!table || listed(LOCAL_TABLE_FUNCTIONS, name))
        }
    }
}

/// A literal a setting or an `EXPLAIN` option may be set to, starting at `toks[j]`:
/// the index after it.
fn literal_at(toks: &[Tok], j: usize) -> Option<usize> {
    match toks.get(j).map(|t| &t.kind) {
        Some(Kind::Num | Kind::Str) => Some(j + 1),
        Some(Kind::Word(w))
            if ["TRUE", "FALSE", "NULL", "DEFAULT"]
                .iter()
                .any(|k| w.eq_ignore_ascii_case(k)) =>
        {
            Some(j + 1)
        }
        Some(Kind::Punct(b'-' | b'+')) if toks.get(j + 1).map(|t| &t.kind) == Some(&Kind::Num) => {
            Some(j + 2)
        }
        _ => None,
    }
}

/// A value a `max_…` setting of a read may be set to, starting at `toks[j]`: a number of
/// at least 1, possibly after a `+` (the index after it). `0` lifts the limit (unlimited),
/// `DEFAULT` may too (the default of `max_memory_usage` is 0), and a string, a boolean, a
/// fraction or a negative number may convert to 0 (#624). A large number still raises a
/// limit as far as the profile's constraints allow (see Settings in the module docs).
fn limit_at(sql: &str, toks: &[Tok], j: usize) -> Option<usize> {
    let j = j + usize::from(toks.get(j).map(|t| &t.kind) == Some(&Kind::Punct(b'+')));
    let t = toks.get(j).filter(|t| t.kind == Kind::Num)?;
    let digits: String = sql[t.start..t.end].chars().filter(|&c| c != '_').collect();
    let lower = digits.to_ascii_lowercase();
    let at_least_one = if let Some(hex) = lower.strip_prefix("0x") {
        hex.bytes().any(|c| c != b'0')
    } else if let Some(bin) = lower.strip_prefix("0b") {
        bin.bytes().any(|c| c != b'0')
    } else {
        lower.parse::<f64>().is_ok_and(|v| v >= 1.0)
    };
    at_least_one.then_some(j + 1)
}

/// Whether the `SETTINGS` at `toks[i]` may be part of a read (see Settings in the module
/// docs).
fn settings_allowed(sql: &str, toks: &[Tok], i: usize) -> bool {
    let next = toks.get(i + 1);
    let pair_follows = is_name(next)
        && matches!(
            toks.get(i + 2).map(|t| &t.kind),
            Some(Kind::Punct(b'=' | b'.'))
        );
    if i > 0 && is_word(toks.get(i - 1), &["SHOW", "CHANGED"]) {
        // `SHOW [CHANGED] SETTINGS LIKE '…'`.
        return !pair_follows;
    }
    match next.map(|t| &t.kind) {
        // A name: `Settings`, `Settings['x']`, `settings.1`, `(SELECT Settings)`.
        None | Some(Kind::Semi | Kind::Close | Kind::Open | Kind::Punct(_)) => return true,
        Some(Kind::Word(w)) if !pair_follows && listed(CLAUSE_WORDS, w) => return true,
        _ => {}
    }
    // A clause: `name = literal` pairs, every name harmless and written bare.
    let mut j = i + 1;
    loop {
        let harmless = matches!(word(toks.get(j)), Some(w) if HARMLESS_SETTINGS.contains(&w));
        if !harmless || toks.get(j + 1).map(|t| &t.kind) != Some(&Kind::Punct(b'=')) {
            return false;
        }
        let after = if word(toks.get(j)).is_some_and(|w| w.starts_with("max_")) {
            limit_at(sql, toks, j + 2)
        } else {
            literal_at(toks, j + 2)
        };
        let Some(after) = after else {
            return false;
        };
        if toks.get(after).map(|t| &t.kind) != Some(&Kind::Punct(b',')) {
            return true;
        }
        j = after + 1;
    }
}

/// What follows `EXPLAIN`: a kind, options, then a query (see the module docs).
fn explain_is_read(rest: &[Tok]) -> bool {
    let kind_words = match rest.first() {
        Some(_) if is_word(rest.first(), &["QUERY"]) && is_word(rest.get(1), &["TREE"]) => 2,
        Some(_)
            if is_word(
                rest.first(),
                &["AST", "SYNTAX", "PLAN", "PIPELINE", "ESTIMATE"],
            ) =>
        {
            1
        }
        _ => 0,
    };
    let mut j = kind_words;
    // `option = literal`, every option one of [`EXPLAIN_OPTIONS`] (none is a setting).
    if word(rest.get(j)).is_some() && rest.get(j + 1).map(|t| &t.kind) == Some(&Kind::Punct(b'=')) {
        loop {
            let known = matches!(word(rest.get(j)), Some(w) if EXPLAIN_OPTIONS.contains(&w));
            if !known || rest.get(j + 1).map(|t| &t.kind) != Some(&Kind::Punct(b'=')) {
                return false;
            }
            let Some(after) = literal_at(rest, j + 2) else {
                return false;
            };
            j = after;
            if rest.get(j).map(|t| &t.kind) != Some(&Kind::Punct(b',')) {
                break;
            }
            j += 1;
        }
    }
    let query = &rest[j.min(rest.len())..];
    let lead = query.iter().take_while(|t| t.kind == Kind::Open).count();
    is_word(query.get(lead), &["SELECT", "WITH"])
}

/// Whether one reading's tokens are a read (rules 2 to 4 of the module docs).
fn is_read(sql: &str, toks: &[Tok], work: &mut u64) -> bool {
    let end = toks
        .iter()
        .position(|t| t.kind == Kind::Semi)
        .unwrap_or(toks.len());
    if toks[end..].iter().any(|t| t.kind != Kind::Semi) {
        return false;
    }
    let body = &toks[..end];
    let lead = body.iter().take_while(|t| t.kind == Kind::Open).count();
    let first = body.get(lead);
    let statement = if is_word(first, &["SELECT", "WITH"]) {
        true
    } else if lead > 0 {
        false
    } else if is_word(first, &["SHOW", "DESCRIBE", "DESC", "EXISTS"]) {
        true
    } else if is_word(first, &["EXPLAIN"]) {
        explain_is_read(&body[1..])
    } else {
        false
    };
    if !statement {
        return false;
    }
    let mut stack = vec![Frame {
        query: true,
        from_list: false,
        view_if_permitted: false,
        table: false,
        order_by: false,
    }];
    for (i, t) in body.iter().enumerate() {
        *work += 1;
        let frame = *stack.last().expect("the statement's frame");
        match &t.kind {
            Kind::Open => {
                let call = i > 0 && is_name(body.get(i - 1));
                if call && !call_is_allowed(body, i, frame) {
                    return false;
                }
                // `{f:Identifier}(…)`: a function whose name only the server knows.
                if i > 0 && body[i - 1].kind == Kind::Param {
                    return false;
                }
                if stack.len() > MAX_DEPTH {
                    return false;
                }
                let subquery = is_word(body.get(i + 1), &["SELECT", "WITH"]);
                // `FROM (f(1))`, `FROM (t, f(1))`: tables inside (`call` is true there too:
                // `FROM` is a word). Not `x IN (f(1), 2)`, a list of values. A real call's
                // `(` follows a name, never a table position.
                let table = !subquery
                    && !is_word(body.get(i.wrapping_sub(1)), &["IN"])
                    && table_position(body, i, frame);
                stack.push(Frame {
                    query: subquery || !call,
                    from_list: table,
                    view_if_permitted: call && is_word(body.get(i - 1), &["viewIfPermitted"]),
                    table,
                    order_by: false,
                });
            }
            Kind::Close => {
                if stack.len() == 1 {
                    return false;
                }
                stack.pop();
            }
            Kind::Word(w) => {
                let w = w.to_ascii_uppercase();
                match w.as_str() {
                    "INSERT" | "INTO" | "INFILE" | "OUTFILE" => return false,
                    "PARALLEL" if is_word(body.get(i + 1), &["WITH"]) => return false,
                    "EXPLAIN" if i > 0 => return false,
                    "SETTINGS" if !settings_allowed(sql, body, i) => return false,
                    "APPLY" => {
                        let f = if body.get(i + 1).map(|t| &t.kind) == Some(&Kind::Open) {
                            i + 2
                        } else {
                            i + 1
                        };
                        let unreadable = body.get(f).map(|t| &t.kind) == Some(&Kind::Name(None));
                        if unreadable
                            || name_of(body.get(f))
                                .is_some_and(|f| side_effects::is_listed(Dialect::ClickHouse, f))
                        {
                            return false;
                        }
                    }
                    _ => {}
                }
                let top = stack.last_mut().expect("the statement's frame");
                if w == "FROM" && top.query && !from_is_operator(body, i, *top) {
                    top.from_list = true;
                } else if w == "JOIN" {
                    top.from_list = !is_word(body.get(i.wrapping_sub(1)), &["ARRAY"]);
                } else if END_OF_FROM_LIST.contains(&w.as_str()) {
                    top.from_list = false;
                }
                if END_OF_FROM_LIST.contains(&w.as_str()) {
                    top.order_by = false;
                }
                if w == "BY" && is_word(body.get(i.wrapping_sub(1)), &["ORDER"]) {
                    top.order_by = true;
                }
            }
            _ => {}
        }
    }
    stack.len() == 1
}

fn classify_counting(sql: &str, work: &mut u64) -> StatementClass {
    // A NUL byte never belongs in a statement, not even in a string.
    if sql.contains('\0') {
        return StatementClass::Write;
    }
    for reading in READINGS {
        let lexed = lex(sql, reading, work);
        if !lexed.complete || !is_read(sql, &params(lexed.toks, work), work) {
            return StatementClass::Write;
        }
    }
    StatementClass::Read
}

/// The class of one ClickHouse statement (see the module docs): `Read` only when it is
/// certain. A text over [`MAX_READ_BYTES`] is a `Write` without being read.
pub(super) fn classify(sql: &str) -> StatementClass {
    if sql.len() > MAX_READ_BYTES {
        return StatementClass::Write;
    }
    classify_counting(sql, &mut 0)
}

fn output_counting(sql: &str, work: &mut u64) -> OutputClause {
    if sql.contains('\0') {
        return OutputClause::Own;
    }
    let lexed = lex(sql, READINGS[0], work);
    let toks = params(lexed.toks, work);
    // `EXPLAIN AST` takes a FORMAT written after it for the explained query's (25.8): its
    // output comes in the server's default format whatever is written.
    if is_word(toks.first(), &["EXPLAIN"]) && is_word(toks.get(1), &["AST"]) {
        return OutputClause::Own;
    }
    // After an INSERT's format name everything is data: its tokens so far are enough.
    let insert = is_word(toks.first(), &["INSERT"]);
    let mut depth = 0usize;
    for (k, t) in toks.iter().enumerate() {
        *work += 1;
        match &t.kind {
            Kind::Open => depth += 1,
            Kind::Close => depth = depth.saturating_sub(1),
            Kind::Word(w) if depth == 0 && w.eq_ignore_ascii_case("FORMAT") => {
                // `FORMAT name`, then the end, `SETTINGS` or `PARALLEL WITH` (25.8: the
                // only things a format name may be followed by). `SELECT 1 AS format`,
                // `SELECT format FROM t`, `format(…)` are not the clause.
                let clause = is_name(toks.get(k + 1))
                    && (insert
                        || match toks.get(k + 2) {
                            None => true,
                            Some(t) => {
                                t.kind == Kind::Semi || is_word(Some(t), &["SETTINGS", "PARALLEL"])
                            }
                        });
                if clause {
                    return OutputClause::Own;
                }
            }
            _ => {}
        }
    }
    if !lexed.complete {
        return OutputClause::Own;
    }
    match toks.iter().rposition(|t| t.kind != Kind::Semi) {
        // A trailing comma (`SELECT 1,`, which 25.8 runs): a FORMAT written after it
        // would be read as one more column, `FORMAT AS TabSeparatedWithNamesAndTypes`.
        Some(last) if toks[last].kind == Kind::Punct(b',') => OutputClause::Own,
        Some(last) => OutputClause::Append { at: toks[last].end },
        None => OutputClause::Own,
    }
}

/// Where the output format of a ClickHouse statement comes from: [`OutputClause::Own`]
/// when it writes a `FORMAT` clause at depth 0 (outside strings, names, comments and
/// parentheses; also an `INSERT … FORMAT`) and for `EXPLAIN AST` (25.8 gives a `FORMAT`
/// after it to the explained query: none can be added), else [`OutputClause::Append`] with the byte
/// after its last token that is not a `;`, where the driver may write
/// `\nFORMAT TabSeparatedWithNamesAndTypes` (spec §6.2, for a `readonly = 1` user). Read
/// as ClickHouse 25.8 reads it; a text that cannot be read to its end, is empty, or ends
/// with a comma (the added clause would be read as one more column) is `Own` (nothing is
/// added to it). Meant for statements [`classify`] calls a read: the
/// driver must never append to a write.
pub fn clickhouse_output(sql: &str) -> OutputClause {
    output_counting(sql, &mut 0)
}

/// The statements that leave the settings and the identity of the server session as they
/// were (#643): queries, `SHOW` / `DESCRIBE` / `EXISTS` / `EXPLAIN`, DML, DDL of tables
/// and databases (see [`changes_session`] for `CREATE` / `ALTER` / `ATTACH` of access
/// entities), `USE` (the current database: names resolve elsewhere, nothing reads more),
/// `KILL`, `SYSTEM`, `CHECK`, `WATCH`, `BACKUP`, `RESTORE`. Not here: `SET` (settings,
/// `SET ROLE`), `EXECUTE AS` (another user), `GRANT` / `REVOKE` (a role carries a settings
/// profile), transactions, and every statement not named. Compared without case.
const KEEPS_SESSION: &[&str] = &[
    "ALTER", "ATTACH", "BACKUP", "CHECK", "CREATE", "DELETE", "DESC", "DESCRIBE", "DETACH", "DROP",
    "EXCHANGE", "EXISTS", "EXPLAIN", "INSERT", "KILL", "OPTIMIZE", "RENAME", "RESTORE", "SELECT",
    "SHOW", "SYSTEM", "TRUNCATE", "UNDROP", "UPDATE", "USE", "WATCH", "WITH",
];

/// Words that make a `CREATE`, `ALTER` or `ATTACH` one of an access entity or of a
/// setting (`ALTER USER … SETTINGS`, `CREATE SETTINGS PROFILE`, `ALTER TABLE … MODIFY
/// SETTING`, `CREATE ROLE`…): looked for among its first [`ENTITY_WORDS`] words.
const ACCESS_WORDS: &[&str] = &[
    "POLICY", "PROFILE", "QUOTA", "ROLE", "SETTING", "SETTINGS", "USER",
];

/// How many words of a `CREATE`, `ALTER` or `ATTACH` are looked at for [`ACCESS_WORDS`].
const ENTITY_WORDS: usize = 8;

/// How much of a statement [`changes_session`] reads: the first words are enough, and a
/// statement whose first word is not in this prefix changes the session.
const SESSION_PREFIX_BYTES: usize = 4096;

/// Whether `sql` may change what later statements of the server session do (#643): `true`
/// unless, under every reading of [`READINGS`], its first word (after opening parentheses)
/// is in [`KEEPS_SESSION`], and a `CREATE`, `ALTER` or `ATTACH` names none of
/// [`ACCESS_WORDS`] among its first words. Fails closed: a text whose first word cannot be
/// read (a NUL, a long or unclosed leading comment, a character this reader stops at) is
/// `true`. Only the first [`SESSION_PREFIX_BYTES`] are read.
pub fn changes_session(sql: &str) -> bool {
    if sql.contains('\0') {
        return true;
    }
    let mut end = sql.len().min(SESSION_PREFIX_BYTES);
    while !sql.is_char_boundary(end) {
        end -= 1;
    }
    let prefix = &sql[..end];
    READINGS.iter().any(|&reading| {
        let toks = lex(prefix, reading, &mut 0).toks;
        let lead = toks.iter().take_while(|t| t.kind == Kind::Open).count();
        let first = toks.get(lead);
        // A word cut by the prefix is not one of the list's, or is followed by more.
        let whole = first.is_some_and(|t| t.end < prefix.len() || end == sql.len());
        if !whole || !is_word(first, KEEPS_SESSION) {
            return true;
        }
        is_word(first, &["CREATE", "ALTER", "ATTACH"])
            && toks[lead..]
                .iter()
                .take(ENTITY_WORDS)
                .any(|t| is_word(Some(t), ACCESS_WORDS))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use StatementClass::{Read, Write};

    fn check(cases: &[&str], want: StatementClass) {
        for sql in cases {
            assert_eq!(classify(sql), want, "{sql:?}");
        }
    }

    /// The plan's cases (Task 4), with what each reading must agree on.
    #[test]
    fn clickhouse_lexing_every_way() {
        check(
            &[
                "SELECT 'it\\'s; DROP TABLE t'",
                "SELECT 'it''s; DROP TABLE t'",
                "SELECT 'a\\\\'",
                "SELECT 'a\\\\' -- '; DROP TABLE t",
                "SELECT `a\\`b; DROP TABLE t` FROM t",
                "SELECT `a``b; DROP` FROM t",
                "SELECT \"a\\\"b; DROP\" FROM t",
                "SELECT 1 # comment with ; DROP TABLE t",
                "SELECT 1 #! comment with ; DROP TABLE t",
                "SELECT 1 --; DROP TABLE t",
                "SELECT 1 --x\r\n",
                "SELECT 1 // comment with ; DROP TABLE t",
                "SELECT 1 // it's\n, 2",
                "SELECT 1 //x\r\n",
                "SELECT 1 /* // */ , 2",
                "SELECT 1 // /* \n, 2",
                "SELECT '//' FROM t",
                "SELECT 1 /* ; DROP TABLE t */",
                "SELECT /* /* nested */ */ 1",
                "SELECT $x$hello$x$",
                "SELECT $$hello$$",
                "SELECT $1$ x $1$",
                "SELECT 1 AS a$b",
                "SELECT 1 AS $x",
                "SELECT {p:UInt8}",
                "SELECT { p : String }",
                "SELECT {p:Enum8('}' = 1)}",
                "SELECT {p:Enum8('--' = 1)} FROM t",
                "SELECT {p:Enum8('$$' = 1)}",
                "SELECT {p:Tuple(into UInt8)}",
                "SELECT {p:DateTime64(3, 'UTC')} AS d",
                "SELECT `{p1:String}` FROM t",
                "SELECT '‘é’ \u{a0}' /* é */ -- é",
                "SELECT 0x1F, 0b101, 1_000, 1.5e-3, 2E10, .5, t.1 FROM t",
                "SELECT 1\x0b\x0cFROM t",
            ],
            Read,
        );
        check(
            &[
                // Read as code by one reading.
                "SELECT /* /* nested */ ; DROP TABLE t */ 1",
                "SELECT 1 /* /* nested */ INTO OUTFILE 'f' */",
                "SELECT $x$ ; DROP TABLE t $x$",
                "SELECT $$ INSERT INTO t VALUES (1) $$",
                "SELECT $x$ INTO OUTFILE 'f' $x$",
                // What 25.8 reads differently, or refuses.
                "SELECT 1 #comment",
                "SELECT 1 #",
                "SELECT 1 --x\r; DROP TABLE t",
                "SELECT 1 # x\rINSERT INTO t VALUES (1)",
                "SELECT 1 // x\r; DROP TABLE t",
                // A quote in a `//` comment opens no string (#356, second pass).
                "SELECT 1 // it's\nFROM url('http://169.254.169.254/', 'CSV', 'a String') -- '",
                "SELECT 1 // '\n, file('a') -- '",
                "SELECT 1 // `\nINTO OUTFILE 'f' -- `",
                "SELECT 1 // $$\n; DROP TABLE t -- $$",
                "SELECT 1 // /*\n; DROP TABLE t -- */",
                "SELECT 1 // x\n; DROP TABLE t",
                "SELECT 1 \u{2215}\u{2215} x",
                "SELECT 1 \\G",
                "SELECT 1e--5",
                "SELECT 1e-- '\n, file('a') -- '",
                "SELECT 1 \u{2212}\u{2212} '\n, file('a') -- '",
                "SELECT \u{feff}1",
                "SELECT x'4' '",
                "SELECT 1\u{a0}FROM t",
                "SELECT \u{2018}x\u{2019}",
                "SELECT \u{201c}x\u{201d}",
                "SELECT pr\u{e9}nom FROM t",
                "SELECT 1into",
                "SELECT 1e5x",
                "SELECT 0x1g",
                "SELECT 1 \\",
                "SELECT \x01 1",
                "SELECT 1\0",
                // Not closed.
                "SELECT 'unterminated",
                "SELECT 'a\\'",
                "SELECT `a",
                "SELECT \"a\\\"",
                "SELECT 1 /* unterminated",
                "SELECT 1 /* /* */",
                "SELECT $a$ unterminated",
                "SELECT $a$ x $A$",
            ],
            Write,
        );
    }

    /// The plan's output cases, and the shapes the driver writes after.
    #[test]
    fn clickhouse_output_clause() {
        use OutputClause::{Append, Own};
        let cases: &[(&str, OutputClause)] = &[
            ("SELECT 1", Append { at: 8 }),
            ("SELECT 1;", Append { at: 8 }),
            ("SELECT 1 ;  \n", Append { at: 8 }),
            ("SELECT 1;; -- done", Append { at: 8 }),
            ("SELECT 1 -- note", Append { at: 8 }),
            ("SELECT 1 /* note */", Append { at: 8 }),
            ("SELECT 1 # note", Append { at: 8 }),
            ("SELECT 1 // note", Append { at: 8 }),
            ("SELECT 1 // FORMAT JSON", Append { at: 8 }),
            ("SELECT 1 FORMAT JSON", Own),
            ("SELECT 1 format JSON;", Own),
            ("SELECT 1 FORMAT `JSON`", Own),
            ("SELECT 1 FORMAT JSON SETTINGS max_threads = 1", Own),
            ("SELECT 1 SETTINGS max_threads = 1 FORMAT JSON", Own),
            ("(SELECT 1) FORMAT CSV", Own),
            ("SELECT 'FORMAT'", Append { at: 15 }),
            ("SELECT (SELECT 1 FORMAT JSON)", Append { at: 29 }),
            ("SELECT 1 AS format", Append { at: 18 }),
            ("SELECT format FROM t", Append { at: 20 }),
            ("SELECT format('{}', 1)", Append { at: 22 }),
            ("SELECT 1 AS format FORMAT JSON", Own),
            ("SELECT x FROM t WHERE format = 1", Append { at: 32 }),
            ("SELECT /* FORMAT JSON */ 1", Append { at: 26 }),
            ("SELECT 1 -- FORMAT JSON", Append { at: 8 }),
            ("SELECT `FORMAT JSON`", Append { at: 20 }),
            ("SELECT $$FORMAT JSON$$", Append { at: 22 }),
            ("SELECT 1 SETTINGS max_threads = 1", Append { at: 33 }),
            ("SELECT 1 UNION ALL SELECT 2", Append { at: 27 }),
            ("SELECT * FROM (SELECT 1)", Append { at: 24 }),
            ("SELECT {p:UInt8}", Append { at: 16 }),
            ("INSERT INTO t FORMAT CSV 1,'x", Own),
            ("EXPLAIN AST SELECT 1", Own),
            ("EXPLAIN AST graph = 0 SELECT 1 FORMAT JSON", Own),
            ("EXPLAIN SELECT 1", Append { at: 16 }),
            ("EXPLAIN SYNTAX SELECT 1;", Append { at: 23 }),
            ("INSERT INTO t FORMAT TabSeparated", Own),
            ("SELECT 'unterminated", Own),
            ("", Own),
            (" ; ", Own),
            ("SELECT 1\0", Own),
            // A trailing comma: an appended FORMAT would be one more column.
            ("SELECT 'a',", Own),
            ("SELECT 'a',# ", Own),
            ("SELECT {p:UInt8},# ", Own),
            ("WITH 1 AS x SELECT x,//", Own),
            ("SELECT 1, ; ", Own),
            ("SELECT (1, 2)", Append { at: 13 }),
            ("SELECT *", Append { at: 8 }),
        ];
        for (sql, want) in cases {
            assert_eq!(clickhouse_output(sql), *want, "{sql:?}");
        }
        // The byte is a character boundary, also after a name that is not ASCII.
        let sql = "SELECT `\u{e9}t\u{e9}`, '\u{1f600}' -- \u{e9}";
        let OutputClause::Append { at } = clickhouse_output(sql) else {
            panic!("{sql:?}");
        };
        assert!(sql.is_char_boundary(at));
        assert_eq!(&sql[at..], " -- \u{e9}");
    }

    #[test]
    fn statements_that_read() {
        check(
            &[
                "select 1",
                "SELECT * FROM t WHERE a = 1 ORDER BY b DESC LIMIT 10",
                "  (SELECT a FROM t)",
                "((SELECT 1)) UNION ALL (SELECT 2)",
                "SELECT 1 UNION DISTINCT SELECT 2 EXCEPT SELECT 3",
                "WITH x AS (SELECT 1) SELECT * FROM x",
                "WITH 1 AS x SELECT x",
                "(WITH 1 AS x SELECT x)",
                "SELECT count() FROM t SAMPLE 1/10 FINAL",
                "SELECT a, b FROM t ARRAY JOIN arr AS a, arrayEnumerate(arr) AS b",
                "SELECT * FROM t LEFT ARRAY JOIN arr AS r",
                "SELECT * FROM t1 GLOBAL ANY LEFT JOIN t2 USING (id)",
                "SELECT * FROM t1 JOIN t2 ON t1.id = t2.id, t3",
                "SELECT * FROM t WHERE x IN (SELECT y FROM u)",
                "SELECT * FROM t WHERE x GLOBAL IN (SELECT y FROM u)",
                "SELECT d FROM t ORDER BY d WITH FILL FROM toDate('2020-01-01') TO today()",
                "SELECT extract(YEAR FROM toDate(x)), substring(s FROM 2 FOR 3) FROM t",
                "SELECT trim(BOTH ' ' FROM toString(x)) FROM t",
                "SELECT a IS NOT DISTINCT FROM toUInt8(b) FROM t",
                "SELECT * EXCEPT (a) REPLACE (b + 1 AS b) APPLY(toString) FROM t",
                "SELECT COLUMNS('^a') APPLY x -> x + 1 FROM t",
                "SELECT dictGet('db.d', 'v', toUInt64(1)), joinGet('j', 'v', 1)",
                "SELECT sleep(1), throwIf(0), getSetting('max_threads'), format('{}', 1)",
                "SELECT Settings['max_threads'] FROM system.processes",
                "SELECT query, Settings FROM system.processes",
                "SELECT settings FROM t",
                "SELECT 1 AS settings",
                "SELECT * FROM system.tables",
                "SELECT 1 FORMAT JSON",
                "SELECT 1 FORMAT JSON;",
                "SELECT 1;;",
                "SHOW TABLES",
                "SHOW TABLES FROM system LIKE 'q%'",
                "SHOW CREATE TABLE t",
                "SHOW DATABASES",
                "SHOW PROCESSLIST",
                "SHOW GRANTS",
                "SHOW SETTINGS LIKE 'max%'",
                "SHOW CHANGED SETTINGS ILIKE '%'",
                "SHOW SETTING max_threads",
                "DESC t",
                "DESCRIBE TABLE db.t",
                "DESCRIBE TABLE numbers(3)",
                "DESC (SELECT 1)",
                "EXISTS TABLE t",
                "EXISTS DATABASE system",
                "EXPLAIN SELECT 1",
                "EXPLAIN (SELECT 1)",
                "EXPLAIN AST SELECT 1",
                "EXPLAIN SYNTAX SELECT 1",
                "EXPLAIN QUERY TREE SELECT 1",
                "EXPLAIN PLAN SELECT 1",
                "EXPLAIN PIPELINE graph = 1, compact = 0 SELECT 1",
                "EXPLAIN ESTIMATE SELECT * FROM t",
                "EXPLAIN PLAN actions = 1, indexes = 1 SELECT * FROM t",
                "EXPLAIN WITH 1 AS x SELECT x",
                "EXPLAIN SELECT 1 FORMAT CSV",
            ],
            Read,
        );
    }

    #[test]
    fn statements_that_write() {
        check(
            &[
                "",
                ";",
                "-- only a comment",
                "INSERT INTO t VALUES (1)",
                "WITH 1 AS x INSERT INTO t SELECT x",
                "SELECT * FROM t INTO OUTFILE 'f'",
                "SELECT * FROM t INTO OUTFILE 'f' FORMAT CSV",
                "SELECT 1 PARALLEL WITH SELECT 2",
                "SELECT * FROM t FROM INFILE 'f'",
                "ALTER TABLE t UPDATE x = 1 WHERE 1",
                "ALTER TABLE t DELETE WHERE 1",
                "DELETE FROM t WHERE 1",
                "UPDATE t SET x = 1 WHERE 1",
                "SYSTEM DROP DNS CACHE",
                "KILL QUERY WHERE 0",
                "OPTIMIZE TABLE t FINAL",
                "SET max_threads = 1",
                "USE db",
                "TRUNCATE TABLE t",
                "DROP TABLE t",
                "UNDROP TABLE t",
                "CREATE TABLE t (x UInt8) ENGINE = Memory",
                "CREATE TABLE t ENGINE = Memory AS SELECT 1",
                "CREATE VIEW v AS SELECT 1",
                "RENAME TABLE a TO b",
                "EXCHANGE TABLES a AND b",
                "ATTACH TABLE t",
                "DETACH TABLE t",
                "GRANT SELECT ON *.* TO u",
                "REVOKE SELECT ON *.* FROM u",
                "BACKUP TABLE t TO Disk('backups', 'x')",
                "RESTORE TABLE t FROM Disk('backups', 'x')",
                "CHECK TABLE t",
                "CHECK GRANT SELECT ON t",
                "WATCH lv",
                "MOVE USER u TO disk",
                "BEGIN TRANSACTION",
                "EXPLAIN INSERT INTO t SELECT 1",
                "EXPLAIN AST INSERT INTO t VALUES (1)",
                "EXPLAIN AST DROP TABLE t",
                "EXPLAIN TABLE OVERRIDE mysql('h:3306', 'db', 't', 'u', 'p') PARTITION BY x",
                "EXPLAIN CURRENT TRANSACTION",
                "EXPLAIN SHOW TABLES",
                "EXPLAIN",
                "EXPLAIN PLAN actions = SELECT 1",
                "EXPLAIN PLAN max_threads = 1 SELECT 1",
                "EXPLAIN PLAN Actions = 1 SELECT 1",
                "EXPLAIN PLAN actions = 1, SELECT 1",
                "(SHOW TABLES)",
                "SELECT count() FROM (EXPLAIN SELECT 1)",
                "WITH e AS (EXPLAIN SELECT 1) SELECT count() FROM e",
                "SELECT 1 IN (EXPLAIN SELECT 1)",
                "EXPLAIN EXPLAIN SELECT 1",
                "(INSERT INTO t VALUES (1))",
                "select 1; drop table t",
                "select 1; select 2",
                "SELECT (1",
                "SELECT 1)",
                "SELECT 1 /* a */ ; /* b */ DROP TABLE t",
            ],
            Write,
        );
    }

    #[test]
    fn table_functions() {
        check(
            &[
                "SELECT * FROM numbers(10)",
                "SELECT * FROM numbers_mt(10) AS n, numbers(2)",
                "SELECT * FROM generateSeries(1, 5)",
                "SELECT * FROM generate_series(1, 5)",
                "SELECT * FROM generateRandom('a UInt8', 1) LIMIT 3",
                "SELECT * FROM values('a UInt8', 1, 2)",
                "SELECT * FROM null('a UInt8')",
                "SELECT * FROM view(SELECT 1 AS a)",
                "SELECT * FROM viewIfPermitted(SELECT 1 AS a ELSE null('a UInt8'))",
                "SELECT count() FROM merge(currentDatabase(), '^t')",
                "SELECT * FROM mergeTreeIndex(currentDatabase(), t)",
                "SELECT * FROM NUMBERS(3)",
                "SELECT * FROM t1 JOIN numbers(3) AS n ON n.number = t1.id",
                "DESCRIBE numbers(3)",
            ],
            Read,
        );
        check(
            &[
                // Outward, in every position.
                "SELECT * FROM url('http://10.0.0.1/', CSV, 'a String')",
                "SELECT * FROM URL('http://10.0.0.1/', CSV, 'a String')",
                "SELECT * FROM `url`('http://10.0.0.1/', CSV, 'a String')",
                "SELECT * FROM \"s3\"('http://x/y')",
                "SELECT * FROM remote('10.0.0.1', system.one)",
                "SELECT * FROM remoteSecure('10.0.0.1', db.t, 'u', 'p')",
                "SELECT * FROM cluster('default', system.one)",
                "SELECT * FROM clusterAllReplicas('default', system.one)",
                "SELECT * FROM file('a.csv')",
                "SELECT * FROM s3Cluster('c', 'http://x/y')",
                "SELECT * FROM mysql('h:3306', 'db', 't', 'u', 'p')",
                "SELECT * FROM postgresql('h:5432', 'db', 't', 'u', 'p')",
                "SELECT * FROM executable('x.sh', TSV, 'a UInt8')",
                "SELECT * FROM input('a UInt8')",
                "SELECT * FROM icebergS3('http://x/y')",
                "SELECT * FROM paimon('http://x/y')",
                "SELECT * FROM zeros(1)",
                "SELECT * FROM dictionary('d')",
                "SELECT * FROM t WHERE id IN (SELECT x FROM url('http://10.0.0.1/', CSV, 'x UInt8'))",
                "WITH c AS (SELECT * FROM file('a.csv')) SELECT * FROM c",
                "SELECT (SELECT count() FROM s3('http://x/y'))",
                "SELECT * FROM t, url('http://10.0.0.1/', CSV, 'a String')",
                "SELECT * FROM t AS a JOIN remote('h', db.t) AS b ON a.id = b.id",
                "SELECT * FROM viewIfPermitted(SELECT 1 AS a ELSE url('http://h/', CSV, 'a UInt8'))",
                "SELECT * FROM view(SELECT * FROM url('http://h/', CSV, 'a UInt8'))",
                "SELECT * FROM cluster('c', url('http://h/', CSV, 'a UInt8'))",
                "DESCRIBE url('http://10.0.0.1/', CSV)",
                "DESCRIBE TABLE url('http://10.0.0.1/', CSV)",
                "DESC s3('http://x/y')",
                "SHOW COLUMNS FROM url('http://h/', CSV)",
                "EXPLAIN SELECT * FROM url('http://h/', CSV, 'a UInt8')",
                "EXISTS TABLE remote('h', db.t)",
                // Unknown names in a table position (a table function of a newer server).
                "SELECT * FROM someNewFunction('http://h/')",
                "SELECT * FROM db.someNewFunction('http://h/')",
                "SELECT * FROM t, someNewFunction(1)",
                "SELECT * FROM t JOIN someNewFunction(1) USING (id)",
                "SELECT * FROM t1 JOIN t2 ON t1.id = t2.id, someNewFunction(1)",
                "SELECT * FROM (SELECT * FROM someNewFunction(1))",
                "SELECT * FROM viewIfPermitted(SELECT 1 AS a ELSE someNewFunction(1))",
                "DESCRIBE TABLE someNewFunction(1)",
                "SELECT * FROM format(CSV, 'a String', 'x')",
            ],
            Write,
        );
        // A quoted name too long to be a known function is an unknown one.
        let long = "x".repeat(MAX_NAME_BYTES + 1);
        assert_eq!(classify(&format!("SELECT * FROM `{long}`(1)")), Write);
        assert_eq!(classify(&format!("SELECT `{long}`(1)")), Write);
        assert_eq!(classify(&format!("SELECT `{long}` FROM t")), Read);
    }

    /// #643: what may change the server session's settings or identity, so that later
    /// statements of the session can no longer be classified one by one.
    #[test]
    fn statements_that_change_the_session() {
        for sql in [
            "SELECT 1",
            "(SELECT 1)",
            "/* c */ select 1",
            "WITH 1 AS x SELECT x",
            "SHOW TABLES",
            "DESCRIBE t",
            "EXPLAIN SELECT 1",
            "INSERT INTO t FORMAT CSV 1,'x",
            "INSERT INTO t VALUES ('unclosed",
            "CREATE TABLE t (id UInt8) ENGINE = MergeTree ORDER BY id SETTINGS index_granularity = 1",
            "ALTER TABLE t DELETE WHERE 1",
            "DROP TABLE t",
            "TRUNCATE TABLE t",
            "OPTIMIZE TABLE t FINAL",
            "USE system",
            "KILL QUERY WHERE 0",
            "SYSTEM FLUSH LOGS",
        ] {
            assert!(!changes_session(sql), "{sql:?}");
        }
        for sql in [
            "SET stream_like_engine_allow_direct_select = 1",
            "set dialect = 'prql'",
            "SET max_threads = 2",
            "/* c */ SET dialect = 'kusto'",
            "-- c\nSET dialect = 'kusto'",
            "SET ROLE ALL",
            "SET DEFAULT ROLE ALL TO u",
            "EXECUTE AS u",
            "GRANT r TO u",
            "REVOKE r FROM u",
            "BEGIN TRANSACTION",
            "CREATE USER u SETTINGS dialect = 'prql'",
            "ALTER USER CURRENT_USER SETTINGS stream_like_engine_allow_direct_select = 1",
            "CREATE SETTINGS PROFILE p SETTINGS dialect = 'prql' TO u",
            "ALTER ROLE r SETTINGS dialect = 'prql'",
            "ALTER TABLE t MODIFY SETTING x = 1",
            "CREATE ROW POLICY p ON t USING 1 TO u",
            // Read another way by one reading, or not read at all.
            "/* /* */ SET dialect = 'prql' -- */ SELECT 1",
            "$x$ SELECT $x$ SET dialect = 'prql'",
            "",
            " ; ",
            "SELECT 1\0",
            "/* unclosed",
            "\u{a0}SELECT 1",
            "WHATEVER 1",
        ] {
            assert!(changes_session(sql), "{sql:?}");
        }
        // Only a prefix is read: a first word past it changes the session.
        let lead = format!("/* {} */ SELECT 1", "x".repeat(SESSION_PREFIX_BYTES));
        assert!(changes_session(&lead));
        let long = format!("SELECT '{}'", "x".repeat(4 * SESSION_PREFIX_BYTES));
        assert!(!changes_session(&long));
        let cut = format!("{}SELECT 1", " ".repeat(SESSION_PREFIX_BYTES - 3));
        assert!(changes_session(&cut), "a word cut by the prefix");
    }

    /// #624: a `FROM` is followed by tables unless it ends `IS [NOT] DISTINCT FROM` after an
    /// operand or `WITH FILL FROM` in an `ORDER BY`; `IN f()`, `ARRAY JOIN f()` and
    /// `FROM (f())` are table positions (a newer server's table function fails closed).
    #[test]
    fn table_positions_behind_aliases_and_parentheses() {
        check(
            &[
                "SELECT x IS DISTINCT FROM y FROM t",
                "SELECT x IS NOT DISTINCT FROM toUInt8(1) FROM t",
                "SELECT (x) IS DISTINCT FROM someFunction(1), 2 FROM t",
                "SELECT 'a' is not distinct from lower(s) FROM t",
                "SELECT n FROM t ORDER BY n WITH FILL FROM toUInt64(0) TO 20",
                "SELECT n FROM t ORDER BY n DESC WITH FILL FROM someFunction(9) TO 0 STEP -1",
                "SELECT 1 AS distinct FROM numbers(1)",
                "SELECT 1 AS fill FROM t, numbers(2)",
                "SELECT * FROM (numbers(3))",
                "SELECT * FROM (t)",
                "SELECT * FROM (SELECT lower('a'))",
                "SELECT 1 IN (1, 2), 1 IN (lower('a'), 'b'), 1 IN (SELECT 1)",
                "SELECT 1 IN numbers(2)",
                "SELECT a, b FROM t ARRAY JOIN arr AS a, arrayEnumerate(arr) AS b",
            ],
            Read,
        );
        check(
            &[
                "SELECT x AS distinct FROM newtf()",
                "SELECT x AS fill FROM newtf()",
                "SELECT x distinct FROM newtf()",
                "SELECT x AS is distinct FROM newtf()",
                "SELECT is distinct FROM newtf()",
                "SELECT is not distinct FROM newtf()",
                "SELECT DISTINCT is distinct FROM newtf()",
                "SELECT with fill FROM newtf()",
                "SELECT x with fill FROM newtf()",
                "SELECT x AS with fill FROM newtf()",
                "SELECT x FROM t ORDER BY x LIMIT 1 WITH FILL FROM newtf()",
                "SELECT 1 AS distinct FROM t, newtf()",
                "SELECT 1 IN newtf(1)",
                "SELECT 1 NOT IN newtf(1)",
                "SELECT 1 GLOBAL IN newtf(1)",
                "SELECT 1 GLOBAL NOT IN db.newtf(1)",
                "SELECT 1 IN url('http://h/', CSV, 'a UInt8')",
                "SELECT * FROM (newtf(1))",
                "SELECT * FROM ((newtf(1)))",
                "SELECT * FROM t, (newtf(1))",
                "SELECT * FROM (t, newtf(1))",
                "SELECT * FROM t JOIN (newtf(1)) USING (id)",
                "DESCRIBE (newtf(1))",
                "SELECT * FROM t ARRAY JOIN newtf()",
                "SELECT * FROM t LEFT ARRAY JOIN newtf() AS x",
                // A scalar there costs a confirmation (the name could be a table function).
                "SELECT * FROM t LEFT ARRAY JOIN range(3) AS r",
            ],
            Write,
        );
    }

    /// #624: a statement over the cap is a write without being read.
    #[test]
    fn long_statements_are_writes() {
        let padded = |n: usize| format!("SELECT '{}'", "x".repeat(n - 9));
        assert_eq!(padded(MAX_READ_BYTES).len(), MAX_READ_BYTES);
        assert_eq!(classify(&padded(MAX_READ_BYTES)), Read);
        assert_eq!(classify(&padded(MAX_READ_BYTES + 1)), Write);
        assert_eq!(classify(&"(".repeat(64 * MAX_READ_BYTES)), Write);
    }

    #[test]
    fn scalar_functions_with_outside_reach() {
        check(
            &[
                "SELECT file('a.txt')",
                "SELECT file('a.txt', 'default')",
                "SELECT hasColumnInTable('10.0.0.1:9000', 'u', 'p', 'db', 't', 'c')",
                "SELECT hasColumnInTable('system', 'one', 'dummy')",
                "SELECT catboostEvaluate('/m.bin', 1)",
                "SELECT modelEvaluate('m', 1)",
                "SELECT generateSerialID('s')",
                "SELECT `file`('a.txt')",
                "SELECT * FROM t WHERE x = file('a.txt')",
                "SELECT * APPLY(file) FROM (SELECT 'a.txt' AS a)",
                "SELECT * APPLY file FROM (SELECT 'a.txt' AS a)",
                "SELECT * APPLY(x -> file(x)) FROM (SELECT 'a.txt' AS a)",
                "SELECT * APPLY(`file`) FROM (SELECT 'a.txt' AS a)",
                // An escape in a quoted name may spell a listed one.
                "SELECT `fi\\le`('a.txt')",
                "SELECT \"fi\\le\"('a.txt')",
                "SELECT * APPLY(`fi\\le`) FROM (SELECT 'a.txt' AS a)",
                "SELECT * FROM t WHERE x IN (SELECT 1 FROM `ur\\l`('http://h/', CSV, 'a UInt8'))",
            ],
            Write,
        );
    }

    #[test]
    fn settings_clauses() {
        check(
            &[
                "SELECT 1 SETTINGS max_threads = 1",
                "SELECT 1 SETTINGS max_threads = 1, max_execution_time = 10",
                "SELECT * FROM t SETTINGS join_algorithm = 'hash', join_use_nulls = true",
                "SELECT 1 SETTINGS max_result_rows = 10, result_overflow_mode = 'break'",
                "SELECT 1 SETTINGS limit = 5",
                "SELECT 1 SETTINGS final = 1",
                "SELECT 1 SETTINGS max_threads = 1 FORMAT JSON",
                "SELECT 1 FORMAT JSON SETTINGS max_threads = 1",
                "SELECT (SELECT 1 SETTINGS max_threads = 2)",
                "DESCRIBE t SETTINGS describe_include_subcolumns = 1",
                "EXPLAIN SELECT 1 SETTINGS max_threads = 1",
                "SELECT 1 SETTINGS log_comment = 'x', max_threads = +2",
                "SELECT 1 SETTINGS max_threads = 0x10, max_memory_usage = 1e9",
                "SELECT 1 SETTINGS max_rows_to_read = 1_000, max_execution_time = 1.5",
                "SELECT 1 SETTINGS max_threads = 0b1, limit = 0",
            ],
            Read,
        );
        check(
            &[
                "SELECT 1 SETTINGS stream_like_engine_allow_direct_select = 1",
                "SELECT 1 SETTINGS readonly = 0",
                "SELECT 1 SETTINGS allow_ddl = 1",
                "SELECT 1 SETTINGS allow_introspection_functions = 1",
                "SELECT 1 SETTINGS use_query_cache = 1, query_cache_share_between_users = 1",
                "SELECT 1 SETTINGS enable_parallel_replicas = 1",
                "SELECT 1 SETTINGS max_threads = 1, readonly = 0",
                "SELECT 1 SETTINGS MAX_THREADS = 1",
                "SELECT 1 SETTINGS `max_threads` = 1",
                "SELECT 1 SETTINGS \"max_threads\" = 1",
                "SELECT 1 SETTINGS max_threads.x = 1",
                "SELECT 1 SETTINGS max_threads = toUInt8(1)",
                "SELECT 1 SETTINGS max_threads = {p:UInt8}",
                "SELECT 1 SETTINGS max_threads = max_threads",
                "SELECT 1 SETTINGS max_threads",
                "SELECT 1 SETTINGS max_threads = 1,",
                "SELECT (SELECT 1 SETTINGS readonly = 0)",
                "SELECT 1 SETTINGS limit = 1, offset = 2, allow_ddl = 1",
                "SELECT Settings s FROM system.processes",
                "SHOW SETTINGS readonly = 0",
                "EXPLAIN PLAN readonly = 0 SELECT 1 SETTINGS readonly = 0",
                // A `max_…` limit lifted, or a value that may convert to 0 (#624).
                "SELECT 1 SETTINGS max_memory_usage = 0, max_execution_time = 0",
                "SELECT 1 SETTINGS max_execution_time = 0",
                "SELECT 1 SETTINGS max_threads = 1, max_memory_usage = 0",
                "SELECT 1 SETTINGS max_threads = DEFAULT",
                "SELECT 1 SETTINGS max_threads = NULL",
                "SELECT 1 SETTINGS max_threads = false",
                "SELECT 1 SETTINGS max_threads = true",
                "SELECT 1 SETTINGS max_result_rows = '0'",
                "SELECT 1 SETTINGS max_result_rows = '1000'",
                "SELECT 1 SETTINGS max_rows_to_read = 0.5",
                "SELECT 1 SETTINGS max_rows_to_read = -1",
                "SELECT 1 SETTINGS max_rows_to_read = 0x0",
                "SELECT 1 SETTINGS max_rows_to_read = 0b0",
                "SELECT 1 SETTINGS max_rows_to_read = 0_0",
                "SELECT 1 SETTINGS max_rows_to_read = 1e-400",
                "SELECT 1 SETTINGS max_rows_to_read = +0",
                "SELECT (SELECT 1 SETTINGS max_memory_usage = 0)",
            ],
            Write,
        );
    }

    #[test]
    fn deep_nesting_is_a_write() {
        let deep = |n: usize| format!("SELECT {}1{}", "(".repeat(n), ")".repeat(n));
        assert_eq!(classify(&deep(MAX_DEPTH - 1)), Read);
        assert_eq!(classify(&deep(MAX_DEPTH + 1)), Write);
        assert_eq!(classify(&deep(100_000)), Write);
        let sub = |n: usize| format!("{}SELECT 1{}", "(".repeat(n), ")".repeat(n));
        assert_eq!(classify(&sub(100_000)), Write);
        // No recursion anywhere: `clickhouse_output` takes the same text.
        assert_eq!(
            clickhouse_output(&deep(100_000)),
            OutputClause::Append {
                at: deep(100_000).len()
            }
        );
    }

    /// No clock: the count of steps depends on the text alone. Shapes that make a naive
    /// reader scan again and again cost a bounded number of steps per byte, and twice the
    /// text twice the steps.
    #[test]
    fn clickhouse_reading_is_linear() {
        const MIB: usize = 1 << 20;
        let shapes: &[(&str, &str, &str)] = &[
            ("", "'", ""),
            ("SELECT ", "''", ""),
            ("SELECT '", "\\'", "'"),
            ("", "`", ""),
            ("", "\"", ""),
            ("", "/*", ""),
            ("", "/* ", ""),
            ("SELECT 1 ", "/* */", ""),
            ("SELECT 1 ", "/*", "*/"),
            ("", "*/", ""),
            ("", "--", ""),
            ("", "-- x\n", "SELECT 1"),
            ("", "# x\n", "SELECT 1"),
            ("", "$", ""),
            ("SELECT ", "$$", ""),
            ("SELECT ", "$a", ""),
            ("SELECT ", "$a$", ""),
            ("SELECT $a$", "$b$", "$a$"),
            ("SELECT $", "a", "$ x $a"),
            ("SELECT ", "$a$ $a$ ", "1"),
            ("SELECT ", "{p:", ""),
            ("SELECT ", "{p:UInt8}, ", "1"),
            ("SELECT {p:Tuple(", "a UInt8, ", "b UInt8)}"),
            ("", "(", ""),
            ("", ")", ""),
            ("SELECT ", "(", "1"),
            ("SELECT ", "(1)+", "1"),
            ("", ";", ""),
            ("SELECT 1", ";", ""),
            ("SELECT ", "1,", "1"),
            ("SELECT ", "a.", "a"),
            ("SELECT ", "a.a(", ""),
            ("SELECT * FROM t", ", t", ""),
            ("SELECT * FROM ", "t JOIN ", "t"),
            ("SELECT 1 SETTINGS ", "max_threads = 1, ", "max_threads = 1"),
            ("SELECT 1 ", "SETTINGS ", ""),
            ("SELECT * ", "APPLY ", "x"),
            ("EXPLAIN PLAN ", "actions = 1, ", "actions = 1 SELECT 1"),
            ("SELECT a ", "FORMAT ", "JSON"),
            ("SELECT ", "1e", ""),
            ("SELECT 0x", "ab", ""),
            ("SELECT ", "\u{e9}", ""),
            ("SELECT '", "\u{e9}", "'"),
            ("", " ", ""),
            ("", "\r\n", ""),
        ];
        let text = |shape: &(&str, &str, &str), len: usize| {
            let mut s = String::with_capacity(len + shape.0.len() + shape.2.len());
            s.push_str(shape.0);
            while s.len() < len {
                s.push_str(shape.1);
            }
            s.push_str(shape.2);
            s
        };
        let steps = |sql: &str| {
            let (mut read, mut output) = (0u64, 0u64);
            let _ = classify_counting(sql, &mut read);
            let _ = output_counting(sql, &mut output);
            read.max(output)
        };
        for shape in shapes {
            let (half, whole) = (text(shape, MIB / 2), text(shape, MIB));
            let (a, b) = (steps(&half), steps(&whole));
            let bytes = whole.len() as u64;
            assert!(
                b <= 24 * bytes + 64,
                "{shape:?}: {b} steps for {bytes} bytes"
            );
            // A text refused at its first bytes takes a handful of steps whatever its
            // length; any other must grow with it, never faster.
            if b > 256 {
                let ratio = b as f64 / a as f64;
                assert!((1.9..=2.1).contains(&ratio), "{shape:?}: {a} then {b}");
            }
        }
    }

    /// Arbitrary text never panics; a read stays a read only for the text as it is:
    /// appending something that writes always makes a write; `clickhouse_output` always
    /// answers a character boundary.
    #[test]
    fn clickhouse_reader_never_panics() {
        let pieces = [
            "SELECT ",
            "1",
            " ",
            ";",
            "(",
            ")",
            "'",
            "''",
            "\\",
            "\"",
            "`",
            "--",
            "//",
            "#",
            "# ",
            "#!",
            "\n",
            "\r",
            "/*",
            "*/",
            "/",
            "*",
            "$",
            "$$",
            "$a$",
            "$A$",
            "{",
            "}",
            "{p:",
            ":",
            "UInt8",
            "FORMAT ",
            "JSON",
            "SETTINGS ",
            "max_threads",
            "=",
            ",",
            ".",
            "FROM ",
            "t",
            "url",
            "numbers",
            "file",
            "APPLY ",
            "INTO ",
            "WITH ",
            "EXPLAIN ",
            "SHOW ",
            "\u{e9}",
            "\u{a0}",
            "\0",
            "\x0b",
            "0x",
            "1e",
            "_",
        ];
        // A small fixed generator (xorshift): the same texts on every run.
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for _ in 0..6000 {
            let len = (next() % 14) as usize;
            let sql: String = (0..len)
                .map(|_| pieces[(next() % pieces.len() as u64) as usize])
                .collect();
            if let OutputClause::Append { at } = clickhouse_output(&sql) {
                assert!(sql.is_char_boundary(at) && at <= sql.len(), "{sql:?}");
            }
            if classify(&sql) == Read {
                for tail in [
                    "\n; DROP TABLE t",
                    "\nINTO OUTFILE 'f'",
                    "\nSETTINGS readonly = 0",
                    "\n, file('a')",
                    "\nPARALLEL WITH DROP TABLE t",
                    "// '\n, file('a') -- '",
                    "-- '\n, file('a') -- '",
                    "# '\n, file('a') -- '",
                ] {
                    let longer = format!("{sql}{tail}");
                    assert_eq!(classify(&longer), Write, "{longer:?}");
                }
            }
        }
    }

    /// What one byte of a text is, for a lexer.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Class {
        /// Whitespace or a comment.
        Ignored,
        Code,
        Str,
        Name,
    }

    /// How a lexer reads a text: the class of each byte, and the byte range of each word.
    type View = (Vec<Class>, Vec<(usize, usize)>);

    /// The server's view (the port of its lexer, [`server_lexer`]); `None` when it
    /// refuses the text (a lexical error: nothing of it runs).
    fn server_view(sql: &str) -> Option<View> {
        use server_lexer::T;
        let b = sql.as_bytes();
        let mut classes = vec![Class::Ignored; b.len()];
        let mut words = Vec::new();
        for t in server_lexer::tokens(b).ok()? {
            let class = match t.kind {
                T::Whitespace | T::Comment => Class::Ignored,
                T::StringLiteral | T::HereDoc => Class::Str,
                T::QuotedIdentifier => Class::Name,
                _ => Class::Code,
            };
            classes[t.start..t.end].fill(class);
            match t.kind {
                // `x'41'`, `b'01'`: this reader reads a word, then the same string.
                T::StringLiteral if matches!(b[t.start], b'x' | b'X' | b'b' | b'B') => {
                    classes[t.start] = Class::Code;
                    words.push((t.start, t.start + 1));
                }
                // A word that starts with a digit (`t.1e5`) is a number for this reader:
                // never a keyword or a function name either way.
                T::BareWord if !b[t.start].is_ascii_digit() => words.push((t.start, t.end)),
                _ => {}
            }
        }
        Some((classes, words))
    }

    /// This reader's view under the server's reading; `None` when it stops (the text is
    /// then a write and gets no `FORMAT`).
    fn reader_view(sql: &str) -> Option<View> {
        let lexed = lex(sql, READINGS[0], &mut 0);
        if !lexed.complete {
            return None;
        }
        let mut classes = vec![Class::Ignored; sql.len()];
        let mut words = Vec::new();
        for t in &lexed.toks {
            let class = match t.kind {
                Kind::Str => Class::Str,
                Kind::Name(_) => Class::Name,
                _ => Class::Code,
            };
            classes[t.start..t.end].fill(class);
            if matches!(t.kind, Kind::Word(_)) {
                words.push((t.start, t.end));
            }
        }
        Some((classes, words))
    }

    /// The invariant of the lexer: for every text, either it reads exactly what the server
    /// reads (code, comments, strings and quoted names at the same bytes, the same words),
    /// or it stops (a write), or the server refuses the text.
    fn agrees_with_the_server(sql: &str) -> Result<(), String> {
        let (Some(reader), Some(server)) = (reader_view(sql), server_view(sql)) else {
            return Ok(());
        };
        if reader == server {
            return Ok(());
        }
        let at = (0..sql.len())
            .find(|&i| reader.0.get(i) != server.0.get(i))
            .unwrap_or(0);
        Err(format!(
            "{sql:?}: this reader and the server differ (from byte {at}: reader {:?}, \
             server {:?}; words reader {:?}, server {:?})",
            reader.0.get(at),
            server.0.get(at),
            reader.1,
            server.1
        ))
    }

    /// Pieces that open, close or look like every token class of the server's lexer.
    const LEXER_ATOMS: &[&str] = &[
        "SELECT ", "FROM ", "t", "x", "X", "b", "B", "e", "p", "_", "a$b", "1", "0", "0x", "0b",
        "1e", "1e-", "1.", ".", ",", ";", "(", ")", "[", "]", "{", "}", ":", "'", "\"", "`", "\\",
        "\\'", "''", "/", "*", "//", "/*", "*/", "-", "--", "->", ">", "<", "=", "!", "+", "#",
        "# ", "#!", "$", "$$", "$a$", "$A$", "$a", " ", "\t", "\n", "\r", "\r\n", "\x0b", "\x0c",
        "\u{a0}", "\u{2018}", "\u{2019}", "\u{201c}", "\u{201d}", "\u{2212}", "\u{3000}",
        "\u{feff}", "\u{e9}", "\0", "\x01", "\\G", "{p:", "url(",
    ];

    /// `iters` texts of up to 16 [`LEXER_ATOMS`] (a fixed SplitMix64 generator); the
    /// first divergences found.
    fn lexer_differential(seed: u64, iters: u64) -> Vec<String> {
        let mut state = seed;
        let mut next = move || {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        let mut found = Vec::new();
        for _ in 0..iters {
            let len = 1 + (next() % 16) as usize;
            let sql: String = (0..len)
                .map(|_| LEXER_ATOMS[(next() % LEXER_ATOMS.len() as u64) as usize])
                .collect();
            if let Err(e) = agrees_with_the_server(&sql) {
                found.push(e);
                if found.len() >= 20 {
                    break;
                }
            }
        }
        found
    }

    /// The reader agrees with the server's lexer on a fixed sample.
    #[test]
    fn clickhouse_lexer_agrees_with_the_servers() {
        let found = lexer_differential(0x0356_1E8E, 200_000);
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    /// The long run: `TABLEMAX_LEXER_ITERS` texts (default 20 000 000) from
    /// `TABLEMAX_LEXER_SEED` (default 1):
    /// `cargo test --manifest-path src-tauri/Cargo.toml --lib clickhouse_lexer_long --
    /// --ignored`.
    #[test]
    #[ignore = "long differential run of the lexer: see its docs"]
    fn clickhouse_lexer_long() {
        let env = |name: &str, default: u64| {
            std::env::var(name)
                .ok()
                .map(|v| v.parse().expect("a number"))
                .unwrap_or(default)
        };
        let found = lexer_differential(
            env("TABLEMAX_LEXER_SEED", 1),
            env("TABLEMAX_LEXER_ITERS", 20_000_000),
        );
        assert!(found.is_empty(), "{}", found.join("\n"));
    }

    /// The token kinds of the shared corpus.
    fn corpus_kind(kind: server_lexer::T) -> &'static str {
        use server_lexer::T;
        match kind {
            T::Whitespace => "whitespace",
            T::Comment => "comment",
            T::BareWord => "word",
            T::Number => "number",
            T::StringLiteral => "string",
            T::HereDoc => "heredoc",
            T::QuotedIdentifier => "quoted_name",
            T::Semicolon => "semicolon",
            T::Open | T::Close | T::CloseSquare | T::Dot | T::Punct => "punct",
        }
    }

    /// The server's statements of a text: split at its `;` tokens, each trimmed of ASCII
    /// whitespace, those without a token other than comments dropped.
    fn corpus_statements(sql: &str, toks: &[server_lexer::Token]) -> Vec<String> {
        use server_lexer::T;
        let mut out = Vec::new();
        let (mut from, mut significant) = (0, false);
        let mut flush = |from: usize, to: usize, significant: bool| {
            if significant {
                out.push(
                    sql[from..to]
                        .trim_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b')
                        .to_string(),
                );
            }
        };
        for t in toks {
            match t.kind {
                T::Semicolon => {
                    flush(from, t.start, significant);
                    (from, significant) = (t.end, false);
                }
                T::Whitespace | T::Comment => {}
                _ => significant = true,
            }
        }
        flush(from, sql.len(), significant);
        out
    }

    /// The shared corpus (`tests/fixtures/clickhouse-lexer-cases.json`, also read by the
    /// frontend's lexer tests): the port of the server's lexer gives its tokens and
    /// statements, this reader agrees with it or stops, and `classify` gives `safeMode`.
    #[test]
    fn clickhouse_shared_lexer_corpus() {
        let corpus: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/clickhouse-lexer-cases.json"
        ))
        .expect("the corpus is JSON");
        let cases = corpus["cases"].as_array().expect("cases");
        assert!(cases.len() >= 40);
        for case in cases {
            let sql = case["sql"].as_str().expect("sql");
            let toks = server_lexer::tokens(sql.as_bytes());
            assert_eq!(
                toks.is_ok(),
                case["lexes"].as_bool().expect("lexes"),
                "{sql:?}: lexes"
            );
            if let Some(want) = case.get("tokens") {
                let got: Vec<serde_json::Value> = toks
                    .as_ref()
                    .expect("tokens only for a text that lexes")
                    .iter()
                    .filter(|t| t.kind != server_lexer::T::Whitespace)
                    .map(|t| serde_json::json!([corpus_kind(t.kind), &sql[t.start..t.end]]))
                    .collect();
                assert_eq!(&serde_json::Value::from(got), want, "{sql:?}: tokens");
            }
            if let Some(want) = case.get("statements") {
                let got = corpus_statements(sql, toks.as_ref().expect("statements"));
                assert_eq!(&serde_json::json!(got), want, "{sql:?}: statements");
            }
            let want = match case["safeMode"].as_str() {
                Some("read") => Read,
                Some("write") => Write,
                other => panic!("{sql:?}: safeMode {other:?}"),
            };
            assert_eq!(classify(sql), want, "{sql:?}: safeMode");
            agrees_with_the_server(sql).unwrap();
        }
    }

    /// Second security pass (#356): every function that reaches outside the server or the
    /// database is a write in every place and spelling, and so is every statement or
    /// clause that does.
    #[test]
    fn outward_reach_in_every_place_and_spelling() {
        let functions = [
            "url",
            "urlCluster",
            "s3",
            "s3Cluster",
            "file",
            "remote",
            "remoteSecure",
            "mysql",
            "postgresql",
            "mongodb",
            "redis",
            "hdfs",
            "azureBlobStorage",
            "gcs",
            "jdbc",
            "odbc",
            "executable",
            "cluster",
            "clusterAllReplicas",
            "dictionary",
            "input",
            "sqlite",
            "iceberg",
            "deltaLake",
        ];
        let places = [
            "SELECT * FROM {f}('h', 'x')",
            "SELECT * FROM db.{f}('h', 'x')",
            "SELECT {f}('h', 'x')",
            "SELECT * FROM t WHERE id IN (SELECT 1 FROM {f}('h', 'x'))",
            "SELECT * FROM t WHERE id GLOBAL IN (SELECT 1 FROM {f}('h', 'x'))",
            "SELECT * FROM t WHERE id IN {f}('h', 'x')",
            "WITH c AS (SELECT * FROM {f}('h', 'x')) SELECT * FROM c",
            "WITH {f}('h', 'x') AS v SELECT v",
            "SELECT (SELECT count() FROM {f}('h', 'x'))",
            "SELECT * FROM t AS a JOIN {f}('h', 'x') AS b ON a.id = b.id",
            "SELECT * FROM t AS a GLOBAL ANY LEFT JOIN {f}('h', 'x') AS b USING (id)",
            "SELECT * FROM t PASTE JOIN {f}('h', 'x')",
            "SELECT * FROM t ARRAY JOIN {f}('h', 'x') AS a",
            "SELECT * FROM t, {f}('h', 'x')",
            "SELECT * FROM (SELECT * FROM {f}('h', 'x')) UNION ALL SELECT 1",
            "SELECT * FROM view(SELECT * FROM {f}('h', 'x'))",
            "SELECT * FROM viewIfPermitted(SELECT 1 ELSE {f}('h', 'x'))",
            "SELECT * FROM merge({f}('h', 'x'))",
            "SELECT * APPLY({f}) FROM t",
            "DESCRIBE {f}('h', 'x')",
            "DESC TABLE {f}('h', 'x')",
            "SHOW COLUMNS FROM {f}('h', 'x')",
            "EXPLAIN SELECT * FROM {f}('h', 'x')",
            "EXPLAIN PLAN SELECT * FROM {f}('h', 'x')",
            "EXISTS TABLE {f}('h', 'x')",
        ];
        let spellings = |f: &str| {
            [
                f.to_string(),
                f.to_ascii_uppercase(),
                f.to_ascii_lowercase(),
                format!("`{f}`"),
                format!("\"{f}\""),
                format!("{f}/**/"),
                format!("{f} /* x */ "),
                format!("{f}\n-- x\n"),
                format!("{f} // x\n"),
                format!("{f} # x\n"),
            ]
        };
        for f in functions {
            for place in places {
                // `APPLY` takes a scalar function only.
                if place.contains("APPLY") && !side_effects::is_listed(Dialect::ClickHouse, f) {
                    continue;
                }
                for spelled in spellings(f) {
                    let sql = place.replace("{f}", &spelled);
                    assert_eq!(classify(&sql), Write, "{sql:?}");
                }
            }
        }
        check(
            &[
                "SELECT * FROM t INTO OUTFILE 'f'",
                "SELECT * FROM t INTO OUTFILE 'f' AND STDOUT",
                "SELECT * FROM t into /* x */ outfile 'f'",
                "SELECT * FROM t FORMAT CSV INTO OUTFILE 'f'",
                "(SELECT 1) INTO OUTFILE 'f'",
                "INSERT INTO t FROM INFILE 'f' FORMAT CSV",
                "INSERT INTO FUNCTION url('http://h/', CSV, 'a String') SELECT 1",
                "CREATE DICTIONARY d (k UInt64, v String) PRIMARY KEY k \
                 SOURCE(HTTP(URL 'http://h/' FORMAT 'TSV')) LAYOUT(FLAT()) LIFETIME(0)",
                "SYSTEM RELOAD DICTIONARY d",
                "SYSTEM FLUSH LOGS",
                "system drop dns cache",
                "KILL QUERY WHERE 1",
                "KILL MUTATION WHERE 1",
                "SET max_threads = 1",
                "SET allow_ddl = 1",
                "SELECT 1 SETTINGS readonly = 0",
                "SELECT * FROM {f:Identifier}('http://h/', CSV, 'a String')",
                "SELECT {f:Identifier}('a.txt')",
            ],
            Write,
        );
    }

    /// The lists are names (no duplicate between or inside them): a typo would let a
    /// function through or refuse a harmless one.
    #[test]
    fn lists_hold_names_once() {
        let mut all: Vec<String> = LOCAL_TABLE_FUNCTIONS
            .iter()
            .chain(OTHER_TABLE_FUNCTIONS)
            .map(|n| n.to_ascii_lowercase())
            .collect();
        let count = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), count, "a table function is listed twice");
        assert!(!all.contains(&"format".to_string()));
        for name in LOCAL_TABLE_FUNCTIONS
            .iter()
            .chain(OTHER_TABLE_FUNCTIONS)
            .chain(HARMLESS_SETTINGS)
        {
            assert!(
                name.bytes().all(is_word_byte) && !name.is_empty(),
                "{name:?}"
            );
        }
        let mut settings = HARMLESS_SETTINGS.to_vec();
        settings.sort_unstable();
        settings.dedup();
        assert_eq!(settings.len(), HARMLESS_SETTINGS.len());
        assert!(
            HARMLESS_SETTINGS
                .iter()
                .all(|s| !s.starts_with("allow_") && *s != "readonly")
        );
    }
}
