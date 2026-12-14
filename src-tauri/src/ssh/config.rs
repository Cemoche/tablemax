//! Minimal `~/.ssh/config` resolver: Host/Match blocks, Include, first value wins.
//!
//! Follows OpenSSH (checked with `ssh -G`): `Host` patterns match the alias as typed,
//! case-sensitively; the resolved host name is lower-cased; `HostName` takes `%%` / `%h`
//! only and `IdentityFile` the tokens ssh_config(5) lists, expanded with the effective port
//! and user (form overrides included). A token this reader cannot expand is an error, never
//! left in the path. `Match` blocks are skipped: their settings apply to no host.
//!
//! The config and the files it includes are read through one handle each, regular files
//! only, bounded in size ([`SSH_CONFIG_MAX`] each, [`SSH_CONFIG_TOTAL_MAX`] together), in
//! number and in depth (`ssh::read_bounded`): a FIFO, a device or a huge file is reported
//! when a host is resolved, never waited on or read whole. A missing file reads as empty.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::{AppError, AppResult, ErrorKind};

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

type Directive = (String, Vec<String>, Origin);

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResolvedHost {
    pub host_name: String,
    pub port: u16,
    pub user: Option<String>,
    pub identity_files: Vec<PathBuf>,
}

#[derive(Debug, Default)]
struct Block {
    /// `None` for the global section before the first `Host`.
    patterns: Option<Vec<String>>,
    options: Vec<(String, String, Origin)>,
}

#[derive(Debug, Default)]
pub struct SshConfigFile {
    blocks: Vec<Block>,
    home: PathBuf,
    /// The first file that could not be read ("<file>: <reason>"): `resolve` fails with it
    /// rather than resolve a host without part of the config.
    problem: Option<String>,
}

/// Splits `Key Value`/`Key=Value` and unquotes the arguments.
fn split_line(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let key_end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
    let key = line[..key_end].to_ascii_lowercase();
    let rest = line[key_end..].trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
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
    Some((key, args))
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

/// Expands an `Include` argument into the matching files (sorted).
fn include_paths(arg: &str, home: &Path) -> Vec<PathBuf> {
    let expanded = expand_tilde(arg, home);
    let path = if expanded.is_absolute() { expanded } else { home.join(".ssh").join(expanded) };
    let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
        return Vec::new();
    };
    if !name.contains(['*', '?']) {
        return vec![path];
    }
    let Some(dir) = path.parent() else { return Vec::new() };
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| glob_match(&name, n)))
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    found.sort();
    found
}

/// The text of a config file: at most [`SSH_CONFIG_MAX`] bytes through one handle, a
/// regular file only. A line that is not UTF-8 reads as an empty line, so the others keep
/// their numbers.
fn read_config(path: &Path) -> std::io::Result<String> {
    let bytes = super::read_bounded(path, SSH_CONFIG_MAX)?;
    let lines: Vec<&str> = bytes.split(|&b| b == b'\n').map(|line| std::str::from_utf8(line).unwrap_or("")).collect();
    Ok(lines.join("\n"))
}

/// One parse: the flattened directives, the current include chain (cycle guard), what may
/// still be read, and the first file that could not be read.
struct Expansion<'a> {
    home: &'a Path,
    seen: Vec<PathBuf>,
    files_left: usize,
    bytes_left: u64,
    problem: Option<String>,
    out: Vec<Directive>,
}

impl Expansion<'_> {
    /// Flattens the text and its includes into `(key, args)` directives. Stops at the first
    /// included file that cannot be read (a missing one is skipped, as by ssh).
    fn directives(&mut self, text: &str, label: &Arc<str>, depth: usize) {
        for (idx, line) in text.lines().enumerate() {
            let Some((key, args)) = split_line(line) else { continue };
            let origin = Origin { label: label.clone(), line: idx + 1 };
            if key != "include" {
                self.out.push((key, args, origin));
                continue;
            }
            if depth >= MAX_INCLUDE_DEPTH {
                continue;
            }
            for arg in &args {
                for file in include_paths(arg, self.home) {
                    let canon = std::fs::canonicalize(&file).unwrap_or_else(|_| file.clone());
                    // `seen` holds the files of the current include chain only (cycle guard):
                    // a file reached through two different chains is expanded twice, like ssh.
                    if self.seen.contains(&canon) {
                        continue;
                    }
                    if self.files_left == 0 || self.problem.is_some() {
                        return;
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
                            return;
                        }
                    };
                    if inner.len() as u64 > self.bytes_left {
                        self.problem = Some(format!(
                            "{inner_label}: the ssh config and its Include files are larger than {} MiB together",
                            SSH_CONFIG_TOTAL_MAX / (1024 * 1024)
                        ));
                        return;
                    }
                    self.bytes_left -= inner.len() as u64;
                    self.files_left -= 1;
                    self.seen.push(canon);
                    self.directives(&inner, &inner_label, depth + 1);
                    self.seen.pop();
                }
            }
        }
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
            out: Vec::new(),
        };
        expansion.directives(text, &label.into(), 0);
        let mut blocks = vec![Block::default()];
        let mut skipping = false;
        for (key, args, origin) in expansion.out {
            match key.as_str() {
                "host" => {
                    skipping = false;
                    blocks.push(Block { patterns: Some(args), options: Vec::new() });
                }
                "match" => skipping = true,
                _ if skipping => {}
                _ => {
                    // A `Port` without a value is kept (empty) so `resolve` reports it.
                    let value = args.into_iter().next();
                    if let Some(value) = value.or_else(|| (key == "port").then(String::new)) {
                        blocks.last_mut().unwrap().options.push((key, value, origin));
                    }
                }
            }
        }
        Self { blocks, home: home.to_path_buf(), problem: expansion.problem }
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

    fn block_applies(block: &Block, alias: &str) -> bool {
        let Some(patterns) = &block.patterns else { return true };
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

    /// Fails with `ErrorKind::Invalid` when a `Port` of an applying block is not 1..=65535
    /// (OpenSSH refuses to connect then), with `ErrorKind::Io` when a file of the config
    /// could not be read.
    /// [`Self::resolve_with`] without overrides.
    pub fn resolve(&self, alias: &str) -> AppResult<ResolvedHost> {
        self.resolve_with(alias, None, None)
    }

    /// The host `alias` resolves to, as `ssh -p <port> -l <user> <alias>` would: `port` and
    /// `user` (the form's) win over the config, and `IdentityFile` tokens are expanded with
    /// the effective values. The returned `host_name` is lower-cased, as by `ssh`.
    pub fn resolve_with(&self, alias: &str, port_override: Option<u16>, user_override: Option<&str>) -> AppResult<ResolvedHost> {
        if let Some(problem) = &self.problem {
            return Err(AppError::new(ErrorKind::Io, format!("cannot read the ssh config: {problem}")));
        }
        let (mut host_name, mut port, mut user) = (None, None, None);
        let mut identities: Vec<(&String, &Origin)> = Vec::new();
        for block in self.blocks.iter().filter(|b| Self::block_applies(b, alias)) {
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
                    _ => {}
                }
            }
        }
        // ssh(1): HostName accepts `%%` and `%h` (the alias as typed); the result, or the
        // alias itself, is then lower-cased.
        let host_name = match host_name {
            Some((raw, origin)) => expand_tokens(raw, &[('h', alias)])
                .map_err(|e| token_error(origin, "HostName", &e))?,
            None => alias.to_string(),
        }
        .to_ascii_lowercase();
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
        let identity_files = identities
            .into_iter()
            .map(|(raw, origin)| {
                // `~` first, then the tokens, as ssh.c does (`tilde_expand_filename`, then
                // `default_client_percent_dollar_expand`).
                let tilde = expand_tilde(raw, &self.home);
                expand_tokens(&tilde.to_string_lossy(), &values)
                    .map(PathBuf::from)
                    .map_err(|e| token_error(origin, "IdentityFile", &e))
            })
            .collect::<AppResult<_>>()?;
        Ok(ResolvedHost { host_name, port, user, identity_files })
    }

    /// Concrete `Host` aliases (no wildcard, no negation), deduplicated, in file order.
    pub fn aliases(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for p in self.blocks.iter().filter_map(|b| b.patterns.as_ref()).flatten() {
            if !p.contains(['*', '?', '!']) && !out.contains(p) {
                out.push(p.clone());
            }
        }
        out
    }
}

/// Expands `%%` and the tokens of `values`; any other token (or a lone `%` at the end) is
/// an error naming it, as OpenSSH's `percent_expand` fails on it.
fn expand_tokens(raw: &str, values: &[(char, &str)]) -> Result<String, String> {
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
                None if "CijkLl".contains(t) => return Err(format!("token %{t} is not supported")),
                None => return Err(format!("unknown token %{t}")),
            },
            None => return Err("a lone % at the end".into()),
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

    #[test]
    fn resolves_alias_with_globals_and_first_wins() {
        let c = SshConfigFile::parse("User global\nHost prod\n  HostName 10.0.0.5\n  Port 2200\n  User deploy\nHost *\n  User fallback\n  IdentityFile ~/.ssh/id_ed25519\n", home());
        assert_eq!(c.resolve("prod").unwrap(), ResolvedHost { host_name: "10.0.0.5".into(), port: 2200, user: Some("global".into()), identity_files: vec!["/home/u/.ssh/id_ed25519".into()] });
    }

    #[test]
    fn identity_files_accumulate_and_expand() {
        let c = SshConfigFile::parse("Host web\n  HostName real.example\n  User bob\n  IdentityFile ~/.ssh/%h_%r\n  IdentityFile /keys/%u-%p-100%%\nHost *\n  IdentityFile ~/.ssh/default\n", home());
        let r = c.resolve("web").unwrap();
        let me = local_user();
        assert_eq!(
            r.identity_files,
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
        let c = SshConfigFile::parse("Match user x\n User matched\nHost db-1\n User fallback\n", home());
        assert_eq!(c.resolve("db-1").unwrap().user.as_deref(), Some("fallback"));
        assert_eq!(c.resolve("other").unwrap().user, None);
    }

    #[test]
    fn equals_syntax_and_quotes() {
        let c = SshConfigFile::parse("Host h\n  Port=2222\n  IdentityFile \"~/k ey\"\n", home());
        let r = c.resolve("h").unwrap();
        assert_eq!(r.port, 2222);
        assert_eq!(r.identity_files, vec![PathBuf::from("/home/u/k ey")]);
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
        let c = SshConfigFile::parse("Host other\n  Port nope\nMatch user x\n  Port 0\nHost h\n  Port 2200\n", home());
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
        for i in 0..7 {
            assert_eq!(c.resolve(&format!("a{i}")).unwrap().port, 2000 + i * 100);
        }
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
            ("Host a,b c\n  User lst\n", "a,b", Some("lst")),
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
        let ids = |port, user| c.resolve_with("h", port, user).unwrap().identity_files;
        assert_eq!(ids(None, None)[0], PathBuf::from("/home/u/k_2200_real.example_bob_h_%"));
        assert_eq!(ids(Some(2222), Some("al"))[0], PathBuf::from("/home/u/k_2222_real.example_al_h_%"));
        assert_eq!(ids(Some(22), None)[0], PathBuf::from("/home/u/k_22_real.example_bob_h_%"));
        assert_eq!(ids(None, None)[1], PathBuf::from("/home/u/x"));
        let r = c.resolve_with("h", Some(2222), Some("al")).unwrap();
        assert_eq!((r.port, r.user.as_deref()), (2222, Some("al")));
        // Without any Port the default 22.
        let c = SshConfigFile::parse("Host h\n  IdentityFile ~/k_%p\n", home());
        assert_eq!(c.resolve("h").unwrap().identity_files, vec![PathBuf::from("/home/u/k_22")]);
    }

    /// A token OpenSSH does not know makes `ssh` fail ("unknown key %q"); one it knows but
    /// this reader cannot compute (`%C`, `%i`, `%j`, `%k`, `%L`, `%l`) is refused too: a
    /// literal path would make the app pick another key than `ssh` does.
    #[test]
    fn identity_file_with_an_unknown_or_unsupported_token_is_refused() {
        for token in ["%q", "%C", "%i", "%j", "%k", "%L", "%l", "%"] {
            let c = SshConfigFile::parse(&format!("Host h\n  IdentityFile ~/k_{token}\n"), home());
            let e = c.resolve("h").unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{token}");
            assert!(e.message.starts_with("ssh config line 2: IdentityFile: "), "{}", e.message);
        }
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
}
