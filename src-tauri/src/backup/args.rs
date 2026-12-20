//! Tool arguments (Task 4): the argv of `pg_dump`, `mysqldump` and `mariadb-dump` built from
//! a saved connection and a [`BackupRequest`], and the command shown in the preview.
//!
//! Pure functions, never given the password: it reaches the tool through the owner-only
//! file of `child` (Task 3), named here by its path only (`passfile=` in PostgreSQL's
//! connection string, `--defaults-file=` first for MySQL and MariaDB).
//!
//! Rules:
//!
//! - Every option is one argument of the form `--option=value`: a value is never the next
//!   argument, where a value starting with `-` could be read as an option. The database and
//!   table names of `mysqldump` come after `--`; `pg_dump`'s are inside its connection string
//!   (quoted) and its `--table=` patterns (double-quoted, so `*`, `?` and `.` are literal).
//! - TLS is never weaker than the app's mode (table of the plan's Global Constraints).
//!   Where the tool cannot do what the mode promises, the backup is refused (`Invalid`, with
//!   the reason) instead of being run with a weaker setting:
//!   - `VerifyCa` exists for PostgreSQL only (MySQL and MariaDB connections never offer it).
//!   - `VerifyFull` without a CA file: `pg_dump` uses `sslrootcert=system` (libpq 16 and
//!     later; an older `pg_dump` is refused), MySQL and MariaDB tools are refused (they
//!     cannot check against the system's roots by a flag). Not even MariaDB 11.4 or later
//!     (#977): without a CA file Connector/C 3.4 does load the system's roots, but a failed
//!     chain or host name check is not fatal there (`send_client_reply_packet`: only with
//!     a CA file, or a failure other than trust / name, does it stop); it then settles for
//!     the server's zero-configuration proof, which binds the certificate to the password
//!     hash, not to the host name. `tests/backup_mariadb_tls.rs` shows it with the real
//!     11.4 tool: no CA, a host the certificate does not name, a chain no system root
//!     signs, and the dump runs; with a CA file the same name is refused.
//!   - `VerifyFull` through the SSH relay: refused for MySQL and MariaDB (the tool dials
//!     `127.0.0.1`: MySQL's would check the certificate against that name, MariaDB's
//!     Connector/C 3.4 checks no name at all on a loopback address); `pg_dump` keeps
//!     `host=<name>` for the check and dials `hostaddr=` (the relay).
//!   - A MySQL `mysqldump` older than 5.7.11 has no `--ssl-mode`: refused.
//!   - `Require` with a MariaDB tool (#974; a `Prefer` session that negotiated TLS is pinned
//!     to it): MariaDB's Connector/C refuses a server without TLS only when it checks the
//!     certificate (`--ssl-verify-server-cert`, or a fingerprint: "SSL is required, but the
//!     server does not support it", `send_client_reply_packet` in `plugins/auth/my_auth.c`);
//!     `--ssl` alone falls back to clear text when the server (or someone on the path)
//!     offers no TLS. So `Require` is always made stricter, `--ssl --ssl-verify-server-cert`
//!     (with `--ssl-ca=<CA>` when the connection has one), and refused where that check
//!     cannot pass for a certificate the app's `Require` accepts:
//!     - a tool before 11.4 (Connector/C 3.3 and older) checks the chain against the CA
//!       and the host name: it needs a CA file and no SSH relay (whose `127.0.0.1` fails
//!       the name check);
//!     - a tool 11.4 or later (Connector/C 3.4, "zero-configuration TLS") with no CA file
//!       does NOT verify the certificate against a CA or the host name: a failed chain or
//!       name check is not fatal without a CA file (#977, checked with 3.4.9), and the
//!       certificate is accepted when a MariaDB server 11.4 or later proves it during the
//!       login (a hash of the password hash, the scramble and the certificate's
//!       fingerprint, sent with the OK packet; password plugins only:
//!       `mysql_native_password`, `ed25519`, `parsec`): that binds it to a server that knows
//!       the password hash, not to the host name. TLS stays enforced (a server without it
//!       is refused). So without a CA and without SSH it is refused unless the server is
//!       MariaDB 11.4 or later; a login that cannot prove it (another plugin, an empty
//!       password) is refused by the tool itself, never run in clear text;
//!     - through the SSH relay, Connector/C 3.4 treats `127.0.0.1` as local: from 3.4.2
//!       (MariaDB 11.4.4) no host name is checked there and the chain only with a CA file:
//!       without one the certificate is not checked at all, TLS is still enforced, which
//!       is the app's `Require`; 3.4.0 and 3.4.1 (11.4.1 to
//!       11.4.3) still check the name there, and the tool refuses a certificate that does
//!       not name `127.0.0.1`.
//!
//!     MySQL's `mysqldump` (`--ssl-mode=REQUIRED`) has no such gap, but it does not dump
//!     MariaDB faithfully (no history of system-versioned tables, MariaDB-only objects): it
//!     stays an alternative the user picks (`tools::choose` ranks it last, with a warning),
//!     never a silent replacement.
//!   - A MariaDB tool older than 10.2 (before Connector/C) is refused when TLS must be
//!     checked (`VerifyFull`, or `Require` made stricter). `Prefer` keeps its fallback, as
//!     the app's `Prefer` does.
//! - `pg_dump` 12 or later: an older one cannot be told `gssencmode=disable`, and a newer
//!   libpq under it would still try GSS encryption first when a ticket cache exists.
//! - A PostgreSQL socket host (starting with `/`) is local: refused with a relay (the tool
//!   would reach this machine's socket, not the tunnel) and with a mode that promises TLS
//!   (libpq ignores `sslmode` on a socket).
//! - The CA, client certificate and key files are the paths of the connection's
//!   [`SslConfig`] (the files the app's own drivers check), and must be absolute: the tool
//!   runs in the private folder, where a relative path would name another file.

use std::ffi::{OsStr, OsString};
use std::net::SocketAddr;
use std::path::Path;

use super::{BackupContent, BackupFormat, BackupRequest, Flavor, ServerVersion, ToolKind, Version};
use crate::driver::tls::{SslConfig, SslMode, TlsState};
use crate::driver::{DriverKind, ObjectRef};
use crate::error::{AppError, AppResult, ErrorKind};

/// Shown in the preview in place of the password file's path.
pub const PASSWORD_FILE_PLACEHOLDER: &str = "<password file>";
/// Shown in the preview in place of the output (part) file's path.
pub const OUTPUT_FILE_PLACEHOLDER: &str = "<output file>";

/// Where the tool connects: the saved host and port, or, through SSH, the relay it dials
/// (`host` is then still the server's name, used by `pg_dump` for the certificate check).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    pub relay: Option<SocketAddr>,
}

/// The connection's TLS settings with the mode a later connection of its session must use
/// ([`SslMode::pinned`]): a `Prefer` session that negotiated TLS gives the tool `Require`,
/// so the dump never falls back to clear text where the session did not. Built only by
/// [`PinnedTls::new`], from the saved settings and the session's recorded state.
#[derive(Debug, Clone, Copy)]
pub struct PinnedTls<'a> {
    config: &'a SslConfig,
    mode: SslMode,
}

impl<'a> PinnedTls<'a> {
    pub fn new(saved: &'a SslConfig, recorded: TlsState) -> Self {
        PinnedTls {
            config: saved,
            mode: saved.mode.pinned(recorded),
        }
    }

    /// The mode the tool must keep.
    pub fn mode(&self) -> SslMode {
        self.mode
    }

    /// The saved files (CA, client certificate and key).
    pub fn config(&self) -> &'a SslConfig {
        self.config
    }
}

/// Everything the arguments are built from. No password.
#[derive(Debug, Clone, Copy)]
pub struct ArgsInput<'a> {
    pub tool: ToolKind,
    pub tool_flavor: Flavor,
    pub tool_version: Version,
    pub server: &'a ServerVersion,
    pub endpoint: &'a Endpoint,
    pub user: &'a str,
    pub database: &'a str,
    pub ssl: PinnedTls<'a>,
    pub request: &'a BackupRequest,
    pub secret_file: &'a Path,
    pub output: &'a Path,
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

const fn v(major: u32, minor: u32, patch: u32) -> Version {
    Version {
        major,
        minor,
        patch,
    }
}

/// `--ssl-mode` appeared in MySQL's clients in 5.7.11.
const MYSQL_SSL_MODE_SINCE: Version = v(5, 7, 11);
/// MariaDB's clients use Connector/C from 10.2, which refuses a server without TLS when it
/// checks the server certificate (never for `--ssl` alone).
const MARIADB_TLS_ENFORCED_SINCE: Version = v(10, 2, 0);
/// MariaDB's clients and servers from 11.4 (Connector/C 3.4): without a CA file the client
/// verifies no chain and no host name, and accepts a certificate the server proves during a
/// password login (zero-configuration TLS); on `127.0.0.1` (the SSH relay) it checks no
/// host name, and no chain without a CA file. TLS stays enforced either way.
const MARIADB_ZERO_CONFIG_TLS_SINCE: Version = v(11, 4, 0);
/// The oldest `pg_dump` used: libpq's `gssencmode` appeared in 12.
pub const PG_DUMP_MIN_MAJOR: u32 = 12;
/// libpq's `sslrootcert=system` appeared in 16.
const PG_SYSTEM_ROOTS_SINCE: u32 = 16;

fn is_stamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 15
        && b.iter().enumerate().all(|(i, c)| {
            if i == 8 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

fn has_nul(s: &str) -> bool {
    s.contains('\0')
}

/// The request makes sense for this engine (before any tool is looked for).
pub fn check_request(kind: DriverKind, r: &BackupRequest) -> AppResult<()> {
    let formats: &[BackupFormat] = match kind {
        DriverKind::Postgres => &[BackupFormat::Custom, BackupFormat::Plain],
        DriverKind::MySql | DriverKind::MariaDb => &[BackupFormat::Plain],
        DriverKind::Sqlite => &[BackupFormat::SqliteFile],
        _ => return Err(invalid("backup is not supported by this connection")),
    };
    if !formats.contains(&r.format) {
        return Err(invalid(
            "this backup format is not available for this database",
        ));
    }
    if !is_stamp(&r.stamp) {
        return Err(invalid("the time stamp must be YYYYMMDD-HHMMSS"));
    }
    if r.gzip && r.format != BackupFormat::Plain {
        return Err(invalid("gzip is only available for a plain SQL backup"));
    }
    if kind == DriverKind::Postgres && r.pg.clean && r.format != BackupFormat::Plain {
        return Err(invalid(
            "\"clean\" is only available for a plain SQL backup",
        ));
    }
    if let Some(db) = &r.database
        && (db.is_empty() || has_nul(db))
    {
        return Err(invalid("invalid database name"));
    }
    if kind == DriverKind::Sqlite && r.content != BackupContent::Full {
        return Err(invalid("a SQLite backup copies the whole file"));
    }
    if !r.tables.is_empty() {
        if kind == DriverKind::Sqlite {
            return Err(invalid("a SQLite backup copies the whole file"));
        }
        if matches!(kind, DriverKind::MySql | DriverKind::MariaDb) && r.mysql.create_database {
            return Err(invalid(
                "\"create database\" cannot be used with selected tables",
            ));
        }
    }
    for t in &r.tables {
        if t.name.is_empty()
            || has_nul(&t.name)
            || t.schema
                .as_deref()
                .is_some_and(|s| s.is_empty() || has_nul(s))
        {
            return Err(invalid("invalid table name"));
        }
    }
    Ok(())
}

/// A value of a libpq connection string: single-quoted, `\` and `'` escaped.
fn conn_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\\' || c == '\'' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('\'');
    out
}

fn utf8_path<'p>(p: &'p Path, what: &str) -> AppResult<&'p str> {
    p.to_str()
        .ok_or_else(|| invalid(format!("the {what} path cannot be passed to pg_dump")))
}

/// A TLS file of the connection: absolute (the tool runs in the private folder), no NUL.
fn tls_file<'s>(file: &'s Option<String>, what: &str) -> AppResult<Option<&'s str>> {
    match file.as_deref() {
        None | Some("") => Ok(None),
        Some(f) if !has_nul(f) && Path::new(f).is_absolute() => Ok(Some(f)),
        Some(_) => Err(invalid(format!(
            "the {what} file must be given by its full path for a backup"
        ))),
    }
}

/// Client certificate and key: both or neither.
fn client_identity(ssl: &SslConfig) -> AppResult<Option<(&str, &str)>> {
    match (
        tls_file(&ssl.cert_file, "client certificate")?,
        tls_file(&ssl.key_file, "client key")?,
    ) {
        (Some(c), Some(k)) => Ok(Some((c, k))),
        (None, None) => Ok(None),
        _ => Err(invalid(
            "a client certificate needs its key, and a key its certificate",
        )),
    }
}

fn check_value(s: &str, what: &str) -> AppResult<()> {
    if has_nul(s) {
        return Err(invalid(format!("invalid {what}")));
    }
    Ok(())
}

/// The libpq connection string given to `pg_dump --dbname=`.
pub fn pg_conninfo(i: &ArgsInput) -> AppResult<String> {
    if i.tool_version.major < PG_DUMP_MIN_MAJOR {
        return Err(invalid(format!(
            "pg_dump {} cannot be told not to use GSS encryption \
             (pg_dump {PG_DUMP_MIN_MAJOR} or later is needed)",
            i.tool_version
        )));
    }
    let e = i.endpoint;
    check_value(&e.host, "host name")?;
    check_value(i.user, "user name")?;
    check_value(i.database, "database name")?;
    if e.host.is_empty() || e.host.contains(',') {
        // libpq reads a comma as a list of hosts.
        return Err(invalid("invalid host name"));
    }
    let socket = e.host.starts_with('/');
    if socket && e.relay.is_some() {
        return Err(invalid(
            "a Unix socket host is local: it cannot be reached through the SSH tunnel",
        ));
    }
    if socket
        && matches!(
            i.ssl.mode(),
            SslMode::Require | SslMode::VerifyCa | SslMode::VerifyFull
        )
    {
        return Err(invalid(
            "a Unix socket connection has no TLS: use \"prefer\" or \"disable\" for it",
        ));
    }
    let mut parts = vec![format!("host={}", conn_value(&e.host))];
    match e.relay {
        Some(relay) => {
            parts.push(format!("hostaddr={}", relay.ip()));
            parts.push(format!("port={}", relay.port()));
        }
        _ => parts.push(format!("port={}", e.port)),
    }
    parts.push(format!("user={}", conn_value(i.user)));
    parts.push(format!("dbname={}", conn_value(i.database)));

    let mode = i.ssl.mode();
    let ssl = i.ssl.config();
    let ca = tls_file(&ssl.ca_file, "CA certificate")?;
    match mode {
        SslMode::Disable => parts.push("sslmode=disable".into()),
        SslMode::Prefer => parts.push("sslmode=prefer".into()),
        SslMode::Require => parts.push("sslmode=require".into()),
        SslMode::VerifyCa => {
            let ca = ca.ok_or_else(|| {
                invalid("\"verify CA\" needs a CA certificate file for a backup with pg_dump")
            })?;
            parts.push("sslmode=verify-ca".into());
            parts.push(format!("sslrootcert={}", conn_value(ca)));
        }
        SslMode::VerifyFull => {
            parts.push("sslmode=verify-full".into());
            match ca {
                Some(ca) => parts.push(format!("sslrootcert={}", conn_value(ca))),
                None if i.tool_version.major >= PG_SYSTEM_ROOTS_SINCE => {
                    parts.push("sslrootcert=system".into())
                }
                None => {
                    return Err(invalid(format!(
                        "pg_dump {} cannot check the server certificate against the system's \
                         certificates (pg_dump {PG_SYSTEM_ROOTS_SINCE} or later is needed): \
                         set a CA certificate file or add a newer pg_dump",
                        i.tool_version
                    )));
                }
            }
        }
    }
    if mode != SslMode::Disable
        && let Some((cert, key)) = client_identity(ssl)?
    {
        parts.push(format!("sslcert={}", conn_value(cert)));
        parts.push(format!("sslkey={}", conn_value(key)));
    }
    parts.push(format!(
        "passfile={}",
        conn_value(utf8_path(i.secret_file, "password file")?)
    ));
    parts.push("gssencmode=disable".into());
    parts.push("connect_timeout=10".into());
    parts.push(format!(
        "application_name={}",
        conn_value("TableMax backup")
    ));
    Ok(parts.join(" "))
}

/// A `pg_dump --table=` pattern that matches exactly this table: each part double-quoted
/// (`"` doubled), so `*`, `?` and `.` are taken literally.
pub fn pg_table_pattern(o: &ObjectRef) -> String {
    let quote = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    match &o.schema {
        Some(schema) => format!("{}.{}", quote(schema), quote(&o.name)),
        None => quote(&o.name),
    }
}

/// `--name=` followed by a path, kept as an OS string (a path need not be UTF-8).
fn opt_path(name: &str, p: &Path) -> OsString {
    let mut s = OsString::from(name);
    s.push(p.as_os_str());
    s
}

/// The arguments of `pg_dump`.
pub fn pg_dump_args(i: &ArgsInput) -> AppResult<Vec<OsString>> {
    if i.tool != ToolKind::PgDump {
        return Err(invalid("not a pg_dump"));
    }
    let r = i.request;
    let conninfo = pg_conninfo(i)?;
    let mut a: Vec<OsString> = vec![
        "--verbose".into(),
        "--no-password".into(),
        "--lock-wait-timeout=30s".into(),
        format!("--dbname={conninfo}").into(),
        opt_path("--file=", i.output),
    ];
    a.push(match r.format {
        BackupFormat::Custom => "--format=custom".into(),
        BackupFormat::Plain => "--format=plain".into(),
        BackupFormat::SqliteFile => return Err(invalid("not a pg_dump format")),
    });
    match r.content {
        BackupContent::Full => {}
        BackupContent::SchemaOnly => a.push("--schema-only".into()),
        BackupContent::DataOnly => a.push("--data-only".into()),
    }
    if r.pg.no_owner {
        a.push("--no-owner".into());
    }
    if r.pg.no_privileges {
        a.push("--no-privileges".into());
    }
    if r.pg.create {
        a.push("--create".into());
    }
    if r.pg.clean && r.format == BackupFormat::Plain {
        a.push("--clean".into());
        a.push("--if-exists".into());
    }
    for t in &r.tables {
        check_value(&t.name, "table name")?;
        a.push(format!("--table={}", pg_table_pattern(t)).into());
    }
    Ok(a)
}

/// TLS options of a MySQL or MariaDB tool for the app's mode (never weaker).
fn mysql_tls_args(i: &ArgsInput) -> AppResult<Vec<OsString>> {
    let mode = i.ssl.mode();
    let ssl = i.ssl.config();
    let tool = match i.tool_flavor {
        Flavor::Mysql => "mysqldump",
        _ => "mariadb-dump",
    };
    if mode == SslMode::VerifyCa {
        return Err(invalid(
            "\"verify CA\" is not available for MySQL and MariaDB connections",
        ));
    }
    let ca = tls_file(&ssl.ca_file, "CA certificate")?;
    let through_ssh = i.endpoint.relay.is_some();
    if mode == SslMode::VerifyFull {
        if ca.is_none() {
            return Err(invalid(format!(
                "{tool} cannot check the server certificate against the system's \
                 certificates: set a CA certificate file for this connection"
            )));
        }
        if through_ssh {
            return Err(invalid(format!(
                "{tool} cannot check the server's name through the SSH tunnel: connect \
                 without SSH for this backup"
            )));
        }
    }
    let mut a: Vec<OsString> = Vec::new();
    match i.tool_flavor {
        Flavor::Mysql => {
            if i.tool_version < MYSQL_SSL_MODE_SINCE {
                return Err(invalid(format!(
                    "mysqldump {} is too old to set its TLS mode (5.7.11 or later is needed)",
                    i.tool_version
                )));
            }
            a.push(
                match mode {
                    SslMode::Disable => "--ssl-mode=DISABLED",
                    SslMode::Prefer => "--ssl-mode=PREFERRED",
                    SslMode::Require => "--ssl-mode=REQUIRED",
                    SslMode::VerifyFull => "--ssl-mode=VERIFY_IDENTITY",
                    SslMode::VerifyCa => unreachable!("refused above"),
                }
                .into(),
            );
        }
        _ => {
            let checked = matches!(mode, SslMode::Require | SslMode::VerifyFull);
            if checked && i.tool_version < MARIADB_TLS_ENFORCED_SINCE {
                return Err(invalid(format!(
                    "{tool} {} cannot be made to refuse a connection without TLS \
                     (10.2 or later is needed)",
                    i.tool_version
                )));
            }
            if mode == SslMode::Require {
                mariadb_require_check(i, tool, ca.is_some())?;
            }
            match mode {
                SslMode::Disable => a.push("--skip-ssl".into()),
                SslMode::Prefer => {
                    a.push("--ssl".into());
                    a.push("--skip-ssl-verify-server-cert".into());
                }
                // `--ssl` alone falls back to clear text: only a checked certificate
                // enforces TLS.
                SslMode::Require | SslMode::VerifyFull => {
                    a.push("--ssl".into());
                    a.push("--ssl-verify-server-cert".into());
                }
                SslMode::VerifyCa => unreachable!("refused above"),
            }
        }
    }
    let checks_certificate =
        mode == SslMode::VerifyFull || (mode == SslMode::Require && i.tool_flavor != Flavor::Mysql);
    if checks_certificate && let Some(ca) = ca {
        a.push(format!("--ssl-ca={ca}").into());
    }
    if mode != SslMode::Disable
        && let Some((cert, key)) = client_identity(ssl)?
    {
        a.push(format!("--ssl-cert={cert}").into());
        a.push(format!("--ssl-key={key}").into());
    }
    Ok(a)
}

/// `Require` with a MariaDB tool is kept by `--ssl-verify-server-cert` (the only way it
/// refuses a server without TLS): refused where that check cannot pass for a certificate
/// the app's `Require` accepts (module docs).
fn mariadb_require_check(i: &ArgsInput, tool: &str, with_ca: bool) -> AppResult<()> {
    let through_ssh = i.endpoint.relay.is_some();
    if i.tool_version < MARIADB_ZERO_CONFIG_TLS_SINCE {
        if with_ca && !through_ssh {
            return Ok(());
        }
        return Err(invalid(format!(
            "{tool} {} refuses a server without TLS only when it checks the server \
             certificate against a CA certificate file, and not through SSH: set a CA \
             certificate file for this connection and connect without SSH, or add \
             mariadb-dump 11.4 or later, or MySQL's mysqldump",
            i.tool_version
        )));
    }
    let proves_its_certificate =
        i.server.flavor == Flavor::Mariadb && i.server.version >= MARIADB_ZERO_CONFIG_TLS_SINCE;
    if with_ca || through_ssh || proves_its_certificate {
        return Ok(());
    }
    Err(invalid(format!(
        "{tool} keeps TLS required only when it can accept the server certificate: \
         without a CA certificate file, only a MariaDB server 11.4 or later proves it \
         during the login: set a CA certificate file for this connection"
    )))
}

/// The arguments of `mysqldump` or `mariadb-dump` (MySQL's or MariaDB's options after
/// `tool_flavor`). `--defaults-file=` is first, as the tools require.
pub fn mysqldump_args(i: &ArgsInput) -> AppResult<Vec<OsString>> {
    if i.tool == ToolKind::PgDump || i.tool_flavor == Flavor::Postgres {
        return Err(invalid("not a mysqldump"));
    }
    let r = i.request;
    if r.format != BackupFormat::Plain {
        return Err(invalid(
            "this backup format is not available for this database",
        ));
    }
    if r.mysql.create_database && !r.tables.is_empty() {
        return Err(invalid(
            "\"create database\" cannot be used with selected tables",
        ));
    }
    let e = i.endpoint;
    check_value(&e.host, "host name")?;
    check_value(i.user, "user name")?;
    check_value(i.database, "database name")?;
    if e.host.is_empty() {
        return Err(invalid("invalid host name"));
    }
    if i.database.is_empty() {
        return Err(invalid("invalid database name"));
    }
    let (host, port) = match e.relay {
        Some(relay) => (relay.ip().to_string(), relay.port()),
        None => (e.host.clone(), e.port),
    };
    let mut a: Vec<OsString> = vec![
        opt_path("--defaults-file=", i.secret_file),
        format!("--host={host}").into(),
        format!("--port={port}").into(),
        format!("--user={}", i.user).into(),
        "--protocol=TCP".into(),
        "--default-character-set=utf8mb4".into(),
        "--hex-blob".into(),
        "--no-tablespaces".into(),
        "--verbose".into(),
        opt_path("--result-file=", i.output),
    ];
    a.extend(mysql_tls_args(i)?);
    if i.tool_flavor == Flavor::Mysql {
        let auto = r.mysql.gtid && i.server.flavor == Flavor::Mysql;
        a.push(
            if auto {
                "--set-gtid-purged=AUTO"
            } else {
                "--set-gtid-purged=OFF"
            }
            .into(),
        );
        // MySQL 8's tool reads information_schema.COLUMN_STATISTICS, which older MySQL
        // servers and MariaDB do not have.
        if i.tool_version.major >= 8
            && (i.server.flavor == Flavor::Mariadb || i.server.version.major < 8)
        {
            a.push("--column-statistics=0".into());
        }
    }
    match r.content {
        BackupContent::Full => {}
        BackupContent::SchemaOnly => a.push("--no-data".into()),
        BackupContent::DataOnly => a.push("--no-create-info".into()),
    }
    if r.mysql.routines {
        a.push("--routines".into());
        a.push("--triggers".into());
    } else {
        a.push("--skip-triggers".into());
    }
    if r.mysql.events {
        a.push("--events".into());
    }
    if r.mysql.single_transaction {
        a.push("--single-transaction".into());
    }
    if r.mysql.create_database {
        a.push("--databases".into());
    }
    a.push("--".into());
    a.push(i.database.into());
    for t in &r.tables {
        check_value(&t.name, "table name")?;
        if t.name.is_empty() {
            return Err(invalid("invalid table name"));
        }
        a.push(t.name.as_str().into());
    }
    Ok(a)
}

/// One word quoted for reading (POSIX shell style): bare when it only has safe characters,
/// else in single quotes, else (it holds a `'`) in double quotes.
fn quote_word(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_-./:@%+,=".contains(c);
    if !s.is_empty() && s.chars().all(safe) {
        return s.to_string();
    }
    if !s.contains('\'') {
        return format!("'{s}'");
    }
    let mut out = String::from("\"");
    for c in s.chars() {
        if matches!(c, '"' | '\\' | '$' | '`') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn display_arg(arg: &OsStr) -> String {
    let s = arg.to_string_lossy();
    match s.split_once('=') {
        Some((name, value)) if name.starts_with("--") && !name.is_empty() => {
            format!("{}={}", quote_word(name), quote_word(value))
        }
        _ => quote_word(&s),
    }
}

/// The command as the preview shows it. The caller builds `args` with
/// [`PASSWORD_FILE_PLACEHOLDER`] and [`OUTPUT_FILE_PLACEHOLDER`] as the paths, so no
/// private path is shown. For reading only: never run through a shell.
pub fn display_command(program: &Path, args: &[OsString]) -> String {
    let mut out = quote_word(&program.to_string_lossy());
    for a in args {
        out.push(' ');
        out.push_str(&display_arg(a));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::{MySqlBackupOptions, PgBackupOptions};

    fn server(flavor: Flavor, major: u32, minor: u32) -> ServerVersion {
        ServerVersion {
            flavor,
            version: v(major, minor, 0),
            text: format!("{major}.{minor}"),
        }
    }

    fn request(format: BackupFormat) -> BackupRequest {
        BackupRequest {
            database: None,
            tables: vec![],
            content: BackupContent::Full,
            format,
            gzip: false,
            tool_id: None,
            pg: PgBackupOptions::default(),
            mysql: MySqlBackupOptions::default(),
            stamp: "20261220-101500".into(),
        }
    }

    fn endpoint() -> Endpoint {
        Endpoint {
            host: "db.example".into(),
            port: 5432,
            relay: None,
        }
    }

    fn relay() -> Option<SocketAddr> {
        Some("127.0.0.1:40123".parse().unwrap())
    }

    /// An absolute path on this platform.
    fn abs(name: &str) -> String {
        if cfg!(windows) {
            format!("C:\\certs\\{name}")
        } else {
            format!("/certs/{name}")
        }
    }

    /// A libpq value, written independently of `conn_value`.
    fn q(s: &str) -> String {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
    }

    fn ssl(mode: SslMode, ca: bool) -> SslConfig {
        SslConfig {
            mode,
            ca_file: ca.then(|| abs("ca.pem")),
            cert_file: None,
            key_file: None,
        }
    }

    struct Case {
        tool: ToolKind,
        flavor: Flavor,
        version: Version,
        server: ServerVersion,
        endpoint: Endpoint,
        ssl: SslConfig,
        /// What the workspace's session negotiated (`Unknown`: the saved mode as is).
        recorded: TlsState,
        request: BackupRequest,
        user: String,
        database: String,
    }

    impl Case {
        fn pg(version: u32) -> Case {
            Case {
                tool: ToolKind::PgDump,
                flavor: Flavor::Postgres,
                version: v(version, 2, 0),
                server: server(Flavor::Postgres, 16, 4),
                endpoint: endpoint(),
                ssl: ssl(SslMode::Prefer, false),
                recorded: TlsState::Unknown,
                request: request(BackupFormat::Custom),
                user: "alice".into(),
                database: "shop".into(),
            }
        }
        fn my(flavor: Flavor, version: Version, server_flavor: Flavor, server_major: u32) -> Case {
            Case {
                tool: if flavor == Flavor::Mysql {
                    ToolKind::MysqlDump
                } else {
                    ToolKind::MariadbDump
                },
                flavor,
                version,
                server: server(server_flavor, server_major, 4),
                endpoint: Endpoint {
                    port: 3306,
                    ..endpoint()
                },
                ssl: ssl(SslMode::Prefer, false),
                recorded: TlsState::Unknown,
                request: request(BackupFormat::Plain),
                user: "alice".into(),
                database: "shop".into(),
            }
        }
        fn input(&self) -> ArgsInput<'_> {
            ArgsInput {
                tool: self.tool,
                tool_flavor: self.flavor,
                tool_version: self.version,
                server: &self.server,
                endpoint: &self.endpoint,
                user: &self.user,
                database: &self.database,
                ssl: PinnedTls::new(&self.ssl, self.recorded),
                request: &self.request,
                secret_file: Path::new("/run/tm/backup-0123456789abcdef.cred"),
                output: Path::new("/out/shop.dump.part"),
            }
        }
        fn pg_args(&self) -> AppResult<Vec<String>> {
            pg_dump_args(&self.input()).map(strings)
        }
        fn my_args(&self) -> AppResult<Vec<String>> {
            mysqldump_args(&self.input()).map(strings)
        }
        fn conninfo(&self) -> AppResult<String> {
            pg_conninfo(&self.input())
        }
    }

    fn strings(a: Vec<OsString>) -> Vec<String> {
        a.into_iter().map(|s| s.into_string().unwrap()).collect()
    }

    fn refused(r: AppResult<impl std::fmt::Debug>, needle: &str) {
        let e = r.expect_err("must be refused");
        assert_eq!(e.kind, ErrorKind::Invalid, "{e:?}");
        assert!(
            e.message.contains(needle),
            "{:?} lacks {needle:?}",
            e.message
        );
    }

    const PASS: &str = "passfile='/run/tm/backup-0123456789abcdef.cred'";
    const TAIL: &str = "connect_timeout=10 application_name='TableMax backup'";

    #[test]
    fn pg_defaults() {
        let c = Case::pg(16);
        assert_eq!(
            c.pg_args().unwrap(),
            [
                "--verbose".to_string(),
                "--no-password".into(),
                "--lock-wait-timeout=30s".into(),
                format!(
                    "--dbname=host='db.example' port=5432 user='alice' dbname='shop' \
                     sslmode=prefer {PASS} gssencmode=disable {TAIL}"
                ),
                "--file=/out/shop.dump.part".into(),
                "--format=custom".into(),
            ]
        );
    }

    #[test]
    fn pg_options_map() {
        let tail = |c: &Case| c.pg_args().unwrap()[6..].to_vec();
        let mut c = Case::pg(16);
        c.request.content = BackupContent::SchemaOnly;
        assert_eq!(tail(&c), ["--schema-only"]);
        c.request.content = BackupContent::DataOnly;
        assert_eq!(tail(&c), ["--data-only"]);
        c.request.content = BackupContent::Full;
        c.request.pg.no_owner = true;
        assert_eq!(tail(&c), ["--no-owner"]);
        c.request.pg = PgBackupOptions {
            no_privileges: true,
            ..Default::default()
        };
        assert_eq!(tail(&c), ["--no-privileges"]);
        c.request.pg = PgBackupOptions {
            create: true,
            ..Default::default()
        };
        assert_eq!(tail(&c), ["--create"]);
        // `clean` is for Plain only: never passed with Custom.
        c.request.pg = PgBackupOptions {
            clean: true,
            ..Default::default()
        };
        assert!(tail(&c).is_empty());
    }

    #[test]
    fn pg_plain_clean_and_create() {
        let mut c = Case::pg(16);
        c.request.format = BackupFormat::Plain;
        c.request.pg = PgBackupOptions {
            no_owner: true,
            no_privileges: true,
            create: true,
            clean: true,
        };
        assert_eq!(
            c.pg_args().unwrap()[5..],
            [
                "--format=plain",
                "--no-owner",
                "--no-privileges",
                "--create",
                "--clean",
                "--if-exists"
            ]
        );
    }

    #[test]
    fn conninfo_quotes_values() {
        let mut c = Case::pg(16);
        c.endpoint.host = "it's a\\b host".into();
        c.user = "o'brien\\x y".into();
        c.database = "my db' sslmode=disable".into();
        let info = c.conninfo().unwrap();
        assert!(
            info.starts_with(
                "host='it\\'s a\\\\b host' port=5432 user='o\\'brien\\\\x y' \
             dbname='my db\\' sslmode=disable' sslmode=prefer "
            ),
            "{info}"
        );
        // A database name read as a connection string or an option stays a name.
        c.database = "-x host=evil".into();
        assert!(c.conninfo().unwrap().contains("dbname='-x host=evil' "));
        #[cfg(unix)]
        {
            let c = Case::pg(16);
            let mut i = c.input();
            i.secret_file = Path::new("/run/a b/it's\\x.cred");
            assert!(
                pg_conninfo(&i)
                    .unwrap()
                    .contains(" passfile='/run/a b/it\\'s\\\\x.cred' ")
            );
        }
    }

    #[test]
    fn pg_relay_uses_hostaddr() {
        let mut c = Case::pg(16);
        c.endpoint.relay = relay();
        c.ssl = ssl(SslMode::VerifyFull, true);
        assert_eq!(
            c.conninfo().unwrap(),
            format!(
                "host='db.example' hostaddr=127.0.0.1 port=40123 user='alice' dbname='shop' \
                 sslmode=verify-full sslrootcert={} {PASS} gssencmode=disable {TAIL}",
                q(&abs("ca.pem"))
            )
        );
    }

    #[test]
    fn pg_unix_socket_host_passes_through() {
        let mut c = Case::pg(16);
        c.endpoint.host = "/var/run/postgresql".into();
        assert!(
            c.conninfo()
                .unwrap()
                .starts_with("host='/var/run/postgresql' port=5432 user=")
        );
        // A socket is local: with a relay, pg_dump would send the password file to whatever
        // listens on this machine's socket instead of going through the tunnel.
        c.endpoint.relay = relay();
        refused(c.conninfo(), "socket");
        // libpq ignores sslmode on a socket: a mode that promises TLS cannot be kept.
        c.endpoint.relay = None;
        for mode in [SslMode::Require, SslMode::VerifyCa, SslMode::VerifyFull] {
            c.ssl = ssl(mode, true);
            refused(c.conninfo(), "socket");
        }
        c.ssl = ssl(SslMode::Disable, false);
        assert!(c.conninfo().is_ok());
    }

    #[test]
    fn pg_host_list_refused() {
        let mut c = Case::pg(16);
        c.endpoint.host = "good,evil".into();
        refused(c.conninfo(), "host");
    }

    #[test]
    fn pg_dump_before_12_refused() {
        // Before 12, `gssencmode` is unknown to pg_dump's own checks while a newer libpq
        // would still try GSS encryption first: refused rather than run without it.
        refused(Case::pg(11).conninfo(), "12 or later");
        refused(Case::pg(10).pg_args(), "12 or later");
        assert!(
            Case::pg(12)
                .conninfo()
                .unwrap()
                .contains(" gssencmode=disable ")
        );
    }

    #[test]
    fn pg_table_patterns_are_literal() {
        let o = |schema: Option<&str>, name: &str| ObjectRef {
            schema: schema.map(Into::into),
            name: name.into(),
        };
        assert_eq!(pg_table_pattern(&o(Some("a"), "b")), "\"a\".\"b\"");
        assert_eq!(pg_table_pattern(&o(None, "a.b")), "\"a.b\"");
        assert_eq!(
            pg_table_pattern(&o(Some("public"), "x*")),
            "\"public\".\"x*\""
        );
        assert_eq!(
            pg_table_pattern(&o(Some("s"), "Mixed\"Q")),
            "\"s\".\"Mixed\"\"Q\""
        );
        assert_eq!(pg_table_pattern(&o(None, "t")), "\"t\"");
        let mut c = Case::pg(16);
        c.request.tables = vec![o(Some("public"), "-x"), o(None, "?")];
        assert_eq!(
            c.pg_args().unwrap()[6..],
            ["--table=\"public\".\"-x\"", "--table=\"?\""]
        );
    }

    /// (app mode, CA file, pg_dump major) → the TLS part of the connection string, or a
    /// refusal containing the text.
    #[test]
    fn ssl_mapping_pg() {
        let ca = q(&abs("ca.pem"));
        let cases: Vec<(SslMode, bool, u32, Result<String, &str>)> = vec![
            (SslMode::Disable, false, 16, Ok("sslmode=disable".into())),
            (SslMode::Disable, true, 16, Ok("sslmode=disable".into())),
            (SslMode::Prefer, false, 16, Ok("sslmode=prefer".into())),
            // The CA is passed for the verifying modes only.
            (SslMode::Prefer, true, 16, Ok("sslmode=prefer".into())),
            (SslMode::Require, true, 12, Ok("sslmode=require".into())),
            (
                SslMode::VerifyCa,
                true,
                12,
                Ok(format!("sslmode=verify-ca sslrootcert={ca}")),
            ),
            (SslMode::VerifyCa, false, 16, Err("needs a CA certificate")),
            (
                SslMode::VerifyFull,
                true,
                12,
                Ok(format!("sslmode=verify-full sslrootcert={ca}")),
            ),
            (
                SslMode::VerifyFull,
                false,
                16,
                Ok("sslmode=verify-full sslrootcert=system".into()),
            ),
            (
                SslMode::VerifyFull,
                false,
                17,
                Ok("sslmode=verify-full sslrootcert=system".into()),
            ),
            (SslMode::VerifyFull, false, 15, Err("16 or later is needed")),
        ];
        for (mode, with_ca, major, want) in cases {
            let mut c = Case::pg(major);
            c.ssl = ssl(mode, with_ca);
            let got = c.conninfo();
            match want {
                Ok(tls) => {
                    let info = got.unwrap();
                    let start = info.find(" sslmode=").unwrap() + 1;
                    let end = info.find(" passfile=").unwrap();
                    assert_eq!(
                        &info[start..end],
                        tls,
                        "{mode:?} ca={with_ca} pg_dump {major}"
                    );
                }
                Err(needle) => refused(got, needle),
            }
        }
    }

    #[test]
    fn pg_verify_ca_without_ca_refused() {
        let mut c = Case::pg(17);
        c.ssl = ssl(SslMode::VerifyCa, false);
        refused(c.pg_args(), "needs a CA certificate");
    }

    #[test]
    fn mysql_defaults_file_is_first() {
        let c = Case::my(Flavor::Mysql, v(8, 4, 3), Flavor::Mysql, 8);
        assert_eq!(
            c.my_args().unwrap(),
            [
                "--defaults-file=/run/tm/backup-0123456789abcdef.cred",
                "--host=db.example",
                "--port=3306",
                "--user=alice",
                "--protocol=TCP",
                "--default-character-set=utf8mb4",
                "--hex-blob",
                "--no-tablespaces",
                "--verbose",
                "--result-file=/out/shop.dump.part",
                "--ssl-mode=PREFERRED",
                "--set-gtid-purged=OFF",
                "--routines",
                "--triggers",
                "--single-transaction",
                "--",
                "shop",
            ]
        );
    }

    #[test]
    fn mysql_options_map() {
        // The arguments after the TLS and GTID ones, for a MariaDB tool (no GTID option).
        let tail = |c: &Case| {
            let a = c.my_args().unwrap();
            let from = a
                .iter()
                .position(|s| s == "--skip-ssl-verify-server-cert")
                .unwrap()
                + 1;
            a[from..].to_vec()
        };
        let mut c = Case::my(Flavor::Mariadb, v(11, 4, 2), Flavor::Mariadb, 11);
        assert_eq!(
            tail(&c),
            [
                "--routines",
                "--triggers",
                "--single-transaction",
                "--",
                "shop"
            ]
        );
        c.request.content = BackupContent::SchemaOnly;
        c.request.mysql = MySqlBackupOptions {
            routines: false,
            events: true,
            single_transaction: false,
            gtid: false,
            create_database: true,
        };
        assert_eq!(
            tail(&c),
            [
                "--no-data",
                "--skip-triggers",
                "--events",
                "--databases",
                "--",
                "shop"
            ]
        );
        c.request.content = BackupContent::DataOnly;
        assert_eq!(tail(&c)[0], "--no-create-info");
    }

    #[test]
    fn mysql_names_after_double_dash() {
        let mut c = Case::my(Flavor::Mysql, v(8, 4, 3), Flavor::Mysql, 8);
        c.database = "--all-databases".into();
        c.user = "-u root".into();
        c.endpoint.host = "-h evil".into();
        c.request.tables = vec![
            ObjectRef {
                schema: None,
                name: "-x".into(),
            },
            ObjectRef {
                schema: None,
                name: "--where=1=0".into(),
            },
        ];
        let a = c.my_args().unwrap();
        let dash = a.iter().position(|s| s == "--").unwrap();
        assert_eq!(a[dash + 1..], ["--all-databases", "-x", "--where=1=0"]);
        // Nothing before `--` is a name standing alone, and every value is in its option.
        assert!(a[..dash].iter().all(|s| s.starts_with("--")), "{a:?}");
        assert!(a.contains(&"--user=-u root".to_string()));
        assert!(a.contains(&"--host=-h evil".to_string()));
    }

    #[test]
    fn nul_in_a_value_refused() {
        let mut c = Case::my(Flavor::Mysql, v(8, 4, 3), Flavor::Mysql, 8);
        c.database = "a\0b".into();
        refused(c.my_args(), "database");
        let mut c = Case::pg(16);
        c.user = "a\0b".into();
        refused(c.pg_args(), "user");
    }

    #[test]
    fn gtid_only_for_mysql_flavor() {
        let has = |c: &Case, s: &str| c.my_args().unwrap().iter().any(|a| a == s);
        let mut c = Case::my(Flavor::Mysql, v(8, 4, 3), Flavor::Mysql, 8);
        c.request.mysql.gtid = true;
        assert!(has(&c, "--set-gtid-purged=AUTO"));
        c.request.mysql.gtid = false;
        assert!(has(&c, "--set-gtid-purged=OFF"));
        // MySQL's tool on MariaDB: never AUTO (MariaDB's GTIDs are not MySQL's).
        let mut c = Case::my(Flavor::Mysql, v(8, 4, 3), Flavor::Mariadb, 11);
        c.request.mysql.gtid = true;
        assert!(has(&c, "--set-gtid-purged=OFF"));
        // MariaDB's tool has no such option.
        let mut c = Case::my(Flavor::Mariadb, v(11, 4, 2), Flavor::Mysql, 8);
        c.request.mysql.gtid = true;
        assert!(
            !c.my_args()
                .unwrap()
                .iter()
                .any(|a| a.starts_with("--set-gtid"))
        );
    }

    #[test]
    fn column_statistics_for_mysql_tool_on_mariadb() {
        let has = |c: Case| {
            c.my_args()
                .unwrap()
                .iter()
                .any(|a| a == "--column-statistics=0")
        };
        assert!(has(Case::my(
            Flavor::Mysql,
            v(8, 0, 36),
            Flavor::Mariadb,
            10
        )));
        assert!(has(Case::my(Flavor::Mysql, v(8, 4, 3), Flavor::Mysql, 5)));
        assert!(!has(Case::my(Flavor::Mysql, v(8, 4, 3), Flavor::Mysql, 8)));
        assert!(!has(Case::my(
            Flavor::Mysql,
            v(5, 7, 44),
            Flavor::Mariadb,
            10
        )));
        assert!(!has(Case::my(
            Flavor::Mariadb,
            v(11, 4, 2),
            Flavor::Mysql,
            5
        )));
    }

    type TlsRow = (
        SslMode,
        bool,
        bool,
        Version,
        Result<&'static [&'static str], &'static str>,
    );

    /// (app mode, CA file, through the relay, tool version) → the TLS arguments, or a
    /// refusal containing the text, for a server of the tool's family (`server_major`.4).
    fn check_tls_rows(flavor: Flavor, server_major: u32, rows: &[TlsRow]) {
        for (mode, with_ca, through, version, want) in rows {
            let mut c = Case::my(flavor, *version, flavor, server_major);
            c.ssl = ssl(*mode, *with_ca);
            if *through {
                c.endpoint.relay = relay();
            }
            let got = mysql_tls_args(&c.input()).map(strings);
            match want {
                Ok(args) => {
                    let ca = format!("--ssl-ca={}", abs("ca.pem"));
                    let want: Vec<String> = args
                        .iter()
                        .map(|a| {
                            if *a == "CA" {
                                ca.clone()
                            } else {
                                a.to_string()
                            }
                        })
                        .collect();
                    assert_eq!(
                        got.unwrap(),
                        want,
                        "{flavor:?} {mode:?} ca={with_ca} relay={through} {version}"
                    );
                }
                Err(needle) => refused(got, needle),
            }
        }
    }

    #[test]
    fn ssl_mapping_mysql() {
        use SslMode::*;
        let new = v(8, 4, 3);
        let rows: &[TlsRow] = &[
            (Disable, true, false, new, Ok(&["--ssl-mode=DISABLED"])),
            (Prefer, true, false, new, Ok(&["--ssl-mode=PREFERRED"])),
            (Prefer, false, true, new, Ok(&["--ssl-mode=PREFERRED"])),
            (Require, false, false, new, Ok(&["--ssl-mode=REQUIRED"])),
            (
                Require,
                true,
                true,
                v(5, 7, 11),
                Ok(&["--ssl-mode=REQUIRED"]),
            ),
            (
                VerifyFull,
                true,
                false,
                new,
                Ok(&["--ssl-mode=VERIFY_IDENTITY", "CA"]),
            ),
            (
                VerifyFull,
                false,
                false,
                new,
                Err("set a CA certificate file"),
            ),
            (VerifyFull, true, true, new, Err("through the SSH tunnel")),
            (VerifyCa, true, false, new, Err("not available")),
            // No `--ssl-mode` before 5.7.11: refused rather than run without it.
            (Require, false, false, v(5, 7, 10), Err("too old")),
            (Disable, false, false, v(5, 6, 51), Err("too old")),
        ];
        check_tls_rows(Flavor::Mysql, 8, rows);
    }

    #[test]
    fn ssl_mapping_mariadb() {
        use SslMode::*;
        let new = v(11, 4, 2);
        let unchecked: &[&str] = &["--ssl", "--skip-ssl-verify-server-cert"];
        // A MariaDB 10.11 server: no zero-configuration proof (`mariadb_require_rules`).
        let rows: &[TlsRow] = &[
            (Disable, true, false, new, Ok(&["--skip-ssl"])),
            (Disable, false, false, v(10, 1, 48), Ok(&["--skip-ssl"])),
            (Prefer, false, false, new, Ok(unchecked)),
            (Prefer, true, true, new, Ok(unchecked)),
            // `--ssl` alone falls back to clear text when the server offers no TLS
            // (Connector/C fails only when it checks the certificate): Require is checked,
            // or refused.
            (
                Require,
                false,
                false,
                v(10, 2, 0),
                Err("checks the server certificate"),
            ),
            (Require, false, false, new, Err("set a CA certificate file")),
            (
                Require,
                true,
                false,
                v(10, 2, 0),
                Ok(&["--ssl", "--ssl-verify-server-cert", "CA"]),
            ),
            (
                Require,
                true,
                true,
                new,
                Ok(&["--ssl", "--ssl-verify-server-cert", "CA"]),
            ),
            (
                VerifyFull,
                true,
                false,
                v(10, 11, 7),
                Ok(&["--ssl", "--ssl-verify-server-cert", "CA"]),
            ),
            (
                VerifyFull,
                false,
                false,
                new,
                Err("set a CA certificate file"),
            ),
            (VerifyFull, true, true, new, Err("through the SSH tunnel")),
            (VerifyCa, true, false, new, Err("not available")),
            // Before Connector/C, even a checked certificate may not stop a fallback.
            (Require, true, false, v(10, 1, 48), Err("10.2 or later")),
            (VerifyFull, true, false, v(10, 1, 48), Err("10.2 or later")),
            // Prefer may fall back to clear text in the app too.
            (Prefer, false, false, v(10, 1, 48), Ok(unchecked)),
        ];
        check_tls_rows(Flavor::Mariadb, 10, rows);
    }

    /// `Require` with a MariaDB tool (#974): (tool, server, CA file, through the relay) →
    /// the TLS arguments, or a refusal containing the text.
    #[test]
    fn mariadb_require_rules() {
        let verify: &[&str] = &["--ssl", "--ssl-verify-server-cert"];
        let verify_ca: &[&str] = &["--ssl", "--ssl-verify-server-cert", "CA"];
        let maria = |major, minor| server(Flavor::Mariadb, major, minor);
        type Row = (
            Version,
            ServerVersion,
            bool,
            bool,
            Result<&'static [&'static str], &'static str>,
        );
        let rows: Vec<Row> = vec![
            // 11.4 tools: a MariaDB 11.4+ server proves its certificate during the login.
            (v(11, 4, 2), maria(11, 4), false, false, Ok(verify)),
            (v(11, 8, 1), maria(12, 0), false, false, Ok(verify)),
            (v(12, 0, 2), maria(11, 4), true, false, Ok(verify_ca)),
            // An older server or MySQL does not: a CA file is needed without SSH.
            (
                v(11, 4, 2),
                maria(10, 11),
                false,
                false,
                Err("set a CA certificate file"),
            ),
            (
                v(11, 4, 2),
                server(Flavor::Mysql, 8, 4),
                false,
                false,
                Err("set a CA certificate file"),
            ),
            (v(11, 4, 2), maria(10, 11), true, false, Ok(verify_ca)),
            // Through SSH, Connector/C 3.4 checks no name on 127.0.0.1, TLS stays required.
            (v(11, 4, 5), maria(10, 11), false, true, Ok(verify)),
            (v(11, 4, 5), maria(11, 4), false, true, Ok(verify)),
            (v(11, 4, 5), maria(10, 6), true, true, Ok(verify_ca)),
            // Before 11.4: the chain against a CA file and the host name, so no SSH.
            (v(10, 11, 7), maria(11, 4), true, false, Ok(verify_ca)),
            (
                v(11, 3, 2),
                maria(11, 4),
                false,
                false,
                Err("mariadb-dump 11.4 or later"),
            ),
            (
                v(10, 11, 7),
                maria(11, 4),
                true,
                true,
                Err("connect without SSH"),
            ),
            (
                v(10, 11, 7),
                maria(11, 4),
                false,
                true,
                Err("set a CA certificate file"),
            ),
            (
                v(10, 1, 48),
                maria(11, 4),
                true,
                false,
                Err("10.2 or later"),
            ),
        ];
        for (tool, server, with_ca, through, want) in rows {
            let mut c = Case::my(Flavor::Mariadb, tool, Flavor::Mariadb, 11);
            c.server = server.clone();
            c.ssl = ssl(SslMode::Require, with_ca);
            if through {
                c.endpoint.relay = relay();
            }
            let got = mysql_tls_args(&c.input()).map(strings);
            let what = format!(
                "{tool} on {:?} {} ca={with_ca} relay={through}",
                server.flavor, server.version
            );
            match want {
                Ok(args) => {
                    let ca = format!("--ssl-ca={}", abs("ca.pem"));
                    let want: Vec<String> = args
                        .iter()
                        .map(|a| {
                            if *a == "CA" {
                                ca.clone()
                            } else {
                                a.to_string()
                            }
                        })
                        .collect();
                    assert_eq!(got.unwrap(), want, "{what}");
                }
                Err(needle) => {
                    let e = got.expect_err(&what);
                    assert!(e.message.contains(needle), "{what}: {:?}", e.message);
                }
            }
        }
    }

    /// Whatever the tool, server, CA file and route: a mode that promises TLS never gets
    /// arguments that can fall back to clear text.
    #[test]
    fn required_tls_never_falls_back() {
        let tools = [
            (Flavor::Mariadb, v(10, 1, 48)),
            (Flavor::Mariadb, v(10, 2, 0)),
            (Flavor::Mariadb, v(10, 11, 7)),
            (Flavor::Mariadb, v(11, 3, 2)),
            (Flavor::Mariadb, v(11, 4, 0)),
            (Flavor::Mariadb, v(11, 8, 2)),
            (Flavor::Mysql, v(5, 7, 10)),
            (Flavor::Mysql, v(8, 0, 36)),
            (Flavor::Mysql, v(8, 4, 3)),
        ];
        let servers = [
            server(Flavor::Mariadb, 10, 11),
            server(Flavor::Mariadb, 11, 4),
            server(Flavor::Mysql, 8, 4),
        ];
        for (flavor, version) in tools {
            for srv in &servers {
                for mode in [SslMode::Require, SslMode::VerifyFull] {
                    for (with_ca, through) in
                        [(false, false), (true, false), (false, true), (true, true)]
                    {
                        let mut c = Case::my(flavor, version, Flavor::Mariadb, 11);
                        c.server = srv.clone();
                        c.ssl = ssl(mode, with_ca);
                        if through {
                            c.endpoint.relay = relay();
                        }
                        let Ok(a) = c.my_args() else { continue };
                        let what = format!(
                            "{flavor:?} {version} {mode:?} ca={with_ca} relay={through}: {a:?}"
                        );
                        assert!(!a.iter().any(|s| s.starts_with("--skip-ssl")), "{what}");
                        match flavor {
                            Flavor::Mysql => assert!(
                                a.iter().any(|s| s == "--ssl-mode=REQUIRED"
                                    || s == "--ssl-mode=VERIFY_IDENTITY"),
                                "{what}"
                            ),
                            _ => {
                                assert!(a.iter().any(|s| s == "--ssl-verify-server-cert"), "{what}")
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn mariadb_require_needs_a_checked_certificate() {
        let mut c = Case::my(Flavor::Mariadb, v(10, 11, 7), Flavor::Mariadb, 11);
        c.ssl = ssl(SslMode::Require, false);
        refused(c.my_args(), "checks the server certificate");
        c.ssl = ssl(SslMode::Require, true);
        let a = c.my_args().unwrap();
        assert!(a.contains(&"--ssl-verify-server-cert".to_string()), "{a:?}");
        assert!(!a.iter().any(|s| s == "--skip-ssl-verify-server-cert"));
        assert!(a.contains(&format!("--ssl-ca={}", abs("ca.pem"))));
        c.endpoint.relay = relay();
        refused(c.my_args(), "checks the server certificate");
        // An 11.4 tool keeps it through the relay, the certificate checked as far as
        // Connector/C does on a loopback address.
        c.version = v(11, 4, 5);
        let a = c.my_args().unwrap();
        assert!(a.contains(&"--ssl-verify-server-cert".to_string()), "{a:?}");
        assert_eq!(a[1..3], ["--host=127.0.0.1", "--port=40123"]);
        // MySQL's tool has a real REQUIRED mode, without a CA and through the relay.
        let mut c = Case::my(Flavor::Mysql, v(8, 4, 3), Flavor::Mariadb, 11);
        c.ssl = ssl(SslMode::Require, false);
        c.endpoint.relay = relay();
        assert!(
            c.my_args()
                .unwrap()
                .contains(&"--ssl-mode=REQUIRED".to_string())
        );
    }

    /// The tool gets the session's pinned mode: a Prefer session that negotiated TLS
    /// never lets the dump fall back to clear text.
    #[test]
    fn pinned_prefer_session_requires_tls() {
        let mut c = Case::pg(16);
        c.recorded = TlsState::Unverified;
        assert!(c.conninfo().unwrap().contains(" sslmode=require "));
        c.recorded = TlsState::Off;
        assert!(c.conninfo().unwrap().contains(" sslmode=prefer "));
        let mut c = Case::my(Flavor::Mysql, v(8, 4, 3), Flavor::Mysql, 8);
        c.recorded = TlsState::Verified;
        assert!(
            c.my_args()
                .unwrap()
                .contains(&"--ssl-mode=REQUIRED".to_string())
        );
        // MariaDB: the session's `Prefer` becomes a checked certificate, never `--ssl` alone
        // (#974: an 11.4 tool on an 11.4 server needs no CA file; an older tool does).
        let mut c = Case::my(Flavor::Mariadb, v(11, 4, 2), Flavor::Mariadb, 11);
        c.recorded = TlsState::Unverified;
        let a = c.my_args().unwrap();
        assert!(a.contains(&"--ssl-verify-server-cert".to_string()), "{a:?}");
        assert!(!a.iter().any(|s| s == "--skip-ssl-verify-server-cert"));
        c.version = v(10, 11, 7);
        refused(c.my_args(), "checks the server certificate");
        c.recorded = TlsState::Off;
        assert!(
            c.my_args()
                .unwrap()
                .contains(&"--skip-ssl-verify-server-cert".to_string())
        );
    }

    #[test]
    fn verify_full_without_ca_mysql_refused() {
        for flavor in [Flavor::Mysql, Flavor::Mariadb] {
            let mut c = Case::my(flavor, v(11, 4, 2), flavor, 8);
            c.ssl = ssl(SslMode::VerifyFull, false);
            refused(c.my_args(), "set a CA certificate file");
        }
    }

    #[test]
    fn verify_full_through_relay_mysql_refused() {
        for flavor in [Flavor::Mysql, Flavor::Mariadb] {
            let mut c = Case::my(flavor, v(11, 4, 2), flavor, 8);
            c.ssl = ssl(SslMode::VerifyFull, true);
            c.endpoint.relay = relay();
            refused(c.my_args(), "through the SSH tunnel");
        }
        // Require through the relay dials the relay.
        let mut c = Case::my(Flavor::Mysql, v(8, 4, 3), Flavor::Mysql, 8);
        c.ssl = ssl(SslMode::Require, false);
        c.endpoint.relay = relay();
        let a = c.my_args().unwrap();
        assert_eq!(a[1..3], ["--host=127.0.0.1", "--port=40123"]);
    }

    #[test]
    fn client_cert_and_key_passed() {
        let with_identity = |mode| SslConfig {
            cert_file: Some(abs("client.pem")),
            key_file: Some(abs("client.key")),
            ..ssl(mode, false)
        };
        let mut c = Case::pg(16);
        c.ssl = with_identity(SslMode::Require);
        assert!(c.conninfo().unwrap().contains(&format!(
            "sslmode=require sslcert={} sslkey={} ",
            q(&abs("client.pem")),
            q(&abs("client.key"))
        )));
        c.ssl = with_identity(SslMode::Disable);
        assert!(!c.conninfo().unwrap().contains("sslcert"));
        let mut c = Case::my(Flavor::Mysql, v(8, 4, 3), Flavor::Mysql, 8);
        c.ssl = with_identity(SslMode::Require);
        assert_eq!(
            strings(mysql_tls_args(&c.input()).unwrap()),
            [
                "--ssl-mode=REQUIRED".to_string(),
                format!("--ssl-cert={}", abs("client.pem")),
                format!("--ssl-key={}", abs("client.key")),
            ]
        );
        // A certificate without its key, or a relative path, is refused.
        c.ssl.key_file = None;
        refused(c.my_args(), "needs its key");
        let mut c = Case::pg(16);
        c.ssl = SslConfig {
            ca_file: Some("ca.pem".into()),
            ..ssl(SslMode::VerifyFull, false)
        };
        refused(c.conninfo(), "full path");
    }

    #[test]
    fn check_request_refuses_bad_combinations() {
        let ok = |kind, r: &BackupRequest| check_request(kind, r).is_ok();
        let pg = request(BackupFormat::Custom);
        assert!(ok(DriverKind::Postgres, &pg));
        assert!(ok(DriverKind::Postgres, &request(BackupFormat::Plain)));
        assert!(ok(DriverKind::MySql, &request(BackupFormat::Plain)));
        assert!(ok(DriverKind::MariaDb, &request(BackupFormat::Plain)));
        assert!(ok(DriverKind::Sqlite, &request(BackupFormat::SqliteFile)));
        // Format by engine.
        refused(check_request(DriverKind::MySql, &pg), "format");
        refused(
            check_request(DriverKind::Sqlite, &request(BackupFormat::Plain)),
            "format",
        );
        refused(
            check_request(DriverKind::Postgres, &request(BackupFormat::SqliteFile)),
            "format",
        );
        refused(
            check_request(DriverKind::MongoDb, &request(BackupFormat::Plain)),
            "not supported",
        );
        // clean only in Plain.
        let mut r = request(BackupFormat::Custom);
        r.pg.clean = true;
        refused(check_request(DriverKind::Postgres, &r), "clean");
        r.format = BackupFormat::Plain;
        assert!(ok(DriverKind::Postgres, &r));
        // gzip refused in Custom and SQLite.
        let mut r = request(BackupFormat::Custom);
        r.gzip = true;
        refused(check_request(DriverKind::Postgres, &r), "gzip");
        let mut r = request(BackupFormat::SqliteFile);
        r.gzip = true;
        refused(check_request(DriverKind::Sqlite, &r), "gzip");
        let mut r = request(BackupFormat::Plain);
        r.gzip = true;
        assert!(ok(DriverKind::MySql, &r));
        // Tables: not for SQLite, not with "create database", never empty.
        let table = |name: &str| ObjectRef {
            schema: None,
            name: name.into(),
        };
        let mut r = request(BackupFormat::SqliteFile);
        r.tables = vec![table("t")];
        refused(check_request(DriverKind::Sqlite, &r), "whole file");
        for content in [BackupContent::SchemaOnly, BackupContent::DataOnly] {
            let mut r = request(BackupFormat::SqliteFile);
            r.content = content;
            refused(check_request(DriverKind::Sqlite, &r), "whole file");
        }
        let mut r = request(BackupFormat::Plain);
        r.tables = vec![table("t")];
        assert!(ok(DriverKind::MySql, &r));
        r.mysql.create_database = true;
        refused(check_request(DriverKind::MySql, &r), "create database");
        let mut r = request(BackupFormat::Custom);
        r.tables = vec![table("")];
        refused(check_request(DriverKind::Postgres, &r), "table name");
        r.tables = vec![ObjectRef {
            schema: Some(String::new()),
            name: "t".into(),
        }];
        refused(check_request(DriverKind::Postgres, &r), "table name");
        // Stamp format.
        for bad in [
            "2026122-101500",
            "20261220101500",
            "20261220-10150x",
            "../../x",
            "",
        ] {
            let mut r = request(BackupFormat::Custom);
            r.stamp = bad.into();
            refused(check_request(DriverKind::Postgres, &r), "YYYYMMDD");
        }
        // Database name.
        let mut r = request(BackupFormat::Custom);
        r.database = Some(String::new());
        refused(check_request(DriverKind::Postgres, &r), "database");
    }

    #[test]
    fn display_command_uses_placeholders() {
        let mut c = Case::pg(16);
        c.request.format = BackupFormat::Plain;
        c.request.tables = vec![ObjectRef {
            schema: Some("public".into()),
            name: "orders".into(),
        }];
        let mut i = c.input();
        i.secret_file = Path::new(PASSWORD_FILE_PLACEHOLDER);
        i.output = Path::new(OUTPUT_FILE_PLACEHOLDER);
        let shown = display_command(Path::new("pg_dump"), &pg_dump_args(&i).unwrap());
        assert_eq!(
            shown,
            "pg_dump --verbose --no-password --lock-wait-timeout=30s \
             --dbname=\"host='db.example' port=5432 user='alice' dbname='shop' sslmode=prefer \
             passfile='<password file>' gssencmode=disable connect_timeout=10 \
             application_name='TableMax backup'\" --file='<output file>' --format=plain \
             --table='\"public\".\"orders\"'"
        );
        assert!(!shown.contains("/run/") && !shown.contains(".cred"));

        let c = Case::my(Flavor::Mariadb, v(11, 4, 2), Flavor::Mariadb, 11);
        let mut i = c.input();
        i.secret_file = Path::new(PASSWORD_FILE_PLACEHOLDER);
        i.output = Path::new(OUTPUT_FILE_PLACEHOLDER);
        let shown = display_command(Path::new("mariadb-dump"), &mysqldump_args(&i).unwrap());
        assert!(
            shown.starts_with("mariadb-dump --defaults-file='<password file>' --host=db.example"),
            "{shown}"
        );
        assert!(shown.contains(" --result-file='<output file>' "));
        assert!(shown.ends_with(" -- shop"));
        // Quoting for reading: `$`, `"` and `\` cannot be read as shell syntax.
        assert_eq!(quote_word("a'$b\"\\"), "\"a'\\$b\\\"\\\\\"");
        assert_eq!(quote_word(""), "''");
    }
}
