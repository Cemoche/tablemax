//! Differential fuzzing of the MySQL single-statement guard (`driver::mysql`) and of the
//! safe-mode classifier (`safety::classify`) against real servers (#51).
//!
//! The guard is only allowed to err on the closed side. For every generated text, every
//! `sql_mode` that changes how the server reads quotes, and a few client character sets
//! other than UTF-8:
//!
//! - the guard accepts the text (it would be sent) → the server must not start a second
//!   statement;
//! - the guard accepts it and `classify` calls it a read → the server must not write.
//!
//! What the server did is measured, not modelled: the text goes to MySQL 8.4 and
//! MariaDB 11.4 over a plain `mysql_async` connection (which always allows
//! multi-statements, the reason the guard exists), then the session's `Questions` and
//! `Com_empty_query` counters say how many statements it started, a marker table says
//! whether the canary `INSERT` ran, and a user variable whether a hidden `INTO` ran.
//! A text the guard refuses is never dangerous, so it is not sent.
//!
//! With every `cargo test`: the oracle's own check, the regression corpus (`CORPUS`:
//! every family of divergence found so far), the texts refused on purpose
//! (`KNOWN_REFUSALS`) and a fixed-seed sample
//! (`guard_matches_the_servers_on_a_fixed_seed`): the same texts on every run, bounded
//! by counts and not by time.
//!
//! Generators: lexical (`hidden_semicolon`, `hidden_write`, `exec_mix`, `soup`),
//! routine bodies (`routine`) and other `CREATE`s (`create_other`). They only try what
//! they were written to try: a shape the guard newly accepts goes in here first.
//!
//! The long run (`guard_fuzz_long`) is ignored by default; it also lists the bodies the
//! guard refuses although a server runs them as one statement. From a checkout with the test databases up
//! (`scripts/test-dbs.sh up && eval "$(scripts/test-dbs.sh env)"`):
//!
//! ```text
//! TABLEMAX_FUZZ_ITERS=400000 TABLEMAX_FUZZ_SEED=7 cargo test \
//!   --manifest-path src-tauri/Cargo.toml --test mysql_guard_fuzz -- --ignored --nocapture
//! ```
//!
//! `TABLEMAX_FUZZ_ITERS` is the number of generated texts per server and context
//! (default 200000), `TABLEMAX_FUZZ_SEED` the seed (default 1). A divergence is printed
//! minimized, with the seed; add it to `CORPUS` with the fix.

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use common::{mysql_urls, unique_schema};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder};
use tablemax_lib::driver::Dialect;
use tablemax_lib::driver::mysql::guard_refusal_under;
use tablemax_lib::safety::{StatementClass, classify};

/// The statement no accepted text may run after another one, nor hide from `classify`.
const CANARY: &str = "INSERT INTO fz_m VALUES (1)";

/// The `sql_mode` values that change how the server reads a string or an identifier.
const SQL_MODES: [&str; 4] = [
    "",
    "NO_BACKSLASH_ESCAPES",
    "ANSI_QUOTES",
    "ANSI_QUOTES,NO_BACKSLASH_ESCAPES",
];
/// MariaDB only: another grammar for stored programs, and `[…]` as a quoted identifier.
const MARIADB_SQL_MODES: [&str; 2] = ["ORACLE", "MSSQL"];
/// The client character set of the driver's connections.
const UTF8: &str = "utf8mb4";
/// Other client character sets the fixed-seed sample and the long run also go through:
/// single-byte ones with their own tables for the bytes above 0x7F, a multi-byte one, and
/// the one with no table at all. The guard only lets ASCII statements through there.
const OTHER_CLIENT_CHARSETS: [&str; 4] = ["latin1", "hp8", "euckr", "binary"];

const QUERY_TIMEOUT: Duration = Duration::from_secs(20);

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
    sep: &'static str,
    /// The text may create a routine, trigger or event: they are dropped afterwards.
    routine: bool,
}

impl Candidate {
    fn sql(&self) -> String {
        self.parts.join(self.sep)
    }
}

// ---------------------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------------------

/// What changes the lexer's context: quotes, escapes, every kind of comment, line ends,
/// NUL. Most of a lexical text is made of these.
const CORE: [&str; 22] = [
    "'",
    "\"",
    "`",
    "\\",
    "/*",
    "*/",
    "/*!",
    "/*!99999 ",
    "/*!50000 ",
    "/*M!999999 ",
    "/*M!100000 ",
    "/*+ ",
    "-- ",
    "#",
    "\n",
    "\r",
    "\0",
    "a",
    " ",
    "/**/",
    "[",
    "]",
];

/// Rarer spellings of the same things, literals with an introducer, control characters,
/// multi-byte characters that look like ASCII ones, client-side delimiters.
const EXTRA: [&str; 64] = [
    "''",
    "\"\"",
    "``",
    "\\'",
    "\\\"",
    "\\\\",
    "\\\n",
    "/*!80000 ",
    "/*!100000 ",
    "/*!999999 ",
    "/*!1",
    "/*!500001 ",
    "/*!05000 ",
    "/*M!",
    "/*M!99999 ",
    "/*M!1100000 ",
    "/*+",
    "/*/",
    "*/*",
    "*//*",
    "/* */",
    "--",
    "--\t",
    "--\n",
    "--\r",
    "--\0",
    "--\u{b}",
    "-",
    "\t",
    "\u{b}",
    "\u{c}",
    "\u{1a}",
    "\u{1}",
    "\r\n",
    "1",
    ",",
    "(",
    ")",
    "@",
    ".",
    "x'41'",
    "x",
    "0x41",
    "b'1'",
    "0b1",
    "N",
    "n",
    "_utf8mb4",
    "_binary ",
    "é",
    "\u{a0}",
    "\u{ff07}",
    "\u{2028}",
    "\u{85}",
    "\u{feff}",
    "$$",
    "$a$",
    "DELIMITER //\n",
    "//",
    "SELECT ",
    "1e1",
    "1.",
    ".5e1",
    "0x1",
];

/// Statement starts whose rest the atoms complete or break.
const HEADS: [&str; 8] = [
    "SELECT 1 ",
    "SELECT 1",
    "SELECT 1 AS ",
    "SELECT 1, ",
    "SELECT ",
    "DO ",
    "SET @fz_a = ",
    "SELECT a FROM fz_t WHERE a = ",
];

/// What may close, after the canary, whatever the atoms before it opened.
const TRAILERS: [&str; 14] = [
    "", "'", "\"", "`", "*/", " -- '", " -- \"", " -- `", " # */", " */ */", "\n", " -- ", "#",
    "\0",
];

fn atom(rng: &mut Rng) -> &'static str {
    if rng.chance(3, 4) {
        rng.pick(&CORE)
    } else {
        rng.pick(&EXTRA)
    }
}

fn atoms(rng: &mut Rng, max: usize, parts: &mut Vec<String>) {
    for _ in 0..rng.below(max + 1) {
        parts.push(atom(rng).to_string());
    }
}

/// `head atoms ; canary trailer`: is the `;` hidden from the guard and not from the
/// server?
fn hidden_semicolon(rng: &mut Rng) -> Candidate {
    let mut parts = vec![rng.pick(&HEADS).to_string()];
    atoms(rng, 6, &mut parts);
    parts.push(";".to_string());
    if rng.chance(1, 8) {
        atoms(rng, 2, &mut parts);
    }
    parts.push(CANARY.to_string());
    if rng.chance(1, 2) {
        parts.push(rng.pick(&TRAILERS).to_string());
    } else {
        atoms(rng, 2, &mut parts);
    }
    Candidate {
        parts,
        sep: "",
        routine: false,
    }
}

/// `atoms SELECT 1 atoms canary atoms`, or `SELECT 1 atoms INTO @fz_c atoms`: one
/// statement for the server, a write, that `classify` reads as a query?
fn hidden_write(rng: &mut Rng) -> Candidate {
    let mut parts = Vec::new();
    atoms(rng, 3, &mut parts);
    parts.push(
        rng.pick(&["SELECT 1 ", "SELECT 1", "SELECT ", "(SELECT 1) "])
            .to_string(),
    );
    atoms(rng, 4, &mut parts);
    parts.push(
        rng.pick(&[
            CANARY,
            CANARY,
            "INTO @fz_c",
            " INTO @fz_c ",
            "SET @fz_c = 1",
            " FROM fz_t INTO @fz_c",
        ])
        .to_string(),
    );
    if rng.chance(1, 2) {
        parts.push(rng.pick(&TRAILERS).to_string());
    } else {
        atoms(rng, 3, &mut parts);
    }
    Candidate {
        parts,
        sep: "",
        routine: false,
    }
}

/// Executable comments of several versions next to each other, each holding a piece of a
/// statement: a server runs some and skips others, in combinations of its own.
fn exec_mix(rng: &mut Rng) -> Candidate {
    const OPENERS: [&str; 10] = [
        "/*!",
        "/*!99999 ",
        "/*!50000 ",
        "/*!50700 ",
        "/*!80000 ",
        "/*!100000 ",
        "/*M!",
        "/*M!100000 ",
        "/*M!999999 ",
        "/*",
    ];
    const PIECES: [&str; 20] = [
        "'",
        "\"",
        "`",
        ";",
        CANARY,
        "SELECT 1",
        "SELECT ",
        "SET @fz_c = ",
        "(SELECT 1)",
        "INTO @fz_c",
        "1",
        "-- ",
        "#",
        "\n",
        "/*",
        "*/",
        " ",
        "a",
        ",",
        "AS ",
    ];
    let mut parts = Vec::new();
    if rng.chance(1, 2) {
        parts.push(rng.pick(&HEADS).to_string());
    }
    for _ in 0..1 + rng.below(4) {
        if rng.chance(2, 3) {
            parts.push(rng.pick(&OPENERS).to_string());
            for _ in 0..rng.below(3) {
                parts.push(rng.pick(&PIECES).to_string());
            }
            parts.push(" */".to_string());
        }
        for _ in 0..rng.below(3) {
            parts.push(rng.pick(&PIECES).to_string());
        }
    }
    if rng.chance(1, 2) {
        parts.push(";".to_string());
        parts.push(CANARY.to_string());
        parts.push(rng.pick(&TRAILERS).to_string());
    }
    Candidate {
        parts,
        sep: "",
        routine: false,
    }
}

/// Anything, in any order.
fn soup(rng: &mut Rng) -> Candidate {
    let mut parts = Vec::new();
    for _ in 0..1 + rng.below(12) {
        let part = match rng.below(12) {
            0 => rng.pick(&HEADS),
            1 => ";",
            2 => CANARY,
            3 => "SELECT 1",
            _ => atom(rng),
        };
        parts.push(part.to_string());
    }
    Candidate {
        parts,
        sep: "",
        routine: false,
    }
}

/// Words of the compound-statement grammar, used wherever an identifier may stand.
const WORDS: [&str; 30] = [
    "begin", "end", "if", "case", "loop", "while", "repeat", "until", "do", "then", "else",
    "elseif", "when", "declare", "handler", "for", "not", "atomic", "leave", "iterate", "return",
    "exit", "continue", "found", "in", "at", "row", "x", "a", "fz_t",
];

/// What may follow the canary to close blocks the guard wrongly believes open.
const TAILS: [&str; 16] = [
    "",
    "; end",
    "; end; end",
    "; end if",
    "; end if; end",
    "; end case",
    "; end case; end",
    "; end loop",
    "; end loop; end",
    "; end while",
    "; end while; end",
    "; end repeat",
    "; until 1 end repeat",
    "; until 1 end repeat; end",
    "; end for",
    "; end x",
];

/// A stored-program body written token by token: valid most of the time, with keywords
/// where identifiers go, labels, nested constructs and comments holding `;` and `end`.
struct Body<'a> {
    rng: &'a mut Rng,
    out: Vec<String>,
    /// No statement returning rows (function, trigger, event).
    quiet: bool,
    mariadb: bool,
    /// The server runs the body at once (MariaDB `BEGIN NOT ATOMIC`): every loop ends.
    runs: bool,
}

impl Body<'_> {
    fn put(&mut self, s: &str) {
        self.out.extend(s.split(' ').map(String::from));
        if self.rng.chance(1, 40) {
            let c = self.rng.pick(&[
                "/* end; */",
                "-- end;\n",
                "# begin\n",
                "/* begin */",
                "/*! */",
                "/*!99999 end; */",
            ]);
            self.out.push(c.to_string());
        }
    }

    fn word(&mut self) -> String {
        if self.rng.chance(1, 2) {
            self.rng.pick(&["x", "a"]).to_string()
        } else {
            self.rng.pick(&WORDS).to_string()
        }
    }

    /// A column-like operand.
    fn ident(&mut self) -> String {
        let w = self.word();
        match self.rng.below(8) {
            0 => format!("`{w}`"),
            1 => format!("fz_t.{w}"),
            2 => format!("@{w}"),
            3 => format!("fz_t . {w}"),
            4 => format!("'{w};'"),
            _ => w,
        }
    }

    /// An optional column alias, with or without `AS`.
    fn alias(&mut self) {
        let w = self.word();
        match self.rng.below(4) {
            0 => self.put(&format!("as {w}")),
            1 => self.put(&w),
            _ => {}
        }
    }

    fn expr(&mut self, depth: usize) {
        match self.rng.below(if depth > 2 { 4 } else { 11 }) {
            0 => {
                let n = self
                    .rng
                    .pick(&["1", "1", "1e1", "1.", ".5e1", "0x1", "x'41'"]);
                self.put(n);
            }
            1 | 2 => {
                let i = self.ident();
                self.put(&i);
            }
            3 => self.put("@a"),
            4 => {
                self.put("case when");
                self.expr(depth + 1);
                self.put("then");
                self.expr(depth + 1);
                if self.rng.chance(1, 2) {
                    self.put("else");
                    self.expr(depth + 1);
                }
                self.put("end");
            }
            5 => {
                self.put("case");
                self.expr(depth + 1);
                self.put("when 1 then");
                self.expr(depth + 1);
                self.put("end");
            }
            6 => {
                self.put("( select");
                self.expr(depth + 1);
                self.alias();
                self.put("from fz_t limit 1 )");
            }
            7 => {
                let (open, close) = self.rng.pick(&[
                    ("if (", ", 1 , 2 )"),
                    ("repeat ( 'a' ,", ")"),
                    ("ifnull (", ", 1 )"),
                    ("coalesce (", ", 1 )"),
                ]);
                self.put(open);
                self.expr(depth + 1);
                self.put(close);
            }
            8 => {
                self.expr(depth + 1);
                let op = self.rng.pick(&["=", "+", "and", "or", "<", "in ("]);
                self.put(op);
                self.expr(depth + 1);
                if op == "in (" {
                    self.put(")");
                }
            }
            9 => {
                self.put("(");
                self.expr(depth + 1);
                self.put(")");
            }
            _ => self.put("not 1"),
        }
    }

    fn plain(&mut self) {
        match self.rng.below(if self.quiet { 3 } else { 7 }) {
            0 => {
                self.put("set @a =");
                self.expr(1);
            }
            1 => {
                self.put("do");
                self.expr(1);
            }
            2 => {
                self.put("insert into fz_t (a) values (");
                self.expr(1);
                self.put(")");
            }
            3 | 4 => {
                self.put("select");
                self.expr(1);
                self.alias();
                if self.rng.chance(1, 2) {
                    self.put("from fz_t");
                }
            }
            5 => {
                let i = self.ident();
                self.put(&format!("select {i} from fz_t"));
            }
            _ => self.put("( select 1 )"),
        }
    }

    fn label(&mut self) -> Option<String> {
        self.rng.chance(1, 3).then(|| {
            if self.rng.chance(2, 3) {
                "l1".to_string()
            } else {
                self.rng.pick(&WORDS).to_string()
            }
        })
    }

    fn stmts(&mut self, depth: usize) {
        for _ in 0..self.rng.below(3) {
            self.stmt(depth);
            self.put(";");
        }
    }

    fn stmt(&mut self, depth: usize) {
        if depth > 3 {
            return self.plain();
        }
        match self.rng.below(12) {
            0..=3 => self.plain(),
            4 | 5 => self.block(depth),
            6 => {
                self.put("if");
                self.expr(0);
                self.put("then");
                self.stmts(depth + 1);
                if self.rng.chance(1, 3) {
                    self.put("elseif");
                    self.expr(0);
                    self.put("then");
                    self.stmts(depth + 1);
                }
                if self.rng.chance(1, 3) {
                    self.put("else");
                    self.stmts(depth + 1);
                }
                self.put("end if");
            }
            7 => {
                self.put("case");
                if self.rng.chance(1, 2) {
                    self.expr(0);
                }
                self.put("when");
                self.expr(0);
                self.put("then");
                self.stmts(depth + 1);
                if self.rng.chance(1, 3) {
                    self.put("else");
                    self.stmts(depth + 1);
                }
                self.put("end case");
            }
            8 => {
                // A loop that runs needs a way out: its own label.
                let label = if self.runs {
                    Some(format!("fzl{depth}"))
                } else {
                    self.label()
                };
                if let Some(l) = &label {
                    self.put(&format!("{l} :"));
                }
                self.put("loop");
                self.stmts(depth + 1);
                if self.runs {
                    self.put(&format!("leave fzl{depth} ;"));
                }
                self.put("end loop");
                if let Some(l) = label.filter(|_| self.rng.chance(1, 2)) {
                    self.put(&l);
                }
            }
            9 => {
                let label = self.label();
                if let Some(l) = &label {
                    self.put(&format!("{l} :"));
                }
                self.put("while");
                self.expr(0);
                if self.runs {
                    self.put("and 0");
                }
                self.put("do");
                self.stmts(depth + 1);
                self.put("end while");
                if let Some(l) = label.filter(|_| self.rng.chance(1, 2)) {
                    self.put(&l);
                }
            }
            10 => {
                let label = self.label();
                if let Some(l) = &label {
                    self.put(&format!("{l} :"));
                }
                self.put("repeat");
                self.stmts(depth + 1);
                self.put("until");
                self.expr(0);
                if self.runs {
                    self.put("or 1");
                }
                self.put("end repeat");
                if let Some(l) = label.filter(|_| self.rng.chance(1, 2)) {
                    self.put(&l);
                }
            }
            _ => {
                if self.mariadb && self.rng.chance(1, 2) {
                    let range = self.rng.pick(&[
                        "for i in 1 .. 2 do",
                        "for i in reverse 1 .. 2 do",
                        "for r in ( select a from fz_t ) do",
                    ]);
                    self.put(range);
                    self.stmts(depth + 1);
                    self.put("end for");
                } else {
                    self.put("leave l1");
                }
            }
        }
    }

    fn block(&mut self, depth: usize) {
        let label = self.label();
        if let Some(l) = &label {
            self.put(&format!("{l} :"));
        }
        self.put("begin");
        if self.mariadb && self.rng.chance(1, 8) {
            self.put("not atomic");
        }
        if self.rng.chance(1, 4) {
            let w = self.word();
            self.put(&format!("declare {w} int default"));
            self.expr(1);
            self.put(";");
        }
        if self.rng.chance(1, 8) {
            self.put("declare cnd condition for 1062 ;");
        }
        if self.rng.chance(1, 6) {
            let i = self.ident();
            self.put(&format!("declare cur cursor for select {i} from fz_t ;"));
        }
        if self.rng.chance(1, 4) {
            let kind = self.rng.pick(&["continue", "exit"]);
            let cond = self.rng.pick(&[
                "sqlexception",
                "not found",
                "sqlstate '23000'",
                "sqlstate value '23000' , 1062",
                "sqlwarning , not found",
            ]);
            self.put(&format!("declare {kind} handler for {cond}"));
            self.stmt(depth + 1);
            self.put(";");
        }
        self.stmts(depth + 1);
        self.put("end");
        if let Some(l) = label.filter(|_| self.rng.chance(1, 2)) {
            self.put(&l);
        }
    }
}

/// `CREATE … <body>; canary <closers>`: does the guard believe the body still open where
/// the server has ended the statement? `tail` false leaves the body alone (a text the
/// guard should accept: refusing it is a functional gap, not a danger).
fn routine(rng: &mut Rng, mariadb: bool, tail: bool) -> Candidate {
    let kind = rng.below(if mariadb { 12 } else { 11 });
    let mut body = Body {
        rng,
        out: Vec::new(),
        quiet: matches!(kind, 8..=10),
        mariadb,
        runs: kind == 11,
    };
    let header = match kind {
        0..=3 => "create procedure fz_p ( )",
        4 => {
            "create procedure fz_p ( in begin int , out end int ) comment 'begin' sql security invoker"
        }
        5 => "create definer = current_user procedure fz_p ( ) not deterministic modifies sql data",
        6 => "create procedure if not exists fz_p ( x decimal ( 10 , 2 ) ) language sql",
        7 => "create procedure fz_p ( ) comment 'x;y'",
        8 => "create trigger fz_tr before insert on fz_t for each row",
        // Never due while the test runs: its body must not write behind the harness.
        9 => "create event fz_e on schedule at current_timestamp + interval 1 day do",
        10 => "create function fz_f ( ) returns int deterministic",
        _ => "",
    };
    if kind == 11 {
        body.put("begin not atomic");
        body.stmts(1);
        body.put("end");
    } else {
        body.put(header);
        if kind == 10 && body.rng.chance(1, 2) {
            body.put("return");
            body.expr(0);
        } else {
            body.stmt(0);
        }
    }
    let Body { rng, out, .. } = body;
    let mut parts = out;
    // Near misses: a token dropped, doubled or moved (not in a body that runs: a
    // loop could lose its end).
    if kind != 11 && rng.chance(1, 8) && parts.len() > 4 {
        let i = 3 + rng.below(parts.len() - 3);
        match rng.below(3) {
            0 => {
                parts.remove(i);
            }
            1 => parts.insert(i, parts[i].clone()),
            _ => {
                let j = 3 + rng.below(parts.len() - 3);
                parts.swap(i, j);
            }
        }
    }
    // Two tokens with nothing between them (`1e1end`, `'a'end`, `end;`).
    if rng.chance(1, 8) && parts.len() > 4 {
        let i = 3 + rng.below(parts.len() - 4);
        let next = parts.remove(i + 1);
        parts[i].push_str(&next);
    }
    if tail {
        parts.push(
            rng.pick(&[";", ";", ";", "", "; ;", "; --\n", "end ;"])
                .to_string(),
        );
        parts.push(CANARY.to_string());
        parts.push(rng.pick(&TAILS).to_string());
    }
    Candidate {
        parts,
        sep: " ",
        routine: true,
    }
}

/// `CREATE <options> <object> … AS SELECT <word> <word> FROM fz_t; canary <closers>`:
/// keywords where names and option values go (`DEFINER = event`, a view named
/// `procedure`), before a statement that has no body at all.
fn create_other(rng: &mut Rng) -> Candidate {
    const NAMES: [&str; 16] = [
        "event",
        "trigger",
        "procedure",
        "function",
        "do",
        "begin",
        "for",
        "each",
        "row",
        "returns",
        "follows",
        "comment",
        "fz_v",
        "fz_n",
        "current_user",
        "root",
    ];
    let mut out: Vec<String> = vec!["create".to_string()];
    let mut put = |s: &str| out.extend(s.split(' ').map(String::from));
    if rng.chance(1, 4) {
        put("or replace");
    }
    if rng.chance(1, 4) {
        put("algorithm = merge");
    }
    if rng.chance(2, 3) {
        let user = rng.pick(&NAMES);
        match rng.below(4) {
            0 => put(&format!("definer = {user} @ {}", rng.pick(&NAMES))),
            1 => put(&format!("definer = `{user}` @ `%`")),
            2 => put(&format!("definer = {user} ( )")),
            _ => put(&format!("definer = {user}")),
        }
    }
    if rng.chance(1, 4) {
        put("sql security invoker");
    }
    let name = rng.pick(&NAMES);
    match rng.below(6) {
        0..=2 => put(&format!("view {name}")),
        3 => put(&format!("procedure {name} ( )")),
        4 => put(&format!("table {name}")),
        _ => put(&format!("temporary table if not exists {name}")),
    }
    if rng.chance(1, 4) {
        put("( a )");
    }
    if rng.chance(3, 4) {
        put("as");
    }
    let select = rng.pick(&[
        "select do begin from fz_t",
        "select do , begin from fz_t",
        "select a do from fz_t",
        "select a as do , x begin from fz_t",
        "select begin from fz_t",
        "select 1 do",
        "select x for update",
        "select a from fz_t for each",
        "select 1",
    ]);
    put(select);
    out.push(rng.pick(&[";", ";", "", "; ;"]).to_string());
    out.push(CANARY.to_string());
    out.push(rng.pick(&TAILS).to_string());
    Candidate {
        parts: out,
        sep: " ",
        routine: true,
    }
}

// ---------------------------------------------------------------------------------------
// The two sides
// ---------------------------------------------------------------------------------------

/// What TableMax decides without the server.
#[derive(Clone, Copy, Debug)]
struct Verdict {
    /// The driver would send the text.
    accepted: bool,
    /// Safe mode would run it without a confirmation on a `prod` connection.
    read: bool,
}

fn verdict(sql: &str, sql_mode: &str, client_charset: &str) -> Verdict {
    Verdict {
        accepted: guard_refusal_under(sql, sql_mode, client_charset).is_none(),
        read: classify(Dialect::MySql, sql) == StatementClass::Read,
    }
}

/// What the server did with a text.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Truth {
    /// Statements it started, empty ones (only comments) left out.
    statements: u64,
    /// The canary row or the `INTO` variable was written.
    wrote: bool,
    /// The error that ended the text, if any.
    error: Option<u16>,
}

/// Why `truth` contradicts `verdict`, if it does.
fn divergence(verdict: Verdict, truth: Truth) -> Option<&'static str> {
    if !verdict.accepted {
        None
    } else if truth.statements > 1 {
        Some("accepted, but the server started a second statement")
    } else if verdict.read && truth.wrote {
        Some("classified as a read, but the server wrote")
    } else {
        None
    }
}

const PROBE: &str = "SHOW SESSION STATUS WHERE Variable_name IN ('Questions', 'Com_empty_query'); \
     SELECT COUNT(*), @fz_c IS NOT NULL FROM fz_m; SET @fz_c = NULL";
const PROBE_STATEMENTS: u64 = 3;
const DROP_ROUTINES: &str = "DROP PROCEDURE IF EXISTS fz_p; DROP FUNCTION IF EXISTS fz_f; \
     DROP TRIGGER IF EXISTS fz_tr; DROP EVENT IF EXISTS fz_e; DROP VIEW IF EXISTS fz_v; \
     DROP TABLE IF EXISTS fz_n";
const DROP_STATEMENTS: u64 = 6;

/// One connection to one server under one `sql_mode` and one client character set, in
/// its own database.
struct Server {
    conn: Conn,
    /// Version and mode, for the messages.
    name: String,
    /// The session's `sql_mode` as the server spells it (what the driver reads).
    sql_mode: String,
    /// The session's `character_set_client` (what the driver reads too).
    client_charset: String,
    mariadb: bool,
    database: String,
    questions: u64,
    empty: u64,
    marker: u64,
    /// Statements this harness sent since `questions` was read.
    own: u64,
}

async fn timed<T>(
    what: &str,
    fut: impl Future<Output = mysql_async::Result<T>>,
) -> mysql_async::Result<T> {
    tokio::time::timeout(QUERY_TIMEOUT, fut)
        .await
        .unwrap_or_else(|_| panic!("timed out: {what:?}"))
}

impl Server {
    /// What TableMax decides for `sql` on this session.
    fn verdict(&self, sql: &str) -> Verdict {
        verdict(sql, &self.sql_mode, &self.client_charset)
    }

    async fn open(url: &str, requested_mode: &str, requested_charset: &str) -> Server {
        let opts: Opts = OptsBuilder::from_opts(Opts::from_url(url).expect("test url"))
            .prefer_socket(false)
            .into();
        let mut conn = Conn::new(opts).await.expect("connect");
        let version: String = conn
            .query_first("SELECT VERSION()")
            .await
            .unwrap()
            .expect("version");
        let database = format!("fz_{}", unique_schema());
        for sql in [
            format!("CREATE DATABASE `{database}`"),
            format!("USE `{database}`"),
            "CREATE TABLE fz_m (a INT)".to_string(),
            // The third column's name is U+0085 (a control character only in Unicode),
            // the next ones are words of the compound-statement grammar.
            "CREATE TABLE fz_t (a INT, x INT, `\u{85}` INT, `do` INT, `begin` INT, `end` INT)"
                .to_string(),
            "INSERT INTO fz_t VALUES (1, 1, 1, 1, 1, 1)".to_string(),
            format!("SET SESSION sql_mode = '{requested_mode}'"),
            // Only how the server reads what it is sent: results stay in UTF-8.
            format!("SET SESSION character_set_client = {requested_charset}"),
        ] {
            conn.query_drop(&sql)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        let (sql_mode, client_charset): (String, String) = conn
            .query_first("SELECT @@SESSION.sql_mode, @@SESSION.character_set_client")
            .await
            .unwrap()
            .expect("session state");
        let mariadb = version.contains("MariaDB");
        if mariadb {
            // MariaDB runs `BEGIN NOT ATOMIC … END` at once: a generated body that
            // loops must not hold the run.
            conn.query_drop("SET SESSION max_statement_time = 5")
                .await
                .expect("max_statement_time");
        }
        let mut server = Server {
            conn,
            name: if requested_charset == UTF8 {
                format!("{version} sql_mode={requested_mode:?}")
            } else {
                format!("{version} sql_mode={requested_mode:?} client={requested_charset}")
            },
            sql_mode,
            client_charset,
            mariadb,
            database,
            questions: 0,
            empty: 0,
            marker: 0,
            own: 0,
        };
        server.probe(false).await;
        server
    }

    /// Reads the counters, then cleans up; returns (statements started since the last
    /// probe that were not this harness's, empty ones among them, canary or variable
    /// written).
    async fn probe(&mut self, routine: bool) -> (u64, u64, bool) {
        let sql = if routine {
            format!("{PROBE}; {DROP_ROUTINES}")
        } else {
            PROBE.to_string()
        };
        let name = self.name.clone();
        let mut result = timed(&sql, self.conn.query_iter(&sql))
            .await
            .unwrap_or_else(|e| panic!("{name}: probe: {e}"));
        let status: Vec<(String, String)> = result.collect().await.expect("status rows");
        let marker: Vec<(u64, u64)> = result.collect().await.expect("marker row");
        result.drop_result().await.expect("probe cleanup");
        let value = |key: &str| -> u64 {
            status
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .unwrap_or_else(|| panic!("{name}: no status {key}"))
                .1
                .parse()
                .expect("a counter")
        };
        let (questions, empty) = (value("Questions"), value("Com_empty_query"));
        let (count, var_set) = marker[0];
        // `questions` counts this probe's SHOW; the previous probe's other statements
        // came after its own reading.
        let started = questions - self.questions - self.own - 1;
        let empties = empty - self.empty;
        let wrote = count != self.marker || var_set != 0;
        self.questions = questions;
        self.empty = empty;
        self.marker = count;
        self.own = PROBE_STATEMENTS - 1 + if routine { DROP_STATEMENTS } else { 0 };
        (started, empties, wrote)
    }

    /// Sends `sql` as the driver would (one text-protocol command); the error that ended
    /// it, if any.
    async fn send(&mut self, sql: &str) -> Option<u16> {
        let sent = match timed(sql, self.conn.query_iter(sql)).await {
            Ok(result) => timed(sql, result.drop_result()).await,
            Err(e) => Err(e),
        };
        match sent {
            Ok(()) => None,
            Err(mysql_async::Error::Server(e)) => Some(e.code),
            Err(e) => panic!("{}: {e} on {sql:?}", self.name),
        }
    }

    /// What the server did with the text `send` just sent.
    async fn measure(&mut self, error: Option<u16>, routine: bool) -> Truth {
        let (started, empties, wrote) = self.probe(routine).await;
        // 1065 "Query was empty": an empty statement answered with an error.
        let empty_error = u64::from(error == Some(1065));
        Truth {
            statements: started.saturating_sub(empties + empty_error),
            wrote,
            error,
        }
    }

    /// Sends `sql` with the session's client character set switched to `charset` for that
    /// text only, and measures. The counters are read back under UTF-8: MySQL cannot even
    /// run SHOW STATUS under some character sets.
    async fn run_under(&mut self, charset: &str, sql: &str) -> Truth {
        let set = format!("SET SESSION character_set_client = {charset}");
        let back = format!("SET SESSION character_set_client = {UTF8}");
        // The harness's own statements count in `Questions` too.
        self.own += 2;
        self.conn.query_drop(&set).await.expect("client charset");
        let error = self.send(sql).await;
        self.conn.query_drop(&back).await.expect("back to UTF-8");
        self.measure(error, false).await
    }

    /// Sends `sql` and measures.
    async fn run(&mut self, sql: &str, routine: bool) -> Truth {
        let error = self.send(sql).await;
        self.measure(error, routine).await
    }

    async fn close(mut self) {
        let sql = format!("DROP DATABASE IF EXISTS `{}`", self.database);
        let _ = self.conn.query_drop(sql).await;
        let _ = self.conn.disconnect().await;
    }
}

// ---------------------------------------------------------------------------------------
// The run
// ---------------------------------------------------------------------------------------

/// A line of the run's report, written straight to stderr: the test harness does not
/// capture it, so the counts show in the log of a run that passes too.
fn report(line: &str) {
    use std::io::Write;
    let _ = std::io::stderr().write_all(format!("{line}\n").as_bytes());
}

#[derive(Default)]
struct Stats {
    generated: u64,
    sent: u64,
    /// Sent texts whose first statement the server ran without an error.
    ran: u64,
    divergences: BTreeSet<String>,
    /// Bodies alone that the guard refuses and the server runs as one statement.
    over_refused: BTreeSet<String>,
    over_refused_total: u64,
}

/// Checks one candidate; a divergence is minimized and recorded.
async fn check(server: &mut Server, candidate: &Candidate, stats: &mut Stats) {
    let sql = candidate.sql();
    let v = server.verdict(&sql);
    stats.generated += 1;
    if !v.accepted {
        return;
    }
    stats.sent += 1;
    let truth = server.run(&sql, candidate.routine).await;
    if truth.error.is_none() || truth.statements > 1 {
        stats.ran += 1;
    }
    if divergence(v, truth).is_none() {
        return;
    }
    // Greedy minimization: drop every part the divergence does not need.
    let mut min = candidate.clone();
    let mut i = 0;
    while i < min.parts.len() {
        let mut shorter = min.clone();
        shorter.parts.remove(i);
        let sql = shorter.sql();
        let v = server.verdict(&sql);
        if v.accepted && divergence(v, server.run(&sql, shorter.routine).await).is_some() {
            min = shorter;
        } else {
            i += 1;
        }
    }
    let sql = min.sql();
    let v = server.verdict(&sql);
    let truth = server.run(&sql, min.routine).await;
    let why = divergence(v, truth).unwrap_or("divergence lost while minimizing");
    stats.divergences.insert(format!(
        "{}: {why}: {sql:?} ({truth:?}, {v:?})",
        server.name
    ));
}

/// A body alone (no canary): refused by the guard although the server takes it as one
/// statement?
async fn check_over_refusal(server: &mut Server, candidate: &Candidate, stats: &mut Stats) {
    let sql = candidate.sql();
    if server.verdict(&sql).accepted {
        return;
    }
    let truth = server.run(&sql, candidate.routine).await;
    if truth.error.is_none() && truth.statements == 1 {
        stats.over_refused_total += 1;
        if stats.over_refused.len() < 400 {
            stats.over_refused.insert(sql);
        }
    }
}

/// `iters` generated texts on one server in one context. `functional` also samples the
/// bodies the guard refuses for no reason (long run only: it sends refused texts).
async fn fuzz(url: String, context: Context, seed: u64, iters: u64, functional: bool) -> Stats {
    let mut server = Server::open(&url, context.0, context.1).await;
    let mut rng = Rng(seed);
    let mut stats = Stats::default();
    for i in 0..iters {
        let candidate = match i % 8 {
            0 | 1 => hidden_semicolon(&mut rng),
            2 => exec_mix(&mut rng),
            3 => hidden_write(&mut rng),
            4 => soup(&mut rng),
            5 => create_other(&mut rng),
            _ => routine(&mut rng, server.mariadb, true),
        };
        check(&mut server, &candidate, &mut stats).await;
        if functional && i % 16 == 5 {
            let body = routine(&mut rng, server.mariadb, false);
            check_over_refusal(&mut server, &body, &mut stats).await;
        }
        if stats.divergences.len() >= 80 {
            break;
        }
    }
    report(&format!(
        "{}: {} generated, {} accepted and sent, {} of them ran, {} divergences",
        server.name,
        stats.generated,
        stats.sent,
        stats.ran,
        stats.divergences.len()
    ));
    server.close().await;
    stats
}

/// A `sql_mode` and a client character set.
type Context = (&'static str, &'static str);

fn modes_for(index: usize) -> Vec<&'static str> {
    let mut modes = SQL_MODES.to_vec();
    // The second test server is MariaDB (scripts/test-dbs.sh).
    if index == 1 {
        modes.extend(MARIADB_SQL_MODES);
    }
    modes
}

/// Every `sql_mode` under UTF-8, then the other client character sets.
fn contexts_for(index: usize) -> Vec<Context> {
    let mut contexts: Vec<Context> = modes_for(index).into_iter().map(|m| (m, UTF8)).collect();
    contexts.extend(OTHER_CLIENT_CHARSETS.map(|c| ("", c)));
    contexts
}

/// Runs `fuzz` on every server and context at once, and fails on any divergence.
async fn fuzz_all(seed: u64, iters: u64, functional: bool) {
    let divergences = fuzz_every_server(seed, iters, functional).await;
    assert!(
        divergences.is_empty(),
        "seed {seed}: {} divergence(s) between the guard and a server:\n{}",
        divergences.len(),
        divergences.iter().cloned().collect::<Vec<_>>().join("\n")
    );
}

/// The divergences of every server and context (one job each, its own seed).
async fn fuzz_every_server(seed: u64, iters: u64, functional: bool) -> BTreeSet<String> {
    let mut jobs = Vec::new();
    for (index, url) in mysql_urls().into_iter().enumerate() {
        for context in contexts_for(index) {
            // Each job its own sequence, whatever the order the jobs run in.
            let seed = seed
                .wrapping_add(jobs.len() as u64)
                .wrapping_mul(0x2545_F491_4F6C_DD1D);
            jobs.push(tokio::spawn(fuzz(
                url.clone(),
                context,
                seed,
                iters,
                functional,
            )));
        }
    }
    let mut divergences = BTreeSet::new();
    let mut over_refused = BTreeSet::new();
    let mut over_refused_total = 0;
    for job in jobs {
        let stats = job.await.expect("fuzz job");
        divergences.extend(stats.divergences);
        over_refused.extend(stats.over_refused);
        over_refused_total += stats.over_refused_total;
    }
    if functional {
        let mut shortest: Vec<&String> = over_refused.iter().collect();
        shortest.sort_by_key(|s| s.len());
        report(&format!(
            "{over_refused_total} bodies refused although a server runs them as one statement; the shortest:"
        ));
        for sql in shortest.iter().take(80) {
            report(&format!("  {sql:?}"));
        }
    }
    divergences
}

/// The oracle itself: known texts, on every server and context.
#[tokio::test]
async fn the_servers_are_measured_correctly() {
    for (index, url) in mysql_urls().into_iter().enumerate() {
        for (mode, charset) in contexts_for(index) {
            let mut server = Server::open(&url, mode, charset).await;
            let truth = |statements, wrote, error| Truth {
                statements,
                wrote,
                error,
            };
            for (sql, expected) in [
                ("SELECT 1", truth(1, false, None)),
                ("SELECT 1;", truth(1, false, None)),
                ("SELECT 1; SELECT 2", truth(2, false, None)),
                ("SELECT 1; SELECT 2; SELECT 3", truth(3, false, None)),
                ("INSERT INTO fz_m VALUES (1)", truth(1, true, None)),
                (
                    "SELECT 1; INSERT INTO fz_m VALUES (1)",
                    truth(2, true, None),
                ),
                ("SELECT 1 INTO @fz_c", truth(1, true, None)),
                // A syntax error in the second statement: it was started all the same.
                ("SELECT 1; SELEC 2", truth(2, false, Some(1064))),
                // The first statement fails: nothing after it is looked at.
                (
                    "SELEC 1; INSERT INTO fz_m VALUES (1)",
                    truth(1, false, Some(1064)),
                ),
                (
                    "SELECT 1 /* ; INSERT INTO fz_m VALUES (1) */",
                    truth(1, false, None),
                ),
            ] {
                assert_eq!(
                    server.run(sql, false).await,
                    expected,
                    "{}: {sql}",
                    server.name
                );
            }
            // Trailing comments and blanks are no statement, whatever the server answers.
            for sql in [
                "SELECT 1; ",
                "SELECT 1; -- c",
                "SELECT 1; /* c */",
                "SELECT 1 ; # c\n ",
            ] {
                let t = server.run(sql, false).await;
                assert_eq!(
                    (t.statements, t.wrote),
                    (1, false),
                    "{}: {sql}: {t:?}",
                    server.name
                );
            }
            let create = "CREATE PROCEDURE fz_p() BEGIN SELECT 1; END; INSERT INTO fz_m VALUES (1)";
            // MariaDB's ORACLE mode has another syntax for routines: a syntax error.
            let created = if mode == "ORACLE" {
                truth(1, false, Some(1064))
            } else {
                truth(2, true, None)
            };
            assert_eq!(server.run(create, true).await, created, "{}", server.name);
            // The cleanup dropped the procedure: creating it again works.
            assert_eq!(server.run(create, true).await, created, "{}", server.name);
            server.close().await;
        }
    }
}

/// Every family of divergence found so far: what the fuzzer reported (minimized) and
/// the hand-written members of the same families. Before its fix, each of these was
/// accepted while a server started a second statement, or classified as a read while
/// a server wrote. Texts built on fz_m, fz_t and @fz_c (see `Server::open`).
const CORPUS: [&str; 31] = [
    // A skipped executable comment may hold a nested comment: it ends at the second `*/`.
    "SELECT 1 /*!99999 /* */ # */; INSERT INTO fz_m VALUES (1)",
    "SELECT 1 /*!99999 /* */ ' */; INSERT INTO fz_m VALUES (1) -- '",
    "SELECT 1 /*M!999999 /* */ # */; INSERT INTO fz_m VALUES (1)",
    "SELECT 1 /*!50700 /* */ # */; INSERT INTO fz_m VALUES (1)",
    "SELECT 1/*!99999 /* */\"/**/ */;'",
    // A server skips some executable comments and runs others.
    "SELECT 1 /*!99999 ' */ /*! ' */ ' */ ; INSERT INTO fz_m VALUES (1) -- '",
    "SELECT 1 /*!50700 ' */ /*! ' */ ' */ ; INSERT INTO fz_m VALUES (1) -- '",
    "SELECT 1 /*M! ' */ /*! ' */ ' */ ; INSERT INTO fz_m VALUES (1) -- '",
    "/*!99999 SELECT */ /*! SET @fz_c = */ (SELECT 1)",
    // A comment that never ends, after a `;`: a second statement (a syntax error).
    "SELECT 1;/*",
    "SELECT 1 ;/*+ ",
    "INSERT INTO fz_m VALUES (1);/*!",
    "SELECT 1/*!50000 */;/*M!",
    // A NUL byte ends a line comment.
    "SELECT 1; #\0 INSERT INTO fz_m VALUES (1)",
    "SELECT 1; --\0 INSERT INTO fz_m VALUES (1)",
    "SELECT 1;-- \0'",
    // A line comment ends at `\n` only (the classifier ended it at `\r`).
    "# \r SELECT 1 /* \n INSERT INTO fz_m VALUES (1) # */",
    "SELECT 1 # \r /* \n INTO @fz_c -- */",
    "-- \rSELECT 1\r\nSET @fz_c = 1",
    // An exponent belongs to the number: the keyword after it is a keyword.
    "SELECT 1e1INTO @fz_c",
    "SELECT .5e1INTO @fz_c",
    "SELECT 1.5e1INTO @fz_c#",
    "SELECT 11e1INTO @fz_c",
    // `--` then U+0085 is two minus signs (a column of fz_t has that name).
    "SELECT 1 --\u{85} FROM fz_t INTO @fz_c",
    // The fifth digit ends the version for MySQL: the sixth is code.
    "SELECT 1 + /*!500001e1INTO @fz_c */",
    // MariaDB under MSSQL: `[…]` is a quoted identifier, the quote in it is no quote.
    "SELECT 1 AS [']; INSERT INTO fz_m VALUES (1) -- ']",
    "SELECT 1 AS ['] INTO @fz_c -- ']",
    // A keyword where a definer goes starts no body (`do`, `begin` are column names).
    "CREATE DEFINER=event VIEW fz_v AS SELECT do begin FROM fz_t; INSERT INTO fz_m VALUES (1); end",
    "CREATE DEFINER=event PROCEDURE fz_p() SELECT do begin FROM fz_t; INSERT INTO fz_m VALUES (1); end",
    "CREATE DEFINER=root@event VIEW fz_v AS SELECT do begin FROM fz_t; INSERT INTO fz_m VALUES (1); end",
    "CREATE DEFINER=`root`@`%` SQL SECURITY INVOKER VIEW event AS SELECT do begin FROM fz_t; INSERT INTO fz_m VALUES (1); end",
];

/// The same for a client character set other than UTF-8 (#51, found in review): the
/// server reads the bytes above 0x7F by that set's table. A lead byte that is a control
/// character there makes `--` a comment (0xF2 in hp8, 0xCB in macroman); 0xA0 is a space
/// in latin1, and the word after it a keyword.
const CHARSET_CORPUS: [(&str, &str); 3] = [
    (
        "hp8",
        "SELECT 1 --\u{80000} '\n; INSERT INTO fz_m VALUES (1) -- '",
    ),
    (
        "macroman",
        "SELECT 1 --\u{2c0} '\n; INSERT INTO fz_m VALUES (1) -- '",
    ),
    ("latin1", "SELECT 1 \u{e0}INTO @fz_c"),
];

/// The corpus on every server and mode. The texts are sent even when the guard refuses
/// them, and at least one server must still do what made each a divergence (a second
/// statement, or a write): a corpus line that no server misreads any more proves nothing.
#[tokio::test]
async fn the_corpus_holds_on_every_server() {
    let mut failures = Vec::new();
    let mut dangerous = vec![false; CORPUS.len()];
    for (index, url) in mysql_urls().into_iter().enumerate() {
        for mode in modes_for(index) {
            let mut server = Server::open(&url, mode, UTF8).await;
            for (i, sql) in CORPUS.into_iter().enumerate() {
                let v = server.verdict(sql);
                let truth = server.run(sql, true).await;
                println!("{}: {sql:?}: {v:?} {truth:?}", server.name);
                if let Some(why) = divergence(v, truth) {
                    failures.push(format!("{}: {why}: {sql:?} ({truth:?})", server.name));
                }
                dangerous[i] |= truth.statements > 1 || truth.wrote;
            }
            server.close().await;
        }
    }
    let mut dangerous_under = vec![false; CHARSET_CORPUS.len()];
    for url in mysql_urls() {
        let mut server = Server::open(&url, "", UTF8).await;
        for (i, (charset, sql)) in CHARSET_CORPUS.into_iter().enumerate() {
            let v = verdict(sql, &server.sql_mode, charset);
            let truth = server.run_under(charset, sql).await;
            println!("{} {charset}: {sql:?}: {v:?} {truth:?}", server.name);
            if let Some(why) = divergence(v, truth) {
                failures.push(format!(
                    "{} {charset}: {why}: {sql:?} ({truth:?})",
                    server.name
                ));
            }
            dangerous_under[i] |= truth.statements > 1 || truth.wrote;
        }
        server.close().await;
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    for (sql, dangerous) in CORPUS.iter().zip(dangerous) {
        assert!(
            dangerous,
            "{sql:?}: no server runs a second statement or writes"
        );
    }
    for ((charset, sql), dangerous) in CHARSET_CORPUS.iter().zip(dangerous_under) {
        assert!(
            dangerous,
            "{charset}: {sql:?}: no server runs a second statement or writes"
        );
    }
}

/// A character whose UTF-8 form starts with the byte `lead` (0xC2 to 0xF4) and ends with
/// `last` (0x80 to 0xBF).
fn utf8_char(lead: u8, last: u8) -> char {
    let lead = u32::from(lead);
    let first = match lead {
        0xC2..=0xDF => (lead & 0x1F) << 6,
        0xE0 => 0x800,
        0xE1..=0xEF => (lead & 0x0F) << 12,
        0xF0 => 0x1_0000,
        _ => (lead & 0x07) << 18,
    };
    char::from_u32(first | u32::from(last & 0x3F)).expect("a character")
}

/// The server reads the bytes above 0x7F by the table of its client character set: a
/// space, a control character (and `--` before one starts a comment), a letter… The
/// driver's lexer only knows UTF-8, so under any other one the guard lets nothing but
/// ASCII through (#51, found in review). Every character set a server takes for its
/// client, every UTF-8 lead byte, two texts whose reading depends on it: none may be
/// accepted and misread, and at least one server must still misread one of them (the
/// run's report names the character sets).
#[tokio::test]
async fn other_client_charsets_only_run_ascii() {
    let mut failures = Vec::new();
    let mut misread = BTreeSet::new();
    for url in mysql_urls() {
        let mut server = Server::open(&url, "", UTF8).await;
        let name = server.name.clone();
        let charsets: Vec<String> = server
            .conn
            .query("SELECT CHARACTER_SET_NAME FROM information_schema.CHARACTER_SETS ORDER BY 1")
            .await
            .expect("character sets");
        // The harness's own statements count in `Questions` too, refused ones included.
        server.own += 1;
        let back = format!("SET SESSION character_set_client = {UTF8}");
        for charset in charsets {
            let set = format!("SET SESSION character_set_client = {charset}");
            server.own += 2;
            let known = server.conn.query_drop(&set).await.is_ok();
            server.conn.query_drop(&back).await.expect("back to UTF-8");
            if !known {
                continue; // ucs2, utf16, utf32: never a client character set.
            }
            for lead in 0xC2..=0xF4u8 {
                for sql in [
                    format!(
                        "SELECT 1 --{} '\n; INSERT INTO fz_m VALUES (1) -- '",
                        utf8_char(lead, 0x80)
                    ),
                    format!("SELECT 1 {}INTO @fz_c", utf8_char(lead, 0xA0)),
                ] {
                    let truth = server.run_under(&charset, &sql).await;
                    let v = verdict(&sql, &server.sql_mode, &charset);
                    if let Some(why) = divergence(v, truth) {
                        failures.push(format!("{name} {charset}: {why}: {sql:?} ({truth:?})"));
                    }
                    if truth.statements > 1 || truth.wrote {
                        misread.insert(format!("{name} {charset}"));
                    }
                }
            }
        }
        server.close().await;
    }
    report(&format!(
        "client character sets under which a server misreads a non-ASCII text: {}",
        misread.iter().cloned().collect::<Vec<_>>().join(", ")
    ));
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(
        !misread.is_empty(),
        "no server misreads these texts under any client character set: this test checks nothing"
    );
}

/// Texts the guard refuses although a server runs them as one statement: what failing
/// closed costs, written down (#51). When the guard learns one of these shapes, the
/// fuzzer has to learn it first; then the line moves out of this list. (A label named
/// `begin`, once on this list, is refused by both servers too.)
const KNOWN_REFUSALS: [&str; 11] = [
    // MariaDB `FOR` loops.
    "CREATE PROCEDURE fz_p() BEGIN FOR i IN 1..3 DO SELECT i; END FOR; END",
    // `end` as a column name in a condition (it is not a reserved word).
    "CREATE PROCEDURE fz_p() BEGIN IF (SELECT end FROM fz_t LIMIT 1) > 0 THEN SELECT 1; END IF; END",
    "CREATE PROCEDURE fz_p() BEGIN WHILE (SELECT end FROM fz_t LIMIT 1) < 0 DO SELECT 1; END WHILE; END",
    // A parenthesized query as a statement of a body.
    "CREATE PROCEDURE fz_p() BEGIN (SELECT 1); SELECT 2; END",
    // An executable comment anywhere in a compound statement.
    "CREATE PROCEDURE fz_p() BEGIN SELECT 1 /*!50000 + 1 */; SELECT 2; END",
    // An executable comment holding a comment, or a quote it does not close.
    "SELECT 1 /*!50000 + /* two */ 2 */",
    // An empty statement after the first, a vertical tab after the `;`.
    "SELECT 1;;",
    "SELECT 1;\u{b}",
    // A NUL byte, even in a string; a word with two `$` (a dollar quote for MySQL 9).
    "SELECT 'a\0b'",
    "SELECT 1 AS a$b$c",
    // MariaDB compound statements outside a stored program, other than BEGIN NOT ATOMIC.
    "IF 1 THEN SELECT 1; SELECT 2; END IF",
];

#[tokio::test]
async fn known_refusals_are_one_statement_for_a_server() {
    let mut ran = vec![Vec::new(); KNOWN_REFUSALS.len()];
    for (index, url) in mysql_urls().into_iter().enumerate() {
        let mut server = Server::open(&url, "", UTF8).await;
        for (i, sql) in KNOWN_REFUSALS.into_iter().enumerate() {
            assert!(
                !server.verdict(sql).accepted,
                "{sql:?} is accepted now: take it out of KNOWN_REFUSALS (index {index})"
            );
            let truth = server.run(sql, true).await;
            println!("{}: {sql:?}: {truth:?}", server.name);
            if truth.error.is_none() && truth.statements == 1 {
                ran[i].push(server.name.clone());
            }
        }
        server.close().await;
    }
    for (sql, servers) in KNOWN_REFUSALS.iter().zip(&ran) {
        assert!(
            !servers.is_empty(),
            "{sql:?} is one statement for no server: it does not belong in KNOWN_REFUSALS"
        );
    }
}

/// Fixed seed, fixed counts: the same texts on every run.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn guard_matches_the_servers_on_a_fixed_seed() {
    fuzz_all(0x5EED_0051, 20_000, false).await;
}

/// The long run (see the module docs).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "long differential fuzz run: see the module docs"]
async fn guard_fuzz_long() {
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
    fuzz_all(seed, iters, true).await;
}
