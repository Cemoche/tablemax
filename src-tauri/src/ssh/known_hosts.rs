//! Host key verification against OpenSSH's `known_hosts` files and the app's own.
//!
//! The files read are OpenSSH's (`ssh_config(5)`, `sshconnect.c`): the user files
//! (`UserKnownHostsFile`, default `~/.ssh/known_hosts`, `~/.ssh/known_hosts2`), then the
//! global ones (`GlobalKnownHostsFile`, default `/etc/ssh/ssh_known_hosts`,
//! `/etc/ssh/ssh_known_hosts2`), as the ssh config sets them for the host, then the app
//! file, which is the only one ever written (OpenSSH writes its first user file; this app
//! never writes a file of OpenSSH's). With `HostKeyAlias`, the key is looked up and stored
//! under the alias alone. A conflicting key in any file is a changed key, and the refusal
//! names its `<file>:<line>`. A global file that cannot be read is skipped, as by ssh; a
//! user file that cannot be read makes the key unverifiable (stricter than ssh).
//!
//! Lines are read as OpenSSH reads them (`sshd(8)`, "SSH_KNOWN_HOSTS FILE FORMAT"), by
//! this module, not by russh (whose reader compares names exactly and knows no pattern,
//! #548): host names without ASCII case, `*` / `?` wildcards, `!` negation, `[host]:port`
//! off port 22, hashed names, the `@revoked` and `@cert-authority` markers. The verdict is
//! then stricter than OpenSSH's where it can be (see [`KnownHosts::verify`]).
//!
//! The files are read with blocking I/O: the tunnel calls this module through
//! `spawn_blocking`. Each file is read once per check, through one handle and at most
//! [`KNOWN_HOSTS_MAX`] bytes (`ssh::read_bounded`), as bytes: a line that is not UTF-8 is
//! read like any other.
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};

use data_encoding::BASE64;
use hmac::{Hmac, KeyInit, Mac};
use russh::keys::{Algorithm, HashAlg, PublicKey};
use sha1::Sha1;

use crate::error::{AppError, AppResult, ErrorKind};

/// A `known_hosts` file larger than this is not read, and the host key is then
/// unverifiable (never trusted): about 30,000 entries of RSA keys, 100,000 of Ed25519 ones.
pub const KNOWN_HOSTS_MAX: u64 = 16 * 1024 * 1024;

/// OpenSSH copies each host pattern into a 1024-byte buffer: a line with a pattern of this
/// many bytes or more (its `!` not counted) names no host at all.
const PATTERN_MAX: usize = 1023;

/// The salt of a hashed name is a SHA-1 digest long; OpenSSH reads no other length.
const HASH_SALT_LEN: usize = 20;

#[derive(Debug, Clone, PartialEq)]
pub enum HostKeyVerdict {
    Known,
    Unknown {
        fingerprint: String,
    },
    /// A file records another key of the presented key's algorithm for the host
    /// without the presented one, or the host has recorded keys and none is the
    /// presented one (whatever their algorithm): never trusted. `offending` is the
    /// conflicting entry, `<file>:<line>` (OpenSSH's "Offending key in …"): for the user
    /// to see, never for a log.
    Changed {
        fingerprint: String,
        offending: String,
    },
    /// A file marks the presented key `@revoked` (the reason names the line): refused,
    /// never offered for trust.
    Revoked {
        reason: String,
    },
    /// The key cannot be checked: a known_hosts file could not be read, a line that
    /// applies to the host does not parse, or only a certificate authority is recorded
    /// for the host (host certificates are not checked). Fail closed: never offer to
    /// trust. The tunnel maps this to `ErrorKind::Connection` with the message
    /// "cannot verify the SSH host key: <reason>".
    Unverifiable {
        reason: String,
    },
}

/// The known_hosts files of OpenSSH a check reads when the ssh config sets none for the
/// host (`ssh_config(5)`). Read only, never written.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SshFiles {
    /// `UserKnownHostsFile`: one that cannot be read makes the key unverifiable.
    pub user: Vec<PathBuf>,
    /// `GlobalKnownHostsFile`: one that cannot be read is skipped, as ssh skips it.
    pub global: Vec<PathBuf>,
}

impl SshFiles {
    /// OpenSSH's defaults: `~/.ssh/known_hosts`, `~/.ssh/known_hosts2`, then
    /// `/etc/ssh/ssh_known_hosts`, `/etc/ssh/ssh_known_hosts2` (`readconf.c`).
    pub fn defaults(home: Option<&Path>) -> Self {
        let ssh = home.map(|h| h.join(".ssh"));
        Self {
            user: ssh
                .iter()
                .flat_map(|d| [d.join("known_hosts"), d.join("known_hosts2")])
                .collect(),
            global: ["/etc/ssh/ssh_known_hosts", "/etc/ssh/ssh_known_hosts2"]
                .map(PathBuf::from)
                .to_vec(),
        }
    }
}

/// What the ssh config sets for one host about its key (`ssh::config`): each `None` keeps
/// the default of [`KnownHosts::system`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostKeySettings {
    /// `UserKnownHostsFile`, expanded (`none`: empty), or why it could not be (a token or
    /// a form this reader cannot expand): the key is then unverifiable.
    pub user_files: Option<Result<Vec<PathBuf>, String>>,
    /// `GlobalKnownHostsFile` as written (`none`: empty).
    pub global_files: Option<Vec<PathBuf>>,
    /// `HostKeyAlias`: the name the key is looked up and stored under.
    pub alias: Option<String>,
    /// `HostKeyAlgorithms` as written (`ssh::config::restrict_host_key_algorithms`).
    pub algorithms: Option<String>,
}

/// Paths only, no secret: `Clone` (and no `Debug` needed).
#[derive(Clone)]
pub struct KnownHosts {
    /// OpenSSH's files read when the config sets none (the app: [`SshFiles::defaults`]);
    /// `None` reads none of them (tests), files the config names are still read.
    pub system: Option<SshFiles>,
    /// `<app_data_dir>/known_hosts`, the only file ever written.
    pub app: PathBuf,
}

/// Where a file read for a check comes from: what an unreadable one means.
#[derive(Clone, Copy, PartialEq)]
enum Source {
    /// The user's or the app's: unreadable, the key is unverifiable.
    Own,
    /// A global file: unreadable, it is skipped.
    Global,
}

/// The check of one host's key: the files to read, in OpenSSH's order (user files, global
/// files) then the app's, and the name the key goes under.
#[derive(Clone)]
pub struct HostKeyCheck {
    files: Vec<(PathBuf, Source)>,
    app: PathBuf,
    alias: Option<String>,
}

/// `SHA256:...` fingerprint, same format as `ssh-keygen -lf`.
pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// The client's host key algorithms (russh defaults) with those of the keys recorded
/// for the host first, like OpenSSH: a server known by its ECDSA key is asked for
/// that key rather than its Ed25519 one, which would read as a changed key. An
/// `ssh-rsa` entry brings every RSA signature variant forward.
pub fn preferred_host_key_algorithms(recorded: &[Algorithm]) -> Vec<Algorithm> {
    let rsa = |a: &Algorithm| matches!(a, Algorithm::Rsa { .. });
    let is_recorded = |a: &Algorithm| recorded.iter().any(|r| r == a || (rsa(r) && rsa(a)));
    let (first, rest): (Vec<Algorithm>, Vec<Algorithm>) = russh::Preferred::DEFAULT
        .key
        .iter()
        .cloned()
        .partition(is_recorded);
    first.into_iter().chain(rest).collect()
}

/// `host` as an IP address, in any form the connection's resolver reads as one: Rust's
/// forms, then the `inet_aton` ones only `getaddrinfo` accepts (`127.1`, `0177.0.0.1`,
/// `2130706433`, `0x7f.1`): the address OpenSSH canonicalises such a host to.
fn address(host: &str) -> Option<IpAddr> {
    host.parse::<IpAddr>().ok().or_else(|| inet_aton(host).map(IpAddr::V4))
}

/// glibc's `inet_aton` (`__inet_aton_exact`): 1 to 4 parts separated by `.`, each decimal,
/// octal (a leading `0`) or hex (`0x`), every part but the last one byte, the last filling
/// the remaining bytes. Nothing else around it.
fn inet_aton(text: &str) -> Option<Ipv4Addr> {
    let parts: Vec<&str> = text.split('.').collect();
    if parts.len() > 4 {
        return None;
    }
    let mut values = Vec::with_capacity(parts.len());
    for part in parts {
        let (digits, radix) = match part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
            Some(hex) => (hex, 16),
            None if part.len() > 1 && part.starts_with('0') => (&part[1..], 8),
            None => (part, 10),
        };
        if (digits.is_empty() && radix != 8) || !digits.chars().all(|c| c.is_digit(radix)) {
            return None;
        }
        values.push(if digits.is_empty() { 0 } else { u32::from_str_radix(digits, radix).ok()? });
    }
    let (last, init) = values.split_last()?;
    if init.iter().any(|&v| v > 0xff) || *last > u32::MAX >> (8 * init.len()) {
        return None;
    }
    let high = init.iter().enumerate().fold(0u32, |acc, (i, &v)| acc | (v << (24 - 8 * i)));
    Some(Ipv4Addr::from(high | last))
}

/// How glibc's `getnameinfo` (and so OpenSSH) prints `ip`: as Rust does, except an
/// IPv4-compatible IPv6 address (six zero groups, the seventh not zero), `::a.b.c.d`.
fn glibc_spelling(ip: IpAddr) -> String {
    if let IpAddr::V6(v6) = ip {
        let groups = v6.segments();
        if groups[..6] == [0; 6] && groups[6] != 0 {
            let [.., a, b, c, d] = v6.octets();
            return format!("::{}", Ipv4Addr::new(a, b, c, d));
        }
    }
    ip.to_string()
}

/// The name OpenSSH looks `host` up under, before the port: an IP address in its
/// canonical form (OpenSSH canonicalises an address given as the host), anything else
/// with its ASCII letters in lower case. Also the name [`KnownHosts::trust`] writes.
fn openssh_name(host: &str) -> String {
    address(host).map_or_else(|| host.to_ascii_lowercase(), glibc_spelling)
}

/// `name` on `port` as known_hosts records it: bare on port 22, `[name]:port` otherwise.
fn with_port(name: &str, port: u16) -> String {
    if port == 22 {
        name.to_string()
    } else {
        format!("[{name}]:{port}")
    }
}

/// The names `host:port` is looked up under: OpenSSH's; for an address, also Rust's
/// spelling of it (`::7f00:1` for `::127.0.0.1`) and the form it was written in, in lower
/// case, which this app recorded before #548 (a record under any of them is the same
/// server's). Stricter than OpenSSH, which looks up its canonical form only (ssh.c
/// canonicalises an address given as the host and does not lower-case it first): kept on
/// purpose (#844), since a name looked up too widely can only show a changed key or a
/// record the user wrote, never hide one.
fn lookup_names(host: &str, port: u16) -> Vec<Vec<u8>> {
    let mut names: Vec<String> = vec![openssh_name(host)];
    names.extend(address(host).map(|ip| ip.to_string()));
    names.push(host.to_ascii_lowercase());
    let mut out: Vec<Vec<u8>> = Vec::new();
    for name in names {
        let name = with_port(&name, port).into_bytes();
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// Whether known_hosts reads `name` back as exactly this one name: no blank or control
/// character (other fields, other lines), no `,` (a list), no `*` / `?` (wildcards), no
/// leading `!`, `#`, `@` or `|` (a negation, a comment, a marker, a hashed name).
fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['!', '#', '@', '|'])
        && !name.contains(|c: char| c.is_whitespace() || c.is_control() || matches!(c, ',' | '*' | '?'))
}

/// OpenSSH's glob: `*` matches any run of bytes, `?` exactly one byte. Iterative: only the
/// last `*` is retried (linear in `text` for each position of it).
fn wildcard_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == b'?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    p = sp + 1;
                    t = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

/// OpenSSH's `match_hostname` for a hosts field that is not hashed: comma-separated
/// patterns, ASCII letters lower-cased, `*` / `?` wildcards; a matching `!pattern`, or a
/// pattern of [`PATTERN_MAX`] bytes or more, means the line names no host. `name` is in
/// lower case already.
fn pattern_list_matches(list: &[u8], name: &[u8]) -> bool {
    let mut positive = false;
    for item in list.split(|&b| b == b',') {
        let (negated, pattern) = match item.strip_prefix(b"!") {
            Some(pattern) => (true, pattern),
            None => (false, item),
        };
        if pattern.len() >= PATTERN_MAX {
            return false;
        }
        if wildcard_match(&pattern.to_ascii_lowercase(), name) {
            if negated {
                return false;
            }
            positive = true;
        }
    }
    positive
}

/// A hashed hosts field, `|1|salt|hash` (`ssh-keygen -H`): HMAC-SHA1 of `name` keyed
/// with the 20-byte salt. OpenSSH compares the field with the base64 form it would
/// write; strict base64 (padded, canonical) decoding of both parts and a comparison of
/// the bytes says the same without formatting a string per line. The whole field is one
/// name: no list, no negation; anything else in it names no host.
fn hashed_name_is(field: &[u8], name: &[u8]) -> bool {
    let Some(rest) = field.strip_prefix(b"|1|") else {
        return false;
    };
    let Some(end) = rest.iter().position(|&b| b == b'|') else {
        return false;
    };
    let (Ok(salt), Ok(hash)) = (BASE64.decode(&rest[..end]), BASE64.decode(&rest[end + 1..])) else {
        return false;
    };
    if salt.len() != HASH_SALT_LEN {
        return false;
    }
    let Ok(mac) = <Hmac<Sha1> as KeyInit>::new_from_slice(&salt) else {
        return false;
    };
    mac.chain_update(name).verify_slice(&hash).is_ok()
}

/// Whether a line's hosts field names one of `names` (OpenSSH's `match_maybe_hashed`): a
/// field that starts with `|` is one hashed name, any other a pattern list.
fn names_host(hosts: &[u8], names: &[Vec<u8>]) -> bool {
    names.iter().any(|name| {
        if hosts.starts_with(b"|") {
            hashed_name_is(hosts, name)
        } else {
            pattern_list_matches(hosts, name)
        }
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Marker {
    None,
    CertAuthority,
    Revoked,
}

/// A known_hosts line that is not blank, a comment or void.
struct Entry<'a> {
    /// 1-based.
    line: usize,
    marker: Marker,
    hosts: &'a [u8],
    /// The key type field, when the line has one.
    key_type: Option<&'a [u8]>,
    /// The base64 field, after the key type, when the line has one.
    key: Option<&'a [u8]>,
}

/// The entries of `text`, read as OpenSSH reads them: fields separated by runs of spaces
/// or tabs (leading ones skipped, a CR before the line end dropped), a first field
/// starting with `#` makes a comment, an optional marker (`@cert-authority` or
/// `@revoked`, only one; any other `@word` voids the line), then the hosts field, the key
/// type and the base64 key (the type must be the key's own, see [`parse_key`]).
fn entries(text: &[u8]) -> impl Iterator<Item = Entry<'_>> {
    text.split(|&b| b == b'\n').enumerate().filter_map(|(i, line)| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let mut fields = line
            .split(|&b| b == b' ' || b == b'\t')
            .filter(|f| !f.is_empty());
        let first = fields.next()?;
        let marker = match first {
            b"@cert-authority" => Marker::CertAuthority,
            b"@revoked" => Marker::Revoked,
            _ if first.starts_with(b"@") || first.starts_with(b"#") => return None,
            _ => Marker::None,
        };
        let hosts = if marker == Marker::None {
            first
        } else {
            fields.next().filter(|f| !f.starts_with(b"@"))?
        };
        Some(Entry {
            line: i + 1,
            marker,
            hosts,
            key_type: fields.next(),
            key: fields.next(),
        })
    })
}

fn parse_key_data(b64: &[u8]) -> Result<PublicKey, String> {
    let b64 = std::str::from_utf8(b64).map_err(|_| "the key is not base64".to_string())?;
    russh::keys::parse_public_key_base64(b64).map_err(|e| e.to_string())
}

/// The key of a line. Its type field must be the name of the key's own algorithm
/// (`sshkey_read`: "ensure type of blob matches type at start of line", else
/// `SSH_ERR_KEY_TYPE_MISMATCH`, and OpenSSH drops the line as invalid, #844). Where
/// OpenSSH skips such a line, this one is an error that fails the file, like a key that
/// does not parse: it may be the server's record.
fn parse_key(label: Option<&[u8]>, b64: &[u8]) -> Result<PublicKey, String> {
    let key = parse_key_data(b64)?;
    let own = key.algorithm();
    if label != Some(own.as_str().as_bytes()) {
        return Err(format!(
            "the key type field does not name the key (a {} key): ssh drops such a line",
            own.as_str()
        ));
    }
    Ok(key)
}

/// What one file records for the looked-up names.
#[derive(Default)]
struct Records {
    /// The keys of the lines without marker that apply, with their 1-based line.
    keys: Vec<(usize, PublicKey)>,
    /// The first `@cert-authority` line that applies.
    cert_authority: Option<usize>,
}

/// The lines of `text` that apply to one of `names`. A key that does not parse on such a
/// line fails the file (it may be the server's record; OpenSSH skips it): the error names
/// the line. A line without a key field is skipped, as OpenSSH does; lines that do not
/// apply are not read further.
fn records(text: &[u8], names: &[Vec<u8>]) -> Result<Records, (usize, String)> {
    let mut out = Records::default();
    for entry in entries(text).filter(|e| names_host(e.hosts, names)) {
        match entry.marker {
            Marker::None => {
                if let Some(b64) = entry.key {
                    out.keys.push((entry.line, parse_key(entry.key_type, b64).map_err(|e| (entry.line, e))?));
                }
            }
            Marker::CertAuthority => {
                out.cert_authority.get_or_insert(entry.line);
            }
            Marker::Revoked => {}
        }
    }
    Ok(out)
}

/// The line of `text` that marks `key` `@revoked`, whatever its host pattern and with
/// tabs after the marker too, and whatever its type field says (stricter than OpenSSH,
/// which applies it to the hosts it names, with a space after the marker, and drops a line
/// whose type field is not its key's). A line whose key does not parse cannot hold the
/// presented key, which did.
fn revoked_line(text: &[u8], key: &PublicKey) -> Option<usize> {
    entries(text)
        .find(|e| {
            e.marker == Marker::Revoked
                && e.key
                    .and_then(|b64| parse_key_data(b64).ok())
                    .is_some_and(|k| k.key_data() == key.key_data())
        })
        .map(|e| e.line)
}

/// What one file says about the presented key.
enum FileVerdict {
    /// The file marks the presented key `@revoked` (the reason names the line).
    Revoked(String),
    /// The file records the presented key for the host, whatever else it records for
    /// it (OpenSSH accepts any recorded key: one name may stand for several servers).
    Known,
    /// Nothing recorded for the host.
    Unknown,
    /// Keys recorded for the host, none the presented one, one of them of its type: the
    /// offending entry (`<file>:<line>`, the first such key).
    Changed(String),
    /// Keys recorded for the host, all of other types than the presented one: the first.
    OtherTypes(String),
    /// No key recorded for the host, but a certificate authority (the reason names the
    /// line): host certificates are not checked.
    CertAuthority(String),
    Unverifiable(String),
}

impl FileVerdict {
    fn reason(&self, of_revoked: bool) -> Option<&str> {
        match self {
            FileVerdict::Revoked(reason) if of_revoked => Some(reason.as_str()),
            FileVerdict::Unverifiable(reason) if !of_revoked => Some(reason.as_str()),
            _ => None,
        }
    }
}

/// The bytes of `path`, `None` when it does not exist. Any other failure (no permission,
/// not a regular file, larger than [`KNOWN_HOSTS_MAX`]) is the reason the host key cannot
/// be checked, naming the file; for a global file it reads as absent (ssh skips a file it
/// cannot open).
fn read_file(path: &Path, source: Source) -> Result<Option<Vec<u8>>, String> {
    match super::read_bounded(path, KNOWN_HOSTS_MAX) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) if source == Source::Global => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// A known_hosts file as read once for a check.
struct ReadFile<'a> {
    path: &'a Path,
    text: Result<Option<Vec<u8>>, String>,
}

/// The keys `path` records for `names` (none when the file does not exist).
fn recorded_keys(path: &Path, source: Source, names: &[Vec<u8>]) -> Vec<PublicKey> {
    match read_file(path, source) {
        Ok(Some(text)) => records(&text, names)
            .map(|r| r.keys.into_iter().map(|(_, k)| k).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Compares the presented key with every key the file records for the host, whatever
/// its algorithm (russh's `check_known_hosts_path` reads a key of another algorithm as
/// unknown).
fn check_file(file: &ReadFile, names: &[Vec<u8>], key: &PublicKey) -> FileVerdict {
    let path = file.path;
    let text = match &file.text {
        Ok(Some(text)) => text,
        Ok(None) => return FileVerdict::Unknown,
        Err(reason) => return FileVerdict::Unverifiable(reason.clone()),
    };
    if let Some(line) = revoked_line(text, key) {
        return FileVerdict::Revoked(format!(
            "{}:{line} marks key {} as @revoked",
            path.display(),
            fingerprint(key)
        ));
    }
    let recorded = match records(text, names) {
        Ok(recorded) => recorded,
        Err((line, e)) => {
            return FileVerdict::Unverifiable(format!("{}:{line}: {e}", path.display()));
        }
    };
    // Parsed RSA keys are all `Rsa { hash: None }`; ECDSA curves are distinct
    // algorithms, as in OpenSSH.
    let (keys, presented) = (recorded.keys, key.algorithm());
    let at = |line: usize| format!("{}:{line}", path.display());
    if keys.is_empty() {
        match recorded.cert_authority {
            Some(line) => FileVerdict::CertAuthority(format!(
                "{}:{line} names a certificate authority for this host (@cert-authority), \
                 and host certificates are not checked: record the server's own key in \
                 known_hosts to connect",
                path.display()
            )),
            None => FileVerdict::Unknown,
        }
    } else if keys.iter().any(|(_, k)| k.key_data() == key.key_data()) {
        FileVerdict::Known
    } else if let Some((line, _)) = keys.iter().find(|(_, k)| k.algorithm() == presented) {
        FileVerdict::Changed(at(*line))
    } else {
        FileVerdict::OtherTypes(at(keys[0].0))
    }
}

/// The verdict of the files taken together for `names` (see [`KnownHosts::verify`]).
fn combined_verdict(files: &[ReadFile], names: &[Vec<u8>], key: &PublicKey) -> HostKeyVerdict {
    let verdicts: Vec<FileVerdict> = files.iter().map(|f| check_file(f, names, key)).collect();
    let fingerprint = fingerprint(key);
    let any = |want: fn(&FileVerdict) -> bool| verdicts.iter().any(want);
    let reasons = |of_revoked: bool| -> String {
        let found: Vec<&str> = verdicts.iter().filter_map(|v| v.reason(of_revoked)).collect();
        found.join("; ")
    };
    // Revoked > Changed > Unverifiable > Known > OtherTypes (Changed) > CertAuthority
    // (refused) > Unknown. An unreadable file may record the presented key, so it
    // outranks OtherTypes but not a same-type conflict.
    if any(|v| matches!(v, FileVerdict::Revoked(_))) {
        return HostKeyVerdict::Revoked {
            reason: reasons(true),
        };
    }
    let first = |want: fn(&FileVerdict) -> Option<&String>| verdicts.iter().find_map(want).cloned();
    if let Some(offending) = first(|v| match v {
        FileVerdict::Changed(at) => Some(at),
        _ => None,
    }) {
        return HostKeyVerdict::Changed {
            fingerprint,
            offending,
        };
    }
    if any(|v| matches!(v, FileVerdict::Unverifiable(_))) {
        return HostKeyVerdict::Unverifiable {
            reason: reasons(false),
        };
    }
    if any(|v| matches!(v, FileVerdict::Known)) {
        return HostKeyVerdict::Known;
    }
    if let Some(offending) = first(|v| match v {
        FileVerdict::OtherTypes(at) => Some(at),
        _ => None,
    }) {
        return HostKeyVerdict::Changed {
            fingerprint,
            offending,
        };
    }
    match verdicts.iter().find_map(|v| match v {
        FileVerdict::CertAuthority(reason) => Some(reason.clone()),
        _ => None,
    }) {
        Some(reason) => HostKeyVerdict::Unverifiable { reason },
        None => HostKeyVerdict::Unknown { fingerprint },
    }
}

impl KnownHosts {
    /// The check of a host whose ssh config says `settings`: the user files it sets (or
    /// [`KnownHosts::system`]'s), the global files it sets (or `system`'s), then the app
    /// file, and its `HostKeyAlias`. Fails with the reason a `UserKnownHostsFile` could
    /// not be expanded: a file of the user's that is not read could record another key.
    pub fn for_host(&self, settings: &HostKeySettings) -> Result<HostKeyCheck, String> {
        let defaults = self.system.clone().unwrap_or_default();
        let user = match &settings.user_files {
            Some(set) => set.clone()?,
            None => defaults.user,
        };
        let global = settings.global_files.clone().unwrap_or(defaults.global);
        let files = user
            .into_iter()
            .map(|p| (p, Source::Own))
            .chain(global.into_iter().map(|p| (p, Source::Global)))
            .chain(std::iter::once((self.app.clone(), Source::Own)))
            .collect();
        Ok(HostKeyCheck {
            files,
            app: self.app.clone(),
            alias: settings.alias.clone(),
        })
    }

    fn plain(&self) -> HostKeyCheck {
        self.for_host(&HostKeySettings::default())
            .expect("no user file to expand")
    }

    /// [`HostKeyCheck::verify`] of a host the ssh config says nothing about.
    pub fn verify(&self, host: &str, port: u16, key: &PublicKey) -> HostKeyVerdict {
        self.plain().verify(host, port, key)
    }

    /// [`HostKeyCheck::host_key_algorithms`] of a host the ssh config says nothing about.
    pub fn host_key_algorithms(&self, host: &str, port: u16) -> Vec<Algorithm> {
        self.plain().host_key_algorithms(host, port)
    }

    /// [`HostKeyCheck::trust`] of a host the ssh config says nothing about.
    pub fn trust(&self, host: &str, port: u16, key: &PublicKey) -> AppResult<()> {
        self.plain().trust(host, port, key)
    }
}

impl HostKeyCheck {
    /// The `HostKeyAlias` the key goes under, if any.
    pub fn alias(&self) -> Option<&str> {
        self.alias.as_deref()
    }

    /// The names `host:port` is looked up under: the alias alone when there is one, as
    /// OpenSSH (no port, no address spelling; lower-cased like every looked-up name).
    fn names(&self, host: &str, port: u16) -> Vec<Vec<u8>> {
        match &self.alias {
            Some(alias) => vec![alias.to_ascii_lowercase().into_bytes()],
            None => lookup_names(host, port),
        }
    }

    /// Checks the presented key against every file taken together (user files, global
    /// files, the app file), so that how the keys are split between them does not raise a
    /// false alarm. Refused (Revoked, never a trust prompt) when any file marks it
    /// `@revoked`, whatever the host pattern. Known when some file records the key and no
    /// file records another key of its type without it (OpenSSH: a conflicting key in any
    /// file read is a changed key). Keys of other types alone do not contradict a file that
    /// records the presented key; when no file does, they make it Changed (the client asks
    /// for the recorded types first, and OpenSSH also says changed). A host with no key
    /// recorded but a `@cert-authority` line is refused (Unverifiable), never offered for
    /// trust. Off port 22 and without `HostKeyAlias`, a host with nothing under
    /// `[host]:port` is Known when the files, looked up by the bare name, say Known (as
    /// OpenSSH), and Unknown otherwise.
    ///
    /// Lines are matched as OpenSSH matches them (module docs). On those lines this never
    /// accepts a key OpenSSH would refuse (OpenSSH accepts any recorded key of the host
    /// that is not revoked), and it reports a change wherever OpenSSH does.
    pub fn verify(&self, host: &str, port: u16, key: &PublicKey) -> HostKeyVerdict {
        // Each file is read once for both lookups below.
        let files: Vec<ReadFile> = self
            .files
            .iter()
            .map(|(path, source)| ReadFile {
                path,
                text: read_file(path, *source),
            })
            .collect();
        let verdict = combined_verdict(&files, &self.names(host, port), key);
        // Off port 22 with nothing recorded under `[host]:port`, OpenSSH accepts the key
        // recorded under the bare name ("checking without port identifier"); another key
        // there leaves the host unknown, never changed. Only OpenSSH's own name: this may
        // only make a host Known, so it is not widened to the other spellings. Never with
        // an alias (`sshconnect.c`: `options.host_key_alias == NULL`).
        let bare = [openssh_name(host).into_bytes()];
        if port != 22
            && self.alias.is_none()
            && matches!(verdict, HostKeyVerdict::Unknown { .. })
            && combined_verdict(&files, &bare, key) == HostKeyVerdict::Known
        {
            return HostKeyVerdict::Known;
        }
        verdict
    }

    /// Algorithms of the keys recorded for `host:port` in the files, in file order,
    /// without duplicates. Unreadable files are skipped (`verify` reports them).
    pub fn host_key_algorithms(&self, host: &str, port: u16) -> Vec<Algorithm> {
        let names = self.names(host, port);
        let mut out: Vec<Algorithm> = Vec::new();
        for key in self
            .files
            .iter()
            .flat_map(|(p, source)| recorded_keys(p, *source, &names))
        {
            let alg = key.algorithm();
            if !out.contains(&alg) {
                out.push(alg);
            }
        }
        out
    }

    /// Appends the key to the app file, in the form OpenSSH writes (its name for the host,
    /// `[name]:port` off port 22, the alias alone with `HostKeyAlias`; not hashed). Never
    /// touches a user or global file nor rewrites a line. A name known_hosts would not
    /// read back as itself is refused (Invalid). The file (and a missing folder) is
    /// created owner-only before russh opens it, which would create it readable by all; a
    /// symbolic link in its place is refused rather than written through.
    pub fn trust(&self, host: &str, port: u16, key: &PublicKey) -> AppResult<()> {
        let (name, port) = match &self.alias {
            Some(alias) => (alias.to_ascii_lowercase(), 22),
            None => (openssh_name(host), port),
        };
        if !is_plain_name(&name) {
            return Err(AppError::new(
                ErrorKind::Invalid,
                format!("cannot record a host key for {name:?}: not a plain host name"),
            ));
        }
        let io = |e: std::io::Error| AppError::new(ErrorKind::Io, e.to_string());
        if let Some(parent) = self.app.parent() {
            crate::private_fs::create_private_dir_all(parent).map_err(io)?;
        }
        crate::private_fs::ensure_regular_file(&self.app).map_err(io)?;
        russh::keys::known_hosts::learn_known_hosts_path(&name, port, key, &self.app)
            .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::{Algorithm, PrivateKey};

    fn key() -> PublicKey {
        PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
            .unwrap()
            .public_key()
            .clone()
    }

    fn kh(dir: &Path) -> KnownHosts {
        KnownHosts {
            system: None,
            app: dir.join("app").join("known_hosts"),
        }
    }

    /// One user file, no global one.
    fn user_only(path: PathBuf) -> SshFiles {
        SshFiles {
            user: vec![path],
            global: Vec::new(),
        }
    }

    /// `path:line` as a Changed verdict names it.
    fn at(path: &Path, line: usize) -> String {
        format!("{}:{line}", path.display())
    }

    #[test]
    fn unknown_then_trusted_then_known() {
        let dir = tempfile::tempdir().unwrap();
        let (kh, k) = (kh(dir.path()), key());
        match kh.verify("db.example", 22, &k) {
            HostKeyVerdict::Unknown { fingerprint } => assert!(fingerprint.starts_with("SHA256:")),
            other => panic!("expected Unknown, got {other:?}"),
        }
        kh.trust("db.example", 22, &k).unwrap();
        assert_eq!(kh.verify("db.example", 22, &k), HostKeyVerdict::Known);
    }

    #[cfg(unix)]
    #[test]
    fn app_file_is_created_owner_only_and_never_through_a_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let dir = tempfile::tempdir().unwrap();
        let (kh, k) = (kh(dir.path()), key());
        kh.trust("db.example", 22, &k).unwrap();
        assert_eq!(mode(&kh.app), 0o600);
        assert_eq!(mode(kh.app.parent().unwrap()), 0o700);
        // A symbolic link in its place is refused and its target left untouched.
        let target = dir.path().join("target");
        std::fs::write(&target, "").unwrap();
        std::fs::remove_file(&kh.app).unwrap();
        std::os::unix::fs::symlink(&target, &kh.app).unwrap();
        assert_eq!(kh.trust("db.example", 22, &k).unwrap_err().kind, ErrorKind::Io);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "");
        // A dangling one too: nothing is created where it points.
        std::fs::remove_file(&target).unwrap();
        assert_eq!(kh.trust("db.example", 22, &k).unwrap_err().kind, ErrorKind::Io);
        assert!(!target.exists());
    }

    #[test]
    fn changed_host_key_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let (kh, k1, k2) = (kh(dir.path()), key(), key());
        kh.trust("db.example", 22, &k1).unwrap();
        let before = std::fs::read_to_string(&kh.app).unwrap();
        assert_eq!(
            kh.verify("db.example", 22, &k2),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&k2),
                offending: at(&kh.app, 2),
            }
        );
        assert_eq!(std::fs::read_to_string(&kh.app).unwrap(), before);
    }

    #[test]
    fn system_file_is_read_and_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys_known_hosts");
        let k = key();
        russh::keys::known_hosts::learn_known_hosts_path("db.example", 22, &k, &sys).unwrap();
        let before = std::fs::read_to_string(&sys).unwrap();
        let kh = KnownHosts {
            system: Some(user_only(sys.clone())),
            ..kh(dir.path())
        };
        assert_eq!(kh.verify("db.example", 22, &k), HostKeyVerdict::Known);
        let other = key();
        kh.trust("other.example", 22, &other).unwrap();
        assert_eq!(std::fs::read_to_string(&sys).unwrap(), before);
        assert!(
            std::fs::read_to_string(&kh.app)
                .unwrap()
                .contains("other.example")
        );
    }

    #[test]
    fn non_default_port_entries() {
        let dir = tempfile::tempdir().unwrap();
        let (kh, k) = (kh(dir.path()), key());
        kh.trust("db.example", 2222, &k).unwrap();
        assert_eq!(kh.verify("db.example", 2222, &k), HostKeyVerdict::Known);
        assert!(matches!(
            kh.verify("db.example", 22, &k),
            HostKeyVerdict::Unknown { .. }
        ));
    }

    #[test]
    fn garbage_matching_line_is_unverifiable_even_if_app_knows_key() {
        let dir = tempfile::tempdir().unwrap();
        let k = key();
        let sys = dir.path().join("sys");
        std::fs::write(&sys, "db.example ssh-ed25519 !!!notbase64!!!\n").unwrap();
        let kh = KnownHosts {
            system: Some(user_only(sys.clone())),
            ..kh(dir.path())
        };
        kh.trust("db.example", 22, &k).unwrap();
        match kh.verify("db.example", 22, &k) {
            HostKeyVerdict::Unverifiable { reason } => assert!(reason.contains("sys")),
            other => panic!("expected Unverifiable, got {other:?}"),
        }
    }

    /// `sshkey_read` refuses a line whose type field is not its key's own (OpenSSH
    /// `sshkey.c`, "ensure type of blob matches type at start of line"): ssh drops it, this
    /// reader refuses the file naming the line, never reads the key as recorded (#844).
    #[test]
    fn a_key_line_whose_type_label_is_not_its_keys_is_refused() {
        let k = key();
        let good = k.to_openssh().unwrap();
        let verdict = |line: String| verdict_with(format!("db.example {line}\n"), "db.example", 22, &k);
        assert_eq!(outcome(&verdict(good.clone())), "Known");
        for label in ["ssh-rsa", "ecdsa-sha2-nistp256", "ssh-ed2551", "SSH-ED25519", "x"] {
            let bad = good.replacen("ssh-ed25519", label, 1);
            match verdict(bad) {
                HostKeyVerdict::Unverifiable { reason } => {
                    assert!(reason.contains(":1:") && reason.contains("type field"), "{label}: {reason}")
                }
                other => panic!("{label}: {other:?}"),
            }
        }
    }

    #[test]
    fn missing_system_file_is_nothing_known() {
        let dir = tempfile::tempdir().unwrap();
        let k = key();
        let kh = KnownHosts {
            system: Some(user_only(dir.path().join("absent"))),
            ..kh(dir.path())
        };
        assert!(matches!(
            kh.verify("h", 22, &k),
            HostKeyVerdict::Unknown { .. }
        ));
        kh.trust("h", 22, &k).unwrap();
        assert_eq!(kh.verify("h", 22, &k), HostKeyVerdict::Known);
    }

    /// A fixed RSA public key (generating one is slow in debug builds).
    const RSA_PUB: &str = "AAAAB3NzaC1yc2EAAAADAQABAAABAQDXkbuvYN3N6Sx24+wNWKlKIMFDAMvbnZ2lJckza6l9AZWH8UxTznFEOdlyalb+9mh5hkV9B3hKfJnchBcezO9PGTNyBqJEem1kQPQSF+nlU6f2zMFFD1VQ/JCtHoLifzDhu/J/a9CT8OVnsvfBP3NQtkNh5WSgo14o0B8Q/tiu4itnsEEaJ58k4Pvb/vXkdX68Ec/LH/6625KwY/2wEAW4KaxqtEIfbyW70xGmSAFvWOi3Ec/NhBuX7x//ejyD6b9SyCALEaYk9Fvrdg6EfEFflJ5QXSZQ3P62qCZuq/6Ryu3UoJ1FSR90saBo93nDI4lnjT8oUp1LxuU5UpnjY8AV";

    fn rsa_key() -> PublicKey {
        russh::keys::parse_public_key_base64(RSA_PUB).unwrap()
    }

    fn ecdsa_key() -> PublicKey {
        let alg = Algorithm::Ecdsa {
            curve: russh::keys::EcdsaCurve::NistP256,
        };
        PrivateKey::random(&mut rand::rng(), alg)
            .unwrap()
            .public_key()
            .clone()
    }

    #[test]
    fn key_of_another_algorithm_than_the_recorded_one_is_changed() {
        let dir = tempfile::tempdir().unwrap();
        let (kh, recorded) = (kh(dir.path()), key());
        kh.trust("db.example", 22, &recorded).unwrap();
        let before = std::fs::read_to_string(&kh.app).unwrap();
        let presented = rsa_key();
        assert_eq!(
            kh.verify("db.example", 22, &presented),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&presented),
                offending: at(&kh.app, 2),
            }
        );
        assert_eq!(std::fs::read_to_string(&kh.app).unwrap(), before);
        // Same in the system file.
        let sys = dir.path().join("sys");
        std::fs::write(&sys, format!("db.example ssh-rsa {RSA_PUB}\n")).unwrap();
        let kh = KnownHosts {
            system: Some(user_only(sys.clone())),
            app: dir.path().join("none"),
        };
        let ed = key();
        assert_eq!(
            kh.verify("db.example", 22, &ed),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&ed),
                offending: at(&sys, 1),
            }
        );
    }

    #[test]
    fn any_recorded_key_of_the_host_matches() {
        let dir = tempfile::tempdir().unwrap();
        let (kh, ed, ec) = (kh(dir.path()), key(), ecdsa_key());
        kh.trust("db.example", 22, &ed).unwrap();
        kh.trust("db.example", 22, &ec).unwrap();
        assert_eq!(kh.verify("db.example", 22, &ec), HostKeyVerdict::Known);
        assert_eq!(kh.verify("db.example", 22, &ed), HostKeyVerdict::Known);
        // Another host's keys say nothing about this one.
        assert!(matches!(
            kh.verify("other.example", 22, &ec),
            HostKeyVerdict::Unknown { .. }
        ));
    }

    #[test]
    fn recorded_algorithms_of_both_files() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys");
        std::fs::write(&sys, format!("db.example ssh-rsa {RSA_PUB}\n")).unwrap();
        let kh = KnownHosts {
            system: Some(user_only(sys)),
            ..kh(dir.path())
        };
        kh.trust("db.example", 22, &ecdsa_key()).unwrap();
        kh.trust("other.example", 22, &key()).unwrap();
        assert_eq!(
            kh.host_key_algorithms("db.example", 22),
            vec![
                Algorithm::Rsa { hash: None },
                Algorithm::Ecdsa {
                    curve: russh::keys::EcdsaCurve::NistP256
                }
            ]
        );
        assert!(kh.host_key_algorithms("nowhere.example", 22).is_empty());
    }

    #[test]
    fn preferred_algorithms_put_the_recorded_ones_first() {
        let default: Vec<Algorithm> = russh::Preferred::DEFAULT.key.to_vec();
        assert_eq!(preferred_host_key_algorithms(&[]), default);
        let p256 = Algorithm::Ecdsa {
            curve: russh::keys::EcdsaCurve::NistP256,
        };
        let prefs = preferred_host_key_algorithms(std::slice::from_ref(&p256));
        assert_eq!(prefs[0], p256);
        assert_eq!(prefs[1], Algorithm::Ed25519);
        assert_eq!(prefs.len(), default.len());
        // An ssh-rsa entry prefers every RSA signature variant, strongest first.
        let prefs = preferred_host_key_algorithms(&[Algorithm::Rsa { hash: None }]);
        assert_eq!(
            prefs[..3],
            [
                Algorithm::Rsa {
                    hash: Some(HashAlg::Sha512)
                },
                Algorithm::Rsa {
                    hash: Some(HashAlg::Sha256)
                },
                Algorithm::Rsa { hash: None },
            ]
        );
        assert_eq!(prefs[3], Algorithm::Ed25519);
    }

    // Unix only: the file is made unreadable with mode 000, which Windows does not have.
    #[cfg(unix)]
    #[test]
    fn unreadable_file_is_unverifiable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (kh, k) = (kh(dir.path()), key());
        kh.trust("db.example", 22, &k).unwrap();
        std::fs::set_permissions(&kh.app, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&kh.app).is_ok() {
            eprintln!("skipped: running as root, chmod 000 does not deny reads");
            return;
        }
        let verdict = kh.verify("db.example", 22, &k);
        std::fs::set_permissions(&kh.app, std::fs::Permissions::from_mode(0o600)).unwrap();
        match verdict {
            HostKeyVerdict::Unverifiable { reason } => {
                assert!(reason.contains("known_hosts"), "{reason}")
            }
            other => panic!("expected Unverifiable, got {other:?}"),
        }
    }

    // Windows variant of the test above (no chmod there): another program holds the file
    // open without sharing, so it cannot be opened for reading.
    #[cfg(windows)]
    #[test]
    fn unreadable_file_is_unverifiable() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (kh, k) = (kh(dir.path()), key());
        kh.trust("db.example", 22, &k).unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&kh.app)
            .unwrap();
        let verdict = kh.verify("db.example", 22, &k);
        drop(held);
        match verdict {
            HostKeyVerdict::Unverifiable { reason } => {
                assert!(reason.contains("known_hosts"), "{reason}")
            }
            other => panic!("expected Unverifiable, got {other:?}"),
        }
    }

    #[test]
    fn changed_in_either_file_wins_over_known_in_the_other() {
        let dir = tempfile::tempdir().unwrap();
        let (k1, k2) = (key(), key());
        let sys = dir.path().join("sys");
        let kh = KnownHosts {
            system: Some(user_only(sys.clone())),
            ..kh(dir.path())
        };
        // system has k1, app has k2; presented k2 -> system Changed, app Known
        russh::keys::known_hosts::learn_known_hosts_path("h", 22, &k1, &sys).unwrap();
        kh.trust("h", 22, &k2).unwrap();
        assert_eq!(
            kh.verify("h", 22, &k2),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&k2),
                offending: at(&sys, 2),
            }
        );
        // presented k1 -> system Known, app Changed
        assert_eq!(
            kh.verify("h", 22, &k1),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&k1),
                offending: at(&kh.app, 2),
            }
        );
    }

    /// `KnownHosts` with a system file holding `sys` and an app file holding `app`
    /// (each a list of keys recorded for `db.example:22`).
    fn two_files(dir: &Path, sys: &[&PublicKey], app: &[&PublicKey]) -> KnownHosts {
        let kh = KnownHosts {
            system: Some(user_only(dir.join("sys"))),
            ..kh(dir)
        };
        for k in sys {
            let path = &kh.system.as_ref().unwrap().user[0];
            russh::keys::known_hosts::learn_known_hosts_path("db.example", 22, k, path).unwrap();
        }
        for k in app {
            kh.trust("db.example", 22, k).unwrap();
        }
        kh
    }

    #[test]
    fn other_algorithm_in_one_file_does_not_hide_the_key_known_by_the_other() {
        let (ed, rsa) = (key(), rsa_key());
        // System file: RSA; app file: the presented Ed25519 key.
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&rsa], &[&ed]);
        assert_eq!(kh.verify("db.example", 22, &ed), HostKeyVerdict::Known);
        assert_eq!(kh.verify("db.example", 22, &rsa), HostKeyVerdict::Known);
        // The other way round.
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&ed], &[&rsa]);
        assert_eq!(kh.verify("db.example", 22, &ed), HostKeyVerdict::Known);
        assert_eq!(kh.verify("db.example", 22, &rsa), HostKeyVerdict::Known);
        // ECDSA curves are distinct algorithms, like in OpenSSH.
        let p384 = PrivateKey::random(
            &mut rand::rng(),
            Algorithm::Ecdsa {
                curve: russh::keys::EcdsaCurve::NistP384,
            },
        )
        .unwrap()
        .public_key()
        .clone();
        let p256 = ecdsa_key();
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&p384], &[&p256]);
        assert_eq!(kh.verify("db.example", 22, &p256), HostKeyVerdict::Known);
    }

    #[test]
    fn same_algorithm_key_in_another_file_is_still_changed() {
        let (rsa, known, other) = (rsa_key(), key(), key());
        // System file: RSA + another Ed25519 key; app file: the presented Ed25519 key.
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&rsa, &other], &[&known]);
        let changed = |offending: String| HostKeyVerdict::Changed {
            fingerprint: fingerprint(&known),
            offending,
        };
        let sys = dir.path().join("sys");
        assert_eq!(kh.verify("db.example", 22, &known), changed(at(&sys, 3)));
        // The other way round: the conflicting key in the app file.
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&known], &[&rsa, &other]);
        assert_eq!(kh.verify("db.example", 22, &known), changed(at(&kh.app, 3)));
    }

    #[test]
    fn key_recorded_nowhere_is_changed_when_both_files_record_other_algorithms() {
        let (rsa, ec, presented) = (rsa_key(), ecdsa_key(), key());
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&rsa], &[&ec]);
        let before = std::fs::read_to_string(&kh.app).unwrap();
        assert_eq!(
            kh.verify("db.example", 22, &presented),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&presented),
                offending: at(&dir.path().join("sys"), 2),
            }
        );
        assert_eq!(std::fs::read_to_string(&kh.app).unwrap(), before);
    }

    #[test]
    fn same_algorithm_keys_in_one_file_accept_any_of_them() {
        // One name, several servers (OpenSSH accepts any recorded key): unchanged.
        let (k1, k2) = (key(), key());
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&k1, &k2], &[]);
        assert_eq!(kh.verify("db.example", 22, &k1), HostKeyVerdict::Known);
        assert_eq!(kh.verify("db.example", 22, &k2), HostKeyVerdict::Known);
        // A third key of the same algorithm is a change.
        let k3 = key();
        assert_eq!(
            kh.verify("db.example", 22, &k3),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&k3),
                offending: at(&dir.path().join("sys"), 2),
            }
        );
    }

    #[test]
    fn unreadable_entry_and_other_algorithm_elsewhere_is_unverifiable() {
        // The unparsable system line may record the presented key: never Known, never
        // offered for trust.
        let (rsa, ed) = (rsa_key(), key());
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys");
        std::fs::write(&sys, "db.example ssh-ed25519 !!!notbase64!!!\n").unwrap();
        let kh = KnownHosts {
            system: Some(user_only(sys)),
            ..kh(dir.path())
        };
        kh.trust("db.example", 22, &rsa).unwrap();
        assert!(matches!(
            kh.verify("db.example", 22, &ed),
            HostKeyVerdict::Unverifiable { .. }
        ));
        // A same-algorithm different key is a change whatever the other file holds.
        kh.trust("db.example", 22, &key()).unwrap();
        assert_eq!(
            kh.verify("db.example", 22, &ed),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&ed),
                offending: at(&kh.app, 3),
            }
        );
    }

    /// A marker line (`@revoked`, `@cert-authority`) for `key`.
    fn marker_line(marker: &str, hosts: &str, key: &PublicKey) -> String {
        format!("{marker} {hosts} {}\n", key.to_openssh().unwrap())
    }

    /// The verdict is a refusal naming the `@revoked` line (never a trust prompt).
    fn assert_revoked(verdict: &HostKeyVerdict, key: &PublicKey, line: &str) {
        match verdict {
            HostKeyVerdict::Revoked { reason } => {
                assert!(reason.contains(line), "{reason}");
                assert!(reason.contains("@revoked"), "{reason}");
                assert!(reason.contains(&fingerprint(key)), "{reason}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn revoked_key_alone_is_refused_and_never_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let k = key();
        let sys = dir.path().join("sys");
        // Whatever the host pattern, and with tabs between the fields.
        let line = marker_line("@revoked", "*", &k).replacen(' ', "\t", 2);
        std::fs::write(&sys, format!("# revoked keys\n{line}")).unwrap();
        let kh = KnownHosts {
            system: Some(user_only(sys)),
            ..kh(dir.path())
        };
        let verdict = kh.verify("db.example", 22, &k);
        assert_revoked(&verdict, &k, "sys:2");
        // The tunnel trusts only `Unknown` with the accepted fingerprint: accepting this
        // one writes nothing to the app file.
        let accept = fingerprint(&k);
        assert!(!matches!(
            &verdict,
            HostKeyVerdict::Unknown { fingerprint } if *fingerprint == accept
        ));
        assert!(!kh.app.exists());
    }

    #[test]
    fn revoked_key_is_refused_even_if_the_other_file_trusts_it() {
        let dir = tempfile::tempdir().unwrap();
        let k = key();
        let kh = two_files(dir.path(), &[], &[&k]);
        std::fs::write(
            &kh.system.as_ref().unwrap().user[0],
            marker_line("@revoked", "db.example", &k),
        )
        .unwrap();
        assert_revoked(&kh.verify("db.example", 22, &k), &k, "sys:1");
    }

    #[test]
    fn revoked_key_with_other_algorithms_recorded_is_refused() {
        // System file: `@revoked K` and an RSA key of the host; app file: K.
        let dir = tempfile::tempdir().unwrap();
        let (k, rsa) = (key(), rsa_key());
        let kh = two_files(dir.path(), &[&rsa], &[&k]);
        let sys = kh.system.as_ref().unwrap().user[0].clone();
        let recorded = std::fs::read_to_string(&sys).unwrap();
        let revoked = marker_line("@revoked", "db.example", &k);
        std::fs::write(&sys, format!("{revoked}{recorded}")).unwrap();
        assert_revoked(&kh.verify("db.example", 22, &k), &k, "sys:1");
        // Also when the app file revokes it.
        let dir = tempfile::tempdir().unwrap();
        let kh = two_files(dir.path(), &[&k], &[&rsa]);
        let app = std::fs::read_to_string(&kh.app).unwrap();
        std::fs::write(&kh.app, format!("{app}{revoked}")).unwrap();
        let line = format!("known_hosts:{}", app.lines().count() + 1);
        assert_revoked(&kh.verify("db.example", 22, &k), &k, &line);
    }

    #[test]
    fn revoked_lines_of_other_keys_change_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (k, other) = (key(), key());
        let kh = two_files(dir.path(), &[], &[&k]);
        let lines = format!(
            "@revoked * ssh-ed25519 !!!notbase64!!!\n{}",
            marker_line("@revoked", "db.example", &other)
        );
        std::fs::write(&kh.system.as_ref().unwrap().user[0], lines).unwrap();
        assert_eq!(kh.verify("db.example", 22, &k), HostKeyVerdict::Known);
    }

    #[test]
    fn cert_authority_keys_are_not_host_keys() {
        let dir = tempfile::tempdir().unwrap();
        let (ca, k) = (key(), key());
        let kh = two_files(dir.path(), &[], &[]);
        let sys = kh.system.as_ref().unwrap().user[0].clone();
        std::fs::write(&sys, marker_line("@cert-authority", "db.example", &ca)).unwrap();
        // The CA key presented as a host key is not known by its CA line, nor offered for
        // trust: the host is vouched for by a CA we cannot check (#548)...
        assert!(matches!(
            kh.verify("db.example", 22, &ca),
            HostKeyVerdict::Unverifiable { .. }
        ));
        // ...and a CA line does not contradict the host key trusted in the app file.
        kh.trust("db.example", 22, &k).unwrap();
        assert_eq!(kh.verify("db.example", 22, &k), HostKeyVerdict::Known);
    }

    /// A known_hosts line naming `host` hashed (`ssh-keygen -H`), with `salt`.
    fn hashed(host: &str, salt: &[u8]) -> String {
        let mac = <Hmac<Sha1> as KeyInit>::new_from_slice(salt)
            .unwrap()
            .chain_update(host)
            .finalize()
            .into_bytes();
        let b64 = data_encoding::BASE64;
        format!("|1|{}|{}", b64.encode(salt), b64.encode(&mac))
    }

    // ---- OpenSSH's matching rules (`sshd(8)`, "SSH_KNOWN_HOSTS FILE FORMAT"; OpenSSH's
    // hostfile.c and match.c). Unless a comment says we are stricter on purpose, each
    // expected outcome is what a real OpenSSH 10.0p2 client said for the same line
    // (`StrictHostKeyChecking=yes` against a test sshd, #548).

    /// The verdict for `host:port` presenting `presented` when the system known_hosts
    /// holds `text` (the app file is empty).
    fn verdict_with(text: impl AsRef<[u8]>, host: &str, port: u16, presented: &PublicKey) -> HostKeyVerdict {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys");
        std::fs::write(&sys, text.as_ref()).unwrap();
        let kh = KnownHosts {
            system: Some(user_only(sys)),
            app: dir.path().join("app"),
        };
        kh.verify(host, port, presented)
    }

    /// What the user gets: `Known`, `Unknown` (a trust prompt), `Changed` (refused as a
    /// changed key) or `Refused` (refused for another reason, never a trust prompt).
    fn outcome(verdict: &HostKeyVerdict) -> &'static str {
        match verdict {
            HostKeyVerdict::Known => "Known",
            HostKeyVerdict::Unknown { .. } => "Unknown",
            HostKeyVerdict::Changed { .. } => "Changed",
            HostKeyVerdict::Revoked { .. } | HostKeyVerdict::Unverifiable { .. } => "Refused",
        }
    }

    /// Checks each `(known_hosts lines, host, port, outcome)`, the presented key being a
    /// random Ed25519 key `{K}` and `{O}` another Ed25519 key.
    fn check_rules<S: AsRef<str>>(rules: &[(S, &str, u16, &str)]) {
        let (k, o) = (key(), key());
        let (kt, ot) = (k.to_openssh().unwrap(), o.to_openssh().unwrap());
        for (lines, host, port, want) in rules {
            let lines = lines.as_ref();
            let text = format!("{}\n", lines.replace("{K}", &kt).replace("{O}", &ot));
            let got = verdict_with(&text, host, *port, &k);
            assert_eq!(outcome(&got), *want, "{lines:?} for {host}:{port}: {got:?}");
        }
    }

    /// Host names are compared without ASCII case: OpenSSH lower-cases the name it looks up
    /// and every pattern (bytes A-Z only: `Ü` is not `ü`, `BüCHER` is `bücher`).
    #[test]
    fn rule_host_names_ignore_ascii_case() {
        check_rules(&[
            ("DB.Example {O}", "db.example", 22, "Changed"),
            ("db.example {O}", "DB.EXAMPLE", 22, "Changed"),
            ("DB.Example {K}", "db.example", 22, "Known"),
            ("[DB.example]:2222 {O}", "db.example", 2222, "Changed"),
            ("BüCHER.example {O}", "bücher.example", 22, "Changed"),
            ("bÜcher.example {O}", "bücher.example", 22, "Unknown"),
        ]);
    }

    /// Wildcards: in each comma-separated pattern `*` matches any run of bytes and `?`
    /// exactly one byte, against the looked-up name, which is `[host]:port` off port 22:
    /// so a bare pattern names port 22 only unless a `*` covers the rest.
    #[test]
    fn rule_wildcards() {
        check_rules(&[
            ("*.example {O}", "db.example", 22, "Changed"),
            ("*.example {K}", "db.example", 22, "Known"),
            ("d?.example {O}", "db.example", 22, "Changed"),
            ("D?.EXAMPLE {O}", "db.example", 22, "Changed"),
            ("*.example {O}", "db.example", 2222, "Unknown"),
            ("* {O}", "db.example", 2222, "Changed"),
            ("[db.example]:* {O}", "db.example", 2222, "Changed"),
            ("[*.example]:2222 {O}", "db.example", 2222, "Changed"),
            ("b?cher.example {O}", "bücher.example", 22, "Unknown"),
            ("b??cher.example {O}", "bücher.example", 22, "Changed"),
        ]);
    }

    /// Negation: a line with a `!pattern` that matches does not apply to the host, even
    /// when another of its patterns matches (so it cannot make the host Known either).
    /// `!!x` is the negation of the literal `!x`; a bare `!` matches nothing.
    #[test]
    fn rule_negation() {
        check_rules(&[
            ("*.example,!db.example {O}", "db.example", 22, "Unknown"),
            ("!db.example,*.example {K}", "db.example", 22, "Unknown"),
            ("!*.example,db.example {O}", "db.example", 22, "Unknown"),
            ("*,!DB.EXAMPLE {O}", "db.example", 22, "Unknown"),
            ("!other.example {O}", "db.example", 22, "Unknown"),
            ("!!db.example {O}", "db.example", 22, "Unknown"),
            ("!,db.example {O}", "db.example", 22, "Changed"),
            ("*.example,!other.example {O}", "db.example", 22, "Changed"),
        ]);
    }

    /// Ports: the server is looked up as `host` on port 22 and as `[host]:port` on any
    /// other port; a bare name does not cover another port, `[host]:22` is not port 22.
    #[test]
    fn rule_ports() {
        check_rules(&[
            ("[db.example]:2222 {O}", "db.example", 2222, "Changed"),
            ("db.example {O}", "db.example", 2222, "Unknown"),
            ("[db.example]:22 {O}", "db.example", 22, "Unknown"),
        ]);
    }

    /// Line syntax: fields separated by runs of spaces or tabs, leading blanks skipped, a
    /// line whose first non-blank is `#` ignored, the hosts field ending at the first
    /// blank (so `a, b` is the list `a,` then a field `b`), empty list items matching
    /// nothing, CR LF line ends.
    #[test]
    fn rule_line_syntax() {
        check_rules(&[
            ("a.example,db.example {O}", "db.example", 22, "Changed"),
            (",,db.example, {O}", "db.example", 22, "Changed"),
            ("a.example, db.example {O}", "db.example", 22, "Unknown"),
            ("db.example\t{O}", "db.example", 22, "Changed"),
            ("   db.example {O}", "db.example", 22, "Changed"),
            ("db.example {O}\r", "db.example", 22, "Changed"),
            ("#db.example {O}", "db.example", 22, "Unknown"),
            ("  # db.example {O}", "db.example", 22, "Unknown"),
        ]);
    }

    /// Names are compared as bytes once ASCII letters are lower-cased: no trailing-dot
    /// folding and no IDN (punycode) conversion.
    #[test]
    fn rule_names_are_bytes() {
        check_rules(&[
            ("db.example. {O}", "db.example", 22, "Unknown"),
            ("db.example {O}", "db.example.", 22, "Unknown"),
            ("xn--bcher-kva.example {O}", "bücher.example", 22, "Unknown"),
        ]);
    }

    /// IP addresses: OpenSSH looks an address given as the host up in its canonical form
    /// (`0:0::1` is `::1`, `FE80::1` is `fe80::1`). Stricter on purpose: the address as
    /// written is looked up too (what this app recorded before), so `0:0::1 {O}` is still
    /// a change where OpenSSH would ask.
    #[test]
    fn rule_ip_addresses() {
        check_rules(&[
            ("::1 {O}", "::1", 22, "Changed"),
            ("[::1]:2222 {O}", "::1", 2222, "Changed"),
            ("::1 {O}", "0:0::1", 22, "Changed"),
            ("FE80::1 {O}", "fe80::1", 22, "Changed"),
            ("fe80::1 {O}", "FE80::1", 22, "Changed"),
            ("[fe80::1]:2222 {O}", "FE80:0::1", 2222, "Changed"),
            ("0:0::1 {O}", "0:0::1", 22, "Changed"),
            ("10.0.0.1 {O}", "10.0.0.1", 22, "Changed"),
        ]);
    }

    /// IPv4 addresses in the forms `getaddrinfo` accepts (`inet_aton`: 1 to 4 parts, decimal,
    /// `0` octal or `0x` hex, the last filling the remaining bytes), which the connection
    /// reaches, are looked up as the address OpenSSH canonicalises them to; an
    /// IPv4-compatible IPv6 address also in glibc's spelling `::a.b.c.d` (#584 review).
    #[test]
    fn rule_ipv4_shorthand_and_compatible_forms() {
        check_rules(&[
            ("127.0.0.1 {O}", "127.1", 22, "Changed"),
            ("127.0.0.? {O}", "127.1", 22, "Changed"),
            ("127.0.0.1 {K}", "127.1", 22, "Known"),
            ("127.0.0.1 {O}", "0177.0.0.1", 22, "Changed"),
            ("127.0.0.1 {O}", "2130706433", 22, "Changed"),
            ("127.0.0.1 {O}", "0x7f.1", 22, "Changed"),
            ("8.0.0.1 {O}", "010.0.0.1", 22, "Changed"),
            ("[10.0.0.1]:2222 {O}", "10.1", 2222, "Changed"),
            ("::127.0.0.1 {O}", "0::7f00:1", 22, "Changed"),
            ("::7f00:1 {O}", "::127.0.0.1", 22, "Changed"),
            // Not addresses: looked up as written.
            ("0.0.0.8 {O}", "08", 22, "Unknown"),
            ("1.2.3.4 {O}", "1.2.3.4.5", 22, "Unknown"),
            ("0.0.1.0 {O}", "256.0", 22, "Unknown"),
        ]);
    }

    /// On a port other than 22 with nothing recorded under `[host]:port`, OpenSSH checks
    /// the bare name again ("checking without port identifier") and accepts the presented
    /// key recorded there; another key there leaves the host unknown, never changed.
    #[test]
    fn rule_bare_name_fallback_on_another_port() {
        check_rules(&[
            ("db.example {K}", "db.example", 2222, "Known"),
            ("*.EXAMPLE {K}", "db.example", 2222, "Known"),
            ("db.example {O}", "db.example", 2222, "Unknown"),
            ("db.example {K}\n[db.example]:2222 {O}", "db.example", 2222, "Changed"),
            ("[db.example]:2222 {K}", "db.example", 22, "Unknown"),
            ("::1 {K}", "0:0::1", 2222, "Known"),
            ("0:0::1 {K}", "0:0::1", 2222, "Unknown"),
        ]);
    }

    /// Hashed names (`|1|salt|hash`, `ssh-keygen -H`): the whole field is one hashed name
    /// (no list, no negation), HMAC-SHA1 keyed with the 20-byte salt over the looked-up
    /// name (lower case, `[host]:port` off port 22), compared in its base64 form.
    #[test]
    fn rule_hashed_names() {
        let salt = [7u8; 20];
        let h = |name: &str| hashed(name, &salt);
        check_rules(&[
            (format!("{} {{O}}", h("db.example")), "db.example", 22, "Changed"),
            (format!("{} {{K}}", h("db.example")), "db.example", 22, "Known"),
            (format!("{} {{O}}", h("db.example")), "DB.Example", 22, "Changed"),
            (format!("{} {{O}}", h("[db.example]:2222")), "db.example", 2222, "Changed"),
            (format!("{} {{O}}", h("db.example")), "db.example", 2222, "Unknown"),
            (format!("{} {{O}}", h("DB.example")), "db.example", 22, "Unknown"),
            (format!("{},db.example {{O}}", h("db.example")), "db.example", 22, "Unknown"),
            (format!("other.example,{} {{O}}", h("db.example")), "db.example", 22, "Unknown"),
            (format!("!{} {{O}}", h("db.example")), "db.example", 22, "Unknown"),
            (format!("{}|x {{O}}", h("db.example")), "db.example", 22, "Unknown"),
            (format!("{} {{O}}", h("db.example").trim_end_matches('=')), "db.example", 22, "Unknown"),
            (format!("{} {{O}}", hashed("db.example", &[7u8; 16])), "db.example", 22, "Unknown"),
            ("|1|!!!|!!! {O}".to_string(), "db.example", 22, "Unknown"),
        ]);
    }

    /// A pattern of 1023 bytes or more (not counting its `!`) voids the whole line, as
    /// OpenSSH's 1024-byte pattern buffer does, whatever its other patterns say.
    #[test]
    fn rule_overlong_pattern_voids_the_line() {
        let (fits, long) = ("x".repeat(1022), "x".repeat(1023));
        check_rules(&[
            (format!("db.example,{fits} {{O}}"), "db.example", 22, "Changed"),
            (format!("db.example,{long} {{O}}"), "db.example", 22, "Unknown"),
            (format!("db.example,!{fits} {{O}}"), "db.example", 22, "Changed"),
            (format!("db.example,!{long} {{O}}"), "db.example", 22, "Unknown"),
        ]);
    }

    /// Markers: only `@cert-authority` and `@revoked`, one per line; any other `@word`
    /// voids the line. `@revoked` is stricter than OpenSSH on purpose: it applies whatever
    /// the line's host pattern and with tabs after it (OpenSSH: matching hosts only, and
    /// only with a space after the marker).
    #[test]
    fn rule_markers() {
        check_rules(&[
            ("@bogus db.example {O}", "db.example", 22, "Unknown"),
            ("@revoked @revoked db.example {O}", "db.example", 22, "Unknown"),
            ("@REVOKED * {K}\ndb.example {K}", "db.example", 22, "Known"),
            ("@revoked other.example {K}\ndb.example {K}", "db.example", 22, "Refused"),
            ("@revoked\t*\t{K}\ndb.example {K}", "db.example", 22, "Refused"),
            ("@revoked db.example {O}\ndb.example {K}", "db.example", 22, "Known"),
        ]);
    }

    /// `@cert-authority` (host certificates are not supported): a CA line that applies to
    /// the host never makes it Known and turns what would be a trust prompt into a refusal
    /// naming the line. OpenSSH would ask there; but the real server would show a
    /// certificate we cannot check, so the prompt could only be clicked through blind.
    /// Plain lines keep their meaning beside it.
    #[test]
    fn rule_cert_authority_lines() {
        check_rules(&[
            ("@cert-authority db.example {O}", "db.example", 22, "Refused"),
            ("@cert-authority *.example {O}", "db.example", 22, "Refused"),
            ("@cert-authority *.example {K}", "db.example", 22, "Refused"),
            ("@cert-authority *.example,!db.example {O}", "db.example", 22, "Unknown"),
            ("@cert-authority other.example {O}", "db.example", 22, "Unknown"),
            ("@cert-authority * {O}\ndb.example {K}", "db.example", 22, "Known"),
            ("@cert-authority * {K}\ndb.example {O}", "db.example", 22, "Changed"),
        ]);
        let ca = key().to_openssh().unwrap();
        let text = format!("# CA\n@cert-authority *.example {ca}\n");
        match verdict_with(text, "db.example", 22, &key()) {
            HostKeyVerdict::Unverifiable { reason } => {
                assert!(reason.contains("sys:2"), "{reason}");
                assert!(reason.contains("@cert-authority"), "{reason}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// A key of another type than the recorded one is a change (OpenSSH 10.0 says so too),
    /// also when the record is a pattern; and the recorded type is the one asked for.
    #[test]
    fn rule_other_key_type_through_a_pattern_is_changed() {
        let rsa = rsa_key();
        let text = format!("*.EXAMPLE {}\n", key().to_openssh().unwrap());
        assert_eq!(outcome(&verdict_with(&text, "db.example", 22, &rsa)), "Changed");
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys");
        std::fs::write(&sys, format!("[*.example]:2222 ssh-rsa {RSA_PUB}\n")).unwrap();
        let kh = KnownHosts {
            system: Some(user_only(sys)),
            ..kh(dir.path())
        };
        assert_eq!(
            kh.host_key_algorithms("DB.example", 2222),
            vec![Algorithm::Rsa { hash: None }]
        );
    }

    /// A key that does not parse on a line that applies (through a pattern too) cannot be
    /// ruled out: the check fails closed and names the line.
    #[test]
    fn unparsable_key_on_a_pattern_line_is_unverifiable_naming_the_line() {
        let text = "# keys\n*.example ssh-ed25519 !!!notbase64!!!\n";
        match verdict_with(text, "db.example", 22, &key()) {
            HostKeyVerdict::Unverifiable { reason } => assert!(reason.contains("sys:2"), "{reason}"),
            other => panic!("expected Unverifiable, got {other:?}"),
        }
        // A line that does not apply is not read further.
        assert_eq!(outcome(&verdict_with(text, "db.other", 22, &key())), "Unknown");
    }

    /// The file is read as bytes: a line that is not UTF-8 (a Latin-1 comment or name) is
    /// read like any other and no longer makes the whole file unverifiable.
    #[test]
    fn lines_that_are_not_utf8_are_read_as_bytes() {
        let (k, o) = (key(), key());
        let mut text = b"# caf\xe9\nb\xfccher.example ".to_vec();
        text.extend_from_slice(o.to_openssh().unwrap().as_bytes());
        text.extend_from_slice(b"\ndb.example ");
        text.extend_from_slice(k.to_openssh().unwrap().as_bytes());
        text.extend_from_slice(b" caf\xe9\n");
        assert_eq!(verdict_with(&text, "db.example", 22, &k), HostKeyVerdict::Known);
        assert_eq!(outcome(&verdict_with(&text, "db.example", 22, &o)), "Changed");
    }

    /// "Trust" appends one line in the form OpenSSH writes: the looked-up name (lower case,
    /// canonical address), `[host]:port` off port 22, never hashed; earlier lines kept.
    #[test]
    fn trust_appends_the_openssh_form_of_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let kh = kh(dir.path());
        let (a, b, c) = (key(), key(), key());
        kh.trust("DB.Example", 22, &a).unwrap();
        kh.trust("0:0::1", 2222, &b).unwrap();
        kh.trust("FE80::1", 22, &c).unwrap();
        let line = |name: &str, k: &PublicKey| format!("{name} {}", k.to_openssh().unwrap());
        let text = std::fs::read_to_string(&kh.app).unwrap();
        // (russh's writer starts an empty file with a blank line.)
        assert_eq!(
            text.lines().filter(|l| !l.is_empty()).collect::<Vec<_>>(),
            [line("db.example", &a), line("[::1]:2222", &b), line("fe80::1", &c)]
        );
        assert_eq!(kh.verify("DB.EXAMPLE", 22, &a), HostKeyVerdict::Known);
        assert_eq!(kh.verify("::1", 2222, &b), HostKeyVerdict::Known);
        assert_eq!(kh.verify("fe80:0::1", 22, &c), HostKeyVerdict::Known);
    }

    /// An address is written in its canonical form, as OpenSSH writes it.
    #[test]
    fn trust_writes_the_canonical_address() {
        let dir = tempfile::tempdir().unwrap();
        let (kh, a, b) = (kh(dir.path()), key(), key());
        kh.trust("127.1", 22, &a).unwrap();
        kh.trust("0::7f00:1", 2222, &b).unwrap();
        let text = std::fs::read_to_string(&kh.app).unwrap();
        let names: Vec<&str> = text.lines().filter_map(|l| l.split(' ').next()).filter(|n| !n.is_empty()).collect();
        assert_eq!(names, ["127.0.0.1", "[::127.0.0.1]:2222"]);
        assert_eq!(kh.verify("127.0.0.1", 22, &a), HostKeyVerdict::Known);
    }

    /// A name that known_hosts would read back as something else (a pattern, a list, a
    /// negation, a marker, a comment, a hashed name, several fields or lines) is never
    /// written.
    #[test]
    fn trust_refuses_a_name_that_would_not_read_back_as_itself() {
        let dir = tempfile::tempdir().unwrap();
        let (kh, k) = (kh(dir.path()), key());
        for bad in [
            "",
            "a b",
            "a\tb",
            "db.example\n* ssh-ed25519 AAAA",
            "db\r",
            "a,b",
            "*.example",
            "d?.example",
            "!db.example",
            "#db",
            "@revoked",
            "|1|x|y",
        ] {
            let e = kh.trust(bad, 22, &k).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{bad:?}");
        }
        assert!(!kh.app.exists());
    }

    /// A file that cannot be read safely is never taken for an empty one: the key cannot
    /// be verified, and nothing is offered for trust.
    #[test]
    fn oversized_or_irregular_files_are_unverifiable() {
        let dir = tempfile::tempdir().unwrap();
        let k = key();
        let sys = dir.path().join("sys");
        let kh = KnownHosts {
            system: Some(user_only(sys.clone())),
            ..kh(dir.path())
        };
        kh.trust("db.example", 22, &k).unwrap();
        // Several hundred MiB (sparse): refused after KNOWN_HOSTS_MAX + 1 bytes.
        std::fs::File::create(&sys)
            .unwrap()
            .set_len(512 * 1024 * 1024)
            .unwrap();
        match kh.verify("db.example", 22, &k) {
            HostKeyVerdict::Unverifiable { reason } => {
                assert!(reason.contains("sys: larger than 16 MiB"), "{reason}")
            }
            other => panic!("expected Unverifiable, got {other:?}"),
        }
        assert!(kh.host_key_algorithms("db.example", 22).len() == 1);
        // A directory in its place.
        std::fs::remove_file(&sys).unwrap();
        std::fs::create_dir(&sys).unwrap();
        assert!(matches!(
            kh.verify("db.example", 22, &k),
            HostKeyVerdict::Unverifiable { .. }
        ));
    }

    /// A FIFO in place of the system file answers at once (Unverifiable) instead of
    /// waiting forever for a writer.
    #[cfg(unix)]
    #[test]
    fn a_fifo_known_hosts_does_not_block() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys");
        let c_path = std::ffi::CString::new(sys.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path; mkfifo only creates the node.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let kh = KnownHosts {
            system: Some(user_only(sys)),
            ..kh(dir.path())
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let k = key();
        std::thread::spawn(move || {
            let _ = tx.send(kh.verify("db.example", 22, &k));
        });
        let verdict = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("a FIFO must not block the check");
        match verdict {
            HostKeyVerdict::Unverifiable { reason } => {
                assert!(reason.ends_with("sys: not a regular file"), "{reason}")
            }
            other => panic!("expected Unverifiable, got {other:?}"),
        }
    }

    #[test]
    fn a_clone_checks_the_same_files() {
        let dir = tempfile::tempdir().unwrap();
        let (kh, k) = (kh(dir.path()), key());
        let copy = kh.clone();
        kh.trust("db.example", 22, &k).unwrap();
        assert_eq!(copy.verify("db.example", 22, &k), HostKeyVerdict::Known);
        assert_eq!(copy.app, kh.app);
    }

    // ---- The files OpenSSH reads (#601): `UserKnownHostsFile`, `GlobalKnownHostsFile`
    // (ssh_config(5)), `HostKeyAlias`, and the offending line of a changed key.

    /// A line recording `key` for `hosts`.
    fn key_line(hosts: &str, key: &PublicKey) -> String {
        format!("{hosts} {}\n", key.to_openssh().unwrap())
    }

    /// `KnownHosts` whose defaults are `user` and `global`, app file in `dir`.
    fn with_defaults(dir: &Path, user: Vec<PathBuf>, global: Vec<PathBuf>) -> KnownHosts {
        KnownHosts {
            system: Some(SshFiles { user, global }),
            ..kh(dir)
        }
    }

    #[test]
    fn default_files_are_openssh_ones() {
        let home = Path::new("/home/demo");
        let files = SshFiles::defaults(Some(home));
        assert_eq!(
            files.user,
            vec![home.join(".ssh/known_hosts"), home.join(".ssh/known_hosts2")]
        );
        assert_eq!(
            files.global,
            vec![
                PathBuf::from("/etc/ssh/ssh_known_hosts"),
                PathBuf::from("/etc/ssh/ssh_known_hosts2")
            ]
        );
        assert!(SshFiles::defaults(None).user.is_empty());
    }

    #[test]
    fn key_only_in_a_global_file_is_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let (global, k) = (dir.path().join("ssh_known_hosts2"), key());
        std::fs::write(&global, key_line("db.example", &k)).unwrap();
        let kh = with_defaults(dir.path(), Vec::new(), vec![dir.path().join("absent"), global.clone()]);
        assert_eq!(kh.verify("db.example", 22, &k), HostKeyVerdict::Known);
        assert_eq!(kh.host_key_algorithms("db.example", 22), vec![Algorithm::Ed25519]);
        // Set by the ssh config instead of the defaults: the same.
        let settings = HostKeySettings {
            global_files: Some(vec![global]),
            ..HostKeySettings::default()
        };
        let check = super::KnownHosts { system: None, app: dir.path().join("app") }.for_host(&settings).unwrap();
        assert_eq!(check.verify("db.example", 22, &k), HostKeyVerdict::Known);
    }

    #[test]
    fn changed_key_in_a_global_file_is_refused_naming_its_line() {
        let dir = tempfile::tempdir().unwrap();
        let (global, recorded, presented) = (dir.path().join("global"), key(), key());
        // A wildcard entry on line 2, a hashed one on line 3.
        let text = format!(
            "# managed\n{}{}",
            key_line("*.example,!other.example", &recorded),
            key_line(&hashed("db.test", &[7; 20]), &recorded)
        );
        std::fs::write(&global, text).unwrap();
        let kh = with_defaults(dir.path(), Vec::new(), vec![global.clone()]);
        // Even when the app file trusts the presented key.
        kh.trust("db.example", 22, &presented).unwrap();
        kh.trust("db.test", 22, &presented).unwrap();
        let changed = |offending: String| HostKeyVerdict::Changed {
            fingerprint: fingerprint(&presented),
            offending,
        };
        assert_eq!(kh.verify("db.example", 22, &presented), changed(at(&global, 2)));
        assert_eq!(kh.verify("db.test", 22, &presented), changed(at(&global, 3)));
        // Revoked in a global file: refused too.
        std::fs::write(&global, marker_line("@revoked", "*", &presented)).unwrap();
        assert_revoked(&kh.verify("db.example", 22, &presented), &presented, "global:1");
    }

    #[test]
    fn an_unreadable_global_file_is_skipped_an_unreadable_user_file_is_not() {
        let dir = tempfile::tempdir().unwrap();
        // A directory where a file is expected cannot be read as one.
        let unreadable = dir.path().join("a-directory");
        std::fs::create_dir(&unreadable).unwrap();
        let k = key();
        let kh = with_defaults(dir.path(), Vec::new(), vec![unreadable.clone()]);
        kh.trust("db.example", 22, &k).unwrap();
        assert_eq!(kh.verify("db.example", 22, &k), HostKeyVerdict::Known);
        let kh = with_defaults(dir.path(), vec![unreadable], Vec::new());
        assert!(matches!(
            kh.verify("db.example", 22, &k),
            HostKeyVerdict::Unverifiable { reason } if reason.contains("a-directory")
        ));
    }

    #[test]
    fn user_known_hosts_files_of_the_config_replace_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second, default) = (
            dir.path().join("first"),
            dir.path().join("second"),
            dir.path().join("default"),
        );
        let (k, other) = (key(), key());
        // The default file would call the key changed: it is not read any more.
        std::fs::write(&default, key_line("db.example", &other)).unwrap();
        std::fs::write(&second, key_line("db.example", &k)).unwrap();
        let kh = with_defaults(dir.path(), vec![default], Vec::new());
        assert!(matches!(kh.verify("db.example", 22, &k), HostKeyVerdict::Changed { .. }));
        let settings = HostKeySettings {
            user_files: Some(Ok(vec![first.clone(), second.clone()])),
            ..HostKeySettings::default()
        };
        let check = kh.for_host(&settings).unwrap();
        assert_eq!(check.verify("db.example", 22, &k), HostKeyVerdict::Known);
        // A conflicting key in the first file names it.
        std::fs::write(&first, format!("\n{}", key_line("db.example", &other))).unwrap();
        assert_eq!(
            check.verify("db.example", 22, &k),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&k),
                offending: at(&first, 2),
            }
        );
        // `UserKnownHostsFile none`: no user file at all.
        let none = HostKeySettings {
            user_files: Some(Ok(Vec::new())),
            ..HostKeySettings::default()
        };
        assert!(matches!(
            kh.for_host(&none).unwrap().verify("db.example", 22, &k),
            HostKeyVerdict::Unknown { .. }
        ));
        // A file the config names but this reader cannot expand: no check at all.
        let unusable = HostKeySettings {
            user_files: Some(Err("token %C is not supported".into())),
            ..HostKeySettings::default()
        };
        assert_eq!(kh.for_host(&unusable).err().as_deref(), Some("token %C is not supported"));
    }

    #[test]
    fn a_new_key_goes_to_the_app_file_only() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second, global) = (
            dir.path().join("first"),
            dir.path().join("second"),
            dir.path().join("global"),
        );
        std::fs::write(&second, "").unwrap();
        let kh = with_defaults(dir.path(), vec![dir.path().join("default")], vec![global.clone()]);
        let settings = HostKeySettings {
            user_files: Some(Ok(vec![first.clone(), second.clone()])),
            ..HostKeySettings::default()
        };
        let check = kh.for_host(&settings).unwrap();
        let k = key();
        assert!(matches!(check.verify("db.example", 22, &k), HostKeyVerdict::Unknown { .. }));
        check.trust("db.example", 22, &k).unwrap();
        assert_eq!(check.verify("db.example", 22, &k), HostKeyVerdict::Known);
        let app = std::fs::read_to_string(&kh.app).unwrap();
        // (russh starts a new file with an empty line.)
        assert!(app.trim_start().lines().count() == 1 && app.trim_start().starts_with("db.example "), "{app}");
        assert!(!first.exists() && !global.exists() && !dir.path().join("default").exists());
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "");
    }

    #[test]
    fn host_key_alias_is_the_only_name_looked_up_and_stored() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("user");
        let (k, other) = (key(), key());
        // Under the real name and port: another key, which the alias does not see.
        std::fs::write(&user, key_line("[10.0.0.5]:2222,10.0.0.5", &other)).unwrap();
        let kh = with_defaults(dir.path(), vec![user.clone()], Vec::new());
        let settings = HostKeySettings {
            alias: Some("Bastion-Key".into()),
            ..HostKeySettings::default()
        };
        let check = kh.for_host(&settings).unwrap();
        assert_eq!(check.alias(), Some("Bastion-Key"));
        assert!(matches!(check.verify("10.0.0.5", 2222, &k), HostKeyVerdict::Unknown { .. }));
        assert!(check.host_key_algorithms("10.0.0.5", 2222).is_empty());
        check.trust("10.0.0.5", 2222, &k).unwrap();
        let app = std::fs::read_to_string(&kh.app).unwrap();
        // (russh starts a new file with an empty line.)
        assert!(app.trim_start().lines().count() == 1 && app.trim_start().starts_with("bastion-key "), "{app}");
        assert_eq!(check.verify("10.0.0.5", 2222, &k), HostKeyVerdict::Known);
        // A conflicting key under the alias is a change, named.
        std::fs::write(&user, key_line("bastion-key", &other)).unwrap();
        assert_eq!(
            check.verify("10.0.0.5", 2222, &k),
            HostKeyVerdict::Changed {
                fingerprint: fingerprint(&k),
                offending: at(&user, 1),
            }
        );
        // No bare-name fallback with an alias: `bastion-key` alone, never `[…]:port`.
        std::fs::write(&user, "").unwrap();
        std::fs::write(&kh.app, key_line("[bastion-key]:2222", &k)).unwrap();
        assert!(matches!(check.verify("10.0.0.5", 2222, &k), HostKeyVerdict::Unknown { .. }));
    }
}
