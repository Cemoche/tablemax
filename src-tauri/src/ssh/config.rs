//! Minimal `~/.ssh/config` resolver: Host/Match blocks, Include, first value wins.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::{AppError, AppResult, ErrorKind};

const MAX_INCLUDE_DEPTH: usize = 8;
/// Upper bound on the files read through `Include` in one parse (files that glob-include
/// each other would otherwise expand factorially).
const MAX_INCLUDED_FILES: usize = 4096;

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

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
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
    if !name.contains('*') {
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

/// Flattens the text and its includes into `(key, args)` directives.
fn directives(
    text: &str,
    label: &Arc<str>,
    home: &Path,
    depth: usize,
    seen: &mut Vec<PathBuf>,
    budget: &mut usize,
    out: &mut Vec<Directive>,
) {
    for (idx, line) in text.lines().enumerate() {
        let Some((key, args)) = split_line(line) else { continue };
        let origin = Origin { label: label.clone(), line: idx + 1 };
        if key == "include" {
            if depth >= MAX_INCLUDE_DEPTH {
                continue;
            }
            for arg in &args {
                for file in include_paths(arg, home) {
                    let canon = std::fs::canonicalize(&file).unwrap_or_else(|_| file.clone());
                    // `seen` holds the files of the current include chain only (cycle guard):
                    // a file reached through two different chains is expanded twice, like ssh.
                    if seen.contains(&canon) {
                        continue;
                    }
                    if *budget == 0 {
                        return;
                    }
                    if let Ok(inner) = std::fs::read_to_string(&file) {
                        *budget -= 1;
                        seen.push(canon);
                        let inner_label: Arc<str> = display_path(&file, home).into();
                        directives(&inner, &inner_label, home, depth + 1, seen, budget, out);
                        seen.pop();
                    }
                }
            }
        } else {
            out.push((key, args, origin));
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
        let mut flat = Vec::new();
        let mut seen: Vec<PathBuf> =
            root.map(|r| std::fs::canonicalize(r).unwrap_or_else(|_| r.to_path_buf())).into_iter().collect();
        let label: Arc<str> = label.into();
        let mut budget = MAX_INCLUDED_FILES;
        directives(text, &label, home, 0, &mut seen, &mut budget, &mut flat);
        let mut blocks = vec![Block::default()];
        let mut skipping = false;
        for (key, args, origin) in flat {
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
        Self { blocks, home: home.to_path_buf() }
    }

    pub fn load(path: &Path, home: &Path) -> Self {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        Self::parse_root(&text, home, Some(path), &display_path(path, home))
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
    /// (OpenSSH refuses to connect then).
    pub fn resolve(&self, alias: &str) -> AppResult<ResolvedHost> {
        let (mut host_name, mut port, mut user) = (None, None, None);
        let mut identities: Vec<String> = Vec::new();
        for block in self.blocks.iter().filter(|b| Self::block_applies(b, alias)) {
            for (key, value, origin) in &block.options {
                match key.as_str() {
                    "hostname" if host_name.is_none() => {
                        host_name = Some(value.replace("%h", alias))
                    }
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
                    "identityfile" => identities.push(value.clone()),
                    _ => {}
                }
            }
        }
        let host_name = host_name.unwrap_or_else(|| alias.to_string());
        let port = port.unwrap_or(22);
        let identity_files = identities
            .iter()
            .map(|raw| {
                let remote = user.clone().unwrap_or_else(local_user);
                expand_tilde(&expand_tokens(raw, &host_name, port, &remote), &self.home)
            })
            .collect();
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

fn expand_tokens(raw: &str, host: &str, port: u16, remote_user: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('h') => out.push_str(host),
            Some('p') => out.push_str(&port.to_string()),
            Some('r') => out.push_str(remote_user),
            Some('u') => out.push_str(&local_user()),
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

/// `~/.ssh/config`; a missing or unreadable file yields an empty config.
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
        assert!(glob_match("a*?c", "ABXc"));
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
}
