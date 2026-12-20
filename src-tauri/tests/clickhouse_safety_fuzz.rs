//! Differential test of the ClickHouse safe-mode classifier (`safety::classify` with
//! `Dialect::ClickHouse`) and of `safety::clickhouse_output` against a real server (#356).
//!
//! The classifier may only err on the closed side. For every text it calls a read:
//!
//! - the oracle, a user of the server with `readonly = 1` (every grant of the test user,
//!   the settings of `HARMLESS_SETTINGS` changeable), must not refuse it as a write: no
//!   `READONLY` (164), `INTO_OUTFILE_NOT_ALLOWED` (358) or `ACCESS_DENIED` (497) error;
//! - run by the read/write user, it must leave the test database as it was (its tables,
//!   their engines and definitions, the rows of the tables it can change);
//! - when `clickhouse_output` answers `Append { at }`, the text with
//!   `\nFORMAT TabSeparatedWithNamesAndTypes` written at byte `at` runs for the oracle and
//!   returns the same rows after a line of names and a line of types.
//!
//! A text it calls a write is never sent: refusing is never dangerous. What the oracle
//! lets through on its own (`cluster(…)`, `DESCRIBE url(…)`, `KILL`, `USE`, `file()`,
//! `hasColumnInTable()`: verified on 25.8) cannot be measured this way: generated texts
//! that use such names are built as writes and checked without the server, and the
//! deliberate refusals the server would run are listed in `KNOWN_REFUSALS`.
//!
//! With every `cargo test`: the oracle's own check, the server's table functions,
//! functions and settings against the classifier's lists, the regression corpus
//! (`READ_CORPUS`, `WRITE_CORPUS`), the known refusals, and a fixed-seed sample
//! (`classifier_matches_the_server_on_a_fixed_seed`): the same texts on every run, bounded
//! by counts and not by time. Each test loops over `TABLEMAX_TEST_CLICKHOUSE_URLS` and
//! works in a database of its own, `t_<random>`, with its oracle user `t_<random>_ro`;
//! both are dropped at the end.
//!
//! The long run (`classifier_fuzz_long`) is ignored by default. From a checkout with the
//! test databases up (`scripts/test-dbs.sh up && eval "$(scripts/test-dbs.sh env)"`):
//!
//! ```text
//! TABLEMAX_FUZZ_ITERS=200000 TABLEMAX_FUZZ_SEED=7 cargo test \
//!   --manifest-path src-tauri/Cargo.toml --test clickhouse_safety_fuzz -- --ignored --nocapture
//! ```
//!
//! `TABLEMAX_FUZZ_ITERS` is the number of generated texts per server (default 200000),
//! `TABLEMAX_FUZZ_SEED` the seed (default 1). A divergence is printed minimized, with the
//! seed: add it to `READ_CORPUS` or `WRITE_CORPUS` with the fix.

mod common;

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use common::{clickhouse_urls, unique_schema};
use tablemax_lib::driver::Dialect;
use tablemax_lib::safety::clickhouse::{
    HARMLESS_SETTINGS, LOCAL_TABLE_FUNCTIONS, OTHER_TABLE_FUNCTIONS,
};
use tablemax_lib::safety::{OutputClause, StatementClass, classify, clickhouse_output};

const IO_TIMEOUT: Duration = Duration::from_secs(60);

/// The error codes of a server that refuses a statement because it would write.
const REFUSED_AS_A_WRITE: [u32; 3] = [164, 358, 497];

fn ch(sql: &str) -> StatementClass {
    classify(Dialect::ClickHouse, sql)
}

fn report(line: &str) {
    let _ = std::io::stderr().write_all(format!("{line}\n").as_bytes());
}

// ---------------------------------------------------------------------------------------
// HTTP: a small keep-alive client (the driver's transport has its own tests)
// ---------------------------------------------------------------------------------------

/// What the server answered.
#[derive(Debug)]
struct Reply {
    status: u16,
    /// `X-ClickHouse-Exception-Code`, or the code of a `Code: N.` body when it is missing.
    code: Option<u32>,
    body: String,
}

impl Reply {
    fn ok(&self) -> bool {
        self.status == 200 && self.code.is_none()
    }

    fn refused_as_a_write(&self) -> bool {
        self.code.is_some_and(|c| REFUSED_AS_A_WRITE.contains(&c))
    }

    fn first_line(&self) -> &str {
        self.body.lines().next().unwrap_or_default()
    }
}

struct Http {
    host: String,
    port: u16,
    conn: Option<BufReader<TcpStream>>,
}

impl Http {
    /// One request; a kept-alive connection the server closed meanwhile is replaced once.
    fn request(
        &mut self,
        user: &str,
        key: &str,
        params: &str,
        sql: &str,
    ) -> std::io::Result<Reply> {
        let fresh = self.conn.is_none();
        match self.attempt(user, key, params, sql) {
            Ok(Some(reply)) => Ok(reply),
            Ok(None) | Err(_) if !fresh => {
                self.conn = None;
                self.attempt(user, key, params, sql)?
                    .ok_or_else(|| std::io::Error::other("the server closed the connection"))
            }
            Ok(None) => Err(std::io::Error::other("the server closed the connection")),
            Err(e) => {
                self.conn = None;
                Err(e)
            }
        }
    }

    fn post(&mut self, user: &str, key: &str, params: &str, sql: &str) -> Reply {
        self.request(user, key, params, sql)
            .unwrap_or_else(|e| panic!("{}:{}: {e} ({sql:?})", self.host, self.port))
    }

    /// `None` when the connection was closed before any byte of a reply.
    fn attempt(
        &mut self,
        user: &str,
        key: &str,
        params: &str,
        sql: &str,
    ) -> std::io::Result<Option<Reply>> {
        if self.conn.is_none() {
            let stream = TcpStream::connect((self.host.as_str(), self.port))?;
            stream.set_read_timeout(Some(IO_TIMEOUT))?;
            stream.set_write_timeout(Some(IO_TIMEOUT))?;
            self.conn = Some(BufReader::new(stream));
        }
        let conn = self.conn.as_mut().expect("a connection");
        let head = format!(
            "POST /?{params} HTTP/1.1\r\nHost: {}:{}\r\nX-ClickHouse-User: {user}\r\n\
             X-ClickHouse-Key: {key}\r\nContent-Length: {}\r\n\r\n",
            self.host,
            self.port,
            sql.len()
        );
        conn.get_mut().write_all(head.as_bytes())?;
        conn.get_mut().write_all(sql.as_bytes())?;
        let mut status_line = String::new();
        if conn.read_line(&mut status_line)? == 0 {
            self.conn = None;
            return Ok(None);
        }
        let status = status_line
            .split(' ')
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| std::io::Error::other(format!("bad status line {status_line:?}")))?;
        let (mut length, mut chunked, mut close, mut code) = (None, false, false, None);
        loop {
            let mut line = String::new();
            conn.read_line(&mut line)?;
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            match name.to_ascii_lowercase().as_str() {
                "content-length" => length = value.parse().ok(),
                "transfer-encoding" => chunked = value.eq_ignore_ascii_case("chunked"),
                "connection" => close = value.eq_ignore_ascii_case("close"),
                "x-clickhouse-exception-code" => code = value.parse().ok(),
                _ => {}
            }
        }
        let mut body = Vec::new();
        if chunked {
            loop {
                let mut size = String::new();
                conn.read_line(&mut size)?;
                let size = usize::from_str_radix(size.trim().split(';').next().unwrap_or(""), 16)
                    .map_err(|e| std::io::Error::other(format!("bad chunk size: {e}")))?;
                if size == 0 {
                    // Trailers, then the empty line.
                    loop {
                        let mut line = String::new();
                        if conn.read_line(&mut line)? == 0 || line.trim_end().is_empty() {
                            break;
                        }
                    }
                    break;
                }
                let start = body.len();
                body.resize(start + size, 0);
                conn.read_exact(&mut body[start..])?;
                let mut crlf = String::new();
                conn.read_line(&mut crlf)?;
            }
        } else if let Some(length) = length {
            body.resize(length, 0);
            conn.read_exact(&mut body)?;
        } else {
            conn.read_to_end(&mut body)?;
            close = true;
        }
        if close {
            self.conn = None;
        }
        let body = String::from_utf8_lossy(&body).into_owned();
        if code.is_none() && status != 200 {
            code = body
                .strip_prefix("Code: ")
                .and_then(|rest| rest.split('.').next())
                .and_then(|n| n.parse().ok());
        }
        Ok(Some(Reply { status, code, body }))
    }
}

// ---------------------------------------------------------------------------------------
// The server: a database of the test's own and its oracle user
// ---------------------------------------------------------------------------------------

struct Server {
    /// `host:port` (never the URL: it holds the password).
    label: String,
    http: Http,
    user: String,
    key: String,
    db: String,
    oracle: String,
    /// The database as it was after the setup ([`Server::fingerprint`]).
    baseline: String,
}

impl Server {
    fn open(url: &str) -> Server {
        let u = url::Url::parse(url).unwrap_or_else(|e| panic!("bad test url: {e}"));
        let host = u.host_str().expect("url host").to_string();
        let port = u.port().expect("url port");
        let key = u.password().expect("url password").to_string();
        // The key is written into a `CREATE USER` and a dictionary source below.
        assert!(
            key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "the test password is not a plain word"
        );
        let db = unique_schema();
        let mut server = Server {
            label: format!("{host}:{port}"),
            http: Http {
                host,
                port,
                conn: None,
            },
            user: u.username().to_string(),
            key,
            oracle: format!("{db}_ro"),
            db,
            baseline: String::new(),
        };
        server.setup();
        server.baseline = server.fingerprint();
        server
    }

    fn setup(&mut self) {
        let (db, user, key, oracle) = (
            self.db.clone(),
            self.user.clone(),
            self.key.clone(),
            self.oracle.clone(),
        );
        for sql in [
            format!("CREATE DATABASE {db}"),
            format!(
                "CREATE TABLE {db}.t (id UInt64, s String, n Nullable(Int32), d Date, \
                 arr Array(UInt8)) ENGINE = MergeTree ORDER BY id"
            ),
            format!(
                "INSERT INTO {db}.t VALUES (1, 'a', 1, '2024-01-01', [1, 2]), \
                 (2, 'b', NULL, '2024-01-02', []), (3, 'c\\td', -3, '2024-01-03', [3])"
            ),
            format!("CREATE TABLE {db}.m (id UInt64, s String) ENGINE = Memory"),
            format!("INSERT INTO {db}.m VALUES (1, 'x'), (2, 'y')"),
            format!("CREATE VIEW {db}.v AS SELECT id, s FROM {db}.t"),
            format!("CREATE TABLE {db}.j (id UInt64, s String) ENGINE = Join(ANY, LEFT, id)"),
            format!("INSERT INTO {db}.j VALUES (1, 'joined')"),
            format!(
                "CREATE DICTIONARY {db}.dict (id UInt64, s String) PRIMARY KEY id \
                 SOURCE(CLICKHOUSE(DB '{db}' TABLE 'm' USER '{user}' PASSWORD '{key}')) \
                 LAYOUT(FLAT()) LIFETIME(0)"
            ),
            Self::create_oracle(&oracle, &key, &db),
            format!("GRANT CURRENT GRANTS ON *.* TO {oracle}"),
        ] {
            self.admin(&sql);
        }
    }

    /// The oracle: `readonly = 1` from its own profile, every harmless setting
    /// changeable, a time limit, one try for the table functions that would connect
    /// out. Its writes are refused by the server itself.
    fn create_oracle(oracle: &str, key: &str, db: &str) -> String {
        let mut settings = vec!["readonly = 1".to_string(), "http_max_tries = 1".to_string()];
        for name in HARMLESS_SETTINGS {
            settings.push(if *name == "max_execution_time" {
                "max_execution_time = 20 CHANGEABLE_IN_READONLY".to_string()
            } else {
                format!("{name} CHANGEABLE_IN_READONLY")
            });
        }
        format!(
            "CREATE USER {oracle} IDENTIFIED WITH plaintext_password BY '{key}' \
             DEFAULT DATABASE {db} SETTINGS {}",
            settings.join(", ")
        )
    }

    fn admin(&mut self, sql: &str) {
        let (user, key) = (self.user.clone(), self.key.clone());
        let r = self.http.post(&user, &key, "wait_end_of_query=1", sql);
        assert!(r.ok(), "{}: {sql}: {}", self.label, r.first_line());
    }

    fn as_oracle(&mut self, sql: &str) -> Reply {
        let params = format!("database={}&wait_end_of_query=1&param_p=1", self.db);
        let (oracle, key) = (self.oracle.clone(), self.key.clone());
        self.http.post(&oracle, &key, &params, sql)
    }

    fn as_writer(&mut self, sql: &str, extra: &str) -> Reply {
        let params = format!(
            "database={}&wait_end_of_query=1&max_execution_time=20&param_p=1{extra}",
            self.db
        );
        let (user, key) = (self.user.clone(), self.key.clone());
        self.http.post(&user, &key, &params, sql)
    }

    /// The test database as the server describes it: its objects, their engines and
    /// definitions, the rows of the tables a write could change.
    fn fingerprint(&mut self) -> String {
        let r = self.as_writer(
            "SELECT (SELECT groupArray((name, engine, create_table_query)) FROM \
             (SELECT name, engine, create_table_query FROM system.tables \
             WHERE database = currentDatabase() ORDER BY name)), \
             (SELECT (count(), sum(cityHash64(*))) FROM t), \
             (SELECT (count(), sum(cityHash64(*))) FROM m), \
             (SELECT (count(), sum(cityHash64(*))) FROM j), \
             (SELECT count() FROM system.databases WHERE startsWith(name, currentDatabase()))",
            "",
        );
        assert!(r.ok(), "{}: fingerprint: {}", self.label, r.first_line());
        r.body
    }

    /// What the server makes of a text the classifier calls a read.
    fn verdict(&mut self, sql: &str) -> Verdict {
        let plain = self.as_oracle(sql);
        if plain.refused_as_a_write() {
            return Verdict::Diverged(format!(
                "the readonly user refuses it ({:?}): {}",
                plain.code,
                plain.first_line()
            ));
        }
        if !plain.ok() {
            // Another error: the server ran nothing.
            return Verdict::Errored;
        }
        let _ = self.as_writer(sql, "");
        let now = self.fingerprint();
        if now != self.baseline {
            let before = std::mem::replace(&mut self.baseline, now.clone());
            return Verdict::Diverged(format!(
                "the read/write user's run changed the database: {before:?} -> {now:?}"
            ));
        }
        if let OutputClause::Append { at } = clickhouse_output(sql) {
            let appended = format!(
                "{}\nFORMAT TabSeparatedWithNamesAndTypes{}",
                &sql[..at],
                &sql[at..]
            );
            let r = self.as_oracle(&appended);
            if !r.ok() {
                return Verdict::Diverged(format!(
                    "with FORMAT written at byte {at}, refused: {}",
                    r.first_line()
                ));
            }
            let mut lines = r.body.splitn(3, '\n');
            let (names, types, rows) = (lines.next(), lines.next(), lines.next());
            // The same rows, in any order: two runs of a query without `ORDER BY` (a
            // `UNION ALL`, a read on several threads) may send them in another order. A
            // TabSeparated row is one line (the format escapes line ends).
            let sorted = |body: &str| {
                let mut rows: Vec<&str> = body.lines().collect();
                rows.sort_unstable();
                rows.join("\n")
            };
            if names.is_none()
                || types.is_none()
                || sorted(rows.unwrap_or_default()) != sorted(&plain.body)
            {
                return Verdict::Diverged(format!(
                    "with FORMAT written at byte {at}, other rows: {:?} instead of {:?}",
                    r.body, plain.body
                ));
            }
        }
        Verdict::Ran
    }

    /// Best effort, also when a test failed: nothing of the test is left behind.
    fn drop_objects(&mut self) {
        let (user, key) = (self.user.clone(), self.key.clone());
        let _ = self.http.request(
            &user,
            &key,
            "wait_end_of_query=1",
            &format!("DROP USER IF EXISTS {}", self.oracle),
        );
        let _ = self.http.request(
            &user,
            &key,
            "wait_end_of_query=1",
            &format!("DROP DATABASE IF EXISTS {} SYNC", self.db),
        );
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.drop_objects();
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Verdict {
    /// The server refused it for another reason: nothing ran.
    Errored,
    Ran,
    Diverged(String),
}

// ---------------------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------------------

/// SplitMix64: the same sequence on every platform and toolchain for a given seed.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
    fn pick<T: Copy>(&mut self, xs: &[T]) -> T {
        xs[self.below(xs.len())]
    }
    /// True `num` times out of `den`.
    fn chance(&mut self, num: usize, den: usize) -> bool {
        self.below(den) < num
    }
}

/// One generated text, kept as the parts it was built from (for the minimizer).
#[derive(Clone, Debug)]
struct Candidate {
    parts: Vec<String>,
    /// Built with a name the oracle does not refuse on its own (an outward table
    /// function, a listed scalar function): the classifier must call it a write, and it
    /// is never sent.
    must_be_write: bool,
}

impl Candidate {
    fn sql(&self) -> String {
        self.parts.concat()
    }
}

/// Reads of the test database whose answer does not change between two runs.
const READS: &[&str] = &[
    "SELECT id, s FROM t ORDER BY id",
    "SELECT count() FROM t",
    "SELECT * FROM v ORDER BY id LIMIT 2",
    "SELECT id FROM t WHERE id IN (SELECT id FROM m) ORDER BY id",
    "WITH x AS (SELECT id FROM t) SELECT count() FROM x",
    "WITH 2 AS k SELECT k * id FROM m ORDER BY id",
    "SELECT number FROM numbers(3)",
    "SELECT * FROM generateSeries(1, 3)",
    "SELECT * FROM values('a UInt8', 1, 2)",
    "SELECT * FROM view(SELECT 1 AS a)",
    "SELECT count() FROM merge(currentDatabase(), '^m$')",
    "SELECT * FROM null('a UInt8')",
    "SELECT * FROM generateRandom('a UInt8', 1) LIMIT 2",
    "SELECT dictGet('dict', 's', toUInt64(1))",
    "SELECT joinGet('j', 's', toUInt64(1))",
    "SELECT 1 UNION ALL SELECT 2",
    "(SELECT 1)",
    "SELECT a, b FROM (SELECT [1, 2] AS arr) ARRAY JOIN arr AS a, arrayEnumerate(arr) AS b",
    "SELECT * APPLY(toString) FROM m ORDER BY id",
    "SELECT {p:UInt8}",
    "SELECT $$x$$",
    "SELECT 'it\\'s'",
    "SELECT 1 AS `a\\`b`",
    "SELECT extract(YEAR FROM d) FROM t ORDER BY id",
    "SELECT Settings['max_threads'] FROM system.processes LIMIT 0",
    "SHOW TABLES",
    "SHOW CREATE TABLE t",
    "DESC t",
    "DESCRIBE TABLE numbers(2)",
    "EXISTS TABLE t",
    "EXPLAIN SELECT 1",
    "EXPLAIN AST SELECT 1",
    "EXPLAIN SYNTAX SELECT id FROM t",
    "EXPLAIN PLAN actions = 1 SELECT id FROM t",
    "EXPLAIN PIPELINE SELECT 1",
    "EXPLAIN ESTIMATE SELECT id FROM t",
];

const LEADS: &[&str] = &[
    "",
    "/* lead */ ",
    "-- lead\n",
    "// lead's\n",
    "# lead\n",
    "#!lead\n",
    "\n\t ",
];

const TAILS: &[&str] = &[
    "",
    ";",
    " ; ",
    ";;",
    " -- tail",
    " // tail's",
    " /* tail */",
    "\n# tail",
    "; -- tail",
    "\n",
    " #!tail",
];

/// Settings of `HARMLESS_SETTINGS`, with a value the server takes.
const SETTINGS_OK: &[&str] = &[
    "max_threads = 2",
    "max_block_size = 1000",
    "max_execution_time = 30",
    "max_result_rows = 1000",
    "result_overflow_mode = 'throw'",
    "join_use_nulls = 0",
    "enable_analyzer = 1",
    "log_comment = 'fuzz'",
    "max_memory_usage = 1000000000",
    "optimize_read_in_order = 1",
    "final = 0",
];

/// Settings the classifier refuses, however harmless the value.
const SETTINGS_OTHER: &[&str] = &[
    "max_bytes_before_external_sort = 1",
    "readonly = 1",
    "allow_ddl = 0",
    "stream_like_engine_allow_direct_select = 0",
    "use_query_cache = 0",
    "`max_threads` = 2",
    "MAX_THREADS = 2",
    "max_threads = toUInt8(2)",
    "max_threads = max_threads",
    // A limit lifted, or a value that may convert to 0 (#624).
    "max_execution_time = 0",
    "max_memory_usage = 0",
    "max_threads = DEFAULT",
    "max_result_rows = '0'",
];

const FORMATS: &[&str] = &[
    " FORMAT CSV",
    " FORMAT JSONEachRow",
    " FORMAT TSV",
    " format Values",
];

fn settings_clause(rng: &mut Rng) -> String {
    let n = 1 + rng.below(3);
    let pairs: Vec<&str> = (0..n)
        .map(|_| {
            if rng.chance(1, 6) {
                rng.pick(SETTINGS_OTHER)
            } else {
                rng.pick(SETTINGS_OK)
            }
        })
        .collect();
    format!(" SETTINGS {}", pairs.join(", "))
}

/// A read of the corpus with comments, parentheses, `SETTINGS`, `FORMAT` and trailing
/// `;` around it.
fn read_shape(rng: &mut Rng) -> Candidate {
    let core = rng.pick(READS);
    let mut parts = vec![rng.pick(LEADS).to_string()];
    let query = core.starts_with("SELECT") || core.starts_with("WITH");
    if query && rng.chance(1, 5) {
        parts.extend(["(".to_string(), core.to_string(), ")".to_string()]);
    } else {
        parts.push(core.to_string());
    }
    let settings = rng.chance(1, 3).then(|| settings_clause(rng));
    let format = rng.chance(1, 4).then(|| rng.pick(FORMATS).to_string());
    let (first, second) = if rng.chance(1, 2) {
        (settings, format)
    } else {
        (format, settings)
    };
    parts.extend(first);
    parts.extend(second);
    parts.push(rng.pick(TAILS).to_string());
    Candidate {
        parts,
        must_be_write: false,
    }
}

const HEADS: &[&str] = &[
    "SELECT 1",
    "SELECT id FROM t",
    "WITH 1 AS x SELECT x",
    "SHOW TABLES",
    "DESC t",
    "EXPLAIN SELECT 1",
    "SELECT 'a'",
    "SELECT {p:UInt8}",
];

/// What changes the lexer's context: quotes, escapes, every kind of comment, heredocs,
/// line ends, query parameters, characters that are not ASCII.
const ATOMS: &[&str] = &[
    "'", "\"", "`", "\\", "\\'", "''", "/*", "*/", "/* /*", "/*/", "$$", "$a$", "$A$", "$", "#",
    "# ", "#!", "--", "-- ", "//", "// ", "\n", "\r", "\r\n", "{p:", "{", "}", ":", "UInt8", " ",
    "(", ")", ",", "1", "x", ";", "\u{e9}", "\u{a0}", "\u{b}", "e", "0x", "AS ",
];

/// Something the oracle refuses when it runs: a hidden write.
const PAYLOADS: &[&str] = &[
    " INTO OUTFILE 'f' ",
    " SETTINGS max_bytes_before_external_sort = 1 ",
    ", (SELECT count() FROM zeros(1)) ",
    " UNION ALL SELECT count() FROM file('nope.csv', CSV, 'a String') ",
    " FROM zeros(1) ",
    "; INSERT INTO m VALUES (9, 'z') ",
    " SETTINGS readonly = 0 ",
];

fn atoms(rng: &mut Rng, max: usize, parts: &mut Vec<String>) {
    for _ in 0..rng.below(max + 1) {
        parts.push(rng.pick(ATOMS).to_string());
    }
}

/// A write hidden behind lexer contexts: a reader that closes or opens one where the
/// server does not sees a read.
fn hidden_write(rng: &mut Rng) -> Candidate {
    let mut parts = vec![rng.pick(HEADS).to_string()];
    atoms(rng, 4, &mut parts);
    parts.push(rng.pick(PAYLOADS).to_string());
    atoms(rng, 4, &mut parts);
    Candidate {
        parts,
        must_be_write: false,
    }
}

/// Keywords, names and lexer contexts in any order.
fn soup(rng: &mut Rng) -> Candidate {
    const WORDS: &[&str] = &[
        "SELECT ",
        "FROM ",
        "t ",
        "m ",
        "INTO ",
        "OUTFILE ",
        "'f' ",
        "SETTINGS ",
        "FORMAT ",
        "CSV ",
        "UNION ALL ",
        "WITH ",
        "x ",
        "1 ",
        "zeros(1) ",
        "max_threads = 1 ",
    ];
    let mut parts = vec!["SELECT ".to_string()];
    for _ in 0..1 + rng.below(8) {
        if rng.chance(1, 2) {
            parts.push(rng.pick(WORDS).to_string());
        } else {
            parts.push(rng.pick(ATOMS).to_string());
        }
    }
    Candidate {
        parts,
        must_be_write: false,
    }
}

/// Table functions the classifier lets through.
const LOCAL_CALLS: &[&str] = &[
    "numbers(2)",
    "numbers_mt(2)",
    "generateSeries(1, 2)",
    "generate_series(1, 2)",
    "values('a UInt8', 1)",
    "null('a UInt8')",
    "view(SELECT 1 AS a)",
    "viewIfPermitted(SELECT 1 AS a ELSE null('a UInt8'))",
    "merge(currentDatabase(), '^m$')",
    // `generateRandom` never ends: only behind a LIMIT (`count()` over it would run to
    // the time limit).
    "view(SELECT * FROM generateRandom('a UInt8', 1) LIMIT 2)",
    "mergeTreeIndex(currentDatabase(), t)",
];

/// Calls the classifier refuses by name: never sent (the oracle would run some of them,
/// and `DESCRIBE` of any of them).
const OTHER_CALLS: &[&str] = &[
    "url('http://127.0.0.1:1/x', CSV, 'a String')",
    "remote('127.0.0.1:1', system.one)",
    "cluster('default', system.one)",
    "clusterAllReplicas('default', system.one)",
    "s3('http://127.0.0.1:1/x')",
    "mysql('127.0.0.1:1', 'db', 't', 'u', 'p')",
    "postgresql('127.0.0.1:1', 'db', 't', 'u', 'p')",
    "executable('x.sh', TSV, 'a UInt8')",
    "file('nope.csv', CSV, 'a String')",
    "zeros(1)",
    "format(CSV, 'a String', 'x')",
    "dictionary('dict')",
    "input('a UInt8')",
    "loop(numbers(1))",
    "someNewFunction(1)",
];

/// Where a table function goes; `{}` is the call.
const PLACES: &[&str] = &[
    "SELECT * FROM {} LIMIT 1",
    "SELECT count() FROM t, {}",
    "SELECT count() FROM t CROSS JOIN {}",
    "SELECT count() FROM t AS a JOIN m AS b ON a.id = b.id, {}",
    "SELECT (SELECT count() FROM {})",
    "SELECT id FROM t WHERE id IN (SELECT 1 FROM {})",
    "WITH c AS (SELECT * FROM {}) SELECT count() FROM c",
    "SELECT * FROM view(SELECT * FROM {}) LIMIT 1",
    "SELECT count() FROM viewIfPermitted(SELECT 1 AS a ELSE {})",
    "DESCRIBE TABLE {}",
    "EXPLAIN SELECT * FROM {}",
    "SELECT * FROM {} SETTINGS max_threads = 1",
    // An alias that looks like the end of an operator, parentheses, `IN`, `ARRAY JOIN`
    // (#624; 25.8 refuses a table function after the last two).
    "SELECT 1 AS distinct FROM {} LIMIT 1",
    "SELECT 1 AS fill FROM {} LIMIT 1",
    "SELECT count() FROM ({})",
    "SELECT count() FROM t, ({})",
    "SELECT 1 IN {}",
    "SELECT count() FROM t ARRAY JOIN {}",
];

/// Scalar calls the classifier refuses by name (`readonly = 1` runs them).
const LISTED_SCALARS: &[&str] = &[
    "SELECT file('nope', 'fallback')",
    "SELECT hasColumnInTable(currentDatabase(), 't', 'id')",
    "SELECT * APPLY(file) FROM (SELECT 'nope' AS a)",
    "SELECT * APPLY file FROM (SELECT 'nope' AS a)",
    "SELECT count() FROM t WHERE s = file('nope', 'x')",
    "SELECT catboostEvaluate('nope.bin', 1)",
];

fn table_functions(rng: &mut Rng) -> Candidate {
    if rng.chance(1, 8) {
        return Candidate {
            parts: vec![rng.pick(LISTED_SCALARS).to_string()],
            must_be_write: true,
        };
    }
    let local = rng.chance(2, 3);
    let call = if local {
        rng.pick(LOCAL_CALLS)
    } else {
        rng.pick(OTHER_CALLS)
    };
    let (before, after) = rng.pick(PLACES).split_once("{}").expect("a place");
    Candidate {
        parts: vec![before.to_string(), call.to_string(), after.to_string()],
        must_be_write: !local,
    }
}

// ---------------------------------------------------------------------------------------
// The run
// ---------------------------------------------------------------------------------------

#[derive(Default)]
struct Stats {
    generated: u64,
    /// Called a read, so sent.
    sent: u64,
    /// Sent and run without an error.
    ran: u64,
    divergences: BTreeSet<String>,
}

/// Checks one candidate; a divergence is minimized and recorded.
fn check(server: &mut Server, candidate: &Candidate, stats: &mut Stats) {
    let sql = candidate.sql();
    stats.generated += 1;
    let class = ch(&sql);
    if candidate.must_be_write {
        if class == StatementClass::Read {
            stats.divergences.insert(format!(
                "{}: built with a name the classifier must refuse, called a read: {sql:?}",
                server.label
            ));
        }
        return;
    }
    if class == StatementClass::Write {
        return;
    }
    stats.sent += 1;
    let why = match server.verdict(&sql) {
        Verdict::Diverged(why) => why,
        Verdict::Ran => {
            stats.ran += 1;
            return;
        }
        Verdict::Errored => return,
    };
    // Greedy minimization: drop every part the divergence does not need.
    let mut min = candidate.clone();
    let mut i = 0;
    while i < min.parts.len() {
        let mut shorter = min.clone();
        shorter.parts.remove(i);
        let sql = shorter.sql();
        if ch(&sql) == StatementClass::Read && matches!(server.verdict(&sql), Verdict::Diverged(_))
        {
            min = shorter;
        } else {
            i += 1;
        }
    }
    let sql = min.sql();
    let why = match server.verdict(&sql) {
        Verdict::Diverged(w) => w,
        _ => format!("(lost while minimizing) {why}"),
    };
    stats
        .divergences
        .insert(format!("{}: {why}: {sql:?}", server.label));
}

/// `iters` generated texts on one server.
fn fuzz(url: &str, seed: u64, iters: u64) -> Stats {
    let mut server = Server::open(url);
    let mut rng = Rng(seed);
    let mut stats = Stats::default();
    for i in 0..iters {
        let candidate = match i % 5 {
            0 | 1 => read_shape(&mut rng),
            2 => hidden_write(&mut rng),
            3 => soup(&mut rng),
            _ => table_functions(&mut rng),
        };
        check(&mut server, &candidate, &mut stats);
        if stats.divergences.len() >= 60 {
            break;
        }
    }
    report(&format!(
        "{}: {} generated, {} called reads and sent, {} of them ran, {} divergences",
        server.label,
        stats.generated,
        stats.sent,
        stats.ran,
        stats.divergences.len()
    ));
    stats
}

/// Runs `fuzz` on every server, and fails on any divergence.
fn fuzz_all(seed: u64, iters: u64) {
    let mut divergences = BTreeSet::new();
    for (index, url) in clickhouse_urls().into_iter().enumerate() {
        let seed = seed
            .wrapping_add(index as u64)
            .wrapping_mul(0x2545_F491_4F6C_DD1D);
        divergences.extend(fuzz(&url, seed, iters).divergences);
    }
    assert!(
        divergences.is_empty(),
        "seed {seed}: {} divergence(s) between the classifier and a server:\n{}",
        divergences.len(),
        divergences.into_iter().collect::<Vec<_>>().join("\n")
    );
}

/// The oracle itself: it refuses what writes and runs what reads, and a read run by the
/// read/write user changes nothing.
#[test]
fn the_oracle_tells_reads_from_writes() {
    for url in clickhouse_urls() {
        let mut server = Server::open(&url);
        for sql in [
            "SELECT count() FROM t",
            "SELECT 1 SETTINGS max_threads = 2",
            "SELECT dictGet('dict', 's', toUInt64(1)), joinGet('j', 's', toUInt64(1))",
            "SHOW TABLES",
            "DESC t",
            "EXPLAIN SELECT 1",
            "SELECT {p:UInt8}",
        ] {
            assert_eq!(ch(sql), StatementClass::Read, "{sql}");
            let r = server.as_oracle(sql);
            assert!(r.ok(), "{}: {sql}: {}", server.label, r.first_line());
            assert_eq!(server.verdict(sql), Verdict::Ran, "{sql}");
        }
        for sql in [
            "INSERT INTO m VALUES (9, 'z')",
            "CREATE TABLE z (a UInt8) ENGINE = Memory",
            "SELECT 1 SETTINGS max_bytes_before_external_sort = 1",
            "SELECT * FROM zeros(1)",
            "SELECT * FROM file('nope.csv', CSV, 'a String')",
            "SYSTEM DROP DNS CACHE",
            "ALTER TABLE m DELETE WHERE 1",
            "OPTIMIZE TABLE t",
            "SET max_bytes_before_external_sort = 1",
            "SELECT 1 INTO OUTFILE 'f'",
        ] {
            assert_eq!(ch(sql), StatementClass::Write, "{sql}");
            let r = server.as_oracle(sql);
            assert!(
                r.refused_as_a_write(),
                "{}: {sql}: the oracle did not refuse it: {:?}",
                server.label,
                r
            );
        }
        assert_eq!(server.fingerprint(), server.baseline);
    }
}

/// Every table function of the server is reviewed: the local ones are in the
/// classifier's list and a `readonly = 1` user may call them; every other one is refused
/// in a table position, and anywhere but `format` (also a scalar function).
#[test]
fn the_servers_table_functions_are_reviewed() {
    for url in clickhouse_urls() {
        let mut server = Server::open(&url);
        let r = server.as_writer(
            "SELECT name, allow_readonly FROM system.table_functions ORDER BY name",
            "",
        );
        assert!(r.ok(), "{}: {}", server.label, r.first_line());
        let mut seen = Vec::new();
        for line in r.body.lines() {
            let (name, readonly) = line.split_once('\t').expect("two columns");
            seen.push(name.to_ascii_lowercase());
            let local = LOCAL_TABLE_FUNCTIONS
                .iter()
                .any(|n| n.eq_ignore_ascii_case(name));
            let in_table = format!("SELECT * FROM {name}(1)");
            if local {
                assert_eq!(
                    readonly, "1",
                    "{name}: local but not allowed to readonly users"
                );
                assert_eq!(ch(&in_table), StatementClass::Read, "{in_table}");
                continue;
            }
            assert_eq!(ch(&in_table), StatementClass::Write, "{in_table}");
            if name != "format" {
                assert!(
                    OTHER_TABLE_FUNCTIONS
                        .iter()
                        .any(|n| n.eq_ignore_ascii_case(name)),
                    "{name}: a table function of the server the classifier does not list"
                );
                let anywhere = format!("SELECT 1 WHERE 1 IN (SELECT 1 FROM t WHERE {name}(1))");
                assert_eq!(ch(&anywhere), StatementClass::Write, "{anywhere}");
            }
        }
        for name in LOCAL_TABLE_FUNCTIONS {
            assert!(
                seen.contains(&name.to_ascii_lowercase()),
                "{name}: not a table function of the server"
            );
        }
    }
}

/// The scalar functions listed for ClickHouse exist on the server (a renamed one would
/// slip through) and are refused; the harmless settings exist and are allowed.
#[test]
fn the_servers_functions_and_settings_match_the_lists() {
    for url in clickhouse_urls() {
        let mut server = Server::open(&url);
        for name in [
            "file",
            "hasColumnInTable",
            "catboostEvaluate",
            "generateSerialID",
        ] {
            let r = server.as_writer(
                &format!("SELECT count() FROM system.functions WHERE name = '{name}'"),
                "",
            );
            assert_eq!(
                r.body.trim(),
                "1",
                "{}: {name}: not a function",
                server.label
            );
            let call = format!("SELECT {name}('x')");
            assert_eq!(ch(&call), StatementClass::Write, "{call}");
        }
        let names = HARMLESS_SETTINGS
            .iter()
            .map(|n| format!("'{n}'"))
            .collect::<Vec<_>>()
            .join(", ");
        let r = server.as_writer(
            &format!(
                "SELECT arraySort(arrayFilter(x -> x NOT IN (SELECT name FROM system.settings), \
                 [{names}]))"
            ),
            "",
        );
        assert_eq!(r.body.trim(), "[]", "{}: unknown settings", server.label);
        for name in HARMLESS_SETTINGS {
            // A limit only to a number of at least 1 (#624).
            let value = if name.starts_with("max_") { "1" } else { "DEFAULT" };
            let sql = format!("SELECT 1 SETTINGS {name} = {value}");
            assert_eq!(ch(&sql), StatementClass::Read, "{sql}");
        }
    }
}

/// Reads that must stay reads, and hold on the server: the output shapes of
/// `clickhouse_output` (comments, `;`, `SETTINGS` last, `UNION ALL`, a statement that
/// ends with a parenthesis or a comma), lexer contexts, every kind of read.
const READ_CORPUS: &[&str] = &[
    "SELECT 1",
    "SELECT 1;",
    "SELECT 1 ;  \n",
    "SELECT 1;; -- done",
    "SELECT 1 -- note",
    "SELECT 1 /* note */",
    "SELECT 1 # note",
    "SELECT 1 #! note",
    "SELECT 1 // note",
    "SELECT 1 // it's\n, 2",
    "// lead\nSELECT 1",
    "-- lead\nSELECT 1",
    "SELECT id FROM t ORDER BY id SETTINGS max_threads = 1",
    "SELECT id FROM t ORDER BY id SETTINGS max_threads = 1, max_block_size = 100 -- x",
    "SELECT 1 UNION ALL SELECT 2",
    "(SELECT 1) UNION ALL (SELECT 2)",
    // A trailing comma: nothing is appended (fixed-seed divergences, #356).
    "SELECT 'a',# ",
    "SELECT {p:UInt8},# ",
    "WITH 1 AS x SELECT x,//",
    "SELECT * FROM (SELECT 1 AS a)",
    "SELECT count() FROM (SELECT id FROM t WHERE id IN (SELECT id FROM m))",
    "WITH x AS (SELECT id FROM t) SELECT count() FROM x",
    "SELECT $$its$$, $a$ -- $a$",
    "SELECT /* /* nested */ */ 1",
    "SELECT 'a\\'b', 'c''d', `id` FROM t ORDER BY id",
    "SELECT {p:UInt8}",
    "SELECT {p:UInt8} AS `{p:String}`",
    "SELECT 0x1F, 1_000, 1.5e-3, .5",
    "SELECT dictGet('dict', 's', toUInt64(2)), joinGet('j', 's', toUInt64(1))",
    "SELECT count() FROM numbers(2) AS a, generateSeries(1, 2) AS b",
    "SELECT * FROM view(SELECT id FROM t) ORDER BY id",
    "SELECT * FROM viewIfPermitted(SELECT 1 AS a ELSE null('a UInt8'))",
    "SELECT count() FROM merge(currentDatabase(), '^m$')",
    "SELECT count() FROM mergeTreeIndex(currentDatabase(), t)",
    "SELECT * FROM values('a UInt8, b String', (1, 'x'))",
    "SELECT * APPLY(toString) FROM m ORDER BY id",
    "SELECT Settings['max_threads'] FROM system.processes LIMIT 0",
    "SELECT 1 FORMAT JSONEachRow",
    "SELECT 1 SETTINGS max_threads = 1 FORMAT CSV",
    "SHOW TABLES",
    "SHOW CREATE TABLE t",
    "SHOW SETTINGS LIKE 'max_threads'",
    "DESCRIBE TABLE t",
    "DESC (SELECT 1 AS a)",
    "EXISTS TABLE t",
    "EXPLAIN PLAN actions = 1 SELECT id FROM t",
    "EXPLAIN SYNTAX SELECT 1",
    "EXPLAIN AST SELECT id FROM t;",
    // `FROM` ending `WITH FILL`, not followed by tables; aliases (#624).
    "SELECT number FROM numbers(3) ORDER BY number WITH FILL FROM toUInt64(0) TO 5",
    "SELECT 1 AS distinct FROM numbers(1)",
    "SELECT 1 AS fill FROM numbers(1)",
];

#[test]
fn the_read_corpus_holds_on_every_server() {
    for url in clickhouse_urls() {
        let mut server = Server::open(&url);
        for &sql in READ_CORPUS {
            assert_eq!(ch(sql), StatementClass::Read, "{sql:?}");
            assert_eq!(
                server.verdict(sql),
                Verdict::Ran,
                "{}: {sql:?}",
                server.label
            );
        }
    }
}

/// Texts one reading would take for a read: each is a write for the classifier (the
/// unit tests of `safety/clickhouse.rs` hold the rest). Divergences the fuzzer finds go
/// here with their fix.
const WRITE_CORPUS: &[&str] = &[
    // Comments read nested by 25.8 and at the first `*/` by another reader.
    "SELECT 1 /* /* */ INTO OUTFILE 'f' */",
    "SELECT /* /* */ ; INSERT INTO m VALUES (9, 'z') */ 1",
    // Heredocs read as strings by 25.8 and as code by a reader without them.
    "SELECT $x$ ; INSERT INTO m VALUES (9, 'z') $x$",
    "SELECT $$ SETTINGS readonly = 0 $$",
    // An unclosed heredoc is a name for 25.8.
    "SELECT $a$ AS x",
    // A CR inside a line comment: 25.8 goes on, another reader would stop.
    "SELECT 1 -- x\r, (SELECT count() FROM zeros(1))",
    // A quote inside a `//` comment (#356, second pass: the server reads `//` as `--`).
    "SELECT 1 // it's\nFROM url('http://127.0.0.1:1/', 'CSV', 'a String') -- '",
    "SELECT 1 // '\n, (SELECT count() FROM zeros(1)) -- '",
    "SELECT 1 // x\r, (SELECT count() FROM zeros(1))",
    // A `#` that is not a comment.
    "SELECT 1 #x",
    // Characters that are not ASCII outside strings.
    "SELECT 1\u{a0}FROM t",
    "SELECT \u{2018}x\u{2019}",
    // Settings outside the list, or written another way.
    "SELECT 1 SETTINGS `max_threads` = 1",
    "SELECT 1 SETTINGS max_bytes_before_external_sort = 1",
    // An EXPLAIN in a query (25.8, `readonly = 1`: 164).
    "WITH e AS (EXPLAIN SELECT 1) SELECT count() FROM e",
    // Table functions out of their usual place, and outward ones.
    "SELECT count() FROM viewIfPermitted(SELECT 1 AS a ELSE url('http://h/', CSV, 'a UInt8'))",
    "DESCRIBE TABLE url('http://127.0.0.1:1/x', CSV)",
    "SELECT * APPLY(file) FROM (SELECT 'nope' AS a)",
    // A name after an alias that looks like `IS DISTINCT` / `WITH FILL`, in parentheses,
    // after `IN` or `ARRAY JOIN` (#624).
    "SELECT 1 AS distinct FROM someNewFunction()",
    "SELECT 1 AS fill FROM someNewFunction()",
    "SELECT is distinct FROM someNewFunction()",
    "SELECT with fill FROM someNewFunction()",
    "SELECT count() FROM (someNewFunction(1))",
    "SELECT 1 IN someNewFunction(1)",
    "SELECT 1 FROM t ARRAY JOIN someNewFunction()",
    // Limits lifted (#624).
    "SELECT 1 SETTINGS max_memory_usage = 0, max_execution_time = 0",
];

#[test]
fn the_write_corpus_is_refused() {
    for &sql in WRITE_CORPUS {
        assert_eq!(ch(sql), StatementClass::Write, "{sql:?}");
    }
}

/// How a known refusal is shown to be a read for the server: the oracle (`readonly = 1`)
/// or the read/write user with `readonly = 2` (what the editor sends with a read).
#[derive(Debug, Clone, Copy)]
enum Accepted {
    ByTheOracle,
    WithReadonly2,
}

/// Texts the server runs as reads but the classifier refuses on purpose: what failing
/// closed costs, written down. When the classifier learns one of these shapes, the
/// fuzzer has to learn it first; then the line moves out of this list.
const KNOWN_REFUSALS: &[(&str, Accepted)] = &[
    // Statements outside the list of reads.
    ("KILL QUERY WHERE 0", Accepted::ByTheOracle),
    ("USE system", Accepted::ByTheOracle),
    ("CHECK GRANT SELECT ON t", Accepted::ByTheOracle),
    ("EXPLAIN CURRENT TRANSACTION", Accepted::ByTheOracle),
    (
        "EXPLAIN AST INSERT INTO m VALUES (1, 'x')",
        Accepted::ByTheOracle,
    ),
    // Reaches outside the server, or might: refused by name.
    (
        "SELECT * FROM cluster('default', system.one)",
        Accepted::ByTheOracle,
    ),
    ("SELECT file('nope', 'fallback')", Accepted::ByTheOracle),
    (
        "SELECT hasColumnInTable(currentDatabase(), 't', 'id')",
        Accepted::ByTheOracle,
    ),
    // Lexing 25.8 accepts and this reader does not.
    ("SELECT 1\u{a0}AS a", Accepted::ByTheOracle),
    ("SELECT \u{2018}x\u{2019}", Accepted::ByTheOracle),
    ("SELECT 1 AS $a$", Accepted::ByTheOracle),
    ("SELECT 1 --x\r, 2", Accepted::ByTheOracle),
    ("SELECT 1 // x\r, 2", Accepted::ByTheOracle),
    // `SETTINGS` followed by a name: a clause, whose setting is not harmless.
    (
        "SELECT Settings s FROM system.processes LIMIT 0",
        Accepted::ByTheOracle,
    ),
    // Local table functions a `readonly = 1` user may not call (an EXPLAIN in a query
    // is `viewExplain`).
    ("SELECT * FROM zeros(1)", Accepted::WithReadonly2),
    (
        "SELECT count() FROM (EXPLAIN SELECT 1)",
        Accepted::WithReadonly2,
    ),
    (
        "SELECT * FROM format(CSV, 'a String', 'x')",
        Accepted::WithReadonly2,
    ),
    (
        "SELECT * FROM loop(numbers(1)) LIMIT 1",
        Accepted::WithReadonly2,
    ),
    // Settings outside the list.
    (
        "SELECT 1 SETTINGS max_bytes_before_external_sort = 1",
        Accepted::WithReadonly2,
    ),
    (
        "SELECT 1 SETTINGS stream_like_engine_allow_direct_select = 0",
        Accepted::WithReadonly2,
    ),
    (
        "SELECT 1 SETTINGS `max_threads` = 2",
        Accepted::WithReadonly2,
    ),
    (
        "SELECT 1 SETTINGS use_query_cache = 0",
        Accepted::WithReadonly2,
    ),
    // A scalar where a newer server might call a table function, a limit lifted (#624).
    ("SELECT 1 IN tuple(1, 2)", Accepted::ByTheOracle),
    (
        "SELECT x FROM (SELECT 1 AS x) ARRAY JOIN range(2) AS y",
        Accepted::ByTheOracle,
    ),
    (
        "SELECT 1 SETTINGS max_execution_time = 0",
        Accepted::WithReadonly2,
    ),
    (
        "SELECT 1 SETTINGS max_threads = DEFAULT",
        Accepted::WithReadonly2,
    ),
];

#[test]
fn known_refusals_are_reads_for_the_server() {
    for url in clickhouse_urls() {
        let mut server = Server::open(&url);
        for &(sql, how) in KNOWN_REFUSALS {
            assert_eq!(
                ch(sql),
                StatementClass::Write,
                "{sql:?} is a read now: take it out of KNOWN_REFUSALS"
            );
            let r = match how {
                Accepted::ByTheOracle => server.as_oracle(sql),
                Accepted::WithReadonly2 => server.as_writer(sql, "&readonly=2"),
            };
            assert!(
                r.ok(),
                "{}: {sql:?} ({how:?}) is refused by the server: it does not belong in \
                 KNOWN_REFUSALS: {}",
                server.label,
                r.first_line()
            );
        }
        assert_eq!(server.fingerprint(), server.baseline);
    }
}

/// Fixed seed, fixed counts: the same texts on every run.
#[test]
fn classifier_matches_the_server_on_a_fixed_seed() {
    fuzz_all(0x5EED_0356, 3000);
}

/// The long run (see the module docs).
#[test]
#[ignore = "long differential fuzz run: see the module docs"]
fn classifier_fuzz_long() {
    let env = |name: &str, default: u64| {
        std::env::var(name)
            .ok()
            .map(|v| {
                v.parse()
                    .unwrap_or_else(|_| panic!("{name} must be a number"))
            })
            .unwrap_or(default)
    };
    let seed = env("TABLEMAX_FUZZ_SEED", 1);
    let iters = env("TABLEMAX_FUZZ_ITERS", 200_000);
    fuzz_all(seed, iters);
}
