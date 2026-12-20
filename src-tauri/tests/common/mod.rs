//! Shared helpers for the database integration tests (PostgreSQL, MySQL/MariaDB, MongoDB,
//! SQL Server, ClickHouse, Redis).
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use tablemax_lib::driver::tls::{SslConfig, SslMode, install_crypto_provider};
use tablemax_lib::driver::{ConnectParams, DriverKind};
use tablemax_lib::error::AppResult;
use tablemax_lib::secrets::{MemorySecretStore, SecretKey, SecretStore};
use tablemax_lib::store::{MongoAuth, MongoSettings};

/// An in-memory keyring that counts its reads.
#[derive(Default)]
pub struct CountingSecrets {
    inner: MemorySecretStore,
    gets: AtomicUsize,
}

impl CountingSecrets {
    /// Keyring reads so far.
    pub fn gets(&self) -> usize {
        self.gets.load(Ordering::SeqCst)
    }

    pub fn reset(&self) {
        self.gets.store(0, Ordering::SeqCst);
    }
}

impl SecretStore for CountingSecrets {
    fn available(&self) -> bool {
        true
    }
    fn set(&self, k: &SecretKey, v: &str) -> AppResult<()> {
        self.inner.set(k, v)
    }
    fn get(&self, k: &SecretKey) -> AppResult<Option<String>> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.inner.get(k)
    }
    fn delete(&self, k: &SecretKey) -> AppResult<()> {
        self.inner.delete(k)
    }
}

fn urls_from_env(var: &str) -> Vec<String> {
    let raw = std::env::var(var).unwrap_or_else(|_| {
        panic!("{var} is not set: run `pnpm test:rust` (scripts/test-dbs.sh up)")
    });
    let urls: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    assert!(
        !urls.is_empty(),
        "{var} is empty: run `pnpm test:rust` (scripts/test-dbs.sh up)"
    );
    urls
}

pub fn pg_urls() -> Vec<String> {
    urls_from_env("TABLEMAX_TEST_PG_URLS")
}

/// The PostgreSQL 16 whose server messages are in French (`lc_messages = fr_FR.UTF-8`,
/// service `pg16fr`), kept out of the `pg_urls()` matrix. `None` (skip, with a message on
/// stderr) when `TABLEMAX_TEST_PG_LOCALE_URL` is not set: the test returns at once, as with
/// [`mssql_urls`]. A test starts with
/// `let Some(url) = common::pg_locale_url() else { return };`.
pub fn pg_locale_url() -> Option<String> {
    let var = "TABLEMAX_TEST_PG_LOCALE_URL";
    let hint = "start the stack with `pnpm test:rust` (scripts/test-dbs.sh up and env)";
    urls_or_skip_with(var, std::env::var(var).ok().as_deref(), false, hint).map(|mut u| u.remove(0))
}

pub fn mysql_urls() -> Vec<String> {
    urls_from_env("TABLEMAX_TEST_MYSQL_URLS")
}

/// MongoDB servers, user `root` (every right).
pub fn mongo_urls() -> Vec<String> {
    urls_from_env("TABLEMAX_TEST_MONGO_URLS")
}

/// User `reader` (`read` on tablemax_test only) on the first MongoDB server.
pub fn mongo_reader_url() -> String {
    urls_from_env("TABLEMAX_TEST_MONGO_READER_URL").remove(0)
}

/// The URLs of a server that is started on demand, from `raw`, the value of `var`. When the
/// variable is absent or empty: `None` with a message on stderr (the test returns at once:
/// a skip), or a panic when the server is `required`, so a run that asked for the server
/// never passes without it.
pub fn urls_or_skip(var: &str, raw: Option<&str>, required: bool) -> Option<Vec<String>> {
    let hint = "start SQL Server with `TABLEMAX_TEST_SQLSERVER=1 pnpm test:rust` \
                (TABLEMAX_TEST_SQLSERVER=1 for scripts/test-dbs.sh up and env)";
    urls_or_skip_with(var, raw, required, hint)
}

/// [`urls_or_skip`] with the `hint` that says how to start the server.
pub fn urls_or_skip_with(
    var: &str,
    raw: Option<&str>,
    required: bool,
    hint: &str,
) -> Option<Vec<String>> {
    let urls: Vec<String> = raw
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    if !urls.is_empty() {
        return Some(urls);
    }
    if required {
        panic!("{var} is not set although the server is required here: {hint}");
    }
    eprintln!("skipped: {var} is not set; to run this test, {hint}");
    None
}

/// Whether the run asked for SQL Server, from `raw`, the value of `TABLEMAX_TEST_SQLSERVER`:
/// `1` asks for it (the SQL Server workflow of the CI does), absent or empty does not. Any
/// other value panics, as `scripts/test-dbs.sh` refuses it: `true` or `0` must not end in
/// tests that skip without a word.
pub fn sqlserver_asked(raw: Option<&str>) -> bool {
    match raw {
        Some("1") => true,
        None | Some("") => false,
        Some(other) => panic!(
            "TABLEMAX_TEST_SQLSERVER='{other}' is not understood: set it to 1 to run the SQL \
             Server tests, or unset it"
        ),
    }
}

/// SQL Server is required, not skipped, when the run asked for it.
fn mssql_required() -> bool {
    sqlserver_asked(std::env::var("TABLEMAX_TEST_SQLSERVER").ok().as_deref())
}

/// SQL Server servers, login `sa`; `None` (skip) when the on-demand server was not started.
/// A test starts with `let Some(urls) = common::mssql_urls() else { return };`.
pub fn mssql_urls() -> Option<Vec<String>> {
    let var = "TABLEMAX_TEST_MSSQL_URLS";
    urls_or_skip(var, std::env::var(var).ok().as_deref(), mssql_required())
}

/// Login `reader` (`db_datareader` on tablemax_test only) on the first SQL Server; `None`
/// (skip) when the on-demand server was not started.
pub fn mssql_reader_url() -> Option<String> {
    let var = "TABLEMAX_TEST_MSSQL_READER_URL";
    urls_or_skip(var, std::env::var(var).ok().as_deref(), mssql_required()).map(|mut u| u.remove(0))
}

/// SQL Server params from `sqlserver://user:pass@host:port/db` (a `TABLEMAX_TEST_MSSQL_*`
/// URL) with the TLS settings `ssl`.
pub fn mssql_params(url: &str, ssl: SslConfig) -> ConnectParams {
    let mut p = params_from_url(url, DriverKind::SqlServer);
    p.ssl = ssl;
    p
}

/// ClickHouse servers over HTTP (`http://user:pass@host:port/db`), user `tablemax` (every
/// right).
pub fn clickhouse_urls() -> Vec<String> {
    urls_from_env("TABLEMAX_TEST_CLICKHOUSE_URLS")
}

/// User `reader` (`readonly = 1`, `SELECT` on tablemax_test only) on the first ClickHouse
/// server.
pub fn clickhouse_reader_url() -> String {
    urls_from_env("TABLEMAX_TEST_CLICKHOUSE_READER_URL").remove(0)
}

/// Host port of the HTTPS interface of the first ClickHouse server (same host as its URL).
pub fn clickhouse_tls_port() -> u16 {
    let var = "TABLEMAX_TEST_CLICKHOUSE_TLS_PORT";
    let raw = std::env::var(var).unwrap_or_else(|_| {
        panic!("{var} is not set: run `pnpm test:rust` (scripts/test-dbs.sh up)")
    });
    raw.parse()
        .unwrap_or_else(|_| panic!("{var} is not a port: {raw}"))
}

/// Redis servers, user `default` (every right), database 0.
pub fn redis_urls() -> Vec<String> {
    urls_from_env("TABLEMAX_TEST_REDIS_URLS")
}

/// ACL user `reader` (`+@read +@connection -@dangerous`: no `CONFIG`, `INFO` nor `KEYS`)
/// on the first Redis server.
pub fn redis_reader_url() -> String {
    urls_from_env("TABLEMAX_TEST_REDIS_READER_URL").remove(0)
}

/// The TLS port of the first Redis server (`rediss://`, user `default`).
pub fn redis_tls_url() -> String {
    urls_from_env("TABLEMAX_TEST_REDIS_TLS_URL").remove(0)
}

/// Redis params from `redis[s]://user:pass@host:port/db`: user `default` is Redis' default
/// user (empty in TableMax); `redis` is TLS `Disable`, `rediss` `VerifyFull` without a CA
/// (a test sets the one it needs).
pub fn redis_params(url: &str) -> ConnectParams {
    let mut p = params_from_url(url, DriverKind::Redis);
    if p.user == "default" {
        p.user.clear();
    }
    let mode = if url.starts_with("rediss://") {
        SslMode::VerifyFull
    } else {
        SslMode::Disable
    };
    p.ssl = SslConfig {
        mode,
        ..Default::default()
    };
    p
}

/// MongoDB params from `mongodb://user:pass@host:port/db?authSource=…` (TLS `Disable`;
/// only `authSource` is read from the query).
pub fn mongo_params(url: &str) -> ConnectParams {
    let mut p = params_from_url(url, DriverKind::MongoDb);
    let u = url::Url::parse(url).unwrap_or_else(|e| panic!("bad test url {url}: {e}"));
    let auth_source = u
        .query_pairs()
        .find(|(k, _)| k == "authSource")
        .map(|(_, v)| v.into_owned());
    p.ssl = SslConfig {
        mode: SslMode::Disable,
        ..Default::default()
    };
    p.mongo = Some(MongoSettings {
        srv: false,
        extra_hosts: Vec::new(),
        auth_source,
        auth_mechanism: MongoAuth::Default,
        replica_set: None,
        options: Vec::new(),
    });
    p
}

/// Parses `scheme://user:pass@host:port/db` into connect params (default TLS: `Prefer`).
/// Also installs the rustls crypto provider, as the app does at startup: every
/// integration test builds its params here.
pub fn params_from_url(url: &str, kind: DriverKind) -> ConnectParams {
    install_crypto_provider();
    let u = url::Url::parse(url).unwrap_or_else(|e| panic!("bad test url {url}: {e}"));
    let decode = percent_decode;
    let db = u.path().trim_start_matches('/');
    ConnectParams {
        kind,
        host: u.host_str().expect("url host").to_string(),
        port: u.port().expect("url port"),
        user: decode(u.username()),
        password: u.password().map(decode),
        database: if db.is_empty() {
            None
        } else {
            Some(decode(db))
        },
        sqlite_path: None,
        ssl: SslConfig::default(),
        tunnel: None,
        mongo: None,
        traffic: None,
    }
}

/// Absolute path of a file generated by `scripts/test-secrets.sh` (ca.pem, foreign-ca.pem,
/// client.pem, client.key...).
pub fn tls_file(name: &str) -> String {
    let dir = std::env::var("TABLEMAX_TEST_TLS_DIR").unwrap_or_else(|_| {
        panic!("TABLEMAX_TEST_TLS_DIR is not set: run `pnpm test:rust` (scripts/test-dbs.sh up)")
    });
    format!("{dir}/{name}")
}

/// The folder `scripts/test-tools.sh` installed the native backup tools into
/// (`TABLEMAX_TEST_TOOLS_DIR`): `pg16/bin`, `mysql80/bin`, `mariadb1011/bin`, and
/// `mariadb114/bin` (not in [`tool_folders`]: the TLS tests of #977 use it by name).
pub fn tools_dir() -> PathBuf {
    let dir = std::env::var("TABLEMAX_TEST_TOOLS_DIR").unwrap_or_else(|_| {
        panic!("TABLEMAX_TEST_TOOLS_DIR is not set: run `pnpm test:rust` (scripts/test-dbs.sh up)")
    });
    PathBuf::from(dir)
}

/// The `bin` folder of each tool family, in the order the backup tests add them to the tool
/// registry. Panics naming `scripts/test-tools.sh` when a folder is missing.
pub fn tool_folders() -> Vec<PathBuf> {
    let root = tools_dir();
    ["pg16", "mysql80", "mariadb1011"]
        .iter()
        .map(|family| {
            let bin = root.join(family).join("bin");
            assert!(
                bin.is_dir(),
                "{} is missing: run `scripts/test-tools.sh` (`pnpm test:rust` does it)",
                bin.display()
            );
            bin
        })
        .collect()
}

/// TLS settings with an optional CA from the test material.
pub fn ssl(mode: SslMode, ca: Option<&str>) -> SslConfig {
    SslConfig {
        mode,
        ca_file: ca.map(tls_file),
        ..Default::default()
    }
}

/// `host:port` of the test sshd (`TABLEMAX_TEST_SSH`, e.g. `127.0.0.1:2222`).
pub fn ssh_addr() -> (String, u16) {
    let raw = std::env::var("TABLEMAX_TEST_SSH").unwrap_or_else(|_| {
        panic!("TABLEMAX_TEST_SSH is not set: run `pnpm test:rust` (scripts/test-dbs.sh up)")
    });
    let (host, port) = raw
        .rsplit_once(':')
        .expect("TABLEMAX_TEST_SSH is host:port");
    (
        host.to_string(),
        port.parse().expect("TABLEMAX_TEST_SSH port"),
    )
}

/// Absolute path of an SSH client key generated by `scripts/test-secrets.sh`
/// (id_ed25519, id_ed25519_enc, id_rsa_pem).
pub fn ssh_file(name: &str) -> std::path::PathBuf {
    let dir = std::env::var("TABLEMAX_TEST_SSH_DIR").unwrap_or_else(|_| {
        panic!("TABLEMAX_TEST_SSH_DIR is not set: run `pnpm test:rust` (scripts/test-dbs.sh up)")
    });
    std::path::Path::new(&dir).join(name)
}

/// Decodes `%XX` escapes (two hex digits); anything else, a lone `%` included, stays.
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(&[hi, lo]) = b.get(i + 1..i + 3)
            && let (Some(hi), Some(lo)) = (hex(hi), hex(lo))
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A unique schema/database name for one test: `t_<uuid simple>`.
pub fn unique_schema() -> String {
    format!("t_{}", uuid::Uuid::new_v4().simple())
}

/// The TCP ports this process listens on, read from `/proc`. Proves that nothing listens.
#[cfg(target_os = "linux")]
pub fn listening_ports() -> Vec<u16> {
    listening_ports_of(std::process::id())
}

/// The TCP ports process `pid` listens on: the sockets in the listening state that one of
/// its descriptors refers to (none when the process cannot be read).
#[cfg(target_os = "linux")]
pub fn listening_ports_of(pid: u32) -> Vec<u16> {
    let Ok(descriptors) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return Vec::new();
    };
    let own: std::collections::HashSet<String> = descriptors
        .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
        .filter_map(|link| {
            let link = link.to_string_lossy();
            let inode = link.strip_prefix("socket:[")?.strip_suffix(']')?;
            Some(inode.to_string())
        })
        .collect();
    let mut ports = Vec::new();
    for table in ["/proc/self/net/tcp", "/proc/self/net/tcp6"] {
        let Ok(text) = std::fs::read_to_string(table) else {
            continue;
        };
        // sl local_address rem_address st tx:rx tr:when retrnsmt uid timeout inode ...
        for line in text.lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() > 9 && fields[3] == "0A" && own.contains(fields[9]) {
                let port = fields[1].rsplit(':').next().unwrap_or_default();
                ports.push(u16::from_str_radix(port, 16).expect("port in /proc/net/tcp"));
            }
        }
    }
    ports
}
