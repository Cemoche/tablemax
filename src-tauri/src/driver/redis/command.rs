//! Console commands (spec R10 to R12): one line is one command, split like `redis-cli`,
//! classed from a static table, guarded by the safe mode before anything is sent.
//!
//! Rules this module keeps:
//!
//! - **The class is computed on the argument vector that is sent.** [`parse_line`] gives
//!   one vector per line and nothing else may be derived from the text: the session must
//!   send exactly that vector as one RESP array (never the line as an inline command), so
//!   a line break, a quote or a control character cannot hide a second command.
//! - **Fail closed.** A command the table does not know (a module command such as
//!   `FT.SEARCH`, a renamed command, a command of a newer server) is a [`Write`]; an
//!   unknown subcommand takes the strictest class of its family. Only names the command
//!   reference flags `readonly`, or that only report on the server, are a [`Read`].
//! - **Words are compared like Redis compares them.** Redis matches a command name, a
//!   subcommand or an option with `strcasecmp`: ASCII case aside, and only up to the first
//!   NUL byte. `"STORE\x00"` is `STORE` for Redis, so it is here; a command name that holds
//!   a NUL is refused outright.
//! - **A line is classed alone.** `MULTI` and `EXEC` are writes and a command typed after
//!   `MULTI` is guarded when it is typed, as if it ran at once: nothing is ever guarded
//!   "inside" a transaction, so a write cannot wait there for a read to release it.
//! - **No secret leaves this module.** Error texts never quote the line, and
//!   [`redacted`] is the only form of a command that may be shown or stored.
//!
//! The table follows the Redis command reference (`data/commands.json` of the
//! `redis/docs` repository, revision of 2026-11-23, commands up to Redis 8.12): its
//! `write` flag and its `@admin` / `@dangerous` categories, checked by the tests at the
//! end of this file. Where the reference and the spec differ the stricter one wins,
//! except for the reporting commands listed in `ADMIN_FLAGGED_READS`.
//!
//! [`Read`]: CommandClass::Read
//! [`Write`]: CommandClass::Write

use crate::driver::keyvalue::{CommandCheck, CommandClass};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::safety::{SafeMode, StatementClass, needs_confirmation};

/// Longest console line, in bytes; a longer one is refused before it is split.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;

/// What stands for the arguments [`redacted`] leaves out.
pub const REDACTED: &str = "<redacted>";

const UNBALANCED_QUOTES: &str = "unbalanced quotes";

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn push_char(out: &mut Vec<u8>, c: char) {
    let mut buf = [0u8; 4];
    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
}

/// The arguments of one console line, split like `redis-cli` does: words separated by
/// spaces or tabs; `"…"` with `\"`, `\\`, `\n`, `\r`, `\t`, `\b`, `\a` and `\xHH` (any
/// other escaped character stands for itself); `'…'` with `\'` only. `None` for a blank
/// line or a `#` comment.
///
/// Errors (the text never quotes the line, which may hold a password): a quote left
/// open, a closing quote followed by anything but a blank, a line break or any other
/// raw control character inside the line (written `\n`, `\xHH` in double quotes
/// instead), a NUL byte in the command name (even written `\x00`), a line longer than
/// [`MAX_LINE_BYTES`]. Line breaks and blanks around the command are dropped.
pub fn parse_line(line: &str) -> Result<Option<Vec<Vec<u8>>>, String> {
    if line.len() > MAX_LINE_BYTES {
        return Err(format!("line longer than {MAX_LINE_BYTES} bytes"));
    }
    let line = line.trim_matches(|c| is_blank(c) || c == '\r' || c == '\n');
    if let Some(c) = line.chars().find(|c| c.is_control() && *c != '\t') {
        return Err(match c {
            '\n' | '\r' => "line break inside a command: one command per line \
                            (write \\n or \\r inside double quotes)"
                .to_string(),
            c => format!(
                "control character U+{:04X}: write its bytes as \\xHH inside double quotes",
                c as u32
            ),
        });
    }
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }

    let mut args = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        while chars.next_if(|c| is_blank(*c)).is_some() {}
        if chars.peek().is_none() {
            break;
        }
        let mut arg = Vec::new();
        // A quoted part ends its word, like `redis-cli`: `a"b c"` is `ab c`, `"a"b` an error.
        let mut closed_quote = false;
        while let Some(c) = chars.next_if(|c| !is_blank(*c)) {
            match c {
                '"' => {
                    double_quoted(&mut chars, &mut arg)?;
                    closed_quote = true;
                }
                '\'' => {
                    single_quoted(&mut chars, &mut arg)?;
                    closed_quote = true;
                }
                c => push_char(&mut arg, c),
            }
            if closed_quote {
                break;
            }
        }
        if closed_quote && chars.peek().is_some_and(|c| !is_blank(*c)) {
            return Err("a closing quote must be followed by a space".to_string());
        }
        args.push(arg);
    }
    // Redis looks a name up to its first NUL: no command needs one, and a name such as
    // `"FLUSHALL\x00x"` only exists to be read differently by a guard and by the server.
    if args.first().is_some_and(|name| name.contains(&0)) {
        return Err("NUL byte in the command name".to_string());
    }
    Ok(Some(args))
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

/// Reads up to the closing `"`; the opening one is already consumed.
fn double_quoted(chars: &mut Chars<'_>, out: &mut Vec<u8>) -> Result<(), String> {
    loop {
        match chars.next().ok_or(UNBALANCED_QUOTES)? {
            '"' => return Ok(()),
            '\\' => match chars.next().ok_or(UNBALANCED_QUOTES)? {
                'x' => {
                    let mut ahead = chars.clone();
                    let digit = |c: Option<char>| c.and_then(|c| c.to_digit(16));
                    match (digit(ahead.next()), digit(ahead.next())) {
                        (Some(high), Some(low)) => {
                            out.push((high * 16 + low) as u8);
                            *chars = ahead;
                        }
                        // Not two hex digits: a plain `x`, like `redis-cli`.
                        _ => out.push(b'x'),
                    }
                }
                'n' => out.push(b'\n'),
                'r' => out.push(b'\r'),
                't' => out.push(b'\t'),
                'b' => out.push(0x08),
                'a' => out.push(0x07),
                c => push_char(out, c),
            },
            c => push_char(out, c),
        }
    }
}

/// Reads up to the closing `'`; the opening one is already consumed.
fn single_quoted(chars: &mut Chars<'_>, out: &mut Vec<u8>) -> Result<(), String> {
    loop {
        match chars.next().ok_or(UNBALANCED_QUOTES)? {
            '\\' if chars.next_if_eq(&'\'').is_some() => out.push(b'\''),
            '\'' => return Ok(()),
            c => push_char(out, c),
        }
    }
}

/// Every line split by [`parse_line`], in order; the first malformed line gives
/// `Invalid` `"<index>: <detail>"` (`index`: position in `lines`).
pub fn parse_lines(lines: &[String]) -> AppResult<Vec<Option<Vec<Vec<u8>>>>> {
    lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            parse_line(line)
                .map_err(|detail| AppError::new(ErrorKind::Invalid, format!("{index}: {detail}")))
        })
        .collect()
}

/// What Redis compares of an argument it reads as a word (a command name, a subcommand,
/// an option): `strcasecmp` stops at the first NUL byte, so the bytes before it.
fn before_nul(arg: &[u8]) -> &[u8] {
    let end = arg.iter().position(|b| *b == 0).unwrap_or(arg.len());
    &arg[..end]
}

/// The word Redis reads in an argument: the bytes before the first NUL, ASCII letters in
/// upper case, nothing else folded. `None` when those bytes are not UTF-8: no command or
/// subcommand is named so.
fn word(arg: &[u8]) -> Option<String> {
    std::str::from_utf8(before_nul(arg))
        .ok()
        .map(str::to_ascii_uppercase)
}

/// True when Redis would read one of `words` in one of the arguments.
fn has_word(args: &[Vec<u8>], words: &[&str]) -> bool {
    args.iter().any(|a| {
        let read = before_nul(a);
        words
            .iter()
            .any(|w| read.eq_ignore_ascii_case(w.as_bytes()))
    })
}

const WHY_AUTH: &str = "TableMax signs the console's connection in: change the user or the \
                        password in the connection's settings";
const WHY_CONNECTION: &str = "this would sign out or close the console's connection";
const WHY_PUBSUB: &str = "Pub/Sub subscriptions are not available in the console";
const WHY_MONITOR: &str = "MONITOR is not available in the console";
const WHY_REPLICATION: &str = "replication commands are not available in the console";
const WHY_REPLY: &str = "the console needs the reply of every command";
const WHY_DEBUGGER: &str = "the Lua debugger is not available in the console";

/// Why the console never sends this command: it would change who the connection is
/// signed in as, or the one request, one reply dialogue the console relies on.
fn refusal(name: &str, sub: &str, args: &[Vec<u8>]) -> Option<&'static str> {
    match (name, sub) {
        ("AUTH", _) => Some(WHY_AUTH),
        ("HELLO", _) if args.len() > 1 => Some(WHY_AUTH),
        ("RESET" | "QUIT", _) => Some(WHY_CONNECTION),
        (
            "SUBSCRIBE" | "PSUBSCRIBE" | "SSUBSCRIBE" | "UNSUBSCRIBE" | "PUNSUBSCRIBE"
            | "SUNSUBSCRIBE",
            _,
        ) => Some(WHY_PUBSUB),
        ("MONITOR", _) => Some(WHY_MONITOR),
        ("SYNC" | "PSYNC" | "REPLCONF", _) => Some(WHY_REPLICATION),
        ("CLIENT", "REPLY") => Some(WHY_REPLY),
        ("SCRIPT", "DEBUG") => Some(WHY_DEBUGGER),
        _ => None,
    }
}

/// The text shown for a [`CommandClass::Refused`] command, `None` for any other.
pub fn refusal_reason(args: &[Vec<u8>]) -> Option<&'static str> {
    let name = word(args.first()?)?;
    let sub = args.get(1).and_then(|a| word(a)).unwrap_or_default();
    refusal(&name, &sub, args)
}

/// The commands the reference flags `readonly`. Not here on purpose: `KEYS` (an `Admin`),
/// `PFCOUNT` (it rewrites the cached count and replicates: Redis itself refuses it in
/// read-only scripts), `EVAL_RO` / `EVALSHA_RO` / `FCALL_RO` (writes here: see
/// [`classify`]), `BITFIELD` (flagged `write`: `BITFIELD_RO` is the read), the vector set
/// commands (a module: spec, step 5).
const READS: &str = "
    ARCOUNT ARGET ARGETRANGE ARGREP ARINFO ARLASTITEMS ARLEN ARMGET ARNEXT AROP ARSCAN
    BITCOUNT BITFIELD_RO BITPOS BITRANGEINTARRAY DBSIZE DIGEST DUMP EXISTS EXPIRETIME GEODIST GEOHASH GEOPOS GEORADIUSBYMEMBER_RO GEORADIUS_RO
    GEOSEARCH GET GETBIT GETRANGE HEXISTS HEXPIRETIME HGET HGETALL HKEYS HLEN HMGET
    HPEXPIRETIME HPTTL HRANDFIELD HSCAN HSTRLEN HTTL HVALS LCS LINDEX LLEN LOLWUT LPOS
    LRANGE MGET PEXPIRETIME PTTL RANDOMKEY SCAN SCARD SDIFF SDIFFCARD SEXPIRETIME SINTER
    SINTERCARD SISMEMBER SMEMBERS SMISMEMBER SORT_RO SPEXPIRETIME SPTTL SRANDMEMBER
    SSCAN STRLEN STTL SUBSTR SUNION SUNIONCARD TOUCH TTL TYPE XLEN XPENDING XRANGE XREAD
    XREVRANGE ZCARD ZCOUNT ZDIFF ZINTER ZINTERCARD ZLEXCOUNT ZMSCORE ZRANDMEMBER ZRANGE
    ZRANGEBYLEX ZRANGEBYSCORE ZRANK ZREVRANGE ZREVRANGEBYLEX ZREVRANGEBYSCORE ZREVRANK
    ZSCAN ZSCORE ZUNION
";

/// What the command may do (spec R11). The name and the subcommand are compared without
/// ASCII case; anything unknown is a `Write`, an unknown subcommand of an administration
/// family an `Admin`.
pub fn classify(args: &[Vec<u8>]) -> CommandClass {
    use CommandClass::{Admin, Read, Refused, Write};
    let Some(name) = args.first().and_then(|a| word(a)) else {
        return Write;
    };
    let sub = args.get(1).and_then(|a| word(a)).unwrap_or_default();
    if refusal(&name, &sub, args).is_some() {
        return Refused;
    }
    let options = args.get(2..).unwrap_or_default();
    match (name.as_str(), sub.as_str()) {
        // Server-wide or destructive, whatever the arguments (`CONFIG GET requirepass`
        // shows a password, `KEYS` walks the whole database in one blocking call).
        (
            "BACKUP" | "BGREWRITEAOF" | "BGSAVE" | "CONFIG" | "DEBUG" | "FAILOVER" | "FLUSHALL"
            | "FLUSHDB" | "HOTKEYS" | "KEYS" | "MIGRATE" | "PFDEBUG" | "PFSELFTEST" | "REPLICAOF"
            | "RESTORE" | "RESTORE-ASKING" | "SAVE" | "SENTINEL" | "SHUTDOWN" | "SLAVEOF"
            | "SWAPDB" | "TRIMSLOTS",
            _,
        ) => Admin,

        // A script or a function may call what a typed line may not (`FLUSHALL`, `KEYS`,
        // `SWAPDB`, `MIGRATE`… are not flagged `noscript`), and `EVALSHA` / `FCALL` do not
        // even show their code: as dangerous as the worst they can call (spec R11,
        // amendment of 2026-12-08). Loading a function is one step from calling it.
        ("EVAL" | "EVALSHA" | "FCALL", _) => Admin,
        // The read-only variants cannot write, but can still run `KEYS` or loop until
        // every client gets `BUSY`: confirmed like a write, never taken for a read.
        ("EVAL_RO" | "EVALSHA_RO" | "FCALL_RO", _) => Write,

        // Families where only the listed subcommands are harmless. `SCRIPT KILL` and
        // `FUNCTION KILL` are writes, not `Admin`: they only stop a script that has not
        // written yet, and are the remedy for a runaway one, on `prod` too.
        ("ACL", "CAT" | "WHOAMI") => Read,
        ("ACL", _) => Admin,
        ("CLIENT", "GETNAME" | "GETREDIR" | "HELP" | "ID" | "INFO" | "LIST" | "TRACKINGINFO") => {
            Read
        }
        ("CLIENT", "SETINFO" | "SETNAME") => Write,
        ("CLIENT", _) => Admin,
        (
            "CLUSTER",
            "COUNT-FAILURE-REPORTS"
            | "COUNTKEYSINSLOT"
            | "GETKEYSINSLOT"
            | "HELP"
            | "INFO"
            | "KEYSLOT"
            | "LINKS"
            | "MYID"
            | "MYSHARDID"
            | "NODES"
            | "REPLICAS"
            | "SHARDS"
            | "SLAVES"
            | "SLOT-STATS"
            | "SLOTS",
        ) => Read,
        ("CLUSTER", _) => Admin,
        ("FUNCTION", "DUMP" | "HELP" | "LIST" | "STATS") => Read,
        ("FUNCTION", "KILL") => Write,
        ("FUNCTION", _) => Admin,
        ("LATENCY", "DOCTOR" | "GRAPH" | "HELP" | "HISTOGRAM" | "HISTORY" | "LATEST") => Read,
        ("LATENCY", _) => Admin,
        ("MEMORY", "DOCTOR" | "HELP" | "MALLOC-STATS" | "STATS" | "USAGE") => Read,
        ("MEMORY", _) => Admin,
        ("MODULE", "HELP" | "LIST") => Read,
        ("MODULE", _) => Admin,
        ("SCRIPT", "EXISTS" | "HELP") => Read,
        ("SCRIPT", "KILL" | "LOAD") => Write,
        ("SCRIPT", _) => Admin,
        ("SLOWLOG", "GET" | "HELP" | "LEN") => Read,
        ("SLOWLOG", _) => Admin,

        // Families that only read, for the subcommands known today.
        ("COMMAND", _) if args.len() == 1 => Read,
        (
            "COMMAND",
            "COUNT" | "DOCS" | "GETKEYS" | "GETKEYSANDFLAGS" | "HELP" | "INFO" | "LIST",
        ) => Read,
        ("OBJECT", "ENCODING" | "FREQ" | "HELP" | "IDLETIME" | "REFCOUNT") => Read,
        ("PUBSUB", "CHANNELS" | "HELP" | "NUMPAT" | "NUMSUB" | "SHARDCHANNELS" | "SHARDNUMSUB") => {
            Read
        }
        ("XINFO", "CONSUMERS" | "GROUPS" | "HELP" | "STREAM") => Read,
        ("COMMAND" | "OBJECT" | "PUBSUB" | "XINFO", _) => Write,

        // Reads unless an option stores the result. The option is looked for anywhere
        // after the key: more than Redis accepts, never less.
        ("SORT", _) if has_word(options, &["STORE"]) => Write,
        ("GEORADIUS" | "GEORADIUSBYMEMBER", _) if has_word(options, &["STORE", "STOREDIST"]) => {
            Write
        }
        ("SORT" | "GEORADIUS" | "GEORADIUSBYMEMBER", _) => Read,

        // `HELLO` alone (with arguments it is refused above).
        ("HELLO", _) => Read,

        // The session only: the console's database, its transaction watch list, its
        // queued commands (`DISCARD` drops them; `MULTI` and `EXEC` are writes).
        ("SELECT" | "WATCH" | "UNWATCH" | "DISCARD", _) => Read,

        // Reports on the server.
        ("ECHO" | "INFO" | "LASTSAVE" | "PING" | "ROLE" | "TIME", _) => Read,

        (name, _) if READS.split_ascii_whitespace().any(|read| read == name) => Read,

        // Everything else: the writes (`SET`, `DEL`, `GETEX`, `GETDEL`, `XADD`,
        // `XGROUP`…), `MULTI` / `EXEC`, and every unknown name.
        _ => Write,
    }
}

/// Parts of a parameter name that mark a credential in `CONFIG SET` and `SENTINEL`
/// (`requirepass`, `masterauth`, `masteruser`, `tls-key-file-pass`, `auth-pass`,
/// `OSS_GLOBAL_PASSWORD`…). Looked for in the whole argument: more than Redis reads.
const SECRET_PARAMETER_PARTS: [&str; 3] = ["pass", "auth", "user"];

fn names_a_secret_parameter(args: &[Vec<u8>]) -> bool {
    args.iter().any(|a| {
        let lower = a.to_ascii_lowercase();
        SECRET_PARAMETER_PARTS
            .iter()
            .any(|part| lower.windows(part.len()).any(|w| w == part.as_bytes()))
    })
}

/// How many leading arguments of a command that carries credentials are safe to show
/// (the command name, and its subcommand when it has one); `None` when the command
/// carries none.
fn credential_free_prefix(args: &[Vec<u8>]) -> Option<usize> {
    credential_free_prefix_at(args, 0)
}

/// How deep a command quoted inside another one is looked into; deeper, it is taken to
/// carry credentials (a line can nest thousands of them).
const MAX_QUOTED_COMMANDS: usize = 3;

fn credential_free_prefix_at(args: &[Vec<u8>], depth: usize) -> Option<usize> {
    let name = word(args.first()?)?;
    let sub = args.get(1).and_then(|a| word(a)).unwrap_or_default();
    let rest = args.get(1..).unwrap_or_default();
    let options = args.get(2..).unwrap_or_default();
    // A command quoted inside another one (`ACL DRYRUN user AUTH p`, `COMMAND GETKEYS
    // MIGRATE … AUTH p`) carries what it would carry alone.
    let quotes_credentials = |from: usize| {
        args.get(from..).is_some_and(|quoted| {
            depth >= MAX_QUOTED_COMMANDS || credential_free_prefix_at(quoted, depth + 1).is_some()
        })
    };
    match (name.as_str(), sub.as_str()) {
        ("AUTH", _) => Some(1),
        ("HELLO", _) if has_word(rest, &["AUTH"]) => Some(1),
        ("MIGRATE", _) if has_word(rest, &["AUTH", "AUTH2"]) => Some(1),
        ("SENTINEL", _) if names_a_secret_parameter(rest) => Some(1),
        ("ACL", "SETUSER") => Some(2),
        // The user name may be missing: the quoted command is looked for at both places.
        ("ACL", "DRYRUN") if quotes_credentials(2) || quotes_credentials(3) => Some(2),
        ("COMMAND", "GETKEYS" | "GETKEYSANDFLAGS") if quotes_credentials(2) => Some(2),
        // A module reads its own arguments and settings: any of them may be a secret.
        ("MODULE", "LOAD" | "LOADEX") if args.len() > 3 => Some(2),
        // `CONFIG SET`, and the same command of a module (`FT.CONFIG SET
        // OSS_GLOBAL_PASSWORD`).
        (config, "SET")
            if (config == "CONFIG" || config.ends_with(".CONFIG"))
                && names_a_secret_parameter(options) =>
        {
            Some(2)
        }
        _ => None,
    }
}

/// True when the arguments may carry a password (spec R12): `AUTH`, `HELLO … AUTH`,
/// `ACL SETUSER`, `CONFIG SET` (a module's `….CONFIG SET` too) of a password or user
/// parameter, `MIGRATE … AUTH|AUTH2`, `MODULE LOAD|LOADEX` with arguments, and a command
/// that quotes one of those (`ACL DRYRUN`, `COMMAND GETKEYS`). Such a command never goes
/// to the history, and is only ever shown as [`redacted`].
pub fn has_credentials(args: &[Vec<u8>]) -> bool {
    credential_free_prefix(args).is_some()
}

/// One argument the way `redis-cli` reads it back: bare when it is plain text, else in
/// double quotes with `\"`, `\\`, `\n`, `\r`, `\t`, `\a`, `\b` and `\xHH`.
// Task 4 adds `key::quote_arg` with the same contract: this helper goes then.
fn quoted(arg: &[u8]) -> String {
    let plain = |c: char| !c.is_control() && !c.is_whitespace() && !matches!(c, '"' | '\'' | '\\');
    if let Ok(text) = std::str::from_utf8(arg)
        && !text.is_empty()
        && !text.starts_with('#')
        && text.chars().all(plain)
    {
        return text.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for chunk in arg.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\u{7}' => out.push_str("\\a"),
                '\u{8}' => out.push_str("\\b"),
                c if c.is_control() => {
                    let mut buf = [0u8; 4];
                    for b in c.encode_utf8(&mut buf).bytes() {
                        out.push_str(&format!("\\x{b:02x}"));
                    }
                }
                c => out.push(c),
            }
        }
        for b in chunk.invalid() {
            out.push_str(&format!("\\x{b:02x}"));
        }
    }
    out.push('"');
    out
}

/// The command as it may be shown in a message or stored: every argument quoted like
/// `redis-cli` ([`parse_line`] reads it back to the same arguments), except that a
/// command that carries credentials ([`has_credentials`]) keeps only its name (and
/// subcommand), the rest replaced by [`REDACTED`]. Nothing of a secret is kept: not
/// its length, not the user name beside it.
pub fn redacted(args: &[Vec<u8>]) -> String {
    let keep = credential_free_prefix(args).unwrap_or(args.len());
    let mut shown: Vec<String> = args.iter().take(keep).map(|a| quoted(a)).collect();
    if keep < args.len() {
        shown.push(REDACTED.to_string());
    }
    shown.join(" ")
}

/// The class of every line, in order, without contacting the server; a blank line or a
/// comment (nothing is sent) counts as a `Read` here, so the result stays aligned with
/// `lines`. The guard itself is [`console_verdict`], which leaves such lines out.
/// Malformed line: as [`parse_lines`].
pub fn checks(lines: &[String]) -> AppResult<Vec<CommandCheck>> {
    let check = |args: Option<Vec<Vec<u8>>>| match args {
        Some(args) => CommandCheck {
            class: classify(&args),
            reason: refusal_reason(&args).map(str::to_string),
        },
        None => CommandCheck {
            class: CommandClass::Read,
            reason: None,
        },
    };
    Ok(parse_lines(lines)?.into_iter().map(check).collect())
}

/// What the safe mode decides for a list of console commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedisVerdict {
    /// Send them.
    Run,
    /// Ask first: the indices to confirm, in order.
    Confirm(Vec<usize>),
    /// Send nothing, confirmed or not.
    Refuse { index: usize, reason: String },
}

const WHY_NOT_IN_CONSOLE: &str = "this command is not available in the console";
const WHY_NOT_ON_PROD: &str = "dangerous command refused on a production connection while \
                               safe mode is on: turn safe mode off for this connection first";

/// The guard of a console run, decided before anything is sent (spec R11), in this
/// order: 1) a `Refused` command refuses the whole list; 2) so does an `Admin` command
/// on a `prod` connection whose effective mode is not `Off`; 3) unless `confirmed`, the
/// `Admin` commands (always) and what [`needs_confirmation`] asks for under `mode`
/// (`Admin` counting as a write) must be confirmed. `reasons[i]` is the refusal text of
/// command `i` ([`refusal_reason`]).
pub fn redis_verdict(
    mode: SafeMode,
    prod: bool,
    classes: &[CommandClass],
    reasons: &[Option<String>],
    confirmed: bool,
) -> RedisVerdict {
    let first = |class: CommandClass| classes.iter().position(|c| *c == class);
    if let Some(index) = first(CommandClass::Refused) {
        let reason = reasons.get(index).cloned().flatten();
        return RedisVerdict::Refuse {
            index,
            reason: reason.unwrap_or_else(|| WHY_NOT_IN_CONSOLE.to_string()),
        };
    }
    if prod
        && mode != SafeMode::Off
        && let Some(index) = first(CommandClass::Admin)
    {
        return RedisVerdict::Refuse {
            index,
            reason: WHY_NOT_ON_PROD.to_string(),
        };
    }
    if confirmed {
        return RedisVerdict::Run;
    }
    let as_statements: Vec<StatementClass> = classes
        .iter()
        .map(|c| match c {
            CommandClass::Read => StatementClass::Read,
            // A new class must be decided here: no wildcard.
            CommandClass::Write | CommandClass::Admin | CommandClass::Refused => {
                StatementClass::Write
            }
        })
        .collect();
    let by_mode = needs_confirmation(mode, &as_statements);
    let to_confirm: Vec<usize> = (0..classes.len())
        .filter(|i| classes[*i] == CommandClass::Admin || by_mode.contains(i))
        .collect();
    if to_confirm.is_empty() {
        RedisVerdict::Run
    } else {
        RedisVerdict::Confirm(to_confirm)
    }
}

/// The guard of a console run from the lines as sent: [`redis_verdict`] on the commands
/// of `lines`, with indices that are positions in `lines`. A blank line or a comment
/// sends nothing: it is neither confirmed (under "confirm all" either) nor refused.
/// Malformed line: as [`parse_lines`], before any verdict.
pub fn console_verdict(
    mode: SafeMode,
    prod: bool,
    lines: &[String],
    confirmed: bool,
) -> AppResult<RedisVerdict> {
    let mut positions = Vec::new();
    let mut classes = Vec::new();
    let mut reasons = Vec::new();
    for (position, args) in parse_lines(lines)?.into_iter().enumerate() {
        if let Some(args) = args {
            positions.push(position);
            classes.push(classify(&args));
            reasons.push(refusal_reason(&args).map(str::to_string));
        }
    }
    Ok(
        match redis_verdict(mode, prod, &classes, &reasons, confirmed) {
            RedisVerdict::Run => RedisVerdict::Run,
            RedisVerdict::Confirm(indices) => {
                RedisVerdict::Confirm(indices.into_iter().map(|i| positions[i]).collect())
            }
            RedisVerdict::Refuse { index, reason } => RedisVerdict::Refuse {
                index: positions[index],
                reason,
            },
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use CommandClass::{Admin, Read, Refused, Write};

    fn args(line: &str) -> Vec<Vec<u8>> {
        parse_line(line)
            .expect("the line parses")
            .expect("the line holds a command")
    }

    fn class(line: &str) -> CommandClass {
        classify(&args(line))
    }

    fn words(parts: &[&str]) -> Vec<Vec<u8>> {
        parts.iter().map(|p| p.as_bytes().to_vec()).collect()
    }

    fn lines(list: &[&str]) -> Vec<String> {
        list.iter().map(|l| l.to_string()).collect()
    }

    /// The entries of a `;`-separated list (console lines, or command names).
    fn each(list: &str) -> impl Iterator<Item = &str> {
        list.split(';').map(str::trim)
    }

    #[test]
    fn tokenizer_follows_redis_cli() {
        assert_eq!(args("SET   a \t b"), words(&["SET", "a", "b"]));
        assert_eq!(args(r#"SET k "a b""#), words(&["SET", "k", "a b"]));
        assert_eq!(args(r#"SET k "\x41\n""#), words(&["SET", "k", "A\n"]));
        assert_eq!(args(r"SET k 'it\'s'"), words(&["SET", "k", "it's"]));
        assert_eq!(args(r#"SET k """#), words(&["SET", "k", ""]));
        assert_eq!(args("SET k ''"), words(&["SET", "k", ""]));
        assert!(parse_line(r#"SET k "a"b"#).is_err());
        assert!(parse_line("SET k 'a'b").is_err());
        assert!(parse_line(r#"SET k "a""b""#).is_err());
        assert_eq!(parse_line(r#"SET k "a"#).unwrap_err(), UNBALANCED_QUOTES);
        assert_eq!(parse_line("SET k 'a").unwrap_err(), UNBALANCED_QUOTES);
        // An escaped quote does not close; a backslash at the very end closes nothing.
        assert_eq!(parse_line(r#"SET k "a\""#).unwrap_err(), UNBALANCED_QUOTES);
        assert_eq!(parse_line(r#"SET k "a\"#).unwrap_err(), UNBALANCED_QUOTES);
        assert_eq!(parse_line(r"SET k 'a\'").unwrap_err(), UNBALANCED_QUOTES);

        // Every escape of double quotes; bytes that are not UTF-8.
        let escapes = args(r#"X "\"\\\n\r\t\b\a""#);
        assert_eq!(escapes[1], b"\"\\\n\r\t\x08\x07".to_vec());
        assert_eq!(args(r#"X "\x00\xff\xFe""#)[1], vec![0x00, 0xff, 0xfe]);
        // Not two hex digits, or any other escaped character: the character itself.
        let literal = args(r#"X "\xZ1" "\x4" "\q" "\é""#);
        assert_eq!(literal[1..], words(&["xZ1", "x4", "q", "é"]));
        // Single quotes keep every backslash but the one before a quote.
        assert_eq!(args(r"X 'a\nb\\c\x41'")[1], br"a\nb\\c\x41".to_vec());
        // The other quote is plain text inside a quoted part.
        let mixed = args(r#"X "it's" 'say "hi"'"#);
        assert_eq!(mixed[1..], words(&["it's", r#"say "hi""#]));
        // A quote may open inside a word and then ends it.
        assert_eq!(args(r#"X a"b c""#)[1], b"ab c".to_vec());
        assert!(parse_line(r#"X a"b"c"#).is_err());
        // A tab separates words outside quotes and is kept inside them.
        assert_eq!(args("X \"a\tb\"")[1], b"a\tb".to_vec());
        // Text that is not ASCII goes through as its UTF-8 bytes; only space and tab split.
        assert_eq!(args("SET clé \"vàl ué\""), words(&["SET", "clé", "vàl ué"]));
        assert_eq!(args("GET a\u{a0}b"), words(&["GET", "a\u{a0}b"]));
    }

    #[test]
    fn comments_and_blank_lines_skipped() {
        for skipped in [
            "",
            "   ",
            "\t",
            "\r\n",
            "# FLUSHALL",
            "   # GET a",
            "#",
            "#GET a",
        ] {
            assert_eq!(parse_line(skipped), Ok(None), "{skipped:?}");
        }
        // `#` only opens a comment at the start of the line.
        assert_eq!(args("GET a # b"), words(&["GET", "a", "#", "b"]));
        assert_eq!(args(r##""#" a"##), words(&["#", "a"]));
        assert_eq!(args(r#""" a"#), words(&["", "a"]));
    }

    #[test]
    fn surrounding_blanks_and_line_ends_are_dropped() {
        for line in [
            "  GET a  ",
            "GET a\n",
            "GET a\r\n",
            "\tGET a\t",
            "\r\n GET a \r\n",
        ] {
            assert_eq!(args(line), words(&["GET", "a"]), "{line:?}");
        }
    }

    #[test]
    fn one_line_is_one_command() {
        // A line break inside the text is never a second command, nor a word break.
        for smuggled in [
            "GET a\nFLUSHALL",
            "GET a\r\nFLUSHALL",
            "GET a\rFLUSHALL",
            "GET a\n\nFLUSHALL\n",
            "DEL a\nDEL b",
            "GET \"a\nFLUSHALL\"",
            "GET 'a\r\nFLUSHALL'",
            "# note\nFLUSHALL",
        ] {
            let err = parse_line(smuggled).expect_err(smuggled);
            assert!(err.contains("one command per line"), "{smuggled:?}: {err}");
        }
        // Written as escapes, the same bytes are one argument of one command.
        let one = args(r#"SET k "a\r\nFLUSHALL\r\n""#);
        assert_eq!(one, words(&["SET", "k", "a\r\nFLUSHALL\r\n"]));
        assert_eq!(classify(&one), Write);
        // What would end an inline command, or open a RESP array, stays an argument too.
        assert_eq!(args(r#"GET "a\r\n*1\r\n$8\r\nFLUSHALL\r\n""#).len(), 2);
        // Separators Redis does not know do not split either.
        assert_eq!(args("GET a\u{2028}FLUSHALL").len(), 2);
        assert_eq!(args("GET a;FLUSHALL"), words(&["GET", "a;FLUSHALL"]));
    }

    #[test]
    fn control_characters_are_refused() {
        for raw in "\0\u{1}\u{7}\u{8}\u{b}\u{c}\u{1b}\u{7f}\u{85}".chars() {
            let code = format!("U+{:04X}", raw as u32);
            for line in [
                format!("GET a{raw}b"),
                format!("GET \"a{raw}b\""),
                format!("GET 'a{raw}'"),
            ] {
                let err = parse_line(&line).expect_err("a raw control character");
                assert!(err.contains(&code), "{err}");
            }
        }
        // A command name cut by a NUL is not the command before the NUL.
        assert!(parse_line("GET\0 a").is_err());
        assert_eq!(args(r#"SET k "\x00\x1b\x7f""#)[2], vec![0x00, 0x1b, 0x7f]);
    }

    #[test]
    fn long_lines_are_capped() {
        let value = "v".repeat(MAX_LINE_BYTES - "SET k ".len());
        let longest = format!("SET k {value}");
        assert_eq!(longest.len(), MAX_LINE_BYTES);
        assert_eq!(args(&longest)[2].len(), value.len());
        let err = parse_line(&format!("{longest}v")).unwrap_err();
        assert_eq!(err, format!("line longer than {MAX_LINE_BYTES} bytes"));
        // The cap is on what was received: padding does not get a line through.
        assert!(parse_line(&" ".repeat(MAX_LINE_BYTES + 1)).is_err());
    }

    #[test]
    fn errors_carry_the_index() {
        let err = parse_lines(&lines(&["GET a", "", "SET k \"open", "SET k 'open"])).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, format!("2: {UNBALANCED_QUOTES}"));

        let parsed = parse_lines(&lines(&["GET a", "", "# x", "SET k v"])).unwrap();
        let expected = vec![
            Some(words(&["GET", "a"])),
            None,
            None,
            Some(words(&["SET", "k", "v"])),
        ];
        assert_eq!(parsed, expected);
        assert_eq!(parse_lines(&[]).unwrap(), vec![]);

        let err = checks(&lines(&["GET a", "GET \"a\"b"])).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(err.message.starts_with("1: "), "{}", err.message);
    }

    #[test]
    fn parse_errors_never_echo_the_line() {
        for line in [
            "AUTH \"s3cr3t-pw",
            "AUTH 's3cr3t-pw",
            "AUTH \"s3cr3t-pw\"x",
            "AUTH s3cr3t-pw\nGET a",
            "AUTH s3cr3t-pw\0",
            &format!("AUTH s3cr3t-pw {}", "x".repeat(MAX_LINE_BYTES)),
        ] {
            let err = parse_line(line).expect_err("a malformed line");
            assert!(!err.contains("s3cr3t"), "{err}");
            let err = checks(&[line.to_string()]).unwrap_err();
            assert!(!err.message.contains("s3cr3t"), "{}", err.message);
        }
    }

    #[test]
    fn classification_table() {
        assert_eq!(class("GET k"), Read);
        assert_eq!(class("SET k v"), Write);
        assert_eq!(class("DEL k"), Write);
        assert_eq!(class("FLUSHDB"), Admin);
        assert_eq!(class("FLUSHALL ASYNC"), Admin);
        assert_eq!(class("KEYS *"), Admin);
        // Spec R11 as amended on 2026-12-08: a script is as dangerous as what it may call.
        assert_eq!(class("EVAL \"return 1\" 0"), Admin);
        assert_eq!(class("EVAL_RO \"return 1\" 0"), Write);
        assert_eq!(class("SELECT 3"), Read);
        assert_eq!(class("hello"), Read);
        assert_eq!(class("get k"), Read);

        for read in each(
            "HGETALL h; LRANGE l 0 -1; SCAN 0 MATCH * COUNT 10; HSCAN h 0; SSCAN s 0; ZSCAN z 0;
             TYPE k; TTL k; PTTL k; INFO; INFO keyspace; DBSIZE; PING; ECHO hi; TIME; ROLE;
             LASTSAVE; XRANGE s - +; XREAD COUNT 1 STREAMS s 0; XPENDING s g; XINFO STREAM s;
             XINFO GROUPS s; OBJECT ENCODING k; OBJECT FREQ k; MEMORY USAGE k; SORT_RO k;
             BITFIELD_RO k GET u8 0; GEOSEARCH g FROMLONLAT 0 0 BYRADIUS 1 km; COMMAND;
             COMMAND DOCS get; PUBSUB CHANNELS; EXISTS k; MGET a b; SMEMBERS s; ZRANGE z 0 -1;
             DUMP k; STRLEN k; GETRANGE k 0 1; HGET h f; LLEN l; SCARD s; ZSCORE z m; XLEN s",
        ) {
            assert_eq!(class(read), Read, "{read}");
        }
        for write in each(
            "SET k v; SETEX k 1 v; APPEND k v; INCR k; DEL a b; UNLINK a; EXPIRE k 1; PERSIST k;
             RENAME a b; COPY a b; MOVE k 1; HSET h f v; HDEL h f; LPUSH l v; LPOP l; BLPOP l 0;
             SADD s m; SPOP s; ZADD z 1 m; ZRANGESTORE d z 0 -1; SINTERSTORE d a b;
             GEOSEARCHSTORE d g FROMMEMBER m BYBOX 1 1 m; XADD s * f v; XDEL s 1-1;
             XTRIM s MAXLEN 1; XACK s g 1-1; XREADGROUP GROUP g c STREAMS s >;
             XAUTOCLAIM s g c 0 0; XCLAIM s g c 0 1-1; XGROUP CREATE s g $; XGROUP DESTROY s g;
             XGROUP HELP; PUBLISH c m; SPUBLISH c m; PFADD h a; PFMERGE d a; MULTI; EXEC;
             SCRIPT LOAD 'return 1'; CLIENT SETNAME me; WAIT 1 0",
        ) {
            assert_eq!(class(write), Write, "{write}");
        }
        for admin in each(
            "FLUSHALL; FLUSHDB SYNC; SWAPDB 0 1; KEYS user:*; SHUTDOWN; SHUTDOWN NOSAVE;
             SHUTDOWN ABORT; DEBUG SLEEP 10; DEBUG SEGFAULT; DEBUG; SAVE; BGSAVE; BGSAVE SCHEDULE;
             BGREWRITEAOF; REPLICAOF NO ONE; REPLICAOF h 6379; SLAVEOF h 6379; FAILOVER;
             MIGRATE h 6379 k 0 5000; RESTORE k 0 payload; PFDEBUG GETREG h; PFSELFTEST;
             SENTINEL MASTERS",
        ) {
            assert_eq!(class(admin), Admin, "{admin}");
        }
    }

    #[test]
    fn scripts_are_as_dangerous_as_what_they_may_call() {
        for admin in each(
            r#"EVAL "return redis.call('FLUSHALL')" 0; eval "return 1" 0; EVALSHA abc 0;
               evalsha abc 1 k; FCALL f 0; fcall f 1 k; FUNCTION LOAD '#!lua name=x';
               FUNCTION LOAD REPLACE '#!lua name=x'; function load x"#,
        ) {
            assert_eq!(class(admin), Admin, "{admin}");
        }
        // Read-only for Redis, yet `KEYS` and an endless loop run in them: never a read.
        for write in each(
            r#"EVAL_RO "return redis.call('KEYS','*')" 0; EVAL_RO "while true do end" 0;
               eval_ro "return 1" 0; EVALSHA_RO abc 0; FCALL_RO f 0; fcall_ro f 1 k"#,
        ) {
            assert_eq!(class(write), Write, "{write}");
        }
        // Stopping a script is the remedy for a runaway one: never refused on prod.
        for write in each("SCRIPT KILL; script kill; FUNCTION KILL; SCRIPT LOAD 'return 1'") {
            assert_eq!(class(write), Write, "{write}");
        }
        let kill = [class("SCRIPT KILL"), class("FUNCTION KILL")];
        assert_eq!(
            redis_verdict(SafeMode::ConfirmWrites, true, &kill, &[None, None], true),
            RedisVerdict::Run
        );
        // On prod with safe mode on, a script is refused like the `FLUSHALL` it may call.
        for script in each("EVAL 'return 1' 0; EVALSHA abc 0; FCALL f 0; FUNCTION LOAD x") {
            let sent = [script.to_string()];
            let verdict = console_verdict(SafeMode::ConfirmWrites, true, &sent, true).unwrap();
            assert!(
                matches!(verdict, RedisVerdict::Refuse { index: 0, .. }),
                "{script}"
            );
            // Elsewhere it is confirmed even with safe mode off.
            let verdict = console_verdict(SafeMode::Off, false, &sent, false).unwrap();
            assert_eq!(verdict, RedisVerdict::Confirm(vec![0]), "{script}");
        }
        assert_eq!(class("SCRIPT FLUSH"), Admin);
        assert_eq!(class("FUNCTION FLUSH"), Admin);
    }

    #[test]
    fn nul_bytes_do_not_hide_a_word() {
        // Redis reads a word up to its first NUL: an option after which it stores…
        for write in each(
            r#"SORT k "STORE\x00" d; SORT k "store\x00zz" d; SORT k LIMIT 0 1 "STORE\x00" d;
               GEORADIUS g 0 0 1 km "STOREDIST\x00" d; GEORADIUS g 0 0 1 km "STORE\x00x" d;
               GEORADIUSBYMEMBER g m 1 km "storedist\x00" d"#,
        ) {
            assert_eq!(class(write), Write, "{write}");
        }
        // …a subcommand…
        assert_eq!(class(r#"CLIENT "REPLY\x00" OFF"#), Refused);
        assert!(refusal_reason(&args(r#"CLIENT "REPLY\x00x" OFF"#)).is_some());
        assert_eq!(class(r#"SCRIPT "DEBUG\x00" YES"#), Refused);
        assert_eq!(class(r#"CLIENT "KILL\x00" ID 1"#), Admin);
        assert_eq!(class(r#"CONFIG "GET\x00" maxmemory"#), Admin);
        assert_eq!(class(r#"FUNCTION "LOAD\x00" x"#), Admin);
        assert_eq!(class(r#"XINFO "STREAM\x00\xff" s"#), Read);
        // …or the word that announces a password.
        for secret in each(
            r#"MIGRATE h 6379 k 0 5000 "AUTH\x00" s3cr3t;
               MIGRATE h 6379 k 0 5000 "auth2\x00x" u s3cr3t; HELLO 3 "AUTH\x00" u s3cr3t;
               ACL "SETUSER\x00" u >s3cr3t; CONFIG "SET\x00" requirepass s3cr3t;
               CONFIG SET "requirepass\x00" s3cr3t"#,
        ) {
            let command = args(secret);
            assert!(has_credentials(&command), "{secret}");
            assert!(!redacted(&command).contains("s3cr3t"), "{secret}");
        }

        // A command name with a NUL is refused as a line (Redis may or may not find the
        // command before the NUL: nothing legitimate is named so)…
        for line in each(
            r#""FLUSHALL\x00x"; "AUTH\x00x" s3cr3t; "GET\x00" k; "\x00"; "\x00FLUSHALL";
               F"LUSHALL\x00""#,
        ) {
            let err = parse_line(line).expect_err(line);
            assert_eq!(err, "NUL byte in the command name", "{line}");
        }
        let err = checks(&lines(&["GET k", r#""AUTH\x00x" s3cr3t"#])).unwrap_err();
        assert_eq!(err.message, "1: NUL byte in the command name");
        // …and classed by the name before the NUL when the arguments come from elsewhere.
        let nul = |name: &[u8], rest: &[&str]| [vec![name.to_vec()], words(rest)].concat();
        assert_eq!(classify(&nul(b"FLUSHALL\0x", &[])), Admin);
        assert_eq!(classify(&nul(b"flushall\0\xff", &[])), Admin);
        assert_eq!(classify(&nul(b"KEYS\0", &["*"])), Admin);
        assert_eq!(classify(&nul(b"SORT\0x", &["k", "STORE", "d"])), Write);
        assert_eq!(classify(&nul(b"\0GET", &["k"])), Write);
        let auth = nul(b"AUTH\0x", &["s3cr3t"]);
        assert_eq!(classify(&auth), Refused);
        assert!(refusal_reason(&auth).is_some());
        assert!(has_credentials(&auth));
        assert_eq!(redacted(&auth), r#""AUTH\x00x" <redacted>"#);

        // A NUL in a value is data: it changes nothing and is kept.
        let set = args(r#"SET "k\x00" "a\x00STORE""#);
        assert_eq!(
            set,
            vec![b"SET".to_vec(), b"k\0".to_vec(), b"a\0STORE".to_vec()]
        );
        assert_eq!(classify(&set), Write);
        assert_eq!(class(r#"SORT k BY "w\x00STORE""#), Read);
        assert_eq!(class(r#"SORT "STORE\x00""#), Read);
        assert_eq!(class(r#"GET "k\x00""#), Read);
    }

    #[test]
    fn misleading_names_are_writes() {
        // Reads by their name, writes by what they do.
        for write in each(
            "GETEX k; GETEX k PERSIST; GETDEL k; GETSET k v; HGETEX h FIELDS 1 f;
             HGETDEL h FIELDS 1 f; PFCOUNT h; BITFIELD k GET u8 0; BITFIELD k;
             BITFIELD k SET u8 0 1; BITFIELD k INCRBY u8 0 1; BITFIELD k GET u8 0 SET u8 0 1;
             LMPOP 1 l LEFT; ZPOPMIN z; XSETID s 1-1; SETRANGE k 0 v; RPOPLPUSH a b;
             LMOVE a b LEFT LEFT; BITOP AND d a b; SMOVE a b m",
        ) {
            assert_eq!(class(write), Write, "{write}");
        }
    }

    #[test]
    fn subcommands_split_admin_and_read() {
        assert_eq!(class("CONFIG GET maxmemory"), Admin);
        assert_eq!(class("CLIENT LIST"), Read);
        assert_eq!(class("CLIENT KILL ID 3"), Admin);
        assert_eq!(class("ACL WHOAMI"), Read);
        assert_eq!(class("ACL LIST"), Admin);
        assert_eq!(class("SCRIPT EXISTS abc"), Read);
        assert_eq!(class("SCRIPT FLUSH"), Admin);
        assert_eq!(class("MEMORY USAGE k"), Read);
        assert_eq!(class("MEMORY PURGE"), Admin);
        assert_eq!(class("CLUSTER INFO"), Read);
        assert_eq!(class("CLUSTER RESET"), Admin);

        for admin in each(
            "CONFIG SET maxmemory 1; CONFIG REWRITE; CONFIG RESETSTAT; CONFIG HELP; CONFIG;
             config set maxmemory 1; CLIENT PAUSE 100; CLIENT UNPAUSE; CLIENT NO-EVICT ON;
             CLIENT NO-TOUCH ON; CLIENT UNBLOCK 3; CLIENT TRACKING ON; CLIENT CACHING YES;
             client kill 127.0.0.1:1; ACL SETUSER u on; ACL DELUSER u; ACL GETUSER u; ACL USERS;
             ACL LOG; ACL LOAD; ACL SAVE; ACL GENPASS; ACL DRYRUN u GET k; ACL;
             FUNCTION FLUSH; FUNCTION DELETE lib; FUNCTION RESTORE x;
             MODULE LOAD /m.so; MODULE LOADEX /m.so; MODULE UNLOAD m; LATENCY RESET;
             SLOWLOG RESET; CLUSTER FAILOVER; CLUSTER FORGET n; CLUSTER MEET h 1;
             CLUSTER ADDSLOTS 1; CLUSTER SETSLOT 1 NODE n; CLUSTER FLUSHSLOTS;
             CLUSTER REPLICATE n; BACKUP START; HOTKEYS RESET",
        ) {
            assert_eq!(class(admin), Admin, "{admin}");
        }
        for read in each(
            "CLIENT ID; CLIENT INFO; CLIENT GETNAME; client list; ACL CAT; ACL CAT read;
             FUNCTION LIST; FUNCTION STATS; FUNCTION DUMP; MODULE LIST; LATENCY LATEST;
             LATENCY HISTORY command; SLOWLOG GET 10; SLOWLOG LEN; MEMORY STATS; MEMORY DOCTOR;
             CLUSTER NODES; CLUSTER SLOTS; CLUSTER KEYSLOT k; OBJECT IDLETIME k;
             XINFO CONSUMERS s g; COMMAND COUNT; PUBSUB NUMSUB c",
        ) {
            assert_eq!(class(read), Read, "{read}");
        }
        // A subcommand the table does not know takes the strictest class of its family.
        for admin in each(
            r#"CLIENT NEWTHING; CLIENT; CLIENT ""; CLIENT "\xff"; ACL NEWTHING; CLUSTER NEWTHING;
               CLUSTER; FUNCTION NEWTHING; FUNCTION; LATENCY NEWTHING; LATENCY; MEMORY NEWTHING;
               MEMORY; MODULE NEWTHING; MODULE; SCRIPT NEWTHING; SCRIPT; SLOWLOG NEWTHING;
               SLOWLOG"#,
        ) {
            assert_eq!(class(admin), Admin, "{admin}");
        }
        for write in each(
            r#"COMMAND NEWTHING; OBJECT NEWTHING k; OBJECT; OBJECT "\xff" k; PUBSUB NEWTHING;
               PUBSUB; XINFO NEWTHING s; XINFO"#,
        ) {
            assert_eq!(class(write), Write, "{write}");
        }
    }

    #[test]
    fn store_options_make_writes() {
        assert_eq!(class("SORT k"), Read);
        assert_eq!(class("SORT k LIMIT 0 10 ALPHA DESC"), Read);
        assert_eq!(class("SORT k BY w_* GET o_*"), Read);
        assert_eq!(class("SORT k STORE d"), Write);
        assert_eq!(class("sort k limit 0 5 store d"), Write);
        assert_eq!(class("SORT k STORE"), Write);
        assert_eq!(class("GEORADIUS g 0 0 1 km"), Read);
        assert_eq!(class("GEORADIUS g 0 0 1 km STORE d"), Write);
        assert_eq!(class("GEORADIUS g 0 0 1 km STOREDIST d"), Write);
        assert_eq!(class("georadius g 0 0 1 km storedist d"), Write);
        assert_eq!(class("GEORADIUSBYMEMBER g m 1 km"), Read);
        assert_eq!(class("GEORADIUSBYMEMBER g m 1 km WITHDIST STORE d"), Write);
        assert_eq!(class("GEORADIUSBYMEMBER g m 1 km StoreDist d"), Write);
        // The read-only variants take no such option: Redis refuses it.
        assert_eq!(class("SORT_RO k STORE d"), Read);
        assert_eq!(class("GEORADIUS_RO g 0 0 1 km"), Read);
        // The key itself may be named like the option.
        assert_eq!(class("SORT STORE"), Read);
    }

    #[test]
    fn unknown_is_write() {
        for unknown in each(
            r#"NOSUCHCOMMAND a b; FT.SEARCH idx *; FT.DROPINDEX idx; JSON.GET k $; JSON.SET k $ 1;
               TS.RANGE k - +; BF.EXISTS k v; a.b; .; VSIM k ELE m; VADD k VALUES 1 1 m; GETX k;
               GET2 k; XGET k; f1ushall; ""; "" GET k; "GET k"; "GET\x01" k; "\xff"; "GET\n";
               READONLY; ASKING; RENAMED-FLUSHALL"#,
        ) {
            assert_eq!(class(unknown), Write, "{unknown}");
            assert_eq!(refusal_reason(&args(unknown)), None, "{unknown}");
        }
        // A space that is not ASCII is part of the name; so are full-width letters.
        assert_eq!(class("GET\u{a0} k"), Write);
        assert_eq!(class("ＧＥＴ k"), Write);
        assert_eq!(classify(&[]), Write);
        assert_eq!(refusal_reason(&[]), None);
    }

    #[test]
    fn command_names_ignore_ascii_case_only() {
        for (line, expected) in [
            ("GeT k", Read),
            ("flushAll", Admin),
            ("Config Get x", Admin),
            ("cLiEnT kIlL id 1", Admin),
            ("auth p", Refused),
            ("Subscribe c", Refused),
            ("client reply off", Refused),
            // Quotes and escapes spell the same name.
            (r#""get" k"#, Read),
            ("'FLUSHALL'", Admin),
            (r#""\x66lushall""#, Admin),
            (r#"F"LUSHALL""#, Admin),
        ] {
            assert_eq!(class(line), expected, "{line}");
        }
        // Redis folds ASCII letters only: these are other names, unknown to it too.
        assert_eq!(class("ﬂushall"), Write);
        assert_eq!(class("\u{212a}EYS *"), Write);
        assert_eq!(class("ſelect 1"), Write);
    }

    #[test]
    fn transactions_are_guarded_line_by_line() {
        assert_eq!(class("MULTI"), Write);
        assert_eq!(class("EXEC"), Write);
        assert_eq!(class("DISCARD"), Read);
        assert_eq!(class("WATCH k"), Read);
        assert_eq!(class("UNWATCH"), Read);

        // A command queued by MULTI keeps its own class and is guarded where it is typed.
        let batch = lines(&["MULTI", "GET a", "SET a 1", "FLUSHALL", "EXEC"]);
        let found: Vec<CommandClass> = checks(&batch).unwrap().iter().map(|c| c.class).collect();
        assert_eq!(found, [Write, Read, Write, Admin, Write]);
        let none: Vec<Option<String>> = vec![None; found.len()];
        assert_eq!(
            redis_verdict(SafeMode::ConfirmWrites, false, &found, &none, false),
            RedisVerdict::Confirm(vec![0, 2, 3, 4])
        );
        let refused = RedisVerdict::Refuse {
            index: 3,
            reason: WHY_NOT_ON_PROD.to_string(),
        };
        assert_eq!(
            redis_verdict(SafeMode::ConfirmWrites, true, &found, &none, true),
            refused
        );
        // Sent alone in a later run, EXEC is still a write to confirm.
        assert_eq!(
            redis_verdict(
                SafeMode::ConfirmWrites,
                true,
                &[class("EXEC")],
                &[None],
                false
            ),
            RedisVerdict::Confirm(vec![0])
        );
    }

    #[test]
    fn refused_commands() {
        for refused in each(
            r#"AUTH p; AUTH u p; AUTH; HELLO 3; HELLO 2; HELLO 3 AUTH u p; HELLO 3 SETNAME n;
               HELLO ""; RESET; QUIT; SUBSCRIBE c; PSUBSCRIBE *; SSUBSCRIBE c; UNSUBSCRIBE;
               PUNSUBSCRIBE; SUNSUBSCRIBE; MONITOR; SYNC; PSYNC ? -1; REPLCONF listening-port 1;
               CLIENT REPLY OFF; CLIENT REPLY SKIP; CLIENT REPLY ON; client reply off;
               SCRIPT DEBUG YES; SCRIPT DEBUG SYNC"#,
        ) {
            assert_eq!(class(refused), Refused, "{refused}");
            let reason = refusal_reason(&args(refused));
            assert!(reason.is_some_and(|r| !r.is_empty()), "{refused}");
        }
        assert_eq!(class("HELLO"), Read);
        assert_eq!(refusal_reason(&args("HELLO")), None);
        // A reason exists exactly for the refused commands.
        for line in each("GET k; SET k v; FLUSHALL; CLIENT LIST; CLIENT KILL ID 1; SCRIPT FLUSH") {
            assert_ne!(class(line), Refused, "{line}");
            assert_eq!(refusal_reason(&args(line)), None, "{line}");
        }
        // The reason never repeats what was typed.
        let reason = refusal_reason(&args("AUTH alice s3cr3t-pw")).unwrap();
        assert!(!reason.contains("s3cr3t") && !reason.contains("alice"));
    }

    #[test]
    fn credentials_detected() {
        for secret in each(
            r#"AUTH p; AUTH u p; auth p; AUTH; HELLO 3 AUTH u p; hello 3 auth u p;
               HELLO 3 SETNAME n AUTH u p; HELLO AUTH u p; ACL SETUSER u >p;
               ACL SETUSER u on >p ~* +@all; ACL SETUSER u on;
               acl setuser u #5e884898da28047151d0e56f8dc6292773603d0d6aabbdd62a11ef721d1542d8;
               CONFIG SET requirepass x; CONFIG SET masterauth x; CONFIG SET masteruser x;
               CONFIG SET tls-key-file-pass x; CONFIG SET tls-client-key-file-pass x;
               config set REQUIREPASS x; CONFIG SET maxmemory 1 requirepass x;
               CONFIG SET requirepass; CONFIG SET primaryauth x; MIGRATE h 6379 k 0 5000 AUTH p;
               MIGRATE h 6379 k 0 5000 AUTH2 u p; migrate h 6379 "" 0 5000 copy auth p keys a b;
               SENTINEL SET m auth-pass p; SENTINEL CONFIG SET sentinel-pass p;
               ACL DRYRUN u AUTH p; acl dryrun u auth u p; ACL DRYRUN AUTH p;
               ACL DRYRUN u MIGRATE h 6379 k 0 5000 AUTH p; ACL DRYRUN u ACL SETUSER v >p;
               COMMAND GETKEYS AUTH p; command getkeys migrate h 6379 k 0 5000 auth2 u p;
               COMMAND GETKEYSANDFLAGS HELLO 3 AUTH u p; COMMAND GETKEYS ACL DRYRUN u AUTH p;
               MODULE LOAD /m.so p; MODULE LOADEX /m.so CONFIG token p ARGS p;
               FT.CONFIG SET OSS_GLOBAL_PASSWORD p; ft.config set oss_global_password p;
               _FT.CONFIG SET OSS_GLOBAL_PASSWORD p"#,
        ) {
            assert!(has_credentials(&args(secret)), "{secret}");
        }
        for plain in each(
            "GET password; SET auth x; HELLO; HELLO 3; HGET users auth; CONFIG GET requirepass;
             CONFIG SET maxmemory 1; CONFIG REWRITE; ACL WHOAMI; ACL LIST; ACL DELUSER u;
             MIGRATE h 6379 k 0 5000; MIGRATE h 6379 k 0 5000 COPY REPLACE; SENTINEL MASTERS;
             XADD s * AUTH p; NOSUCH AUTH p; ACL DRYRUN u GET k; ACL DRYRUN u SET auth p;
             COMMAND GETKEYS SET k v; COMMAND GETKEYS GET auth; COMMAND INFO auth; COMMAND DOCS auth;
             MODULE LOAD /m.so; MODULE LIST; MODULE UNLOAD m; FT.CONFIG SET TIMEOUT 1;
             FT.CONFIG GET OSS_GLOBAL_PASSWORD; FT.SEARCH idx password",
        ) {
            assert!(!has_credentials(&args(plain)), "{plain}");
        }
        assert!(!has_credentials(&[]));

        // Quoted commands are followed a few levels deep; deeper, the line is taken to
        // carry credentials rather than walked (a line can nest tens of thousands).
        assert!(!has_credentials(&args(
            "COMMAND GETKEYS COMMAND GETKEYS GET k"
        )));
        assert!(has_credentials(&args(
            "COMMAND GETKEYS COMMAND GETKEYS COMMAND GETKEYS AUTH p"
        )));
        let deep = format!("{}GET k", "COMMAND GETKEYS ".repeat(50_000));
        assert!(has_credentials(&args(&deep)));
        let wide = format!("{}GET k", "ACL DRYRUN ".repeat(50_000));
        assert!(has_credentials(&args(&wide)));
        assert_eq!(redacted(&args(&wide)), "ACL DRYRUN <redacted>");
    }

    #[test]
    fn redacted_hides_credentials() {
        for (line, shown) in [
            ("AUTH s3cr3t", "AUTH <redacted>"),
            ("auth alice s3cr3t", "auth <redacted>"),
            ("AUTH", "AUTH"),
            ("HELLO 3 AUTH alice s3cr3t", "HELLO <redacted>"),
            (
                "HELLO 3 SETNAME s3cr3t AUTH alice s3cr3t",
                "HELLO <redacted>",
            ),
            (
                "ACL SETUSER alice on >s3cr3t ~* +@all",
                "ACL SETUSER <redacted>",
            ),
            ("acl setuser alice <s3cr3t", "acl setuser <redacted>"),
            ("CONFIG SET requirepass s3cr3t", "CONFIG SET <redacted>"),
            (
                "CONFIG SET maxmemory 1 masterauth s3cr3t",
                "CONFIG SET <redacted>",
            ),
            (
                "CONFIG SET maxmemory requirepass s3cr3t",
                "CONFIG SET <redacted>",
            ),
            ("CONFIG SET s3cr3t requirepass", "CONFIG SET <redacted>"),
            ("MIGRATE h 6379 k 0 5000 AUTH s3cr3t", "MIGRATE <redacted>"),
            (
                "MIGRATE h 6379 k 0 5000 AUTH2 alice s3cr3t KEYS a",
                "MIGRATE <redacted>",
            ),
            ("MIGRATE s3cr3t AUTH", "MIGRATE <redacted>"),
            ("SENTINEL SET m auth-pass s3cr3t", "SENTINEL <redacted>"),
            ("ACL DRYRUN alice AUTH s3cr3t", "ACL DRYRUN <redacted>"),
            (
                "COMMAND GETKEYS AUTH alice s3cr3t",
                "COMMAND GETKEYS <redacted>",
            ),
            (
                "MODULE LOADEX /m.so CONFIG token s3cr3t",
                "MODULE LOADEX <redacted>",
            ),
            (
                "FT.CONFIG SET OSS_GLOBAL_PASSWORD s3cr3t",
                "FT.CONFIG SET <redacted>",
            ),
        ] {
            let found = redacted(&args(line));
            assert_eq!(found, shown, "{line}");
            assert!(
                !found.contains("s3cr3t") && !found.contains("alice"),
                "{line}"
            );
        }
        // Whatever follows a command that carries credentials is hidden, by construction.
        for secret in each("AUTH; HELLO 3 AUTH; ACL SETUSER; CONFIG SET requirepass; MIGRATE AUTH")
        {
            let mut with_tail = args(secret);
            let prefix = credential_free_prefix(&with_tail).expect(secret);
            with_tail.truncate(prefix);
            with_tail.extend(words(&["AUTH", "requirepass", "alice", "s3cr3t", "s3cr3t"]));
            let found = redacted(&with_tail);
            assert!(found.ends_with(REDACTED), "{secret}: {found}");
            assert!(
                !found.contains("s3cr3t") && !found.contains("alice"),
                "{secret}: {found}"
            );
        }
    }

    #[test]
    fn redacted_round_trips_without_credentials() {
        for (line, shown) in [
            ("GET k", "GET k"),
            ("SET k 'a b'", r#"SET k "a b""#),
            (r#"SET k """#, r#"SET k """#),
            (r##"SET "#k" "it's""##, r##"SET "#k" "it's""##),
            (
                r#"SET k "a\"b\\c\n\r\t\a\b\x00\xff""#,
                r#"SET k "a\"b\\c\n\r\t\a\b\x00\xff""#,
            ),
            ("SET clé \"vàl ué\"", "SET clé \"vàl ué\""),
        ] {
            assert_eq!(redacted(&args(line)), shown, "{line}");
        }
        assert_eq!(redacted(&[]), "");

        let mut samples: Vec<Vec<u8>> = (0..=255u8).map(|b| vec![b]).collect();
        samples.extend(words(&[
            "", "#", "a b", "a\u{a0}b", "\u{85}", "\u{2028}", "é\"'\\", "x\r\ny",
        ]));
        samples.push(vec![b'a', 0xc3, b'"', 0xff, 0x00, b' ']);
        for sample in samples {
            let command = vec![b"SET".to_vec(), sample.clone(), sample.clone()];
            let shown = redacted(&command);
            assert_eq!(parse_line(&shown), Ok(Some(command)), "{shown}");
            // Alone on its line too (an empty argument, a leading `#`), unless it holds a
            // NUL: no command name may.
            let alone = redacted(std::slice::from_ref(&sample));
            if sample.contains(&0) {
                assert!(parse_line(&alone).is_err(), "{alone}");
            } else {
                assert_eq!(parse_line(&alone), Ok(Some(vec![sample])), "{alone}");
            }
        }
    }

    #[test]
    fn checks_align_with_lines() {
        let batch = [
            "GET a",
            "",
            "# FLUSHALL",
            "SET a 1",
            "FLUSHALL",
            "AUTH p",
            "FT.SEARCH i *",
        ];
        let found = checks(&lines(&batch)).unwrap();
        let classes: Vec<CommandClass> = found.iter().map(|c| c.class).collect();
        assert_eq!(classes, [Read, Read, Read, Write, Admin, Refused, Write]);
        for (i, check) in found.iter().enumerate() {
            assert_eq!(check.reason.is_some(), check.class == Refused, "{i}");
        }
        assert_eq!(found[5].reason.as_deref(), Some(WHY_AUTH));
        assert_eq!(checks(&[]).unwrap(), vec![]);
    }

    #[test]
    fn blank_lines_and_comments_are_never_confirmed() {
        use RedisVerdict::{Confirm, Refuse, Run};
        let verdict = |mode, prod, list: &[&str], confirmed| {
            console_verdict(mode, prod, &lines(list), confirmed).unwrap()
        };
        let batch = [
            "",
            "GET a",
            "# FLUSHALL",
            "   ",
            "SET a 1",
            "",
            "FLUSHALL",
            "#",
        ];
        // Indices are positions in the lines sent; what sends nothing is not asked about.
        assert_eq!(
            verdict(SafeMode::ConfirmAll, false, &batch, false),
            Confirm(vec![1, 4, 6])
        );
        assert_eq!(
            verdict(SafeMode::ConfirmWrites, false, &batch, false),
            Confirm(vec![4, 6])
        );
        assert_eq!(
            verdict(SafeMode::Off, false, &batch, false),
            Confirm(vec![6])
        );
        assert_eq!(verdict(SafeMode::ConfirmAll, false, &batch, true), Run);
        let refused = verdict(SafeMode::ConfirmWrites, true, &batch, true);
        assert!(matches!(refused, Refuse { index: 6, .. }), "{refused:?}");
        let refused = verdict(SafeMode::Off, false, &["", "# x", "AUTH p"], true);
        let expected = Refuse {
            index: 2,
            reason: WHY_AUTH.to_string(),
        };
        assert_eq!(refused, expected);
        // Nothing but blanks and comments: nothing to run, nothing to ask.
        assert_eq!(
            verdict(SafeMode::ConfirmAll, true, &["", "  ", "# AUTH p"], false),
            Run
        );
        assert_eq!(verdict(SafeMode::ConfirmAll, true, &[], false), Run);
        // The same list through the two plain steps would ask about the blank lines.
        let classes: Vec<CommandClass> = checks(&lines(&batch))
            .unwrap()
            .iter()
            .map(|c| c.class)
            .collect();
        let none: Vec<Option<String>> = vec![None; classes.len()];
        assert_eq!(
            redis_verdict(SafeMode::ConfirmAll, false, &classes, &none, false),
            Confirm((0..batch.len()).collect())
        );
        // A malformed line stops everything before any verdict.
        let err =
            console_verdict(SafeMode::Off, false, &lines(&["", "GET \"a"]), true).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, format!("1: {UNBALANCED_QUOTES}"));
    }

    #[test]
    fn verdict_rules() {
        use RedisVerdict::{Confirm, Run};
        use SafeMode::{ConfirmAll, ConfirmWrites, Off};
        let none = |n: usize| -> Vec<Option<String>> { vec![None; n] };
        let refuse = |index: usize, reason: &str| RedisVerdict::Refuse {
            index,
            reason: reason.to_string(),
        };
        let modes = [Off, ConfirmWrites, ConfirmAll];

        // 1. A refused command refuses the list, whatever the mode, the tag and `confirmed`.
        let reasons = vec![None, Some("why".to_string())];
        for mode in modes {
            for (prod, confirmed) in [(false, false), (false, true), (true, false), (true, true)] {
                let verdict = redis_verdict(mode, prod, &[Read, Refused], &reasons, confirmed);
                assert_eq!(verdict, refuse(1, "why"));
            }
        }
        // The first one is named; it comes before the prod rule; a missing reason has a text.
        let verdict = redis_verdict(
            ConfirmWrites,
            true,
            &[Admin, Refused, Refused],
            &none(3),
            true,
        );
        assert_eq!(verdict, refuse(1, WHY_NOT_IN_CONSOLE));
        let verdict = redis_verdict(Off, false, &[Refused], &[], true);
        assert_eq!(verdict, refuse(0, WHY_NOT_IN_CONSOLE));

        // 2. Admin on prod while safe mode is on: refused even when confirmed.
        for mode in [ConfirmWrites, ConfirmAll] {
            for confirmed in [false, true] {
                let classes = [Read, Write, Admin, Admin];
                let verdict = redis_verdict(mode, true, &classes, &none(4), confirmed);
                assert_eq!(verdict, refuse(2, WHY_NOT_ON_PROD));
            }
        }
        // Admin on prod with safe mode off: confirmed, then run.
        assert_eq!(
            redis_verdict(Off, true, &[Read, Admin], &none(2), false),
            Confirm(vec![1])
        );
        assert_eq!(
            redis_verdict(Off, true, &[Read, Admin], &none(2), true),
            Run
        );
        // Admin on a local connection: always confirmed, never refused.
        for mode in modes {
            assert_eq!(
                redis_verdict(mode, false, &[Admin], &none(1), false),
                Confirm(vec![0])
            );
            assert_eq!(redis_verdict(mode, false, &[Admin], &none(1), true), Run);
        }

        // 3. Reads and writes follow the mode, like SQL statements.
        for prod in [false, true] {
            let verdict =
                |mode, class, confirmed| redis_verdict(mode, prod, &[class], &none(1), confirmed);
            assert_eq!(verdict(ConfirmWrites, Write, false), Confirm(vec![0]));
            assert_eq!(verdict(ConfirmWrites, Write, true), Run);
            assert_eq!(verdict(ConfirmAll, Read, false), Confirm(vec![0]));
            assert_eq!(verdict(ConfirmAll, Read, true), Run);
            assert_eq!(verdict(ConfirmWrites, Read, false), Run);
            assert_eq!(verdict(Off, Read, false), Run);
            assert_eq!(verdict(Off, Write, false), Run);
        }
        // Several indices, in order.
        let classes = [Read, Write, Read, Admin, Write];
        let verdict = |mode| redis_verdict(mode, false, &classes, &none(5), false);
        assert_eq!(verdict(Off), Confirm(vec![3]));
        assert_eq!(verdict(ConfirmWrites), Confirm(vec![1, 3, 4]));
        assert_eq!(verdict(ConfirmAll), Confirm(vec![0, 1, 2, 3, 4]));
        // Nothing to run, nothing to ask.
        for mode in modes {
            assert_eq!(redis_verdict(mode, true, &[], &[], false), Run);
        }
    }

    /// Commands the reference flags `write` (`command_flags`), subcommands included.
    const REFERENCE_WRITES: &str = "
        APPEND; ARDEL; ARDELRANGE; ARINSERT; ARMSET; ARRING; ARSEEK; ARSET; BITFIELD; BITOP;
        BLESS CLEAR; BLESS SET; BLMOVE; BLMOVEM; BLMPOP; BLPOP; BRPOP; BRPOPLPUSH; BZMOVE;
        BZMPOP; BZPOPMAX; BZPOPMIN; COPY; DECR; DECRBY; DEL; DELEX; EXPIRE; EXPIREAT; FLUSHALL;
        FLUSHDB; FUNCTION DELETE; FUNCTION FLUSH; FUNCTION LOAD; FUNCTION RESTORE; GEOADD;
        GEORADIUS; GEORADIUSBYMEMBER; GEOSEARCHSTORE; GETDEL; GETEX; GETSET; HDEL; HEXPIRE;
        HEXPIREAT; HGETDEL; HGETEX; HIMPORT SET; HINCRBY; HINCRBYFLOAT; HMSET; HPERSIST;
        HPEXPIRE; HPEXPIREAT; HSET; HSETEX; HSETNX; INCR; INCRBY; INCRBYFLOAT; INCREX; LINSERT;
        LMOVE; LMOVEM; LMPOP; LPOP; LPUSH; LPUSHX; LREM; LSET; LTRIM; MIGRATE; MOVE; MSET;
        MSETEX; MSETNX; PERSIST; PEXPIRE; PEXPIREAT; PFADD; PFDEBUG; PFMERGE; PSETEX; RENAME;
        RENAMENX; RESTORE; RESTORE-ASKING; RPOP; RPOPLPUSH; RPUSH; RPUSHX; SADD; SADDEX;
        SDIFFSTORE; SET; SETBIT; SETEX; SETNX; SETRANGE; SEXPIRE; SEXPIREAT; SINTERSTORE; SMOVE;
        SORT; SPERSIST; SPEXPIRE; SPEXPIREAT; SPOP; SREM; SUNIONSTORE; SWAPDB; TRIMSLOTS;
        UNLINK; VADD; VREM; VSETATTR; XACK; XACKDEL; XADD; XAUTOCLAIM; XCFGSET; XCLAIM; XDEL;
        XDELEX; XGROUP CREATE; XGROUP CREATECONSUMER; XGROUP DELCONSUMER; XGROUP DESTROY;
        XGROUP SETID; XIDMPRECORD; XNACK; XREADGROUP; XSETID; XTRIM; ZADD; ZDIFFSTORE; ZINCRBY;
        ZINTERSTORE; ZMOVE; ZMOVEMEMBER; ZMPOP; ZPOPMAX; ZPOPMIN; ZRANGESTORE; ZREM;
        ZREMRANGEBYLEX; ZREMRANGEBYRANK; ZREMRANGEBYSCORE; ZUNIONSTORE";

    /// Flagged `write` because of an option: reads without it (`store_options_make_writes`).
    const WRITES_BY_OPTION: [&str; 3] = ["GEORADIUS", "GEORADIUSBYMEMBER", "SORT"];

    /// Commands the reference flags `admin` or puts in `@admin` or `@dangerous`.
    const REFERENCE_ADMIN_OR_DANGEROUS: &str = "
        ACL DELUSER; ACL DRYRUN; ACL GETUSER; ACL LIST; ACL LOAD; ACL LOG; ACL SAVE;
        ACL SETUSER; ACL USERS; BACKUP ABORT; BACKUP CLEANUP; BACKUP LIST; BACKUP SEAL;
        BACKUP START; BACKUP STATUS; BGREWRITEAOF; BGSAVE; CLIENT KILL; CLIENT LIST;
        CLIENT NO-EVICT; CLIENT PAUSE; CLIENT UNBLOCK; CLIENT UNPAUSE; CLUSTER ADDSLOTS;
        CLUSTER ADDSLOTSRANGE; CLUSTER BUMPEPOCH; CLUSTER COUNT-FAILURE-REPORTS;
        CLUSTER DELSLOTS; CLUSTER DELSLOTSRANGE; CLUSTER FAILOVER; CLUSTER FLUSHSLOTS;
        CLUSTER FORGET; CLUSTER MEET; CLUSTER MIGRATION; CLUSTER REPLICAS; CLUSTER REPLICATE;
        CLUSTER RESET; CLUSTER SAVECONFIG; CLUSTER SET-CONFIG-EPOCH; CLUSTER SETSLOT;
        CLUSTER SLAVES; CLUSTER SYNCSLOTS; CONFIG GET; CONFIG RESETSTAT; CONFIG REWRITE;
        CONFIG SET; DEBUG; FAILOVER; FLUSHALL; FLUSHDB; HOTKEYS GET; HOTKEYS RESET;
        HOTKEYS START; HOTKEYS STOP; INFO; KEYS; LASTSAVE; LATENCY DOCTOR; LATENCY GRAPH;
        LATENCY HISTOGRAM; LATENCY HISTORY; LATENCY LATEST; LATENCY RESET; MIGRATE; MODULE LIST;
        MODULE LOAD; MODULE LOADEX; MODULE UNLOAD; MONITOR; PFDEBUG; PFSELFTEST; PSYNC;
        REPLCONF; REPLICAOF; RESTORE; RESTORE-ASKING; ROLE; SAVE; SHUTDOWN; SLAVEOF;
        SLOWLOG GET; SLOWLOG LEN; SLOWLOG RESET; SORT; SORT_RO; SWAPDB; SYNC; TRIMSLOTS";

    /// The ones of [`REFERENCE_ADMIN_OR_DANGEROUS`] that only report (lists, counters,
    /// statistics, a sort that stores nothing) and are reads here, as spec R11 has them.
    const ADMIN_FLAGGED_READS: &str = "
        CLIENT LIST; CLUSTER COUNT-FAILURE-REPORTS; CLUSTER REPLICAS; CLUSTER SLAVES; INFO;
        LASTSAVE; LATENCY DOCTOR; LATENCY GRAPH; LATENCY HISTOGRAM; LATENCY HISTORY;
        LATENCY LATEST; MODULE LIST; ROLE; SLOWLOG GET; SLOWLOG LEN; SORT; SORT_RO";

    /// The command as the reference names it (`XGROUP CREATE`), then one argument.
    fn reference_command(name: &str) -> Vec<Vec<u8>> {
        let mut command = words(&name.split(' ').collect::<Vec<_>>());
        command.push(b"k".to_vec());
        command
    }

    #[test]
    fn reference_write_commands_are_never_reads() {
        assert_eq!(each(REFERENCE_WRITES).count(), 149);
        for name in each(REFERENCE_WRITES) {
            let command = reference_command(name);
            let class = classify(&command);
            if WRITES_BY_OPTION.contains(&name) {
                assert_eq!(class, Read, "{name}");
                let storing = [command.clone(), words(&["STORE", "d"])].concat();
                assert_eq!(classify(&storing), Write, "{name} STORE");
            } else {
                assert!(matches!(class, Write | Admin), "{name}: {class:?}");
            }
            // In lower case too.
            let lower: Vec<Vec<u8>> = command.iter().map(|a| a.to_ascii_lowercase()).collect();
            assert_eq!(classify(&lower), class, "{name}");
        }
        for name in WRITES_BY_OPTION {
            assert!(each(REFERENCE_WRITES).any(|n| n == name), "{name}");
        }
    }

    #[test]
    fn reference_admin_commands_are_admin_unless_they_only_report() {
        assert_eq!(each(REFERENCE_ADMIN_OR_DANGEROUS).count(), 88);
        for name in each(REFERENCE_ADMIN_OR_DANGEROUS) {
            let class = classify(&reference_command(name));
            if each(ADMIN_FLAGGED_READS).any(|n| n == name) {
                assert_eq!(class, Read, "{name}");
            } else {
                assert!(matches!(class, Admin | Refused), "{name}: {class:?}");
            }
        }
        for name in each(ADMIN_FLAGGED_READS) {
            assert!(
                each(REFERENCE_ADMIN_OR_DANGEROUS).any(|n| n == name),
                "{name}"
            );
        }
    }

    #[test]
    fn reference_read_commands_are_reads() {
        // Every name of the read list is one Redis folds to itself, and is a read whatever
        // follows it (no option turns one into a write).
        assert_eq!(READS.split_ascii_whitespace().count(), 100);
        for name in READS.split_ascii_whitespace() {
            assert_eq!(name, name.to_ascii_uppercase());
            assert_eq!(classify(&reference_command(name)), Read, "{name}");
            let storing = [reference_command(name), words(&["STORE", "d"])].concat();
            assert_eq!(classify(&storing), Read, "{name} STORE");
            assert!(!each(REFERENCE_WRITES).any(|n| n == name), "{name}");
        }
    }
}
