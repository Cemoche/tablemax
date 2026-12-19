//! Opening a SQL Server session (spec §3 "Connexion", decisions 2 to 5, 17, 20).
//!
//! In order, all within [`CONNECT_TIMEOUT`]:
//!
//! 1. The TLS mode becomes tiberius settings ([`tls_settings`], the table of the plan's
//!    Global Constraints). In `verifyFull` the CA file, when there is one, is read and
//!    checked before anything is dialed: at most [`MAX_CA_FILE_BYTES`], one certificate
//!    ([`check_ca_certificate`]). tiberius-ng 0.13.2 takes a CA only as a path, which it
//!    reads again during the handshake: it gets the path of a private copy of the bytes
//!    that were checked ([`CaCopy`]), removed after the login, never the user's file.
//! 2. The stream comes from the connection's route (`ConnectParams::route`, #151): an SSH
//!    channel through a tunnel, a counted TCP stream otherwise; without a route, a direct
//!    one with a fresh counter. The driver never dials by itself and never listens.
//! 3. tiberius logs in on that stream (pre-login, TLS, login), under the stream guard
//!    (`guard.rs`) that bounds what the not-yet-trusted server may send. TLS checks the
//!    host the user typed (`ConnectParams::host`), through a tunnel too. In `verifyFull`
//!    tiberius reads files during the handshake (the CA copy, or the system's roots through
//!    `rustls-native-certs`, at every connect: it takes no root store of ours), so that
//!    login runs on a blocking-pool thread ([`off_workers`]), never on the runtime's
//!    workers.
//! 4. The server's version and edition are read ([`check_server`]): below SQL Server 2012
//!    (major 11) or on Azure Synapse / Fabric warehouses, the session is refused.
//! 5. The session options the driver relies on are set ([`SESSION_OPTIONS`]).
//!
//! Dropping the returned future at any point closes the stream: nothing keeps running.

use std::future::Future;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use tiberius::{AuthMethod, Client, Config, EncryptionLevel};
use tokio_util::compat::TokioAsyncReadCompatExt;

use super::conn::TdsClient;
use super::errors::{self, ConnectContext};
use super::guard::{Guarded, Io, Watch};
use super::SqlServerSession;
use crate::driver::{ConnectParams, dml};
use crate::driver::tls::{SslConfig, SslMode, TlsState, install_crypto_provider, off_runtime};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::relay::Route;
use crate::traffic::Traffic;

/// Bound on a whole connection attempt: the route, the TLS handshake, the login and the
/// session setup.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Oldest SQL Server major version the driver accepts: SQL Server 2012 (`OFFSET … FETCH`).
pub const MIN_MAJOR_VERSION: u32 = 11;

/// `SERVERPROPERTY('EngineEdition')` values the driver tells apart.
pub const EDITION_AZURE_SQL_DATABASE: i32 = 5;
pub const EDITION_AZURE_SYNAPSE: i32 = 6;
pub const EDITION_AZURE_MANAGED_INSTANCE: i32 = 8;
pub const EDITION_SYNAPSE_SERVERLESS_OR_FABRIC: i32 = 11;

/// The name the session shows in `sys.dm_exec_sessions.program_name` (`APP_NAME()`).
pub const APPLICATION_NAME: &str = "TableMax";

/// Largest CA file read.
pub const MAX_CA_FILE_BYTES: u64 = 1024 * 1024;

pub const CA_ONE_CERTIFICATE: &str =
    "the CA file of a SQL Server connection must hold one certificate";
pub const TOO_OLD: &str = "SQL Server 2012 or newer is required";

/// The CA file extensions tiberius reads (PEM for `.pem` / `.crt`, DER for `.der`).
const CA_EXTENSIONS: [&str; 3] = ["pem", "crt", "der"];

/// The only protocol version of a verified session: TDS 7.x runs TLS 1.2 inside its
/// pre-login packets (TLS 1.3 needs TDS 8.0 strict mode, spec §2 step 2).
static TLS12_ONLY: &[&rustls::SupportedProtocolVersion] = &[&rustls::version::TLS12];

/// The options every SQL Server session of the app runs with, set once right after the
/// login. tiberius already logs in as an ODBC client, for which the server turns
/// `ANSI_DEFAULTS` on; they are set again here so a server's `user options` cannot change
/// them, and they are what SSMS uses, so a script behaves as it does there:
///
/// - `ANSI_NULLS`, `ANSI_PADDING`, `ANSI_WARNINGS`, `ARITHABORT`,
///   `CONCAT_NULL_YIELDS_NULL` on and `NUMERIC_ROUNDABORT` off: what writes to tables with
///   indexed views, filtered indexes or computed column indexes need, and a value too long
///   for its column fails instead of being cut (decision 20).
/// - `QUOTED_IDENTIFIER` on: `"name"` is a name, not a string, as the safe-mode classifier
///   (`safety.rs`) and the grid's statements read it. A user can turn it off in a SQL tab;
///   it then stays off in that tab's session only.
/// - `ANSI_NULL_DFLT_ON` on, `IMPLICIT_TRANSACTIONS` and `CURSOR_CLOSE_ON_COMMIT` off.
///
/// Left at the server's defaults: `XACT_ABORT` (off; the grid's writes turn it on for
/// their own transaction), `LOCK_TIMEOUT` (-1: catalog reads set theirs inside their own
/// statement, `browse.rs`), `DATEFORMAT` / `LANGUAGE` (the login's; the browse connection
/// sets `DATEFORMAT ymd` before its first grid statement, plan Task 10).
pub const SESSION_OPTIONS: &str = "SET ANSI_NULLS ON; SET ANSI_NULL_DFLT_ON ON; \
     SET ANSI_PADDING ON; SET ANSI_WARNINGS ON; SET ARITHABORT ON; \
     SET CONCAT_NULL_YIELDS_NULL ON; SET NUMERIC_ROUNDABORT OFF; SET QUOTED_IDENTIFIER ON; \
     SET IMPLICIT_TRANSACTIONS OFF; SET CURSOR_CLOSE_ON_COMMIT OFF";

/// Read before anything else, so an old server or another dialect is refused first. The
/// third column is what the server identity is made of ([`server_identity`]).
pub(crate) const SERVER_QUERY: &str = "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(128)), \
     CAST(SERVERPROPERTY('EngineEdition') AS int), \
     CAST(COALESCE(@@SERVERNAME, SERVERPROPERTY('ServerName')) AS nvarchar(256))";

/// The server identity of a session (`Session::server_identity`, #790), from what
/// [`SERVER_QUERY`] read: `@@SERVERNAME`, the name SQL Server recorded for itself at setup
/// (`sys.servers`, id 0; `SERVERPROPERTY('ServerName')`, machine and instance, when it was
/// dropped). It stays with the server's `master` database: renaming the machine, recreating
/// a container on the same data volume or restarting keeps it, while another installation
/// has its own (Docker: the container's host name when its volume was first set up; Azure
/// SQL Database: the logical server's name).
///
/// What it misses: two servers set up under the same host name (containers given the same
/// `hostname`, cloned virtual machines, an image shipped with its data) read alike and are
/// told apart only by the table identity (#791: `object_id` and `create_date`); a replica or
/// a failover partner has its own name, so a tab bound on the primary is refused after a
/// failover through a listener. Not the machine name alone: it changes with a recreated
/// container, which would refuse as "another server" the same data. Nothing read (a server
/// that answers `NULL` for both): `None`, as on the other engines.
pub(crate) fn server_identity(name: Option<&str>) -> Option<String> {
    name.map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| dml::server_identity_of(&format!("sqlserver:servername:{n}")))
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

/// What a TLS mode asks of tiberius.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TlsSettings {
    pub encryption: EncryptionLevel,
    pub trust: Trust,
}

/// How the server's certificate is checked.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Trust {
    /// Not at all (`trust_cert`): `disable`, `prefer`, `require`. The modes that encrypt
    /// without verifying.
    ///
    /// Known gap (#933, until tiberius-ng changes): unlike the other engines' `NoVerify`
    /// (`driver/tls.rs`), which accepts any certificate but still verifies the handshake
    /// signature (CertificateVerify, `TLS_SIGNATURE_INVALID`), tiberius-ng 0.13.2's
    /// `trust_cert` verifier (`NoCertVerifier`, `client/tls_stream/rustls_tls_stream.rs`)
    /// accepts the signature without checking it, so these modes do not prove the server
    /// holds the key of the certificate it sent, and `TLS_SIGNATURE_INVALID` is never
    /// reported on SQL Server. The driver cannot supply its own verifier: tiberius-ng builds
    /// the rustls `ClientConfig` itself (`TrustConfig` is crate-private; no setter takes a
    /// `ClientConfig` or a `ServerCertVerifier`; `tls_crypto_provider` is refused with
    /// `trust_cert`) and runs the TLS handshake itself, inside the TDS pre-login packets, so
    /// the caller cannot hand it a TLS stream either. What these modes promise is unchanged
    /// (encryption without identity: an interceptor can send a certificate of its own with a
    /// valid signature anyway); `verifyFull` uses rustls' own verifier and checks both.
    /// Not vendored for this: a copy of the TDS client for a check that adds no protection
    /// against an interceptor in these modes; to revisit when tiberius-ng takes a verifier.
    AnyCertificate,
    /// Against the system's roots, the name being the host the user typed (`verifyFull`
    /// without a CA file); `ring` and TLS 1.2 pinned for the session.
    SystemRoots,
    /// Against the one certificate of this file only (`verifyFull` with a CA file), read
    /// and checked before dialing; name checked, `ring` and TLS 1.2 pinned.
    CaFile(String),
}

/// The tiberius settings of a saved TLS configuration (Global Constraints, "TLS"). No
/// mode gives `EncryptionLevel::NotSupported`: even `disable` encrypts the login.
pub(crate) fn tls_settings(ssl: &SslConfig) -> AppResult<TlsSettings> {
    if ssl.cert_file.is_some() || ssl.key_file.is_some() {
        return Err(invalid(
            "SQL Server connections do not use a client certificate or key: remove them from the TLS settings",
        ));
    }
    let (encryption, trust) = match ssl.mode {
        SslMode::Disable => (EncryptionLevel::Off, Trust::AnyCertificate),
        SslMode::Prefer => (EncryptionLevel::On, Trust::AnyCertificate),
        SslMode::Require => (EncryptionLevel::Required, Trust::AnyCertificate),
        SslMode::VerifyFull => (
            EncryptionLevel::Required,
            match &ssl.ca_file {
                Some(path) => Trust::CaFile(path.clone()),
                None => Trust::SystemRoots,
            },
        ),
        SslMode::VerifyCa => {
            return Err(invalid(
                "SQL Server connections support the TLS modes disable, prefer, require and verify-full only",
            ));
        }
    };
    Ok(TlsSettings { encryption, trust })
}

/// The lowercase extension of `path` when it is one tiberius reads, else `Invalid`.
fn ca_extension(path: &str) -> AppResult<String> {
    std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|e| CA_EXTENSIONS.contains(&e.as_str()))
        .ok_or_else(|| {
            invalid(
                "the CA file of a SQL Server connection must be one certificate in a .pem, .crt or .der file",
            )
        })
}

/// Reads the CA file at `path`: a regular file of at most [`MAX_CA_FILE_BYTES`]. Blocking:
/// called off the runtime. Messages name the file, never its content.
fn read_ca_file(path: &str) -> AppResult<Vec<u8>> {
    let cannot = |e: std::io::Error| invalid(format!("cannot read the CA file \"{path}\": {e}"));
    let too_big = || {
        invalid(format!(
            "the CA file \"{path}\" is larger than 1 MiB: {CA_ONE_CERTIFICATE}"
        ))
    };
    let meta = std::fs::metadata(path).map_err(cannot)?;
    if !meta.is_file() {
        return Err(invalid(format!("the CA file \"{path}\" is not a file")));
    }
    if meta.len() > MAX_CA_FILE_BYTES {
        return Err(too_big());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(cannot)?
        .take(MAX_CA_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(cannot)?;
    if bytes.len() as u64 > MAX_CA_FILE_BYTES {
        return Err(too_big());
    }
    Ok(bytes)
}

/// A private copy of a checked CA file, the path tiberius-ng reads: owner-only, created
/// new (`O_EXCL`, never through a link) in the temporary folder under a random name with
/// the original's extension (tiberius picks PEM or DER from it). Removed when dropped,
/// which [`connect`] does on a blocking thread.
pub(crate) struct CaCopy {
    path: PathBuf,
}

impl CaCopy {
    /// Writes `bytes` to a new copy. Blocking.
    pub(crate) fn write(bytes: &[u8], extension: &str) -> AppResult<CaCopy> {
        let path = std::env::temp_dir().join(format!(
            "tablemax-ca-{}.{extension}",
            uuid::Uuid::new_v4().simple()
        ));
        let cannot = |e: std::io::Error| invalid(format!("cannot copy the CA file: {e}"));
        let mut file = crate::private_fs::create_new_private_file(&path).map_err(cannot)?;
        let copy = CaCopy { path };
        file.write_all(bytes).map_err(cannot)?;
        file.flush().map_err(cannot)?;
        Ok(copy)
    }

    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for CaCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl std::fmt::Debug for CaCopy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CaCopy")
    }
}

/// Reads the CA file at `path` once, checks it and copies the bytes read ([`CaCopy`]).
/// Blocking.
fn copy_checked_ca(path: &str) -> AppResult<CaCopy> {
    let bytes = read_ca_file(path)?;
    check_ca_certificate(path, &bytes)?;
    CaCopy::write(&bytes, &ca_extension(path)?)
}

/// Runs `fut` on a thread of the blocking pool (`Handle::block_on`), so the blocking
/// file reads inside it do not stall the runtime's workers. Dropping the returned future
/// stops `fut` at its next await point and drops it there (its stream closes with it).
/// Needs a runtime that drives its I/O and timers from its own threads (the app's
/// multi-thread runtime; a current-thread one while it is being driven).
pub(crate) async fn off_workers<T: Send + 'static>(
    fut: impl Future<Output = T> + Send + 'static,
) -> AppResult<T> {
    let handle = tokio::runtime::Handle::current();
    let (keep, stop) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::task::spawn_blocking(move || {
        handle.block_on(async move {
            tokio::select! {
                biased;
                _ = stop => None,
                out = fut => Some(out),
            }
        })
    });
    let out = task.await;
    drop(keep);
    // A join error carries the panic message: never forward it.
    match out {
        Ok(Some(out)) => Ok(out),
        _ => Err(AppError::new(ErrorKind::Io, "the SQL Server login stopped")),
    }
}

/// The length of the DER value starting `bytes` (tag, length, content), when it is a
/// SEQUENCE with a definite length.
fn der_length(bytes: &[u8]) -> Option<usize> {
    if bytes.first() != Some(&0x30) {
        return None;
    }
    let first = usize::from(*bytes.get(1)?);
    if first < 0x80 {
        return Some(2 + first);
    }
    let count = first & 0x7F;
    if !(1..=4).contains(&count) {
        return None;
    }
    let length = bytes
        .get(2..2 + count)?
        .iter()
        .fold(0usize, |n, &b| (n << 8) | usize::from(b));
    Some(2 + count + length)
}

/// Checks that `bytes`, the CA file at `path`, holds exactly one usable certificate, in
/// the encoding tiberius will read it in (from its extension).
pub(crate) fn check_ca_certificate(path: &str, bytes: &[u8]) -> AppResult<()> {
    let certificate = match ca_extension(path)?.as_str() {
        "der" => match der_length(bytes) {
            Some(n) if n == bytes.len() => CertificateDer::from(bytes.to_vec()),
            Some(n) if n < bytes.len() => {
                return Err(invalid(format!(
                    "{CA_ONE_CERTIFICATE}: \"{path}\" holds more than one"
                )));
            }
            _ => {
                return Err(invalid(format!(
                    "the CA file \"{path}\" is not a DER certificate"
                )));
            }
        },
        _ => {
            let mut certs = CertificateDer::pem_slice_iter(bytes)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| invalid(format!("the CA file \"{path}\" is not a valid PEM file")))?;
            match certs.len() {
                1 => certs.remove(0),
                0 if der_length(bytes).is_some() => {
                    return Err(invalid(format!(
                        "the CA file \"{path}\" holds no PEM certificate: a DER certificate \
                         must be in a .der file"
                    )));
                }
                0 => {
                    return Err(invalid(format!(
                        "the CA file \"{path}\" holds no PEM certificate"
                    )));
                }
                n => {
                    return Err(invalid(format!(
                        "{CA_ONE_CERTIFICATE}: \"{path}\" holds {n}"
                    )));
                }
            }
        }
    };
    rustls::RootCertStore::empty()
        .add(certificate)
        .map_err(|e| {
            invalid(format!(
                "the CA file \"{path}\" holds an unusable certificate: {e}"
            ))
        })
}

/// What a session is connected to.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerInfo {
    /// `SERVERPROPERTY('ProductVersion')`, e.g. `16.0.4135.4`.
    pub product_version: String,
    pub major: u32,
    /// `SERVERPROPERTY('EngineEdition')`: 5 is Azure SQL Database, 8 Azure SQL Managed
    /// Instance; 1 to 4 an installed SQL Server.
    pub engine_edition: i32,
}

impl ServerInfo {
    /// The version as `server_version()` shows it (decision 17).
    pub fn label(&self) -> String {
        if self.is_azure_sql_database() {
            format!("Azure SQL {}", self.product_version)
        } else {
            self.product_version.clone()
        }
    }

    /// Azure SQL Database: no `USE` (a database switch reconnects, as everywhere in this
    /// driver), `sys.databases` lists the current database and `master` only, unless
    /// connected to `master`.
    pub fn is_azure_sql_database(&self) -> bool {
        self.engine_edition == EDITION_AZURE_SQL_DATABASE
    }
}

/// Accepts the server from its version and edition, or says why not: an unknown version,
/// one below [`MIN_MAJOR_VERSION`], or Azure Synapse / a Fabric warehouse (another
/// dialect, spec §2 "Exclu").
pub fn check_server(version: Option<&str>, edition: Option<i32>) -> AppResult<ServerInfo> {
    let refused = |message: String| AppError::new(ErrorKind::Connection, message);
    let version = version.map(str::trim).unwrap_or_default();
    let major = version
        .split('.')
        .next()
        .and_then(|m| m.parse::<u32>().ok())
        .ok_or_else(|| {
            refused(format!(
                "the server did not report a SQL Server version: {TOO_OLD}"
            ))
        })?;
    if major < MIN_MAJOR_VERSION {
        return Err(refused(format!(
            "{TOO_OLD}: this server reports version {version}"
        )));
    }
    let engine_edition = edition.unwrap_or(0);
    if matches!(
        engine_edition,
        EDITION_AZURE_SYNAPSE | EDITION_SYNAPSE_SERVERLESS_OR_FABRIC
    ) {
        return Err(refused(
            "Azure Synapse Analytics and Microsoft Fabric warehouses are not supported: they \
             speak another SQL dialect"
                .into(),
        ));
    }
    Ok(ServerInfo {
        product_version: version.to_string(),
        major,
        engine_edition,
    })
}

/// The tiberius configuration of one connection. It holds the password until the login
/// is sent (tiberius keeps it zeroized on drop); its `Debug` never shows it.
pub(crate) struct Login {
    config: Config,
    host: String,
    port: u16,
    database: Option<String>,
    tls: TlsSettings,
    /// The file tiberius reads for `Trust::CaFile`, kept until the handshake is over.
    ca_copy: Option<CaCopy>,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Login")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("tls", &self.tls)
            .field("password", &"<redacted>")
            .finish()
    }
}

impl Login {
    /// The configuration for `p` under `tls`. Only `verifyFull` pins a provider: tiberius
    /// refuses one with `trust_cert`, and the other modes take the process's own (ring,
    /// the only one in the build). `Trust::CaFile` takes the CA from `ca_copy`, the copy of
    /// that file's checked bytes, never from the file itself.
    pub(crate) fn new(
        p: &ConnectParams,
        tls: &TlsSettings,
        ca_copy: Option<CaCopy>,
    ) -> AppResult<Login> {
        let mut config = Config::new();
        config.host(&p.host);
        config.port(p.port);
        let database = p.database.clone().filter(|d| !d.is_empty());
        if let Some(db) = &database {
            config.database(db);
        }
        config.application_name(APPLICATION_NAME);
        config.authentication(AuthMethod::sql_server(
            &p.user,
            p.password.as_deref().unwrap_or_default(),
        ));
        config.encryption(tls.encryption);
        match &tls.trust {
            Trust::AnyCertificate => config.trust_cert(),
            Trust::SystemRoots => {}
            Trust::CaFile(_) => match &ca_copy {
                Some(copy) => config.trust_cert_ca(copy.path().display()),
                None => return Err(invalid("the CA file was not read")),
            },
        }
        if tls.trust != Trust::AnyCertificate {
            config
                .tls_crypto_provider(
                    Arc::new(rustls::crypto::ring::default_provider()),
                    TLS12_ONLY,
                )
                .map_err(|e| invalid(format!("TLS configuration error: {e}")))?;
        }
        Ok(Login {
            config,
            host: p.host.clone(),
            port: p.port,
            database,
            tls: tls.clone(),
            ca_copy: ca_copy.filter(|_| matches!(tls.trust, Trust::CaFile(_))),
        })
    }
}

/// Opens a SQL Server session with `p` (see the module docs).
pub async fn connect(p: &ConnectParams) -> AppResult<Arc<SqlServerSession>> {
    let tls = tls_settings(&p.ssl)?;
    let ca_copy = match &tls.trust {
        Trust::CaFile(path) => {
            let path = path.clone();
            Some(off_runtime(move || copy_checked_ca(&path)).await?)
        }
        _ => None,
    };
    let login = Login::new(p, &tls, ca_copy)?;
    let route = p.route().unwrap_or_else(|| Route {
        host: p.host.clone(),
        port: p.port,
        traffic: Arc::new(Traffic::default()),
        tunnel: None,
    });
    let watch = Arc::new(Watch::default());
    let attempt = async {
        let (stream, _) = route.connect().await?;
        open(login, Box::new(stream), watch.clone()).await
    };
    within_timeout(&watch, attempt).await.map(Arc::new)
}

/// `attempt` within [`CONNECT_TIMEOUT`]; past it, dropped (its stream closes).
async fn within_timeout<T>(
    watch: &Watch,
    attempt: impl std::future::Future<Output = AppResult<T>>,
) -> AppResult<T> {
    tokio::time::timeout(CONNECT_TIMEOUT, attempt)
        .await
        .unwrap_or_else(|_| Err(errors::timed_out(watch)))
}

/// Logs in with `login` on `stream`, checks the server and sets the session up.
pub(crate) async fn open(
    login: Login,
    stream: Box<dyn Io>,
    watch: Arc<Watch>,
) -> AppResult<SqlServerSession> {
    let ctx = ConnectContext {
        host: &login.host,
        port: login.port,
        database: login.database.as_deref(),
        mode: match login.tls.trust {
            Trust::AnyCertificate => match login.tls.encryption {
                EncryptionLevel::Off => SslMode::Disable,
                EncryptionLevel::On => SslMode::Prefer,
                _ => SslMode::Require,
            },
            _ => SslMode::VerifyFull,
        },
        ca_file: match &login.tls.trust {
            Trust::CaFile(path) => Some(path),
            _ => None,
        },
        watch: &watch,
    };
    // The modes that do not pin a provider take the process's (ring), installed here.
    install_crypto_provider();
    let guarded = Guarded::new(stream, watch.clone());
    let Login {
        config, ca_copy, ..
    } = login;
    let logged_in = if ctx.mode == SslMode::VerifyFull {
        // tiberius reads the CA copy or the system's roots during this handshake.
        off_workers(async move {
            let client = Client::connect(config, guarded.compat()).await;
            drop(ca_copy);
            client
        })
        .await?
    } else {
        Client::connect(config, guarded.compat()).await
    };
    let mut client = logged_in.map_err(|e| errors::connect_error(e, &ctx))?;
    watch.logged_in();
    let tls = negotiated_tls(ctx.mode, watch.server_encryption());
    let (server, identity) = set_up(&mut client).await?;
    Ok(SqlServerSession::new(client, watch, server, tls).with_server_identity(identity))
}

/// What a login in `mode` negotiated, given the server's pre-login encryption flag (#612).
/// `disable` encrypts the login only, unless the server asks for encryption (a flag other
/// than `ENCRYPT_OFF`): tiberius then keeps TLS for the whole session, unverified. The
/// other modes always encrypt the session (a server that would not is refused before the
/// login); only `verify-full` checks the certificate.
pub(crate) fn negotiated_tls(mode: SslMode, server_encryption: Option<u8>) -> TlsState {
    let encrypted = mode != SslMode::Disable
        || server_encryption.is_some_and(|flag| flag != super::guard::ENCRYPT_OFF);
    TlsState::negotiated(mode, encrypted)
}

/// Reads and checks the server, then sets [`SESSION_OPTIONS`].
async fn set_up(client: &mut TdsClient) -> AppResult<(ServerInfo, Option<String>)> {
    let row = client
        .simple_query(SERVER_QUERY)
        .await
        .map_err(errors::setup_error)?
        .into_row()
        .await
        .map_err(errors::setup_error)?;
    let version = row
        .as_ref()
        .and_then(|r| r.try_get::<&str, _>(0).ok().flatten());
    let edition = row
        .as_ref()
        .and_then(|r| r.try_get::<i32, _>(1).ok().flatten());
    let identity = server_identity(
        row.as_ref()
            .and_then(|r| r.try_get::<&str, _>(2).ok().flatten()),
    );
    let server = check_server(version, edition)?;
    client
        .simple_query(SESSION_OPTIONS)
        .await
        .map_err(errors::setup_error)?
        .into_results()
        .await
        .map_err(errors::setup_error)?;
    Ok((server, identity))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #612: disable is clear data unless the server forced encryption; prefer and require
    /// are unverified TLS; verify-full is verified.
    #[test]
    fn negotiated_tls_per_mode() {
        use super::super::guard::ENCRYPT_OFF;
        const ENCRYPT_ON: u8 = 1;
        const ENCRYPT_REQ: u8 = 3;
        assert_eq!(negotiated_tls(SslMode::Disable, Some(ENCRYPT_OFF)), TlsState::Off);
        assert_eq!(negotiated_tls(SslMode::Disable, None), TlsState::Off);
        for forced in [ENCRYPT_ON, ENCRYPT_REQ] {
            assert_eq!(
                negotiated_tls(SslMode::Disable, Some(forced)),
                TlsState::Unverified
            );
        }
        for flag in [ENCRYPT_OFF, ENCRYPT_ON, ENCRYPT_REQ] {
            for mode in [SslMode::Prefer, SslMode::Require] {
                assert_eq!(negotiated_tls(mode, Some(flag)), TlsState::Unverified);
            }
            assert_eq!(
                negotiated_tls(SslMode::VerifyFull, Some(flag)),
                TlsState::Verified
            );
        }
    }
    #[test]
    fn server_identity_is_the_recorded_name() {
        let a = server_identity(Some("mssql-a")).unwrap();
        assert_eq!(a, dml::server_identity_of("sqlserver:servername:mssql-a"));
        assert_eq!(server_identity(Some(" mssql-a ")), Some(a.clone()));
        assert_ne!(server_identity(Some("mssql-b")), Some(a.clone()));
        assert!(!a.contains('/'));
        assert_eq!(server_identity(None), None);
        assert_eq!(server_identity(Some("  ")), None);
        assert!(SERVER_QUERY.contains("@@SERVERNAME"));
    }

    use crate::driver::DriverKind;
    use crate::driver::sqlserver::fake;

    fn params(mode: SslMode, ca: Option<&str>) -> ConnectParams {
        ConnectParams {
            kind: DriverKind::SqlServer,
            host: "db.example".into(),
            port: 1433,
            user: "sa".into(),
            password: Some(fake::PASSWORD.into()),
            database: Some("sales".into()),
            sqlite_path: None,
            ssl: SslConfig {
                mode,
                ca_file: ca.map(String::from),
                ..Default::default()
            },
            tunnel: None,
            mongo: None,
            traffic: None,
        }
    }

    #[test]
    fn tls_mode_to_tiberius_config() {
        let row = |mode, ca: Option<&str>| tls_settings(&params(mode, ca).ssl).unwrap();
        assert_eq!(
            row(SslMode::Disable, None),
            TlsSettings {
                encryption: EncryptionLevel::Off,
                trust: Trust::AnyCertificate
            }
        );
        assert_eq!(
            row(SslMode::Prefer, None),
            TlsSettings {
                encryption: EncryptionLevel::On,
                trust: Trust::AnyCertificate
            }
        );
        assert_eq!(
            row(SslMode::Require, None),
            TlsSettings {
                encryption: EncryptionLevel::Required,
                trust: Trust::AnyCertificate
            }
        );
        assert_eq!(
            row(SslMode::VerifyFull, None),
            TlsSettings {
                encryption: EncryptionLevel::Required,
                trust: Trust::SystemRoots
            }
        );
        assert_eq!(
            row(SslMode::VerifyFull, Some("/ca.pem")),
            TlsSettings {
                encryption: EncryptionLevel::Required,
                trust: Trust::CaFile("/ca.pem".into())
            }
        );
        // A CA file is not read, nor used, by the modes that do not verify.
        assert_eq!(row(SslMode::Require, Some("/ca.pem")).trust, Trust::AnyCertificate);
    }

    /// The configuration tiberius gets, through its own `Debug`: `trust_cert` (TrustAll)
    /// only for the modes that do not verify, a pinned provider only for `verifyFull`.
    #[test]
    fn trust_cert_only_without_verification() {
        for (mode, ca, trust_all, pinned) in [
            (SslMode::Disable, None, true, false),
            (SslMode::Prefer, None, true, false),
            (SslMode::Require, None, true, false),
            (SslMode::VerifyFull, None, false, true),
            (SslMode::VerifyFull, Some("/ca.der"), false, true),
        ] {
            let p = params(mode, ca);
            let copy = ca.map(|_| CaCopy::write(&pem(1), "der").unwrap());
            let login = Login::new(&p, &tls_settings(&p.ssl).unwrap(), copy).unwrap();
            let debug = format!("{:?}", login.config);
            assert_eq!(debug.contains("TrustAll"), trust_all, "{mode:?}: {debug}");
            assert_eq!(
                debug.contains("tls_provider: Some"),
                pinned,
                "{mode:?}: {debug}"
            );
            assert!(debug.contains("application_name: Some(\"TableMax\")"), "{debug}");
            assert!(!debug.contains("NotSupported"), "{debug}");
        }
    }

    #[test]
    fn disable_still_encrypts_the_login() {
        assert_eq!(
            tls_settings(&params(SslMode::Disable, None).ssl)
                .unwrap()
                .encryption,
            EncryptionLevel::Off,
            "Off: TLS for the login, then the data in clear"
        );
        for mode in [
            SslMode::Disable,
            SslMode::Prefer,
            SslMode::Require,
            SslMode::VerifyFull,
        ] {
            let s = tls_settings(&params(mode, None).ssl).unwrap();
            assert_ne!(s.encryption, EncryptionLevel::NotSupported, "{mode:?}");
        }
        let e = tls_settings(&params(SslMode::VerifyCa, None).ssl).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        let mut p = params(SslMode::Require, None);
        p.ssl.cert_file = Some("/client.pem".into());
        assert_eq!(tls_settings(&p.ssl).unwrap_err().kind, ErrorKind::Invalid);
    }

    #[test]
    fn connect_params_never_print_the_password() {
        let p = params(SslMode::VerifyFull, None);
        let login = Login::new(&p, &tls_settings(&p.ssl).unwrap(), None).unwrap();
        for out in [
            format!("{p:?}"),
            format!("{login:?}"),
            format!("{:?}", login.config),
        ] {
            assert!(!out.contains(fake::PASSWORD), "{out}");
        }
        assert!(format!("{login:?}").contains("<redacted>"));
    }

    #[test]
    fn version_below_2012_is_refused() {
        for old in ["10.50.6000.34", "9.00.5000.00", "8.0"] {
            let e = check_server(Some(old), Some(3)).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Connection);
            assert!(e.message.starts_with(TOO_OLD), "{}", e.message);
            assert!(e.message.contains(old), "{}", e.message);
        }
        for unknown in [None, Some(""), Some("abc"), Some(".1")] {
            let e = check_server(unknown, Some(3)).unwrap_err();
            assert!(e.message.contains(TOO_OLD), "{}", e.message);
        }
        let ok = check_server(Some("11.0.2100.60"), Some(4)).unwrap();
        assert_eq!(ok.major, 11);
        assert_eq!(ok.label(), "11.0.2100.60");
        let azure = check_server(Some("12.0.2000.8"), Some(EDITION_AZURE_SQL_DATABASE)).unwrap();
        assert_eq!(azure.label(), "Azure SQL 12.0.2000.8");
        assert!(azure.is_azure_sql_database());
        let mi = check_server(Some("16.0.4140.1"), Some(EDITION_AZURE_MANAGED_INSTANCE)).unwrap();
        assert_eq!(mi.label(), "16.0.4140.1");
        for other_dialect in [EDITION_AZURE_SYNAPSE, EDITION_SYNAPSE_SERVERLESS_OR_FABRIC] {
            let e = check_server(Some("12.0.2000.8"), Some(other_dialect)).unwrap_err();
            assert!(e.message.contains("Synapse"), "{}", e.message);
        }
    }

    #[test]
    fn session_options_are_explicit() {
        for option in [
            "SET ANSI_NULLS ON",
            "SET ANSI_PADDING ON",
            "SET ANSI_WARNINGS ON",
            "SET ARITHABORT ON",
            "SET CONCAT_NULL_YIELDS_NULL ON",
            "SET NUMERIC_ROUNDABORT OFF",
            "SET QUOTED_IDENTIFIER ON",
            "SET IMPLICIT_TRANSACTIONS OFF",
        ] {
            assert!(SESSION_OPTIONS.contains(option), "{option}");
        }
        for untouched in ["XACT_ABORT", "LOCK_TIMEOUT", "DATEFORMAT", "LANGUAGE"] {
            assert!(!SESSION_OPTIONS.contains(untouched), "{untouched}");
        }
    }

    fn pem(blocks: usize) -> Vec<u8> {
        let mut out = String::new();
        for _ in 0..blocks {
            out.push_str("-----BEGIN CERTIFICATE-----\nMAMCAQA=\n-----END CERTIFICATE-----\n");
        }
        out.into_bytes()
    }

    #[test]
    fn ca_file_holds_exactly_one_certificate() {
        // Two PEM certificates: the plan's text.
        let e = check_ca_certificate("/x/ca.pem", &pem(2)).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.starts_with(CA_ONE_CERTIFICATE), "{}", e.message);
        let e = check_ca_certificate("/x/ca.CRT", &pem(3)).unwrap_err();
        assert!(e.message.contains("holds 3"), "{}", e.message);
        // None at all.
        let e = check_ca_certificate("/x/ca.pem", b"hello").unwrap_err();
        assert!(e.message.contains("no PEM certificate"), "{}", e.message);
        // DER bytes in a .crt: tiberius would read them as PEM.
        let der = [0x30u8, 0x03, 0x02, 0x01, 0x00];
        let e = check_ca_certificate("/x/ca.crt", &der).unwrap_err();
        assert!(e.message.contains(".der"), "{}", e.message);
        // Two DER certificates one after the other.
        let two: Vec<u8> = der.iter().chain(der.iter()).copied().collect();
        let e = check_ca_certificate("/x/ca.der", &two).unwrap_err();
        assert!(e.message.starts_with(CA_ONE_CERTIFICATE), "{}", e.message);
        // A truncated or non-DER file.
        for bad in [&der[..3], b"-----BEGIN"] {
            let e = check_ca_certificate("/x/ca.der", bad).unwrap_err();
            assert!(e.message.contains("not a DER certificate"), "{}", e.message);
        }
        // One block that is not a certificate rustls can use.
        let e = check_ca_certificate("/x/ca.pem", &pem(1)).unwrap_err();
        assert!(e.message.contains("unusable certificate"), "{}", e.message);
        let e = check_ca_certificate("/x/ca.der", &der).unwrap_err();
        assert!(e.message.contains("unusable certificate"), "{}", e.message);
        // An extension tiberius does not read.
        let e = check_ca_certificate("/x/ca.p12", &pem(1)).unwrap_err();
        assert!(e.message.contains(".pem, .crt or .der"), "{}", e.message);
    }

    #[test]
    fn der_lengths() {
        assert_eq!(der_length(&[0x30, 0x03]), Some(5));
        assert_eq!(der_length(&[0x30, 0x81, 0x80]), Some(3 + 0x80));
        assert_eq!(der_length(&[0x30, 0x82, 0x01, 0x00]), Some(4 + 256));
        assert_eq!(der_length(&[0x30, 0x80]), None, "indefinite length");
        assert_eq!(der_length(&[0x30, 0x85, 1, 1, 1, 1, 1]), None);
        assert_eq!(der_length(&[0x31, 0x03]), None);
        assert_eq!(der_length(&[0x30, 0x82, 0x01]), None);
    }

    #[test]
    fn ca_file_is_bounded_and_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.pem");
        std::fs::write(&big, vec![b'a'; MAX_CA_FILE_BYTES as usize + 1]).unwrap();
        let e = read_ca_file(big.to_str().unwrap()).unwrap_err();
        assert!(e.message.contains("larger than 1 MiB"), "{}", e.message);
        let e = read_ca_file(dir.path().to_str().unwrap()).unwrap_err();
        assert!(e.message.contains("is not a file"), "{}", e.message);
        let missing = dir.path().join("missing.pem");
        let e = read_ca_file(missing.to_str().unwrap()).unwrap_err();
        assert!(e.message.contains("cannot read the CA file"), "{}", e.message);
        let ok = dir.path().join("ok.pem");
        std::fs::write(&ok, pem(1)).unwrap();
        assert_eq!(read_ca_file(ok.to_str().unwrap()).unwrap(), pem(1));
    }

    /// #934: tiberius gets a private copy of the bytes that were read and checked: a file
    /// replaced after the check (here by one over the size bound) is not what it reads,
    /// and the copy is gone once dropped.
    #[test]
    fn tiberius_reads_a_private_copy_of_the_checked_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("ca.CRT");
        std::fs::write(&original, pem(1)).unwrap();
        let bytes = read_ca_file(original.to_str().unwrap()).unwrap();
        let copy = CaCopy::write(&bytes, &ca_extension(original.to_str().unwrap()).unwrap())
            .unwrap();
        std::fs::write(&original, vec![b'a'; MAX_CA_FILE_BYTES as usize + 1]).unwrap();
        assert_eq!(std::fs::read(copy.path()).unwrap(), pem(1));
        assert_eq!(copy.path().extension().unwrap(), "crt");
        assert_ne!(copy.path().parent(), original.parent());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(copy.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "owner-only");
        }
        // The configuration names the copy, never the user's file.
        let p = params(SslMode::VerifyFull, original.to_str());
        let path = copy.path().to_path_buf();
        let login = Login::new(&p, &tls_settings(&p.ssl).unwrap(), Some(copy)).unwrap();
        let debug = format!("{:?}", login.config);
        // `Debug` escapes backslashes (Windows paths), so look for the escaped form.
        let escaped = |p: &std::path::Path| {
            let quoted = format!("{p:?}");
            quoted[1..quoted.len() - 1].to_string()
        };
        assert!(debug.contains(&escaped(&path)), "{debug}");
        assert!(!debug.contains(&escaped(&original)), "{debug}");
        drop(login);
        assert!(!path.exists(), "removed with the login");
        // Without its copy, a CA file mode is refused rather than read by path.
        let e = Login::new(&p, &tls_settings(&p.ssl).unwrap(), None).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
    }

    #[test]
    fn the_copied_file_is_the_one_checked() {
        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("big.pem");
        std::fs::write(&big, vec![b'a'; MAX_CA_FILE_BYTES as usize + 1]).unwrap();
        let e = copy_checked_ca(big.to_str().unwrap()).unwrap_err();
        assert!(e.message.contains("larger than 1 MiB"), "{}", e.message);
        let two = dir.path().join("two.pem");
        std::fs::write(&two, pem(2)).unwrap();
        let e = copy_checked_ca(two.to_str().unwrap()).unwrap_err();
        assert!(e.message.starts_with(CA_ONE_CERTIFICATE), "{}", e.message);
    }

    /// #934: a blocking read inside the login does not stall the runtime: on a
    /// current-thread runtime, another task keeps running while it blocks.
    #[tokio::test]
    async fn the_verified_login_runs_off_the_runtime_workers() {
        let ticks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ticker = {
            let ticks = ticks.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    ticks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            })
        };
        let seen = off_workers({
            let ticks = ticks.clone();
            async move {
                let before = ticks.load(std::sync::atomic::Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(300));
                ticks.load(std::sync::atomic::Ordering::SeqCst) - before
            }
        })
        .await
        .unwrap();
        ticker.abort();
        assert!(seen >= 5, "the runtime ran {seen} ticks while the login blocked");
    }

    /// Dropping the connect future stops the login off the workers too, and drops it
    /// (with its stream and its CA copy).
    #[tokio::test]
    async fn a_dropped_login_off_the_workers_is_dropped() {
        struct Dropped(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                let _ = self.0.take().unwrap().send(());
            }
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        let held = Dropped(Some(tx));
        let login = off_workers(async move {
            let _held = held;
            std::future::pending::<()>().await;
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(100), login)
                .await
                .is_err()
        );
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .expect("the login was dropped")
            .unwrap();
    }

    /// A CA file that is refused stops the connection before anything is dialed: port 1
    /// of 127.0.0.1 would answer with a Connection error.
    #[tokio::test]
    async fn a_bad_ca_file_is_refused_before_dialing() {
        let dir = tempfile::tempdir().unwrap();
        let two = dir.path().join("two.pem");
        std::fs::write(&two, pem(2)).unwrap();
        let mut p = params(SslMode::VerifyFull, two.to_str());
        p.host = "127.0.0.1".into();
        p.port = 1;
        let e = connect(&p).await.expect_err("refused");
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.starts_with(CA_ONE_CERTIFICATE), "{}", e.message);
    }

    #[tokio::test]
    async fn nothing_listens_on_port_one_is_a_connection_error() {
        let mut p = params(SslMode::Require, None);
        p.host = "127.0.0.1".into();
        p.port = 1;
        let e = connect(&p).await.expect_err("nothing listens");
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(!e.message.contains(fake::PASSWORD));
    }

    /// `open` on an in-memory stream whose server end runs `serve`.
    async fn open_against<F, Fut>(mode: SslMode, serve: F) -> AppResult<SqlServerSession>
    where
        F: FnOnce(tokio::io::DuplexStream) -> Fut,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let (near, far) = tokio::io::duplex(1 << 20);
        let server = tokio::spawn(serve(far));
        let p = params(mode, None);
        let login = Login::new(&p, &tls_settings(&p.ssl).unwrap(), None).unwrap();
        let watch = Arc::new(Watch::default());
        let opened = within_timeout(&watch, open(login, Box::new(near), watch.clone())).await;
        // The server ends once the client closed its end; a silent one is stopped.
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
        opened
    }

    /// A server that offers no encryption gets the pre-login and nothing else, in every
    /// mode: the login (and the password in it) is never sent.
    #[tokio::test]
    async fn no_login_to_a_server_without_encryption() {
        for mode in [
            SslMode::Disable,
            SslMode::Prefer,
            SslMode::Require,
            SslMode::VerifyFull,
        ] {
            let (seen, got) = tokio::sync::oneshot::channel();
            let e = open_against(mode, |mut far| async move {
                let first = fake::read_message(&mut far).await.unwrap();
                use tokio::io::AsyncWriteExt;
                far.write_all(&super::super::guard::tests::prelogin_answer(
                    super::super::guard::ENCRYPT_NOT_SUP,
                ))
                .await
                .unwrap();
                let next = fake::read_message(&mut far).await;
                let _ = seen.send((first.0, next.map(|m| m.0).ok()));
            })
            .await
            .expect_err("refused");
            assert_eq!(e.kind, ErrorKind::Connection);
            assert_eq!(e.message, errors::NO_ENCRYPTION, "{mode:?}");
            let (first, next) = got.await.unwrap();
            assert_eq!(first, fake::PRELOGIN);
            assert_eq!(next, None, "{mode:?}: nothing after the pre-login");
        }
    }

    #[tokio::test]
    async fn another_protocol_is_not_sql_server() {
        let e = open_against(SslMode::Require, |mut far| async move {
            use tokio::io::AsyncWriteExt;
            let _ = far.write_all(b"SSH-2.0-OpenSSH_9.6\r\n").await;
            let _ = fake::read_message(&mut far).await;
        })
        .await
        .expect_err("refused");
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(
            e.message.contains("did not answer as SQL Server"),
            "{}",
            e.message
        );
        assert!(e.message.contains("db.example:1433"), "{}", e.message);
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_server_times_out() {
        let e = open_against(SslMode::Require, |mut far| async move {
            let _ = fake::read_message(&mut far).await;
            std::future::pending::<()>().await;
        })
        .await
        .expect_err("timed out");
        assert_eq!(e.message, errors::NO_ANSWER);
        let e = open_against(SslMode::Require, |mut far| async move {
            use tokio::io::AsyncWriteExt;
            let _ = fake::read_message(&mut far).await;
            let _ = far
                .write_all(&super::super::guard::tests::prelogin_answer(1))
                .await;
            std::future::pending::<()>().await;
        })
        .await
        .expect_err("timed out");
        assert_eq!(e.message, errors::LOGIN_TOO_LONG);
    }

    /// The server's text of a refused login is not shown, even when it quotes the
    /// password; the error is `Auth`.
    #[tokio::test]
    async fn a_refused_login_is_auth_without_the_password() {
        let said = format!("Login failed for user 'sa'. Password: {}", fake::PASSWORD);
        let (client, _far) = fake::login(fake::login_refused(errors::LOGIN_FAILED, &said)).await;
        let watch = Watch::default();
        let ctx = ConnectContext {
            host: "db.example",
            port: 1433,
            database: None,
            mode: SslMode::Require,
            ca_file: None,
            watch: &watch,
        };
        let e = errors::connect_error(client.expect_err("refused"), &ctx);
        assert_eq!(e.kind, ErrorKind::Auth);
        assert_eq!(e.message, errors::AUTH_FAILED);
        assert!(!format!("{e:?}").contains(fake::PASSWORD));
    }
}
