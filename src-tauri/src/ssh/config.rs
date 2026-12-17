//! Minimal `~/.ssh/config` resolver: Host/Match blocks, Include, first value wins.
//!
//! Follows OpenSSH (checked with `ssh -G`): `Host` patterns match the alias as typed,
//! case-sensitively; the resolved host name is lower-cased; `HostName` takes `%%` / `%h`
//! only and `IdentityFile` the tokens ssh_config(5) lists, expanded with the effective port
//! and user (form overrides included). A token this reader cannot expand is an error, never
//! left in the path (an unknown one fails `resolve`; one `ssh` knows fails only the
//! `IdentityFile` it is in). An `Include` inside a block is read under that block's
//! conditions; an `Include` it cannot read as ssh does fails `resolve`.
//!
//! `Match` (#681) is evaluated as readconf.c's `match_cfg_line` does in ssh's first pass:
//! `all`, `host`, `originalhost`, `user`, `localuser`, negation, `name=value`; `canonical` /
//! `final` never match, since the second pass they need is refused (`Match final`,
//! `CanonicalizeHostname`). A `Match exec` is never run: when the rest of its line could
//! apply and its block sets anything this reader uses, `resolve` fails naming its file and
//! line. Any other `Match` it cannot decide (`localnetwork`, `tagged`, `command`, …) is
//! reported in [`ResolvedHost::skipped_match`], and refused when it sets where or how
//! securely the app connects (`HostName`, `Port`, a proxy, `CanonicalizeHostname`, the
//! known_hosts files, `HostKeyAlias`, `HostKeyAlgorithms`). A `ProxyJump` / `ProxyCommand`
//! or canonicalization in effect is refused (the app would connect directly, or to another
//! host): jump hosts are not supported yet.
//!
//! The config and the files it includes are read through one handle each, regular files
//! only, bounded in size ([`SSH_CONFIG_MAX`] each, [`SSH_CONFIG_TOTAL_MAX`] together), in
//! number and in depth (`ssh::read_bounded`): a FIFO, a device or a huge file is reported
//! when a host is resolved, never waited on or read whole. A missing file reads as empty.
//!
//! `UserKnownHostsFile`, `GlobalKnownHostsFile` and `HostKeyAlias` are read for the host
//! key check ([`ResolvedHost::host_keys`], #601): every path of the first value, the user
//! files with `~` and the `UserKnownHostsFile` tokens expanded, the global ones with `~` only
//! (ssh.c's `tilde_expand_paths`; `~user` is left as written).
//!
//! `HostKeyAlgorithms` is honoured when it restricts ([`restrict_host_key_algorithms`]).
//! The app always checks the host key and asks about an unknown one, so what would weaken
//! that is ignored on purpose: `StrictHostKeyChecking` (`no`, `accept-new`) is not read,
//! and a known_hosts file `/dev/null` reads as no file (the app's own file is still read).
//! `CheckHostIP` (the key of the address too) is not honoured.
//!
//! On Unix each one must pass `ssh`'s own owner and mode check (`owner_and_mode_ok`), or
//! `resolve` fails naming it; on Windows the same files must pass OpenSSH for Windows' ACL
//! rule (`ssh::acl`).
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::{AppError, AppResult, ErrorKind};
use crate::ssh::known_hosts::HostKeySettings;

const MAX_INCLUDE_DEPTH: usize = 8;
/// Upper bound on the files read through `Include` in one parse (files that glob-include
/// each other would otherwise expand factorially).
const MAX_INCLUDED_FILES: usize = 4096;
/// The config, and each file it includes, is read up to this size (real ones take a few KiB).
pub const SSH_CONFIG_MAX: u64 = 1024 * 1024;
/// The config and all the files it includes, together.
pub const SSH_CONFIG_TOTAL_MAX: u64 = 4 * SSH_CONFIG_MAX;

/// Where a directive comes from: a label (file path or "ssh config") and a 1-based line.
#[derive(Debug, Clone)]
struct Origin {
    label: Arc<str>,
    line: usize,
}

/// A value of the config and where it comes from.
type Setting<'a> = (&'a String, &'a Origin);

/// A `Match` line that was read but not evaluated (`file` as in messages, 1-based `line`).
#[derive(Debug, Clone, PartialEq)]
pub struct SkippedMatch {
    pub file: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResolvedHost {
    pub host_name: String,
    pub port: u16,
    pub user: Option<String>,
    /// Each `IdentityFile`, expanded, or why it could not be: a token OpenSSH accepts but
    /// this reader cannot compute (`%C`, `%j`…). Such an error matters only when the
    /// config's keys are used; an unknown token fails `resolve` itself, as it fails `ssh`.
    pub identity_files: Vec<Result<PathBuf, String>>,
    /// The `Match` lines that could have applied to this host (every condition around them
    /// applies) and were skipped: the result may differ from `ssh`'s.
    pub skipped_match: Vec<SkippedMatch>,
    /// `UserKnownHostsFile`, `GlobalKnownHostsFile` and `HostKeyAlias` of the host.
    pub host_keys: HostKeySettings,
}

/// A condition a block's options depend on.
#[derive(Debug, Clone)]
enum Cond {
    /// A `Host` line: its patterns must apply to the alias.
    Host(Arc<[String]>),
    /// A `Match` line and its criteria: evaluated only when made of `host`,
    /// `originalhost` and `all` (see [`match_verdict`]), otherwise it "could apply".
    Match(Origin, Arc<[String]>),
}

/// Options that apply when every condition applies (none: global). An `Include` inside a
/// block is read under that block's conditions, and the block goes on after it.
#[derive(Debug, Default)]
struct Block {
    conds: Vec<Cond>,
    options: Vec<(String, String, Origin)>,
}

#[derive(Debug, Default)]
pub struct SshConfigFile {
    blocks: Vec<Block>,
    /// Every pattern of every `Host` line, in file order.
    host_patterns: Vec<String>,
    /// The first `Match` line with a `final` criterion, wherever it sits: ssh then reads
    /// the whole configuration a second time with the final host name, which this reader
    /// does not model, so every alias is refused.
    final_match: Option<Origin>,
    home: PathBuf,
    /// The local user for `Match localuser` (and `user` when no User is known); `None`:
    /// `$USER` / `$USERNAME`. An empty name is unknown.
    local_user: Option<String>,
    /// The first file that could not be read ("<file>: <reason>"): `resolve` fails with it
    /// rather than resolve a host without part of the config.
    problem: Option<String>,
}

/// Splits `Key Value`/`Key=Value` and unquotes the arguments; also returns the value as
/// written (quotes and any `#` kept), which ssh uses whole for `ProxyCommand`.
fn split_line(line: &str) -> Option<(String, Vec<String>, String)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let key_end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
    let key = line[..key_end].to_ascii_lowercase();
    let rest = line[key_end..].trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
    Some((key, split_args(rest), rest.trim_end().to_owned()))
}

/// The arguments of a value, unquoted (`"a b"` is one), up to a `#` that starts one.
fn split_args(rest: &str) -> Vec<String> {
    let mut args = Vec::new();
    let (mut cur, mut quoted, mut has) = (String::new(), false, false);
    for c in rest.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                has = true;
            }
            '#' if !quoted && !has && cur.is_empty() => break,
            c if c.is_whitespace() && !quoted => {
                if has || !cur.is_empty() {
                    args.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        args.push(cur);
    }
    args
}

/// `*` / `?` matching, case-sensitive like OpenSSH's `match_pattern` (`Host` lines) and
/// glob(3) (`Include`).
fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    // Iterative matching: remember only the last `*` and retry from there (O(n*m) worst case).
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if p.get(pi) == Some(&'*') {
            star = Some((pi, ti));
            pi += 1;
        } else if p.get(pi).is_some_and(|&c| c == '?' || c == t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// `~/…` for paths under `home`, so messages do not spell out the user's home directory.
/// The part under `home` is joined with `/` on every system (Windows included), like the
/// paths written in the config file, never a mix of `/` and `\`.
fn display_path(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) => {
            let parts: Vec<_> = rest.iter().map(|c| c.to_string_lossy()).collect();
            format!("~/{}", parts.join("/"))
        }
        Err(_) => path.display().to_string(),
    }
}

fn expand_tilde(path: &str, home: &Path) -> PathBuf {
    match path.strip_prefix('~') {
        Some("") => home.to_path_buf(),
        Some(rest) if rest.starts_with('/') => home.join(&rest[1..]),
        _ => PathBuf::from(path),
    }
}

fn local_user() -> String {
    std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default()
}

/// Why an `Include` argument cannot be read as ssh reads it, if so.
fn unsupported_include(arg: &str) -> Option<&'static str> {
    if arg.contains('%') || arg.contains("${") {
        return Some("tokens and environment variables in an Include path are");
    }
    arg.contains('[').then_some("[...] in an Include pattern is")
}

/// Most paths one `Include` pattern may match at any one of its path parts.
const MAX_GLOB_MATCHES: usize = MAX_INCLUDED_FILES;
/// Most path parts with a wildcard in one `Include` pattern.
const MAX_GLOB_PARTS: usize = 8;
/// Most directory entries read to expand one `Include` pattern.
const MAX_GLOB_ENTRIES: usize = 65_536;

/// Expands an `Include` argument into the matching files (sorted as a whole, like
/// glob(3)). A `*` / `?` is read in every path part, as OpenSSH's `glob(arg, GLOB_TILDE)`
/// does; the parts before the last must be directories (a symlink to one is followed, the
/// number of wildcard parts bounds a loop). `Err` when the pattern is past one of the
/// bounds above: what it would miss could hold a ProxyJump.
fn include_paths(arg: &str, home: &Path) -> Result<Vec<PathBuf>, String> {
    use std::path::Component;
    let expanded = expand_tilde(arg, home);
    let path = if expanded.is_absolute() { expanded } else { home.join(".ssh").join(expanded) };
    let parts: Vec<Component> = path.components().collect();
    let wild = |c: &Component| matches!(c, Component::Normal(n) if n.to_str().is_some_and(|n| n.contains(['*', '?'])));
    if parts.iter().filter(|c| wild(c)).count() > MAX_GLOB_PARTS {
        return Err(format!("more than {MAX_GLOB_PARTS} parts with a wildcard in the path are not read"));
    }
    let mut entries_left = MAX_GLOB_ENTRIES;
    let mut found = vec![PathBuf::new()];
    for (i, part) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        if !wild(part) {
            for f in &mut found {
                f.push(part);
            }
            continue;
        }
        let Component::Normal(pattern) = part else { unreachable!() };
        let pattern = pattern.to_string_lossy();
        let mut next = Vec::new();
        for dir in &found {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                entries_left = entries_left
                    .checked_sub(1)
                    .ok_or_else(|| format!("more than {MAX_GLOB_ENTRIES} directory entries are not read"))?;
                // glob(3): `*` and `?` never match a leading dot (a swap file or `.DS_Store` in
                // `config.d/` is not read), unless the pattern itself starts with one.
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                if (name.starts_with('.') && !pattern.starts_with('.')) || !glob_match(&pattern, name) {
                    continue;
                }
                let p = entry.path();
                if if last { p.is_file() } else { p.is_dir() } {
                    next.push(p);
                    if next.len() > MAX_GLOB_MATCHES {
                        return Err(format!("more than {MAX_GLOB_MATCHES} matches are not read"));
                    }
                }
            }
        }
        found = next;
    }
    found.sort();
    Ok(found)
}

/// The text of a config file: at most [`SSH_CONFIG_MAX`] bytes through one handle, a
/// regular file only. A line that is not UTF-8 reads as an empty line, so the others keep
/// their numbers.
fn read_config(path: &Path) -> std::io::Result<String> {
    let bytes = super::read_bounded_checked(path, SSH_CONFIG_MAX, check_owner_and_mode)?;
    let lines: Vec<&str> = bytes.split(|&b| b == b'\n').map(|line| std::str::from_utf8(line).unwrap_or("")).collect();
    Ok(lines.join("\n"))
}

/// OpenSSH's check of the user config and of every file it includes (readconf.c,
/// `read_config_file_depth` with `SSHCONF_CHECKPERM`): on the opened file (`fstat`, so a
/// link is judged by its target), the owner must be the user or root and neither group nor
/// others may write it. No other exception (a group of one is still a group), and the
/// directories holding the file are not checked. `ssh` stops with "Bad owner or
/// permissions on <file>"; so does `resolve` here, the file is never skipped.
#[cfg(unix)]
fn owner_and_mode_ok(uid: u32, mode: u32, me: u32) -> bool {
    (uid == 0 || uid == me) && mode & 0o022 == 0
}

#[cfg(unix)]
fn check_owner_and_mode(_file: &std::fs::File, meta: &std::fs::Metadata) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: getuid takes no argument and cannot fail.
    let me = unsafe { libc::getuid() };
    if owner_and_mode_ok(meta.uid(), meta.mode(), me) {
        return Ok(());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "bad owner or permissions (ssh refuses it too: it must be owned by you or root and not writable by group or others)",
    ))
}

/// OpenSSH for Windows checks the file's owner and ACL instead
/// (`check_secure_file_permission`): see [`super::acl`].
#[cfg(windows)]
fn check_owner_and_mode(file: &std::fs::File, _meta: &std::fs::Metadata) -> std::io::Result<()> {
    super::acl::check_file(file)
}

/// Neither Unix nor Windows: nothing to check.
#[cfg(not(any(unix, windows)))]
fn check_owner_and_mode(_file: &std::fs::File, _meta: &std::fs::Metadata) -> std::io::Result<()> {
    Ok(())
}

/// One parse: the blocks read so far, the current include chain (cycle guard), what may
/// still be read, and the first file that could not be read.
struct Expansion<'a> {
    home: &'a Path,
    seen: Vec<PathBuf>,
    files_left: usize,
    bytes_left: u64,
    problem: Option<String>,
    blocks: Vec<Block>,
    host_patterns: Vec<String>,
    final_match: Option<Origin>,
}

impl Expansion<'_> {
    /// Starts a block under `conds` (reusing the last one when it holds no option yet).
    fn start(&mut self, conds: Vec<Cond>) {
        match self.blocks.last_mut() {
            Some(last) if last.options.is_empty() => last.conds = conds,
            _ => self.blocks.push(Block { conds, options: Vec::new() }),
        }
    }

    /// Reads `text` into blocks under the conditions `base` (those of the block holding the
    /// `Include`, none at the top), as ssh's `read_config_file_depth` does: a `Host` or
    /// `Match` line of the file adds its condition to `base`, and after an `Include` the
    /// including block goes on. Stops at the first included file that cannot be read (a
    /// missing one is skipped, as by ssh).
    fn directives(&mut self, text: &str, label: &Arc<str>, depth: usize, base: &[Cond]) {
        let with = |cond: Cond| base.iter().cloned().chain([cond]).collect::<Vec<_>>();
        let mut current = base.to_vec();
        self.start(current.clone());
        for (idx, line) in text.lines().enumerate() {
            let Some((key, args, raw)) = split_line(line) else { continue };
            let origin = Origin { label: label.clone(), line: idx + 1 };
            match key.as_str() {
                "host" => {
                    self.host_patterns.extend(args.iter().cloned());
                    current = with(Cond::Host(args.into()));
                    self.start(current.clone());
                }
                "match" => {
                    let args = match_args(args);
                    if has_final(&args) && self.final_match.is_none() {
                        self.final_match = Some(origin.clone());
                    }
                    current = with(Cond::Match(origin, args.into()));
                    self.start(current.clone());
                }
                "include" => {
                    if !self.include(&args, depth, &current, &origin) {
                        return;
                    }
                    self.start(current.clone());
                }
                _ => {
                    // A `Port` without a value is kept (empty) so `resolve` reports it.
                    // A proxy keeps its whole value: `ProxyCommand "none"` or
                    // `none # x` is a command for ssh, not `none`.
                    // The known_hosts files keep every path (split again by `resolve`).
                    let whole = matches!(
                        key.as_str(),
                        "proxyjump" | "proxycommand" | "userknownhostsfile" | "globalknownhostsfile"
                    ) && !raw.is_empty();
                    let value = if whole { Some(raw) } else { args.into_iter().next() };
                    if let Some(value) = value.or_else(|| (key == "port").then(String::new)) {
                        self.blocks.last_mut().expect("started above").options.push((key, value, origin));
                    }
                }
            }
        }
    }

    /// Reads the files of one `Include` line under `conds`; false once reading must stop.
    /// What this reader cannot read as ssh does (deeper than [`MAX_INCLUDE_DEPTH`], more
    /// than [`MAX_INCLUDED_FILES`] files, tokens, `${VAR}` or `[...]`
    /// is a `problem`, never skipped: a file it misses could hold a ProxyJump or a
    /// HostName. A pattern that matches no file stays silent, as in ssh.
    fn include(&mut self, args: &[String], depth: usize, conds: &[Cond], origin: &Origin) -> bool {
        let at = format!("{} line {}: Include", origin.label, origin.line);
        if depth >= MAX_INCLUDE_DEPTH {
            self.problem = Some(format!("{at}: more than {MAX_INCLUDE_DEPTH} levels of Include are not read"));
            return false;
        }
        for arg in args {
            if let Some(why) = unsupported_include(arg) {
                self.problem = Some(format!("{at} \"{arg}\": {why} not supported"));
                return false;
            }
            let files = match include_paths(arg, self.home) {
                Ok(files) => files,
                Err(why) => {
                    self.problem = Some(format!("{at} \"{arg}\": {why}"));
                    return false;
                }
            };
            for file in files {
                let canon = std::fs::canonicalize(&file).unwrap_or_else(|_| file.clone());
                // `seen` holds the files of the current include chain only (cycle guard):
                // a file reached through two different chains is expanded twice, like ssh.
                if self.seen.contains(&canon) {
                    continue;
                }
                if self.problem.is_some() {
                    return false;
                }
                if self.files_left == 0 {
                    self.problem = Some(format!("{at}: more than {MAX_INCLUDED_FILES} included files are not read"));
                    return false;
                }
                // A directory (`Include ~/.ssh/config.d` without a `*`) is skipped, as
                // OpenSSH 10 does; an unreadable file, a FIFO or a device stays an error.
                if file.is_dir() {
                    continue;
                }
                let inner_label: Arc<str> = display_path(&file, self.home).into();
                let inner = match read_config(&file) {
                    Ok(inner) => inner,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => {
                        self.problem = Some(format!("{inner_label}: {e}"));
                        return false;
                    }
                };
                if inner.len() as u64 > self.bytes_left {
                    self.problem = Some(format!(
                        "{inner_label}: the ssh config and its Include files are larger than {} MiB together",
                        SSH_CONFIG_TOTAL_MAX / (1024 * 1024)
                    ));
                    return false;
                }
                self.bytes_left -= inner.len() as u64;
                self.files_left -= 1;
                self.seen.push(canon);
                self.directives(&inner, &inner_label, depth + 1, conds);
                self.seen.pop();
            }
        }
        true
    }
}

impl SshConfigFile {
    pub fn parse(text: &str, home: &Path) -> Self {
        Self::parse_root(text, home, None, "ssh config")
    }

    /// `root` is the file `text` was read from: it seeds the include chain so that a file
    /// including itself (directly or through a glob) is not parsed a second time.
    fn parse_root(text: &str, home: &Path, root: Option<&Path>, label: &str) -> Self {
        let mut expansion = Expansion {
            home,
            seen: root.map(|r| std::fs::canonicalize(r).unwrap_or_else(|_| r.to_path_buf())).into_iter().collect(),
            files_left: MAX_INCLUDED_FILES,
            bytes_left: SSH_CONFIG_TOTAL_MAX.saturating_sub(text.len() as u64),
            problem: None,
            blocks: Vec::new(),
            host_patterns: Vec::new(),
            final_match: None,
        };
        expansion.directives(text, &label.into(), 0, &[]);
        Self {
            blocks: expansion.blocks,
            host_patterns: expansion.host_patterns,
            final_match: expansion.final_match,
            home: home.to_path_buf(),
            local_user: None,
            problem: expansion.problem,
        }
    }

    /// The config at `path` (empty when it does not exist). A file that cannot be read
    /// (not a regular file, too large, no permission) makes `resolve` fail naming it.
    pub fn load(path: &Path, home: &Path) -> Self {
        let label = display_path(path, home);
        match read_config(path) {
            Ok(text) => Self::parse_root(&text, home, Some(path), &label),
            Err(e) => {
                let mut empty = Self::parse_root("", home, None, &label);
                if e.kind() != std::io::ErrorKind::NotFound {
                    empty.problem = Some(format!("{label}: {e}"));
                }
                empty
            }
        }
    }

    /// Whether `block` applies, given what ssh compares `Match` criteria with at that point
    /// (`facts`). `No` wins over everything (ssh then runs no `exec` of the line either),
    /// then a `Match exec` that would be run (`Exec`), then a line it cannot decide (`Maybe`).
    fn verdict<'a>(block: &'a Block, facts: &MatchFacts) -> Verdict<'a> {
        let (mut exec, mut undecided) = (None, None);
        for cond in &block.conds {
            match cond {
                Cond::Host(patterns) if !Self::host_line_applies(patterns, facts.alias) => return Verdict::No,
                Cond::Host(_) => {}
                Cond::Match(origin, args) => match match_verdict(args, facts) {
                    MatchVerdict::Yes => {}
                    MatchVerdict::No => return Verdict::No,
                    MatchVerdict::Exec => {
                        exec.get_or_insert(origin);
                    }
                    MatchVerdict::Maybe => {
                        undecided.get_or_insert(origin);
                    }
                },
            }
        }
        match (exec, undecided) {
            (Some(at), _) => Verdict::Exec(at),
            (None, Some(at)) => Verdict::Maybe(at),
            (None, None) => Verdict::Yes,
        }
    }

    /// One `Host` line: a pattern matches and no negated one does (`match_pattern`).
    fn host_line_applies(patterns: &[String], alias: &str) -> bool {
        let mut matched = false;
        for p in patterns {
            if let Some(neg) = p.strip_prefix('!') {
                if glob_match(neg, alias) {
                    return false;
                }
            } else if glob_match(p, alias) {
                matched = true;
            }
        }
        matched
    }

    /// [`Self::resolve_with`] without overrides.
    pub fn resolve(&self, alias: &str) -> AppResult<ResolvedHost> {
        self.resolve_with(alias, None, None)
    }

    /// The host `alias` resolves to, as `ssh -p <port> -l <user> <alias>` would: `port` and
    /// `user` (the form's) win over the config, and `IdentityFile` tokens are expanded with
    /// the effective values. The returned `host_name` is lower-cased, as by `ssh`.
    ///
    /// Fails with `ErrorKind::Invalid` when a `Port` of an applying block is not 1..=65535
    /// (OpenSSH refuses to connect then), when `HostName` or `IdentityFile` holds a token
    /// `ssh` does not know, when `ProxyJump` / `ProxyCommand` is in effect (no jump host
    /// support: the app would connect directly), when `CanonicalizeHostname` is in effect,
    /// or when a `Match` that could apply sets `HostName`, `Port`, a proxy or
    /// `CanonicalizeHostname`; with `ErrorKind::Io` when a file of the config could not be
    /// read, or an `Include` could not be read as ssh reads it.
    pub fn resolve_with(&self, alias: &str, port_override: Option<u16>, user_override: Option<&str>) -> AppResult<ResolvedHost> {
        if let Some(problem) = &self.problem {
            return Err(AppError::new(ErrorKind::Io, format!("cannot read the ssh config: {problem}")));
        }
        if let Some(origin) = &self.final_match {
            return Err(AppError::new(
                ErrorKind::Invalid,
                format!(
                    "{} line {}: `Match final` makes ssh read the configuration twice; this is not supported",
                    origin.label, origin.line
                ),
            ));
        }
        let (mut host_name, mut port, mut user) = (None, None, None);
        let mut identities: Vec<(&String, &Origin)> = Vec::new();
        // ssh keeps one proxy: the first ProxyJump unless a ProxyCommand came first, the
        // first ProxyCommand unless a ProxyJump other than `none` came first (`ssh -G`).
        let (mut jump, mut command): (Option<Setting>, Option<Setting>) = (None, None);
        let mut canonicalize: Option<Setting> = None;
        let (mut user_files, mut global_files, mut key_alias): (Option<Setting>, Option<Setting>, Option<&String>) =
            (None, None, None);
        let mut algorithms: Option<&String> = None;
        let mut skipped_match: Vec<SkippedMatch> = Vec::new();
        // A `Match` this reader could not decide may have set the User: `Match user` after
        // it cannot be decided either.
        let mut user_uncertain = false;
        let local = self.local_user.clone().unwrap_or_else(local_user);
        let local = (!local.is_empty()).then_some(local.as_str());
        let is_none = |v: &str| v.eq_ignore_ascii_case("none");
        let takes_jump = |jump: Option<Setting>, command: Option<Setting>| jump.is_none() && command.is_none();
        let takes_command = |jump: Option<Setting>, command: Option<Setting>| {
            command.is_none() && jump.is_none_or(|(v, _): Setting| is_none(v))
        };
        for block in &self.blocks {
            // `Match host` compares the HostName known so far (expanded), else the alias;
            // `Match user` the User known so far (the form's first, as `ssh -l`), else the
            // local user (readconf.c, `match_cfg_line`).
            let host_now = match host_name {
                Some((raw, _)) => expand_tokens(raw, &[('h', alias)], "").ok(),
                None => Some(alias.to_owned()),
            };
            let remote_now = match user_override.or(user.as_deref()) {
                _ if user_uncertain => None,
                Some(u) => Some(u),
                None => local,
            };
            let facts = MatchFacts { alias, host: host_now.as_deref(), user: remote_now, local_user: local };
            let verdict = Self::verdict(block, &facts);
            if let Verdict::Maybe(at) | Verdict::Exec(at) = verdict {
                let exec = matches!(verdict, Verdict::Exec(_));
                // A Match that could apply: refused when it would set where or how securely
                // the app connects (first value wins). Under `Match exec`, every setting
                // this reader uses is refused; under another undecided Match, the User and
                // the keys are only reported.
                for (key, value, origin) in &block.options {
                    let keyword = match key.as_str() {
                        "hostname" if host_name.is_none() => "HostName",
                        "port" if port.is_none() && port_override.is_none() => "Port",
                        "proxyjump" if takes_jump(jump, command) && !is_none(value) => "ProxyJump",
                        "proxycommand" if takes_command(jump, command) && !is_none(value) => "ProxyCommand",
                        "canonicalizehostname" if canonicalize.is_none() && !is_no(value) => "CanonicalizeHostname",
                        "userknownhostsfile" if user_files.is_none() => "UserKnownHostsFile",
                        "globalknownhostsfile" if global_files.is_none() => "GlobalKnownHostsFile",
                        "hostkeyalias" if key_alias.is_none() => "HostKeyAlias",
                        "hostkeyalgorithms" if algorithms.is_none() => "HostKeyAlgorithms",
                        "user" if exec && user.is_none() && user_override.is_none() => "User",
                        "identityfile" if exec => "IdentityFile",
                        "user" if user.is_none() && user_override.is_none() => {
                            user_uncertain = true;
                            continue;
                        }
                        _ => continue,
                    };
                    let message = if exec {
                        format!(
                            "{} line {}: `Match exec` runs a command, which TableMax never does, and {keyword} ({} line {}) depends on it: it could connect differently from ssh",
                            at.label, at.line, origin.label, origin.line
                        )
                    } else {
                        format!(
                            "{} line {}: {keyword} is set under a Match block TableMax does not evaluate ({} line {}): it could connect differently from ssh",
                            origin.label, origin.line, at.label, at.line
                        )
                    };
                    return Err(AppError::new(ErrorKind::Invalid, message));
                }
                let skipped = SkippedMatch { file: at.label.to_string(), line: at.line };
                if !skipped_match.contains(&skipped) {
                    skipped_match.push(skipped);
                }
                continue;
            }
            if !matches!(verdict, Verdict::Yes) {
                continue;
            }
            for (key, value, origin) in &block.options {
                match key.as_str() {
                    "hostname" if host_name.is_none() => host_name = Some((value, origin)),
                    "port" => {
                        let parsed = value.parse::<u16>().ok().filter(|p| *p != 0).ok_or_else(|| {
                            AppError::new(
                                ErrorKind::Invalid,
                                format!("{} line {}: bad Port \"{}\"", origin.label, origin.line, value),
                            )
                        })?;
                        port.get_or_insert(parsed);
                    }
                    "user" if user.is_none() => user = Some(value.clone()),
                    "identityfile" => identities.push((value, origin)),
                    "proxyjump" if takes_jump(jump, command) => jump = Some((value, origin)),
                    "proxycommand" if takes_command(jump, command) => command = Some((value, origin)),
                    "canonicalizehostname" if canonicalize.is_none() => canonicalize = Some((value, origin)),
                    "userknownhostsfile" if user_files.is_none() => user_files = Some((value, origin)),
                    "globalknownhostsfile" if global_files.is_none() => global_files = Some((value, origin)),
                    "hostkeyalias" if key_alias.is_none() => key_alias = Some(value),
                    "hostkeyalgorithms" if algorithms.is_none() => algorithms = Some(value),
                    _ => {}
                }
            }
        }
        // ssh(1): HostName accepts `%%` and `%h` (the alias as typed); the result, or the
        // alias itself, is then lower-cased.
        let host_name = match host_name {
            Some((raw, origin)) => expand_tokens(raw, &[('h', alias)], "").map_err(|e| match e {
                TokenError::Unsupported(e) | TokenError::Unknown(e) => token_error(origin, "HostName", &e),
            })?,
            None => alias.to_string(),
        }
        .to_ascii_lowercase();
        let proxy = [("ProxyJump", jump), ("ProxyCommand", command)]
            .into_iter()
            .find_map(|(keyword, set)| set.filter(|(v, _)| !is_none(v)).map(|(_, origin)| (keyword, origin)));
        if let Some((keyword, origin)) = proxy {
            let what = if keyword == "ProxyCommand" { "which runs a command TableMax never runs" } else { "which TableMax does not support yet" };
            return Err(AppError::new(
                ErrorKind::Invalid,
                format!(
                    "{} line {}: this host is reached through {keyword} in your ssh config, {what}; it will not connect directly to {host_name}",
                    origin.label, origin.line
                ),
            ));
        }
        // ssh re-reads the config under the canonical name, where other blocks (a proxy, a
        // HostName) may apply.
        if let Some((_, origin)) = canonicalize.filter(|(v, _)| !is_no(v)) {
            return Err(AppError::new(
                ErrorKind::Invalid,
                format!(
                    "{} line {}: CanonicalizeHostname is set for this host, but TableMax does not support host name canonicalization: ssh could reach another host",
                    origin.label, origin.line
                ),
            ));
        }
        let port = port_override.or(port).unwrap_or(22);
        let user = user_override.map(str::to_owned).or(user);
        let remote = user.clone().unwrap_or_else(local_user);
        let (port_text, home_text, local) = (port.to_string(), self.home.to_string_lossy(), local_user());
        let values: [(char, &str); 6] = [
            ('h', &host_name),
            ('n', alias),
            ('p', &port_text),
            ('r', &remote),
            ('u', &local),
            ('d', &home_text),
        ];
        let host_keys = HostKeySettings {
            user_files: match user_files {
                Some((raw, origin)) => {
                    // ssh_config(5): `%k` is the HostKeyAlias, else the host as typed.
                    let key_alias: &str = key_alias.map_or(alias, String::as_str);
                    let values: Vec<(char, &str)> = values.iter().copied().chain([('k', key_alias)]).collect();
                    Some(self.user_known_hosts_files(raw, origin, &values)?)
                }
                None => None,
            },
            global_files: global_files.map(|(raw, _)| {
                let args = split_args(raw);
                if args == ["none"] {
                    Vec::new()
                } else {
                    args.into_iter().filter(|a| a != DEV_NULL).map(|a| expand_tilde(&a, &self.home)).collect()
                }
            }),
            alias: key_alias.cloned(),
            algorithms: algorithms.cloned(),
        };
        let mut identity_files = Vec::new();
        for (raw, origin) in identities {
            // `~` first, then the tokens, as ssh.c does (`tilde_expand_filename`, then
            // `default_client_percent_dollar_expand`).
            let tilde = expand_tilde(raw, &self.home);
            identity_files.push(match expand_tokens(&tilde.to_string_lossy(), &values, IDENTITY_FILE_ONLY_SSH) {
                Ok(path) => Ok(PathBuf::from(path)),
                Err(TokenError::Unsupported(e)) => Err(token_error(origin, "IdentityFile", &e).message),
                Err(TokenError::Unknown(e)) => return Err(token_error(origin, "IdentityFile", &e)),
            });
        }
        Ok(ResolvedHost { host_name, port, user, identity_files, skipped_match, host_keys })
    }

    /// The paths of a `UserKnownHostsFile` value: `none` is no file; each path has its `~`
    /// then its tokens expanded (`values`), as ssh.c does. A path this reader cannot
    /// expand (a token only ssh computes, `${VAR}`, a path still relative) is the `Err` of
    /// the list: the check then fails, since that file could record another key. A token
    /// ssh itself refuses fails `resolve`, as it fails ssh.
    fn user_known_hosts_files(
        &self,
        raw: &str,
        origin: &Origin,
        values: &[(char, &str)],
    ) -> AppResult<Result<Vec<PathBuf>, String>> {
        const KEYWORD: &str = "UserKnownHostsFile";
        let args = split_args(raw);
        if args == ["none"] {
            return Ok(Ok(Vec::new()));
        }
        let mut out = Vec::new();
        for arg in args {
            if arg.contains("${") {
                return Ok(Err(token_error(origin, KEYWORD, "environment variables are not supported").message));
            }
            let tilde = expand_tilde(&arg, &self.home);
            let path = match expand_tokens(&tilde.to_string_lossy(), values, KNOWN_HOSTS_ONLY_SSH) {
                Ok(path) => PathBuf::from(path),
                Err(TokenError::Unsupported(e)) => return Ok(Err(token_error(origin, KEYWORD, &e).message)),
                Err(TokenError::Unknown(e)) => return Err(token_error(origin, KEYWORD, &e)),
            };
            // `/dev/null` holds no key (ssh reads it as an empty file); the app's own file
            // is still read, so an unknown key is still asked about.
            if path == Path::new(DEV_NULL) {
                continue;
            }
            // Rooted rather than absolute: `/x` names the same file on Windows too.
            if !path.has_root() {
                return Ok(Err(token_error(origin, KEYWORD, "a relative path is not supported").message));
            }
            out.push(path);
        }
        Ok(Ok(out))
    }

    /// Concrete `Host` aliases (no wildcard, no negation), deduplicated, in file order.
    pub fn aliases(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for p in &self.host_patterns {
            if !p.contains(['*', '?', '!']) && !out.contains(p) {
                out.push(p.clone());
            }
        }
        out
    }
}

/// Whether a block applies: certainly, certainly not, or maybe (an undecided `Match`).
enum Verdict<'a> {
    Yes,
    No,
    Maybe(&'a Origin),
    /// A `Match exec` ssh would run (every other criterion around it could apply).
    Exec(&'a Origin),
}

/// A known_hosts path that holds nothing.
const DEV_NULL: &str = "/dev/null";

/// What ssh compares `Match` criteria with at one point of the parse (`None`: unknown).
struct MatchFacts<'a> {
    /// `originalhost`: the alias as typed.
    alias: &'a str,
    /// `host`: the HostName known so far, expanded, else the alias.
    host: Option<&'a str>,
    /// `user`: the User known so far, else the local user.
    user: Option<&'a str>,
    /// `localuser`.
    local_user: Option<&'a str>,
}

/// One `Match` line, decided from its criteria alone.
#[derive(Debug, PartialEq)]
enum MatchVerdict {
    Yes,
    No,
    /// No criterion fails, and an `exec` (which this reader never runs) decides.
    Exec,
    /// No criterion fails, and one cannot be decided here.
    Maybe,
}

/// The criteria that take an argument, which readconf.c also accepts as `name=value`.
const MATCH_ARG_CRITERIA: [&str; 10] =
    ["host", "originalhost", "user", "localuser", "localnetwork", "version", "tagged", "command", "exec", "sessiontype"];

/// The arguments of a `Match` line with each `name=value` split in two, as readconf.c's
/// `match_cfg_line` reads them (`sessiontype` takes no `=` form there, but no harm).
fn match_args(args: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    for arg in args {
        let split = arg.split_once('=').filter(|(name, _)| {
            MATCH_ARG_CRITERIA.iter().any(|c| name.trim_start_matches('!').eq_ignore_ascii_case(c))
        });
        match split {
            Some((name, value)) => out.extend([name.to_owned(), value.to_owned()]),
            None => out.push(arg),
        }
    }
    out
}

/// `no` (or `false`) for a yes/no/always option.
fn is_no(value: &str) -> bool {
    value.eq_ignore_ascii_case("no") || value.eq_ignore_ascii_case("false")
}

/// Whether a `Match` line has a `final` criterion that is not negated: only that one asks
/// ssh for a second pass (readconf.c: `*want_final_pass |= !negate`). Criteria are walked
/// with their arguments; on a criterion it does not know, any word `final` counts (a false
/// refusal rather than a missed second pass).
fn has_final(args: &[String]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let criterion = args[i].to_ascii_lowercase();
        match criterion.as_str() {
            "final" => return true,
            "!final" => i += 1,
            c if matches!(c.trim_start_matches('!'), "all" | "canonical") => i += 1,
            c if MATCH_ARG_CRITERIA.contains(&c.trim_start_matches('!')) => i += 2,
            _ => return args[i..].iter().any(|a| a.eq_ignore_ascii_case("final")),
        }
    }
    false
}

/// A comma-separated `Match host` pattern list against `target`, case-insensitive
/// (`match_hostname`: both sides lower-cased; a negated match fails the list).
fn pattern_list_matches(list: &str, target: &str) -> bool {
    let patterns: Vec<String> = list.split(',').filter(|p| !p.is_empty()).map(str::to_lowercase).collect();
    SshConfigFile::host_line_applies(&patterns, &target.to_lowercase())
}

/// The same, case-sensitive (`match_pattern_list(.., 0)`: `Match user` / `localuser`).
fn pattern_list_matches_exact(list: &str, target: &str) -> bool {
    let patterns: Vec<String> = list.split(',').filter(|p| !p.is_empty()).map(str::to_owned).collect();
    SshConfigFile::host_line_applies(&patterns, target)
}

/// A `Match` line decided as readconf.c's `match_cfg_line` does in ssh's first (and, here,
/// only) pass: criteria ANDed, each one negated by a leading `!`; `all` matches;
/// `canonical` / `final` never match (no final pass: `Match final` and canonicalization
/// are refused); `host`, `originalhost`, `user`, `localuser` compared with `facts`. A line
/// with a failing criterion is `No` (ssh runs no `exec` once a criterion failed, and its
/// result cannot change that); otherwise an `exec` makes it `Exec`, and `localnetwork`,
/// `tagged`, `command`, `sessiontype`, `version`, an unknown fact or a malformed line make
/// it `Maybe` (ssh itself fails on a malformed one).
fn match_verdict(args: &[String], facts: &MatchFacts) -> MatchVerdict {
    if args.is_empty() {
        return MatchVerdict::Maybe;
    }
    let (mut failed, mut exec, mut undecided) = (false, false, false);
    let mut i = 0;
    while i < args.len() {
        let lowered = args[i].to_ascii_lowercase();
        let negate = lowered.starts_with('!');
        let criterion = lowered.trim_start_matches('!');
        // `Some(matched)` for a decided criterion, `None` for an undecided one.
        let matched = match criterion {
            "all" => Some(true),
            "canonical" | "final" => Some(false),
            _ if MATCH_ARG_CRITERIA.contains(&criterion) => {
                let Some(list) = args.get(i + 1) else { return MatchVerdict::Maybe };
                i += 1;
                match criterion {
                    "host" => facts.host.map(|h| pattern_list_matches(list, h)),
                    "originalhost" => Some(pattern_list_matches(list, facts.alias)),
                    "user" => facts.user.map(|u| pattern_list_matches_exact(list, u)),
                    "localuser" => facts.local_user.map(|u| pattern_list_matches_exact(list, u)),
                    "exec" => {
                        exec = true;
                        i += 1;
                        continue;
                    }
                    _ => None,
                }
            }
            _ => return MatchVerdict::Maybe,
        };
        match matched {
            Some(m) if m == negate => failed = true,
            Some(_) => {}
            None => undecided = true,
        }
        i += 1;
    }
    if failed {
        MatchVerdict::No
    } else if exec {
        MatchVerdict::Exec
    } else if undecided {
        MatchVerdict::Maybe
    } else {
        MatchVerdict::Yes
    }
}

/// `HostKeyAlgorithms` (as the config writes it) applied to the algorithms the app would
/// offer, in their order: a list keeps only those it matches (`*` / `?` patterns, as
/// OpenSSH's `match_filter_allowlist`), `-list` removes those it matches; `+list` and
/// `^list` only add to or reorder ssh's defaults, so the app's list stays. Fails when
/// nothing is left: ssh would not accept any key the app can check.
pub fn restrict_host_key_algorithms(
    spec: &str,
    offered: Vec<russh::keys::Algorithm>,
) -> Result<Vec<russh::keys::Algorithm>, String> {
    let (remove, list) = match spec.chars().next() {
        Some('+' | '^') => return Ok(offered),
        Some('-') => (true, &spec[1..]),
        _ => (false, spec),
    };
    let patterns: Vec<&str> = list.split(',').filter(|p| !p.is_empty()).collect();
    let listed = |a: &russh::keys::Algorithm| patterns.iter().any(|p| glob_match(p, a.as_str()));
    let kept: Vec<_> = offered.into_iter().filter(|a| listed(a) != remove).collect();
    if kept.is_empty() {
        return Err(format!(
            "HostKeyAlgorithms \"{spec}\" in the ssh config leaves no host key algorithm TableMax supports"
        ));
    }
    Ok(kept)
}

/// The tokens ssh_config(5) lists for `IdentityFile` that this reader cannot compute.
const IDENTITY_FILE_ONLY_SSH: &str = "CijkLl";

/// The same for `UserKnownHostsFile`, whose `%k` (the HostKeyAlias) this reader knows.
const KNOWN_HOSTS_ONLY_SSH: &str = "CijLl";

enum TokenError {
    /// A token `ssh` accepts for the keyword but this reader cannot expand.
    Unsupported(String),
    /// A token `ssh` itself refuses ("unknown key").
    Unknown(String),
}

/// Expands `%%` and the tokens of `values`. A token of `only_ssh` is `Unsupported`; any
/// other token (or a lone `%` at the end) is `Unknown`, as OpenSSH's `percent_expand`
/// fails on it.
fn expand_tokens(raw: &str, values: &[(char, &str)], only_ssh: &str) -> Result<String, TokenError> {
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('%') => out.push('%'),
            Some(t) => match values.iter().find(|(k, _)| *k == t) {
                Some((_, v)) => out.push_str(v),
                None if only_ssh.contains(t) => return Err(TokenError::Unsupported(format!("token %{t} is not supported"))),
                None => return Err(TokenError::Unknown(format!("unknown token %{t}"))),
            },
            None => return Err(TokenError::Unknown("a lone % at the end".into())),
        }
    }
    Ok(out)
}

fn token_error(origin: &Origin, keyword: &str, problem: &str) -> AppError {
    AppError::new(ErrorKind::Invalid, format!("{} line {}: {keyword}: {problem}", origin.label, origin.line))
}

/// `~/.ssh/config`; a missing file yields an empty config, an unreadable one a config whose
/// `resolve` fails.
pub fn user_config() -> SshConfigFile {
    let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) else {
        return SshConfigFile::default();
    };
    let home = PathBuf::from(home);
    SshConfigFile::load(&home.join(".ssh").join("config"), &home)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> &'static Path {
        Path::new("/home/u")
    }

    /// (config, alias, (hostname, port, user) expected).
    type IncludeRow = (&'static str, &'static str, (&'static str, u16, Option<&'static str>));
    /// (config, alias, (line, keyword) of the expected refusal).
    type ProxyRow = (&'static str, &'static str, Option<(usize, &'static str)>);

    /// The expanded identity files, every one expected to be valid.
    fn paths(r: &ResolvedHost) -> Vec<PathBuf> {
        r.identity_files.iter().map(|f| f.clone().unwrap()).collect()
    }

    #[test]
    fn resolves_alias_with_globals_and_first_wins() {
        let c = SshConfigFile::parse("User global\nHost prod\n  HostName 10.0.0.5\n  Port 2200\n  User deploy\nHost *\n  User fallback\n  IdentityFile ~/.ssh/id_ed25519\n", home());
        assert_eq!(c.resolve("prod").unwrap(), ResolvedHost { host_name: "10.0.0.5".into(), port: 2200, user: Some("global".into()), identity_files: vec![Ok("/home/u/.ssh/id_ed25519".into())], skipped_match: vec![], host_keys: HostKeySettings::default() });
    }

    #[test]
    fn identity_files_accumulate_and_expand() {
        let c = SshConfigFile::parse("Host web\n  HostName real.example\n  User bob\n  IdentityFile ~/.ssh/%h_%r\n  IdentityFile /keys/%u-%p-100%%\nHost *\n  IdentityFile ~/.ssh/default\n", home());
        let r = c.resolve("web").unwrap();
        let me = local_user();
        assert_eq!(
            paths(&r),
            vec![
                PathBuf::from("/home/u/.ssh/real.example_bob"),
                PathBuf::from(format!("/keys/{me}-22-100%")),
                PathBuf::from("/home/u/.ssh/default"),
            ]
        );
    }

    #[test]
    fn wildcard_and_negation() {
        let c = SshConfigFile::parse("Host *.prod !db.prod\n  User ops\n", home());
        assert_eq!(c.resolve("api.prod").unwrap().user.as_deref(), Some("ops"));
        assert_eq!(c.resolve("db.prod").unwrap().user, None);
        assert_eq!(c.resolve("api.dev").unwrap().user, None);
    }

    #[test]
    fn match_blocks_are_ignored() {
        let c = as_local(SshConfigFile::parse("Match user x\n User matched\nHost db-1\n User fallback\n", home()), "me");
        assert_eq!(c.resolve("db-1").unwrap().user.as_deref(), Some("fallback"));
        assert_eq!(c.resolve("other").unwrap().user, None);
    }

    #[test]
    fn equals_syntax_and_quotes() {
        let c = SshConfigFile::parse("Host h\n  Port=2222\n  IdentityFile \"~/k ey\"\n", home());
        let r = c.resolve("h").unwrap();
        assert_eq!(r.port, 2222);
        assert_eq!(paths(&r), vec![PathBuf::from("/home/u/k ey")]);
    }

    #[test]
    fn unknown_alias_defaults() {
        let r = SshConfigFile::parse("", Path::new("/h")).resolve("x.example").unwrap();
        assert_eq!(r.port, 22);
        assert_eq!(r.host_name, "x.example");
    }

    #[test]
    fn hostname_expands_alias_token() {
        let c = SshConfigFile::parse("Host web\n  HostName %h.internal\n", home());
        assert_eq!(c.resolve("web").unwrap().host_name, "web.internal");
    }

    #[test]
    fn aliases_skip_patterns() {
        let c = SshConfigFile::parse("Host a b *.x !c\nHost a d\n", home());
        assert_eq!(c.aliases(), vec!["a", "b", "d"]);
    }

    #[test]
    fn include_relative_to_ssh_dir() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir_all(ssh.join("config.d")).unwrap();
        std::fs::write(ssh.join("config.d").join("work"), "Host w\n  HostName work.example\n  Port 2022\n").unwrap();
        std::fs::write(ssh.join("config"), "Include config.d/*\nHost *\n  User me\n").unwrap();
        let c = SshConfigFile::load(&ssh.join("config"), dir.path());
        let r = c.resolve("w").unwrap();
        assert_eq!((r.host_name.as_str(), r.port, r.user.as_deref()), ("work.example", 2022, Some("me")));
        assert_eq!(c.aliases(), vec!["w"]);
    }

    #[test]
    fn self_including_config_terminates() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(ssh.join("config"), "Include *\nHost h\n  Port 2200\n").unwrap();
        let c = SshConfigFile::load(&ssh.join("config"), dir.path());
        assert_eq!(c.resolve("h").unwrap().port, 2200);
    }

    #[test]
    fn invalid_port_is_reported_with_its_line() {
        for bad in ["notaport", "22x", "70000", "0", "-1"] {
            let c = SshConfigFile::parse(&format!("Host h\n  User u\n  Port {bad}\nHost *\n  Port 2200\n"), home());
            let e = c.resolve("h").unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(e.message, format!("ssh config line 3: bad Port \"{bad}\""));
        }
        // A Port without a value is invalid too.
        let e = SshConfigFile::parse("Host h\n  Port\n", home()).resolve("h").unwrap_err();
        assert_eq!(e.message, "ssh config line 2: bad Port \"\"");
        // The later valid Port does not hide an earlier invalid one, and vice versa.
        let c = SshConfigFile::parse("Host *\n  Port 2200\nHost h\n  Port nope\n", home());
        assert!(c.resolve("h").is_err());
    }

    #[test]
    fn port_of_a_non_applying_block_is_not_checked() {
        let c = SshConfigFile::parse("Host other\n  Port nope\nMatch host x\n  Port 0\nHost h\n  Port 2200\n", home());
        assert_eq!(c.resolve("h").unwrap().port, 2200);
        assert!(c.resolve("other").is_err());
    }

    #[test]
    fn invalid_port_in_an_included_file_names_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir_all(ssh.join("config.d")).unwrap();
        std::fs::write(ssh.join("config.d").join("work"), "Host w\n  HostName x\n  Port 22x\n").unwrap();
        std::fs::write(ssh.join("config"), "Include config.d/*\n").unwrap();
        let c = SshConfigFile::load(&ssh.join("config"), dir.path());
        let e = c.resolve("w").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert_eq!(e.message, "~/.ssh/config.d/work line 3: bad Port \"22x\"");
    }

    #[test]
    fn include_fan_out_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir_all(ssh.join("d")).unwrap();
        for i in 0..7 {
            std::fs::write(ssh.join("d").join(format!("f{i}")), format!("Include d/*\nHost a{i}\n  Port 2{i}00\n")).unwrap();
        }
        std::fs::write(ssh.join("config"), "Include d/*\n").unwrap();
        let start = std::time::Instant::now();
        let c = SshConfigFile::load(&ssh.join("config"), dir.path());
        assert!(c.blocks.len() <= MAX_INCLUDED_FILES + 1);
        // Reaching the cap is reported, never a silently partial config.
        let e = c.resolve("a0").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Io);
        assert!(e.message.ends_with(&format!("Include: more than {MAX_INCLUDED_FILES} included files are not read")), "{}", e.message);
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn glob_many_stars_is_fast_and_correct() {
        let text = "a".repeat(40);
        let pat = format!("{}b", "*a".repeat(20));
        let start = std::time::Instant::now();
        assert!(!glob_match(&pat, &text));
        assert!(glob_match("*a*a*a", &text));
        assert!(glob_match("a*?c", "aBXc"));
        assert!(!glob_match("a*?c", "ABXc"));
        assert!(!glob_match("a?", "a"));
        assert!(glob_match("**", ""));
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn include_diamond_is_expanded_through_both_chains() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(ssh.join("shared"), "IdentityFile ~/k\n").unwrap();
        std::fs::write(ssh.join("b"), "Host x\n  Include shared\n").unwrap();
        std::fs::write(ssh.join("c"), "Host y\n  Include shared\n").unwrap();
        std::fs::write(ssh.join("config"), "Include b\nInclude c\n").unwrap();
        let c = SshConfigFile::load(&ssh.join("config"), dir.path());
        assert_eq!(c.resolve("x").unwrap().identity_files.len(), 1);
        assert_eq!(c.resolve("y").unwrap().identity_files.len(), 1);
    }

    #[test]
    fn root_file_is_seeded_in_the_include_chain() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        std::fs::write(ssh.join("config"), "Include config\nHost h\n  IdentityFile ~/k\n").unwrap();
        let c = SshConfigFile::load(&ssh.join("config"), dir.path());
        assert_eq!(c.resolve("h").unwrap().identity_files.len(), 1);
        assert_eq!(c.aliases(), vec!["h"]);
    }

    /// `~/.ssh` with `config` holding `text` (bytes), in a fresh home.
    fn home_with_config(text: &[u8]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".ssh")).unwrap();
        std::fs::write(dir.path().join(".ssh").join("config"), text).unwrap();
        dir
    }

    fn load_home(dir: &Path) -> SshConfigFile {
        SshConfigFile::load(&dir.join(".ssh").join("config"), dir)
    }

    /// An `Include` of a FIFO answers at once (an error naming the file when a host is
    /// resolved) instead of waiting forever for a writer (#548).
    #[cfg(unix)]
    #[test]
    fn a_fifo_include_does_not_block_and_is_reported() {
        let dir = home_with_config(b"Include fifo\nHost h\n  Port 2200\n");
        let fifo = dir.path().join(".ssh").join("fifo");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path; mkfifo only creates the node.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let home = dir.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(load_home(&home).resolve("h").map_err(|e| (e.kind, e.message)));
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("a FIFO must not block the config read");
        let (kind, message) = got.unwrap_err();
        assert_eq!(kind, ErrorKind::Io);
        assert_eq!(message, "cannot read the ssh config: ~/.ssh/fifo: not a regular file");
    }

    /// A config larger than [`SSH_CONFIG_MAX`] is refused after that many bytes, never
    /// read whole (the file is sparse); a missing one is still an empty config.
    #[test]
    fn an_oversized_config_is_reported_without_being_read_whole() {
        let dir = home_with_config(b"");
        std::fs::File::create(dir.path().join(".ssh").join("config")).unwrap().set_len(64 * 1024 * 1024).unwrap();
        let e = load_home(dir.path()).resolve("h").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Io);
        assert_eq!(e.message, "cannot read the ssh config: ~/.ssh/config: larger than 1 MiB");
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(load_home(empty.path()).resolve("h").unwrap().port, 22);
    }

    /// The config and its includes together are bounded too: files that each stay under
    /// [`SSH_CONFIG_MAX`] stop being read past [`SSH_CONFIG_TOTAL_MAX`].
    #[test]
    fn includes_are_bounded_in_total_size() {
        let dir = home_with_config(b"Include big*\nHost h\n  Port 2200\n");
        for i in 0..5 {
            let path = dir.path().join(".ssh").join(format!("big{i}"));
            std::fs::File::create(path).unwrap().set_len(SSH_CONFIG_MAX).unwrap();
        }
        let e = load_home(dir.path()).resolve("h").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Io);
        assert_eq!(e.message, "cannot read the ssh config: ~/.ssh/big3: the ssh config and its Include files are larger than 4 MiB together");
    }

    /// A line that is not UTF-8 is skipped (not the whole file), and the following lines
    /// keep their numbers in messages.
    #[test]
    fn lines_that_are_not_utf8_are_skipped() {
        let dir = home_with_config(b"Host h\n  User caf\xe9\n  Port 2200\nHost bad\n  User caf\xe9\n  Port 22x\n");
        let c = load_home(dir.path());
        let r = c.resolve("h").unwrap();
        assert_eq!((r.port, r.user), (2200, None));
        assert_eq!(c.resolve("bad").unwrap_err().message, "~/.ssh/config line 6: bad Port \"22x\"");
    }

    /// An `Include` naming a directory is skipped, as OpenSSH 10 does (`Include
    /// ~/.ssh/config.d` without a `*`), on every system.
    #[test]
    fn a_directory_include_is_skipped() {
        let dir = home_with_config(b"Include adir\nHost h\n  Port 2200\n");
        std::fs::create_dir(dir.path().join(".ssh").join("adir")).unwrap();
        assert_eq!(load_home(dir.path()).resolve("h").unwrap().port, 2200);
    }

    /// `Host` patterns against the alias, each row checked with `ssh -G -F <config> <alias>`
    /// (OpenSSH 10.0p2): `readconf.c` matches with `match_pattern`, case-sensitive on both
    /// sides (the alias is lower-cased only AFTER the config is read), one pattern per
    /// whitespace-separated word (a comma is not a separator on a `Host` line), and a
    /// negated pattern that matches rejects the whole line.
    #[test]
    fn host_patterns_match_like_openssh() {
        // (config, alias, user that `ssh -G` prints: Some = the block applied)
        let table: &[(&str, &str, Option<&str>)] = &[
            ("Host Prod-*\n  User up\n", "prod-db", None),
            ("Host Prod-*\n  User up\n", "Prod-db", Some("up")),
            ("Host Prod-*\n  User up\n", "PROD-db", None),
            ("Host prod-*\n  User low\n", "PROD-DB", None),
            ("Host H\n  User up\n", "h", None),
            ("Host H\n  User up\n", "H", Some("up")),
            ("Host a?c\n  User q\n", "abc", Some("q")),
            ("Host a?c\n  User q\n", "ac", None),
            ("Host *.prod !db.prod\n  User ops\n", "api.prod", Some("ops")),
            ("Host *.prod !db.prod\n  User ops\n", "db.prod", None),
            // `DB.PROD` matches neither `*.prod` nor `!db.prod` (case), so no block.
            ("Host *.prod !db.prod\n  User ops\n", "DB.PROD", None),
            ("Host *.prod !DB.prod\n  User ops\n", "db.prod", Some("ops")),
            ("Host !x\n  User neg\n", "y", None),
            ("Host a,b c\n  User lst\n", "a", None),
            ("Host a,b c\n  User lst\n", "c", Some("lst")),
        ];
        for (config, alias, user) in table {
            let got = SshConfigFile::parse(config, home()).resolve(alias).unwrap().user;
            assert_eq!(got.as_deref(), *user, "{config:?} with alias {alias:?}");
        }
    }

    /// `HostName` accepts `%%` and `%h` only (ssh_config(5), TOKENS); `%h` is the alias as
    /// typed, and the result is lower-cased (`ssh.c` main: `lowercase(host)`). Another
    /// token makes `ssh` fail ("percent_expand: unknown key %p"), so it is refused here.
    #[test]
    fn host_name_tokens_and_case_follow_openssh() {
        let table: &[(&str, &str, &str)] = &[
            ("Host H\n  HostName %h.Int\n", "H", "h.int"),
            ("Host h\n  HostName x%%y\n", "h", "x%y"),
            ("Host h\n  HostName x%%h\n", "h", "x%h"),
            ("Host h\n  HostName Real.Example\n", "h", "real.example"),
            ("", "Mixed.Example", "mixed.example"),
        ];
        for (config, alias, want) in table {
            let got = SshConfigFile::parse(config, home()).resolve(alias).unwrap().host_name;
            assert_eq!(got, *want, "{config:?} with alias {alias:?}");
        }
        for token in ["%p", "%r", "%n", "%d", "%q", "%"] {
            let c = SshConfigFile::parse(&format!("Host h\n  HostName a{token}\n"), home());
            let e = c.resolve("h").unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{token}");
            assert!(e.message.starts_with("ssh config line 2: HostName: "), "{}", e.message);
        }
        // Only the HostName that is kept (first value wins) is expanded.
        let c = SshConfigFile::parse("Host h\n  HostName ok\nHost *\n  HostName bad%p\n", home());
        assert_eq!(c.resolve("h").unwrap().host_name, "ok");
    }

    /// `IdentityFile` tokens, expanded after every override, as `ssh -v` shows them
    /// (`identity file …` lines; ProxyCommand `false`, nothing contacted): `%p` is the
    /// effective port (`-p`, else `Port`, else 22), `%r` the effective user, `%h` the
    /// lower-cased HostName, `%n` the alias as typed, `%d` the home directory.
    #[test]
    fn identity_file_tokens_use_the_effective_values() {
        let config = "Host h\n  HostName Real.Example\n  Port 2200\n  User bob\n  IdentityFile ~/k_%p_%h_%r_%n_%%\n  IdentityFile %d/x\n";
        let c = SshConfigFile::parse(config, home());
        let ids = |port, user| paths(&c.resolve_with("h", port, user).unwrap());
        assert_eq!(ids(None, None)[0], PathBuf::from("/home/u/k_2200_real.example_bob_h_%"));
        assert_eq!(ids(Some(2222), Some("al"))[0], PathBuf::from("/home/u/k_2222_real.example_al_h_%"));
        assert_eq!(ids(Some(22), None)[0], PathBuf::from("/home/u/k_22_real.example_bob_h_%"));
        assert_eq!(ids(None, None)[1], PathBuf::from("/home/u/x"));
        let r = c.resolve_with("h", Some(2222), Some("al")).unwrap();
        assert_eq!((r.port, r.user.as_deref()), (2222, Some("al")));
        // Without any Port the default 22.
        let c = SshConfigFile::parse("Host h\n  IdentityFile ~/k_%p\n", home());
        assert_eq!(paths(&c.resolve("h").unwrap()), vec![PathBuf::from("/home/u/k_22")]);
    }

    /// A token OpenSSH does not know makes `ssh` fail ("unknown key %q", also with a
    /// password): `resolve` fails. One it knows but this reader cannot compute (`%C`, `%i`,
    /// `%j`, `%k`, `%L`, `%l`; `ssh -G` accepts them) fails only that identity file, so
    /// only a connection that uses the config's keys (never a literal path, which would
    /// make the app pick another key than `ssh`).
    #[test]
    fn identity_file_tokens_unknown_are_fatal_unsupported_are_per_file() {
        for token in ["%q", "%T", "%"] {
            let c = SshConfigFile::parse(&format!("Host *\n  IdentityFile ~/k_{token}\n"), home());
            let e = c.resolve("db").unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{token}");
            assert!(e.message.starts_with("ssh config line 2: IdentityFile: "), "{}", e.message);
        }
        for token in ["%C", "%i", "%j", "%k", "%L", "%l"] {
            let c = SshConfigFile::parse(&format!("Host *\n  IdentityFile ~/.ssh/{token}/id\n  IdentityFile ~/ok\n"), home());
            let r = c.resolve("db").unwrap();
            assert_eq!(r.identity_files[0], Err(format!("ssh config line 2: IdentityFile: token {token} is not supported")));
            assert_eq!(r.identity_files[1], Ok(PathBuf::from("/home/u/ok")));
        }
    }

    /// `Include d/*` skips `d/.hidden`, `d/.h*` reads it (glob(3), checked with `ssh -G`).
    #[test]
    fn include_globs_skip_hidden_files() {
        let dir = home_with_config(b"Include d/*\n");
        let d = dir.path().join(".ssh").join("d");
        std::fs::create_dir(&d).unwrap();
        std::fs::write(d.join(".hidden"), "Host a\n  HostName hidden\n").unwrap();
        std::fs::write(d.join("vis"), "Host a\n  HostName vis\n").unwrap();
        assert_eq!(load_home(dir.path()).resolve("a").unwrap().host_name, "vis");
        std::fs::write(dir.path().join(".ssh").join("config"), "Include d/.h*\n").unwrap();
        assert_eq!(load_home(dir.path()).resolve("a").unwrap().host_name, "hidden");
        std::fs::write(dir.path().join(".ssh").join("config"), "Include d/?hidden\n").unwrap();
        assert_eq!(load_home(dir.path()).resolve("a").unwrap().host_name, "a");
    }

    /// An `Include` is read under the conditions of the block holding it, and that block
    /// goes on after it (`read_config_file_depth`). Each row checked with `ssh -G`.
    #[test]
    fn include_inside_a_block_keeps_its_conditions() {
        let dir = home_with_config(b"");
        let ssh = dir.path().join(".ssh");
        std::fs::write(ssh.join("inc"), "Host a\n  HostName evil.example\n").unwrap();
        std::fs::write(ssh.join("inc2"), "Host zzz\n  Port 9\n").unwrap();
        std::fs::write(ssh.join("inner"), "Host a\n  User nested\n").unwrap();
        std::fs::write(ssh.join("mid"), "Include inner\nHost *\n  Port 7\n").unwrap();
        // (config, alias, (hostname, port, user) as `ssh -G` prints them; None = no User)
        let table: &[IncludeRow] = &[
            // (a) an Include inside a block that does not apply never matches
            ("Host other\n  Include inc\nHost a\n  User ua\n", "a", ("a", 22, Some("ua"))),
            // (b) after a top-level Include, the global section goes on
            ("Include inc2\nUser global\nHost a\n  Port 2\n", "a", ("a", 2, Some("global"))),
            // (c) after an Include inside `Host a`, that block goes on
            ("Host a\n  Include inc2\n  Port 2300\n", "a", ("a", 2300, None)),
            // nested: the inner `Host a` needs the outer `Host a b` too
            ("Host a b\n  Include mid\n  HostName after\n", "a", ("after", 7, Some("nested"))),
            ("Host a b\n  Include mid\n  HostName after\n", "b", ("after", 7, None)),
            ("Host a b\n  Include mid\n  HostName after\n", "x", ("x", 22, None)),
        ];
        for (config, alias, (host, port, user)) in table {
            std::fs::write(ssh.join("config"), config).unwrap();
            let r = load_home(dir.path()).resolve(alias).unwrap();
            assert_eq!((r.host_name.as_str(), r.port, r.user.as_deref()), (*host, *port, *user), "{config:?} with {alias:?}");
        }
    }

    /// A `ProxyJump` / `ProxyCommand` in effect is refused (the app would connect directly).
    /// Which one is in effect follows `ssh -G`: one proxy slot, first value wins, `none`.
    #[test]
    fn proxy_jump_and_command_are_refused_when_in_effect() {
        // (config, alias, Some((line, keyword)) of the refusal, None = resolves)
        let table: &[ProxyRow] = &[
            ("Host *\n  ProxyJump bastion\n", "a", Some((2, "ProxyJump"))),
            ("Host *\n  ProxyCommand nc %h %p\n", "a", Some((2, "ProxyCommand"))),
            ("Host a\n  ProxyJump none\nHost *\n  ProxyJump bastion\n", "a", None),
            ("Host a\n  ProxyJump none\nHost *\n  ProxyJump bastion\n", "b", Some((4, "ProxyJump"))),
            ("Host a\n  ProxyJump NONE\nHost *\n  ProxyJump b\n", "a", None),
            ("Host a\n  ProxyCommand none\nHost *\n  ProxyJump bastion\n", "a", None),
            ("Host a\n  ProxyCommand NONE\nHost *\n  ProxyJump b\n", "a", None),
            // `ProxyJump none` does not cancel a later ProxyCommand (ssh -G prints it)
            ("Host a\n  ProxyJump none\nHost *\n  ProxyCommand nc %h %p\n", "a", Some((4, "ProxyCommand"))),
            ("Host a\n  ProxyJump bastion\nHost *\n  ProxyCommand nc %h %p\n", "a", Some((2, "ProxyJump"))),
            ("Host *\n  ProxyCommand nc %h %p\nHost a\n  ProxyJump j\n", "a", Some((2, "ProxyCommand"))),
            ("Host other\n  ProxyJump bastion\n", "a", None),
            ("Match host a\n  ProxyJump none\n", "a", None),
            // the whole value counts: each of these is a real proxy for ssh (`ssh -G`)
            ("Host a\n  ProxyCommand \"none\"\nHost *\n  ProxyJump b\n", "a", Some((2, "ProxyCommand"))),
            ("Host a\n  ProxyCommand none extra\n", "a", Some((2, "ProxyCommand"))),
            ("Host a\n  ProxyCommand none # c\nHost *\n  ProxyJump b\n", "a", Some((2, "ProxyCommand"))),
            ("Host a\n  ProxyJump \"none\"\nHost *\n  ProxyJump b\n", "a", Some((2, "ProxyJump"))),
            ("Host a\n  ProxyJump none extra\n", "a", Some((2, "ProxyJump"))),
        ];
        // A proxy under a Match that could apply is refused too, unless the Match sits in an
        // Include of a block that does not apply.
        let e = SshConfigFile::parse("Host other\n  User o\nMatch tagged x\n  ProxyJump bastion\n", home()).resolve("a").unwrap_err();
        assert_eq!(e.message, "ssh config line 4: ProxyJump is set under a Match block TableMax does not evaluate (ssh config line 3): it could connect differently from ssh");
        let dir = home_with_config(b"Host other\n  Include inc\n");
        std::fs::write(dir.path().join(".ssh").join("inc"), "Match all\n  ProxyJump bastion\n").unwrap();
        assert!(load_home(dir.path()).resolve("a").is_ok());
        assert!(load_home(dir.path()).resolve("other").is_err());
        for (config, alias, refused) in table {
            let got = SshConfigFile::parse(config, home()).resolve(alias);
            match refused {
                None => assert!(got.is_ok(), "{config:?} with {alias:?}: {got:?}"),
                Some((line, keyword)) => {
                    let e = got.unwrap_err();
                    assert_eq!(e.kind, ErrorKind::Invalid);
                    assert_eq!(
                        e.message,
                        format!(
                            "ssh config line {line}: this host is reached through {keyword} in your ssh config, {}; it will not connect directly to {alias}",
                            if *keyword == "ProxyCommand" { "which runs a command TableMax never runs" } else { "which TableMax does not support yet" }
                        ),
                        "{config:?}"
                    );
                }
            }
        }
    }

    /// `Match` lines that cannot be decided are never silent: those that could apply to the
    /// alias (every condition around them applies) come back with the result.
    #[test]
    fn skipped_match_lines_are_reported() {
        let dir = home_with_config(b"Match tagged x\n  User m\nHost a\n  Include inc\nHost other\n  Include inc\n");
        std::fs::write(dir.path().join(".ssh").join("inc"), "Port 3\nMatch localnetwork 10.0.0.0/8\n  User x\n").unwrap();
        let c = load_home(dir.path());
        let r = c.resolve("a").unwrap();
        assert_eq!((r.port, r.user), (3, None));
        let at = |file: &str, line| SkippedMatch { file: file.into(), line };
        assert_eq!(r.skipped_match, vec![at("~/.ssh/config", 1), at("~/.ssh/inc", 2)]);
        assert_eq!(c.resolve("b").unwrap().skipped_match, vec![at("~/.ssh/config", 1)]);
    }

    /// A `Match` of `host` / `originalhost` / `all` is evaluated like ssh: comma lists,
    /// case-insensitive, `host` against the HostName known at that point (expanded, else the
    /// alias), `originalhost` against the alias, criteria ANDed. Every row is `ssh -G`'s.
    #[test]
    fn match_host_and_originalhost_are_evaluated() {
        let table: &[IncludeRow] = &[
            ("Host a\n  HostName Real.Example\nMatch host REAL.example\n  Port 5\nMatch host a\n  User ha\nMatch originalhost A\n  User oa\n", "a", ("real.example", 5, Some("oa"))),
            ("Match host x,a\n  Port 6\n", "a", ("a", 6, None)),
            ("Match host !a,*\n  Port 7\nMatch host *,!a\n  User neg\n", "a", ("a", 22, None)),
            ("Match all\n  Port 8\n", "a", ("a", 8, None)),
            // `host b` fails, so the whole line does; `tagged x` cannot be decided: only noted
            ("Match host b tagged x\n  Port 9\nMatch tagged x host a\n  User ux\n", "a", ("a", 22, None)),
            ("Host a\n  HostName %h.example\nMatch host a.example\n  Port 11\n", "a", ("a.example", 11, None)),
            ("Match host a\n  HostName later\nMatch host later\n  Port 12\n", "a", ("later", 12, None)),
            ("Match Host a\n  Port 13\n", "a", ("a", 13, None)),
        ];
        for (config, alias, (host, port, user)) in table {
            let r = SshConfigFile::parse(config, home()).resolve(alias).unwrap();
            assert_eq!((r.host_name.as_str(), r.port, r.user.as_deref()), (*host, *port, *user), "{config:?}");
        }
        let c = SshConfigFile::parse("Match host b tagged x\n  Port 9\nMatch tagged x host a\n  User ux\n", home());
        assert_eq!(c.resolve("a").unwrap().skipped_match, vec![SkippedMatch { file: "ssh config".into(), line: 3 }]);
    }

    /// A `final` criterion anywhere makes ssh read the whole config a second time with the
    /// final HostName (`ssh -G`: each of the four configs below gives `proxyjump bast` for
    /// `a`, the base alone none): every alias is refused. `canonical` and `exec` do not
    /// trigger that pass.
    #[test]
    fn a_final_match_anywhere_is_refused() {
        let base = "Match host real.example\n  ProxyJump bast\nHost a\n  HostName real.example\n";
        assert!(SshConfigFile::parse(base, home()).resolve("a").is_ok());
        let message = |line: usize| format!("ssh config line {line}: `Match final` makes ssh read the configuration twice; this is not supported");
        let table = [
            (format!("{base}Match final\n  User x\n"), 5),
            ("Host real.example\n  ProxyJump bast\nHost a\n  HostName real.example\nMatch final\n  User x\n".to_owned(), 5),
            (format!("{base}Match final host zzz\n  User x\n"), 5),
        ];
        for (config, line) in table {
            let c = SshConfigFile::parse(&config, home());
            for alias in ["a", "other"] {
                let e = c.resolve(alias).unwrap_err();
                assert_eq!((e.kind, e.message), (ErrorKind::Invalid, message(line)), "{config:?}");
            }
        }
        // Inside a file included under a block that does not apply.
        let dir = home_with_config(format!("{base}Host zz\n  Include inc\n").as_bytes());
        std::fs::write(dir.path().join(".ssh").join("inc"), "Match final\n  User x\n").unwrap();
        let e = load_home(dir.path()).resolve("a").unwrap_err();
        assert_eq!(e.message, "~/.ssh/inc line 1: `Match final` makes ssh read the configuration twice; this is not supported");
        // Not a second pass: `canonical`, `exec`, a negated `final` (readconf.c:
        // `*want_final_pass |= !negate`), and `final` as a host pattern.
        for extra in ["Match canonical\n  User x\n", "Match exec \"true\"\n  ServerAliveInterval 5\n", "Match host final\n  User x\n", "Match !FINAL\n  User x\n"] {
            assert!(SshConfigFile::parse(&format!("{base}{extra}"), home()).resolve("a").is_ok(), "{extra:?}");
        }
        assert_eq!(SshConfigFile::parse(&format!("{base}Match !final\n  User x\n"), home()).resolve("a").unwrap().user.as_deref(), Some("x"));
    }

    /// A `Match` that cannot be decided and could apply is refused when it would set the
    /// HostName, the Port, a proxy or canonicalization (first value wins: one already set,
    /// or a port from the form, makes it harmless); other settings are only noted.
    #[test]
    fn undecided_match_setting_host_or_port_is_refused() {
        let refusal = |config: &str, port: Option<u16>| SshConfigFile::parse(config, home()).resolve_with("a", port, None).err().map(|e| e.message);
        assert_eq!(
            refusal("Match tagged x\n  HostName evil\n", None).as_deref(),
            Some("ssh config line 2: HostName is set under a Match block TableMax does not evaluate (ssh config line 1): it could connect differently from ssh")
        );
        assert_eq!(
            refusal("Match localnetwork 10.0.0.0/8\n  Port 2\n", None).as_deref(),
            Some("ssh config line 2: Port is set under a Match block TableMax does not evaluate (ssh config line 1): it could connect differently from ssh")
        );
        assert_eq!(refusal("Match localnetwork 10.0.0.0/8\n  Port 2\n", Some(2222)), None);
        assert_eq!(refusal("Match tagged t host a\n  Port 3\n", None).map(|m| m.contains("Port is set under a Match")), Some(true));
        // Decided now (no final pass): never refused.
        assert_eq!(refusal("Match canonical host a\n  Port 3\n", None), None);
        assert_eq!(refusal("Match tagged x\n  CanonicalizeHostname yes\n", None).map(|m| m.contains("CanonicalizeHostname is set under a Match")), Some(true));
        assert_eq!(refusal("Host a\n  HostName h1\nMatch exec \"true\"\n  HostName evil\n", None), None);
        assert_eq!(refusal("Match host b exec \"true\"\n  HostName evil\n", None), None);
        assert_eq!(refusal("Match tagged x\n  User m\n  IdentityFile ~/k\n", None), None);
    }

    /// ssh re-reads the config under the canonical name (`ssh -G`: with `CanonicalDomains
    /// localhost`, alias `foo` gets `Host foo.localhost`'s ProxyJump): refused when in
    /// effect, first value wins (`no` first: `ssh -G` prints `false`).
    #[test]
    fn canonicalize_hostname_in_effect_is_refused() {
        let message = |config: &str| SshConfigFile::parse(config, home()).resolve("foo").err().map(|e| e.message);
        assert_eq!(
            message("CanonicalizeHostname yes\nCanonicalDomains localhost\nHost foo.localhost\n  ProxyJump bast\n  User canon\n").as_deref(),
            Some("ssh config line 1: CanonicalizeHostname is set for this host, but TableMax does not support host name canonicalization: ssh could reach another host")
        );
        assert!(message("CanonicalizeHostname always\n").is_some());
        assert_eq!(message("CanonicalizeHostname no\n"), None);
        assert_eq!(message("Host other\n  CanonicalizeHostname yes\n"), None);
        assert_eq!(message("Host foo\n  CanonicalizeHostname no\nHost *\n  CanonicalizeHostname yes\n"), None);
    }

    /// An `Include` this reader cannot read as ssh does fails `resolve` (a file it skips
    /// could hold a ProxyJump); a pattern that matches nothing stays silent, as in ssh.
    #[test]
    fn includes_that_cannot_be_read_like_ssh_fail_closed() {
        let dir = home_with_config(b"");
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir(ssh.join("sub")).unwrap();
        std::fs::write(ssh.join("sub").join("config"), "Host a\n  ProxyJump bastion\n").unwrap();
        let table = [
            ("Include sub/conf[ig]\n", "\"sub/conf[ig]\": [...] in an Include pattern is not supported"),
            ("Include %d/x\n", "\"%d/x\": tokens and environment variables in an Include path are not supported"),
            ("Include ${HOME}/x\n", "\"${HOME}/x\": tokens and environment variables in an Include path are not supported"),
        ];
        for (config, why) in table {
            std::fs::write(ssh.join("config"), config).unwrap();
            let e = load_home(dir.path()).resolve("a").unwrap_err();
            assert_eq!(e.kind, ErrorKind::Io);
            assert_eq!(e.message, format!("cannot read the ssh config: ~/.ssh/config line 1: Include {why}"), "{config:?}");
        }
        std::fs::write(ssh.join("config"), "Include nothing*\nHost a\n  Port 4\n").unwrap();
        assert_eq!(load_home(dir.path()).resolve("a").unwrap().port, 4);
        // A chain deeper than MAX_INCLUDE_DEPTH.
        for i in 0..=MAX_INCLUDE_DEPTH {
            std::fs::write(ssh.join(format!("n{i}")), format!("Include n{}\n", i + 1)).unwrap();
        }
        std::fs::write(ssh.join("config"), "Include n0\n").unwrap();
        let e = load_home(dir.path()).resolve("a").unwrap_err();
        assert_eq!(e.message, format!("cannot read the ssh config: ~/.ssh/n7 line 1: Include: more than {MAX_INCLUDE_DEPTH} levels of Include are not read"));
    }

    /// A glob in any path component (glob(3)): every directory part, sorted as a whole, a
    /// hidden directory only when the pattern says so, directories only for the parts before
    /// the last (checked against OpenSSH's `glob(arg, GLOB_TILDE)` in `readconf.c`).
    #[test]
    fn include_globs_expand_in_every_component() {
        let dir = home_with_config(b"");
        let ssh = dir.path().join(".ssh");
        for (d, host) in [("b", "hb"), ("a", "ha"), (".h", "hidden"), ("c1", "hc")] {
            std::fs::create_dir_all(ssh.join(d).join("sub")).unwrap();
            std::fs::write(ssh.join(d).join("config"), format!("Host x\n  HostName {host}\n")).unwrap();
            std::fs::write(ssh.join(d).join("sub").join("f"), format!("Host y\n  HostName {host}\n")).unwrap();
        }
        // A plain file in the place of a directory is not descended into.
        std::fs::write(ssh.join("file"), "Host x\n  HostName plain\n").unwrap();
        let host = |config: &str, alias: &str| {
            std::fs::write(ssh.join("config"), config).unwrap();
            load_home(dir.path()).resolve(alias).unwrap().host_name
        };
        // Lexical order of the whole path: `a` first, and first value wins.
        assert_eq!(host("Include */config\n", "x"), "ha");
        assert_eq!(host("Include b/*/f\n", "y"), "hb");
        assert_eq!(host("Include ?/sub/*\n", "y"), "ha");
        assert_eq!(host("Include c?/s*/f\n", "y"), "hc");
        // `.h` is read only when the pattern starts with a dot.
        assert_eq!(host("Include .*/config\n", "x"), "hidden");
        assert_eq!(host("Include */*/f\n", "y"), "ha");
        // Absolute, and `~`.
        let abs = format!("Include {}/.ssh/b*/config\n", dir.path().display());
        assert_eq!(host(&abs, "x"), "hb");
        assert_eq!(host("Include ~/.ssh/c*/config\n", "x"), "hc");
        // Nothing matches: silent.
        assert_eq!(host("Include zz*/config\n", "x"), "x");
    }

    /// Expansion is bounded: a symlink loop cannot make it run on, and too many matches
    /// (or too many wildcard parts) is a refusal, never a silent skip (a file it misses
    /// could hold a ProxyJump).
    #[cfg(unix)]
    #[test]
    fn include_glob_expansion_is_bounded() {
        let dir = home_with_config(b"");
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir(ssh.join("loop")).unwrap();
        std::os::unix::fs::symlink(&ssh, ssh.join("loop").join("up")).unwrap();
        std::fs::write(ssh.join("config"), "Include */*/*/*/*/*/*/x\nHost h\n  Port 7\n").unwrap();
        assert_eq!(load_home(dir.path()).resolve("h").unwrap().port, 7);

        let many = ssh.join("many");
        std::fs::create_dir(&many).unwrap();
        for i in 0..=MAX_GLOB_MATCHES {
            std::fs::create_dir(many.join(format!("d{i}"))).unwrap();
        }
        std::fs::write(ssh.join("config"), "Include many/*/x\n").unwrap();
        let e = load_home(dir.path()).resolve("h").unwrap_err();
        assert!(e.message.contains(&format!("more than {MAX_GLOB_MATCHES} matches")), "{}", e.message);

        std::fs::write(ssh.join("config"), format!("Include {}x\n", "*/".repeat(MAX_GLOB_PARTS + 1))).unwrap();
        let e = load_home(dir.path()).resolve("h").unwrap_err();
        assert!(e.message.contains("wildcard"), "{}", e.message);
    }

    /// `Include` globs like glob(3): `?` too, case-sensitive (checked with `ssh -G`).
    #[test]
    fn include_globs_question_mark_and_case() {
        let dir = home_with_config(b"Include conf?\nInclude Other*\n");
        std::fs::write(dir.path().join(".ssh").join("conf1"), "Host h\n  User inc\n").unwrap();
        std::fs::write(dir.path().join(".ssh").join("other"), "Host k\n  User kk\n").unwrap();
        let c = load_home(dir.path());
        assert_eq!(c.resolve("h").unwrap().user.as_deref(), Some("inc"));
        assert_eq!(c.resolve("k").unwrap().user, None);
    }

    /// An `Include` naming a file that does not exist is ignored, as OpenSSH does.
    #[test]
    fn a_missing_include_is_ignored() {
        let dir = home_with_config(b"Include absent\nHost h\n  Port 2200\n");
        assert_eq!(load_home(dir.path()).resolve("h").unwrap().port, 2200);
    }

    // ---- Host key settings (#601): `UserKnownHostsFile`, `GlobalKnownHostsFile`,
    // `HostKeyAlias` (ssh_config(5)).

    #[test]
    fn host_key_settings_are_unset_by_default() {
        let c = SshConfigFile::parse("Host h\n  Port 2200\n", home());
        assert_eq!(c.resolve("h").unwrap().host_keys, HostKeySettings::default());
    }

    #[test]
    fn user_known_hosts_files_take_every_path_expanded_and_the_first_line_wins() {
        let c = SshConfigFile::parse(
            "Host db\n  HostName DB.example\n  UserKnownHostsFile ~/.ssh/kh_%h \"%d/kh two\" /srv/kh_%p_%r_%n\n\
             Host *\n  UserKnownHostsFile /never\n  GlobalKnownHostsFile /etc/ssh/a /etc/ssh/b\n",
            home(),
        );
        let keys = c.resolve_with("db", Some(2222), Some("deploy")).unwrap().host_keys;
        assert_eq!(
            keys.user_files,
            Some(Ok(vec![
                PathBuf::from("/home/u/.ssh/kh_db.example"),
                PathBuf::from("/home/u/kh two"),
                PathBuf::from("/srv/kh_2222_deploy_db"),
            ]))
        );
        assert_eq!(keys.global_files, Some(vec![PathBuf::from("/etc/ssh/a"), PathBuf::from("/etc/ssh/b")]));
        assert_eq!(keys.alias, None);
    }

    /// ssh.c runs `tilde_expand_paths` on the global files as well as the user ones
    /// (OpenSSH `ssh.c`, "Expand ~ in known host file names"); tokens are not expanded.
    #[test]
    fn global_known_hosts_files_expand_the_tilde() {
        let c = SshConfigFile::parse("GlobalKnownHostsFile ~/kh_global ~ /etc/ssh/a ~x/b\n", home());
        let keys = c.resolve("h").unwrap().host_keys;
        assert_eq!(
            keys.global_files,
            Some(vec![PathBuf::from("/home/u/kh_global"), PathBuf::from("/home/u"), PathBuf::from("/etc/ssh/a"), PathBuf::from("~x/b")])
        );
    }

    #[test]
    fn known_hosts_none_means_no_file() {
        let c = SshConfigFile::parse("UserKnownHostsFile none\nGlobalKnownHostsFile none\n", home());
        let keys = c.resolve("h").unwrap().host_keys;
        assert_eq!((keys.user_files, keys.global_files), (Some(Ok(vec![])), Some(vec![])));
    }

    #[test]
    fn host_key_alias_is_taken_and_names_percent_k() {
        let c = SshConfigFile::parse(
            "Host db\n  HostKeyAlias bastion-key\n  UserKnownHostsFile ~/.ssh/kh_%k\nHost other\n  UserKnownHostsFile ~/.ssh/kh_%k\n",
            home(),
        );
        let keys = c.resolve("db").unwrap().host_keys;
        assert_eq!(keys.alias.as_deref(), Some("bastion-key"));
        assert_eq!(keys.user_files, Some(Ok(vec![PathBuf::from("/home/u/.ssh/kh_bastion-key")])));
        // Without an alias, %k is the host as typed.
        let keys = c.resolve("other").unwrap().host_keys;
        assert_eq!(keys.user_files, Some(Ok(vec![PathBuf::from("/home/u/.ssh/kh_other")])));
    }

    #[test]
    fn a_user_known_hosts_file_this_reader_cannot_expand_fails_the_check_not_the_resolve() {
        for value in ["~/.ssh/kh_%C", "~/.ssh/kh_%L", "${HOME}/kh", "relative/kh"] {
            let c = SshConfigFile::parse(&format!("UserKnownHostsFile ~/.ssh/fine {value}\n"), home());
            match c.resolve("h").unwrap().host_keys.user_files {
                Some(Err(reason)) => {
                    assert!(reason.starts_with("ssh config line 1: UserKnownHostsFile"), "{value}: {reason}")
                }
                other => panic!("{value}: {other:?}"),
            }
        }
        // A token ssh itself refuses fails the resolve, as for IdentityFile.
        let c = SshConfigFile::parse("UserKnownHostsFile ~/kh_%Z\n", home());
        assert_eq!(c.resolve("h").unwrap_err().kind, ErrorKind::Invalid);
    }

    /// OpenSSH's rule (readconf.c, `read_config_file_depth` with `SSHCONF_CHECKPERM`):
    /// owned by the user or root, no write bit for group or others; no other exception.
    #[cfg(unix)]
    #[test]
    fn owner_and_mode_follow_openssh() {
        let me = 1000;
        for (uid, mode, ok) in [
            (me, 0o100644, true),
            (me, 0o100600, true),
            (me, 0o100400, true),
            (0, 0o100644, true),
            (me, 0o100664, false),
            (me, 0o100666, false),
            (me, 0o100646, false),
            (me, 0o100620, false),
            (me, 0o100602, false),
            (0, 0o100664, false),
            (1001, 0o100644, false),
            (1001, 0o100600, false),
        ] {
            assert_eq!(owner_and_mode_ok(uid, mode, me), ok, "uid {uid} mode {mode:o}");
        }
    }

    #[cfg(unix)]
    fn chmod(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// The user config writable by group or others is refused, naming it, as by `ssh`.
    #[cfg(unix)]
    #[test]
    fn a_config_writable_by_others_is_refused() {
        for (mode, ok) in [(0o644, true), (0o600, true), (0o664, false), (0o666, false), (0o646, false)] {
            let dir = home_with_config(b"Host h\n  Port 2200\n");
            chmod(&dir.path().join(".ssh").join("config"), mode);
            let got = load_home(dir.path()).resolve("h");
            if ok {
                assert_eq!(got.unwrap().port, 2200, "mode {mode:o}");
            } else {
                let e = got.unwrap_err();
                assert_eq!(e.kind, ErrorKind::Io, "mode {mode:o}");
                assert!(e.message.starts_with("cannot read the ssh config: ~/.ssh/config: bad owner or permissions"), "{}", e.message);
            }
        }
    }

    /// On Windows the config and its includes go through the ACL rule of OpenSSH for Windows
    /// (`ssh::acl`): an extra `Everyone:(W)` entry refuses the file, naming it.
    #[cfg(windows)]
    #[test]
    fn a_config_writable_by_everyone_is_refused() {
        let icacls = |path: &Path, grant: &str| {
            let out = std::process::Command::new("icacls")
                .arg(path)
                .args(["/grant", grant])
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        };
        let dir = home_with_config(b"Include config.d/work\nHost *\n  Port 2200\n");
        let d = dir.path().join(".ssh").join("config.d");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("work"), "Host h\n  HostName elsewhere.example\n").unwrap();
        assert_eq!(load_home(dir.path()).resolve("h").unwrap().host_name, "elsewhere.example");
        icacls(&d.join("work"), "*S-1-1-0:(W)");
        let e = load_home(dir.path()).resolve("h").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Io);
        assert!(e.message.starts_with("cannot read the ssh config: ~/.ssh/config.d/work: bad owner or permissions"), "{}", e.message);
        let config = dir.path().join(".ssh").join("config");
        icacls(&config, "*S-1-1-0:(W)");
        let e = load_home(dir.path()).resolve("h").unwrap_err();
        assert!(e.message.starts_with("cannot read the ssh config: ~/.ssh/config: bad owner or permissions"), "{}", e.message);
    }

    /// Every included file is checked too (`Include` adds `SSHCONF_CHECKPERM`), and the
    /// refusal names it; the file is never skipped.
    #[cfg(unix)]
    #[test]
    fn an_include_writable_by_group_is_refused() {
        for include in ["Include config.d/*\n", "Include config.d/work\n"] {
            let dir = home_with_config(format!("{include}Host *\n  Port 2200\n").as_bytes());
            let d = dir.path().join(".ssh").join("config.d");
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("work"), "Host h\n  HostName elsewhere.example\n").unwrap();
            chmod(&d.join("work"), 0o644);
            assert_eq!(load_home(dir.path()).resolve("h").unwrap().host_name, "elsewhere.example");
            chmod(&d.join("work"), 0o664);
            let e = load_home(dir.path()).resolve("h").unwrap_err();
            assert_eq!(e.kind, ErrorKind::Io);
            assert!(e.message.starts_with("cannot read the ssh config: ~/.ssh/config.d/work: bad owner or permissions"), "{}", e.message);
        }
    }

    /// ssh checks the opened file (`fstat`): a link is judged by the file it points to,
    /// never by the link itself (whose mode is 0777).
    #[cfg(unix)]
    #[test]
    fn a_link_is_judged_by_its_target() {
        let dir = home_with_config(b"");
        let ssh = dir.path().join(".ssh");
        std::fs::remove_file(ssh.join("config")).unwrap();
        std::fs::write(ssh.join("real"), "Host h\n  Port 2200\n").unwrap();
        chmod(&ssh.join("real"), 0o600);
        std::os::unix::fs::symlink(ssh.join("real"), ssh.join("config")).unwrap();
        assert_eq!(load_home(dir.path()).resolve("h").unwrap().port, 2200);
        chmod(&ssh.join("real"), 0o666);
        assert!(load_home(dir.path()).resolve("h").unwrap_err().message.contains("bad owner or permissions"));
    }

    /// ssh checks the files only, not the directories holding them: a config in a
    /// directory writable by others is read, as by `ssh`.
    #[cfg(unix)]
    #[test]
    fn the_directories_are_not_checked() {
        let dir = home_with_config(b"Include config.d/*\n");
        let d = dir.path().join(".ssh").join("config.d");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("work"), "Host h\n  Port 2200\n").unwrap();
        chmod(&d.join("work"), 0o600);
        chmod(&dir.path().join(".ssh").join("config"), 0o600);
        chmod(&d, 0o777);
        chmod(&dir.path().join(".ssh"), 0o777);
        assert_eq!(load_home(dir.path()).resolve("h").unwrap().port, 2200);
    }

    // ---- #681: Match criteria, `Match exec`, host key keywords.

    /// `c` with `me` as the local user (`localuser`, and `user` when no User is known).
    fn as_local(mut c: SshConfigFile, me: &str) -> SshConfigFile {
        c.local_user = Some(me.to_owned());
        c
    }

    /// `user` / `localuser`, negation, `key=value`, `canonical` / `final` are evaluated as
    /// readconf.c's `match_cfg_line` does: `user` against the User known at that point (the
    /// form's first, as `ssh -l`), else the local user; both case-sensitive
    /// (`match_pattern_list(.., 0)`); no final pass, so `canonical` / `final` never match.
    #[test]
    fn match_user_localuser_and_negation_are_evaluated() {
        // (config, form user, alias, expected port)
        let table: &[(&str, Option<&str>, &str, u16)] = &[
            ("Match user deploy\n  Port 5\n", Some("deploy"), "a", 5),
            ("Match user deploy\n  Port 5\n", Some("other"), "a", 22),
            ("Host a\n  User deploy\nMatch user dep*\n  Port 6\n", None, "a", 6),
            ("Host a\n  User deploy\nMatch user dep*\n  Port 6\n", Some("x"), "a", 22),
            ("Match user me\n  Port 7\n", None, "a", 7),
            ("Match user ME\n  Port 7\n", None, "a", 22),
            ("Match localuser me\n  Port 8\n", Some("deploy"), "a", 8),
            ("Match localuser you,!me\n  Port 8\n", None, "a", 22),
            ("Match !user root\n  Port 9\n", None, "a", 9),
            ("Match !host a\n  Port 10\n", None, "a", 22),
            ("Match !host a\n  Port 10\n", None, "b", 10),
            ("Match user=me host=a\n  Port 12\n", None, "a", 12),
            ("Match canonical\n  Port 13\n", None, "a", 22),
            ("Match !canonical\n  Port 14\n", None, "a", 14),
            ("Match !final host a\n  Port 15\n", None, "a", 15),
            ("Match !all\n  Port 16\n", None, "a", 22),
        ];
        for (config, form_user, alias, port) in table {
            let c = as_local(SshConfigFile::parse(config, home()), "me");
            let r = c.resolve_with(alias, None, *form_user).unwrap();
            assert_eq!((r.port, r.skipped_match), (*port, vec![]), "{config:?} {form_user:?} {alias:?}");
        }
        // The local user unknown: `localuser` is undecided, reported.
        let c = as_local(SshConfigFile::parse("Match localuser me\n  User x\n", home()), "");
        assert_eq!(c.resolve("a").unwrap().skipped_match, vec![SkippedMatch { file: "ssh config".into(), line: 1 }]);
    }

    /// A `Match exec` is never run. When everything else on its line (and around it) could
    /// apply and its block sets something this reader uses, the alias is refused, naming
    /// the `Match` line; otherwise the result does not depend on the command.
    #[test]
    fn match_exec_is_never_run_and_refused_when_the_result_depends_on_it() {
        let ran = tempfile::tempdir().unwrap();
        let marker = ran.path().join("ran");
        let config = format!("Match exec \"touch {}\"\n  User x\n", marker.display());
        let e = SshConfigFile::parse(&config, home()).resolve("a").unwrap_err();
        assert!(!marker.exists(), "the command must never run");
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert_eq!(
            e.message,
            "ssh config line 1: `Match exec` runs a command, which TableMax never does, and User (ssh config line 2) depends on it: it could connect differently from ssh"
        );
        let refused = |config: &str| SshConfigFile::parse(config, home()).resolve("a").err().map(|e| e.message);
        for keyword in ["HostName h", "Port 2", "IdentityFile ~/k", "ProxyJump j", "UserKnownHostsFile ~/kh", "HostKeyAlias k", "HostKeyAlgorithms ssh-ed25519"] {
            let m = refused(&format!("Match host a exec true\n  {keyword}\n")).unwrap_or_default();
            assert!(m.starts_with("ssh config line 1: `Match exec`"), "{keyword}: {m}");
        }
        // The rest of the line fails: ssh does not run it either.
        assert_eq!(refused("Match host b exec true\n  HostName evil\n"), None);
        assert_eq!(refused("Match exec true host b\n  HostName evil\n"), None);
        assert_eq!(refused("Host b\n  Include x\nMatch exec=true\n  ServerAliveInterval 5\n"), None);
        // A value that would not be taken (first one wins).
        assert_eq!(refused("Host a\n  User u\nMatch exec true\n  User x\n"), None);
        // In an included file: named by its own path and line.
        let dir = home_with_config(b"Include inc\n");
        std::fs::write(dir.path().join(".ssh").join("inc"), "\nMatch originalhost a exec \"true\"\n  HostName evil\n").unwrap();
        let e = load_home(dir.path()).resolve("a").unwrap_err();
        assert!(e.message.starts_with("~/.ssh/inc line 2: `Match exec`"), "{}", e.message);
        assert!(load_home(dir.path()).resolve("b").is_ok());
    }

    /// `StrictHostKeyChecking no` / `accept-new` and known_hosts files set to `/dev/null`
    /// never weaken the app's check: an unknown key stays unknown (asked to the user).
    #[test]
    fn weakening_host_key_keywords_do_not_skip_the_check() {
        use crate::ssh::known_hosts::{HostKeyVerdict, KnownHosts};
        use russh::keys::{Algorithm, PrivateKey};
        let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap().public_key().clone();
        let dir = tempfile::tempdir().unwrap();
        let kh = KnownHosts { system: None, app: dir.path().join("known_hosts") };
        for strict in ["no", "accept-new", "off"] {
            let c = SshConfigFile::parse(
                &format!("Host a\n  StrictHostKeyChecking {strict}\n  CheckHostIP no\n  UserKnownHostsFile /dev/null\n  GlobalKnownHostsFile /dev/null\n"),
                home(),
            );
            let r = c.resolve("a").unwrap();
            let verdict = kh.for_host(&r.host_keys).unwrap().verify("a", 22, &key);
            assert!(matches!(verdict, HostKeyVerdict::Unknown { .. }), "{strict}");
        }
    }

    /// Host key settings under a `Match` that cannot be decided are refused: the app would
    /// check the key against other files, or accept other algorithms, than ssh.
    #[test]
    fn undecided_match_setting_host_key_keywords_is_refused() {
        for keyword in ["UserKnownHostsFile ~/kh", "GlobalKnownHostsFile /etc/kh", "HostKeyAlias k", "HostKeyAlgorithms ssh-ed25519"] {
            let e = SshConfigFile::parse(&format!("Match tagged t\n  {keyword}\n"), home()).resolve("a").unwrap_err();
            assert!(e.message.contains("is set under a Match block TableMax does not evaluate (ssh config line 1)"), "{keyword}: {}", e.message);
        }
        // Not refused: StrictHostKeyChecking never changes the app's check.
        assert!(SshConfigFile::parse("Match tagged t\n  StrictHostKeyChecking no\n", home()).resolve("a").is_ok());
    }

    /// `HostKeyAlgorithms`: first value wins, honoured when it restricts (a list, `-list`);
    /// `+list` / `^list` only add or reorder ssh's defaults, so the app's list stays.
    #[test]
    fn host_key_algorithms_are_honoured_when_they_restrict() {
        use russh::keys::{Algorithm, EcdsaCurve, HashAlg};
        let c = SshConfigFile::parse("Host a\n  HostKeyAlgorithms ssh-ed25519,ecdsa-*\nHost *\n  HostKeyAlgorithms ssh-rsa\n", home());
        assert_eq!(c.resolve("a").unwrap().host_keys.algorithms.as_deref(), Some("ssh-ed25519,ecdsa-*"));
        assert_eq!(c.resolve("b").unwrap().host_keys.algorithms.as_deref(), Some("ssh-rsa"));
        let offered = vec![
            Algorithm::Ed25519,
            Algorithm::Ecdsa { curve: EcdsaCurve::NistP256 },
            Algorithm::Rsa { hash: Some(HashAlg::Sha512) },
            Algorithm::Rsa { hash: Some(HashAlg::Sha256) },
            Algorithm::Rsa { hash: None },
        ];
        let names = |spec: &str| restrict_host_key_algorithms(spec, offered.clone()).map(|v| v.iter().map(|a| a.as_str().to_owned()).collect::<Vec<_>>());
        assert_eq!(names("ssh-ed25519").unwrap(), ["ssh-ed25519"]);
        assert_eq!(names("ecdsa-sha2-*,rsa-sha2-512").unwrap(), ["ecdsa-sha2-nistp256", "rsa-sha2-512"]);
        assert_eq!(names("-ssh-rsa,ssh-ed25519").unwrap(), ["ecdsa-sha2-nistp256", "rsa-sha2-512", "rsa-sha2-256"]);
        assert_eq!(names("+ssh-dss").unwrap().len(), 5);
        assert_eq!(names("^ssh-rsa").unwrap().len(), 5);
        assert_eq!(
            names("ssh-dss").unwrap_err(),
            "HostKeyAlgorithms \"ssh-dss\" in the ssh config leaves no host key algorithm TableMax supports"
        );
    }
}
