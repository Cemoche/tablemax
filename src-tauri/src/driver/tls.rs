//! TLS settings shared by the PostgreSQL and MySQL/MariaDB drivers (rustls + ring).
//!
//! Modes follow libpq: `Prefer` and `Require` encrypt without checking the certificate
//! (`Prefer` falls back to cleartext when the server has no TLS), `VerifyCa` checks the
//! chain but not the host name, `VerifyFull` checks both. Even when the certificate is
//! not checked, the handshake signature is, so the session keys stay bound to the
//! certificate the server presented.
//!
//! Trust roots: a configured CA file replaces every other root. Without one, the OS store
//! is used, or the bundled Mozilla roots when the OS store is empty.
//!
//! Errors about the CA / client certificate / client key files name the file and its
//! role, never its content (a key file must never end up in a message or a log).

use std::sync::Arc;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use serde::{Deserialize, Serialize};

use super::DriverKind;
use crate::error::{AppError, AppResult, ErrorKind};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum SslMode {
    Disable,
    #[default]
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SslConfig {
    pub mode: SslMode,
    pub ca_file: Option<String>,
    pub cert_file: Option<String>,
    pub key_file: Option<String>,
}

/// `localhost`, a loopback IP (bracketed or not) or a unix socket directory.
fn is_local_host(host: &str) -> bool {
    host.starts_with('/')
        || host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// The SSL mode a new connection starts with: `VerifyFull` for a remote host reached
/// directly, `Prefer` for a local host or through an SSH tunnel (the tunnel already
/// encrypts and authenticates the path to the SSH server).
pub fn default_ssl_mode(host: &str, over_ssh: bool) -> SslMode {
    if over_ssh || is_local_host(host) {
        SslMode::Prefer
    } else {
        SslMode::VerifyFull
    }
}

/// [`default_ssl_mode`] for a driver. Redis has no `Prefer` (its TLS is not negotiated
/// in the protocol), nor has ClickHouse (HTTP or HTTPS): `Disable` for a local host or
/// through an SSH tunnel.
pub fn default_ssl_mode_for(kind: DriverKind, host: &str, over_ssh: bool) -> SslMode {
    match kind {
        DriverKind::ClickHouse | DriverKind::Redis if over_ssh || is_local_host(host) => {
            SslMode::Disable
        }
        DriverKind::ClickHouse | DriverKind::Redis => SslMode::VerifyFull,
        _ => default_ssl_mode(host, over_ssh),
    }
}

/// The SSL modes a driver offers: MySQL/MariaDB have no `VerifyCa` (mysql_async), MongoDB
/// only `Disable`, `Require` and `VerifyFull` (the `mongodb` crate cannot verify a
/// certificate without verifying the host name), ClickHouse no `Prefer` (HTTP and HTTPS
/// are two ports: there is nothing to fall back to), Redis no `Prefer` (TLS or not is
/// decided before the first byte: there is nothing to fall back from).
pub fn ssl_modes_for(kind: DriverKind) -> &'static [SslMode] {
    use SslMode::*;
    match kind {
        DriverKind::Postgres | DriverKind::Sqlite => &[Disable, Prefer, Require, VerifyCa, VerifyFull],
        DriverKind::MySql | DriverKind::MariaDb => &[Disable, Prefer, Require, VerifyFull],
        // No `VerifyCa`: the TDS client cannot check a chain without the host name.
        DriverKind::SqlServer => &[Disable, Prefer, Require, VerifyFull],
        DriverKind::ClickHouse => &[Disable, Require, VerifyCa, VerifyFull],
        DriverKind::MongoDb => &[Disable, Require, VerifyFull],
        DriverKind::Redis => &[Disable, Require, VerifyCa, VerifyFull],
    }
}

/// What an open session really negotiated (#612), as its driver's handshake left it: never
/// read from the configured mode alone (a `Prefer` session may have fallen back to clear
/// text). The frontend shows it for an open connection and falls back on the configured
/// mode's wording for `Unknown`.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum TlsState {
    /// TLS, the server certificate's chain and host name checked (`VerifyFull`).
    Verified,
    /// TLS, the chain checked but not the host name (`VerifyCa`): without a CA file the
    /// roots are the system's, so any publicly trusted certificate for any host passes.
    VerifiedCa,
    /// TLS, any certificate accepted (`Prefer`, `Require`).
    Unverified,
    /// Clear text.
    Off,
    /// No network connection (a SQLite file).
    NotApplicable,
    /// The driver does not report it.
    #[default]
    Unknown,
}

impl TlsState {
    /// The state of a session whose handshake did (`encrypted`) or did not run TLS, with the
    /// verifier `mode` built ([`rustls_client_config`]: only `VerifyCa` (chain) and
    /// `VerifyFull` (chain and host name) check the certificate, and a refused one fails the
    /// handshake).
    pub fn negotiated(mode: SslMode, encrypted: bool) -> Self {
        match (encrypted, mode) {
            (false, _) => TlsState::Off,
            (true, SslMode::VerifyFull) => TlsState::Verified,
            (true, SslMode::VerifyCa) => TlsState::VerifiedCa,
            (true, SslMode::Disable | SslMode::Prefer | SslMode::Require) => TlsState::Unverified,
        }
    }

    /// How much the state promises, for [`Self::weakest`]: clear text known as such, then
    /// unknown, then TLS by how much of the certificate was checked. `NotApplicable` (a
    /// SQLite file, compared with itself only) sits with `Unknown`.
    fn strength(self) -> u8 {
        match self {
            TlsState::Off => 0,
            TlsState::Unknown | TlsState::NotApplicable => 1,
            TlsState::Unverified => 2,
            TlsState::VerifiedCa => 3,
            TlsState::Verified => 4,
        }
    }

    /// The one of the two that promises least (#641: a workspace shows the weakest state of
    /// the connections it opened since its open or its last Reconnect).
    pub fn weakest(self, other: TlsState) -> TlsState {
        if other.strength() < self.strength() {
            other
        } else {
            self
        }
    }

    /// Whether this state promises less than `other`.
    pub fn is_weaker_than(self, other: TlsState) -> bool {
        self.strength() < other.strength()
    }
}

impl SslMode {
    /// The mode for a later connection of a session whose recorded state is `recorded`
    /// (#641). A `Prefer` session that negotiated TLS opens its later connections (browse
    /// rebuild, query, job and board sessions) under `Require`: same verifier, but no
    /// clear-text fallback, so a server or network path that stops offering TLS fails the
    /// connection (`TlsUnavailable`) instead of silently going on unencrypted. Every other
    /// mode already gives the same state on every connection, or fails.
    pub fn pinned(self, recorded: TlsState) -> SslMode {
        match (self, recorded) {
            (
                SslMode::Prefer,
                TlsState::Unverified | TlsState::VerifiedCa | TlsState::Verified,
            ) => SslMode::Require,
            (mode, _) => mode,
        }
    }
}

/// Installs ring as the process-wide rustls provider (mysql_async builds its
/// `ClientConfig` from the process default). Idempotent.
pub fn install_crypto_provider() {
    // Err only means a provider is already installed.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The PEM files of an `SslConfig`, read and checked (not yet parsed into rustls types).
pub(crate) struct TlsFiles {
    pub ca: Option<Vec<u8>>,
    /// Client certificate chain and key, always together.
    pub identity: Option<(Vec<u8>, Vec<u8>)>,
}

fn read_file(path: &str, what: &str) -> AppResult<Vec<u8>> {
    std::fs::read(path).map_err(|e| {
        AppError::new(
            ErrorKind::Invalid,
            format!("cannot read {what} \"{path}\": {e}"),
        )
    })
}

/// Parses every certificate of a PEM file; the message never includes the content.
fn parse_certs(pem: &[u8], path: &str, what: &str) -> AppResult<Vec<CertificateDer<'static>>> {
    let certs = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| {
            AppError::new(
                ErrorKind::Invalid,
                format!("{what} \"{path}\" is not a valid PEM file"),
            )
        })?;
    if certs.is_empty() {
        return Err(AppError::new(
            ErrorKind::Invalid,
            format!("{what} \"{path}\" contains no PEM certificate"),
        ));
    }
    Ok(certs)
}

/// Accepts PKCS#8, PKCS#1 and SEC1 keys; encrypted keys are not supported.
fn parse_key(pem: &[u8], path: &str) -> AppResult<PrivateKeyDer<'static>> {
    PrivateKeyDer::from_pem_slice(pem).map_err(|_| {
        AppError::new(
            ErrorKind::Invalid,
            format!("client key \"{path}\" is not an unencrypted PEM private key"),
        )
    })
}

/// Reads and validates the files named by `ssl` (whatever the mode).
pub(crate) fn load_files(ssl: &SslConfig) -> AppResult<TlsFiles> {
    let ca = match &ssl.ca_file {
        Some(path) => {
            let pem = read_file(path, "CA file")?;
            parse_certs(&pem, path, "CA file")?;
            Some(pem)
        }
        None => None,
    };
    let identity = match (&ssl.cert_file, &ssl.key_file) {
        (Some(cert_path), Some(key_path)) => {
            let cert = read_file(cert_path, "client certificate")?;
            parse_certs(&cert, cert_path, "client certificate")?;
            let key = read_file(key_path, "client key")?;
            parse_key(&key, key_path)?;
            Some((cert, key))
        }
        (None, None) => None,
        _ => {
            return Err(AppError::new(
                ErrorKind::Invalid,
                "a client certificate needs a client key, and a client key needs a certificate",
            ));
        }
    };
    Ok(TlsFiles { ca, identity })
}

/// OS trust store certificates that rustls accepts as trust anchors (unparsable ones are
/// skipped). Empty when the OS store is missing or unreadable.
pub(crate) fn native_roots() -> Vec<CertificateDer<'static>> {
    rustls_native_certs::load_native_certs()
        .certs
        .into_iter()
        .filter(|c| RootCertStore::empty().add(c.clone()).is_ok())
        .collect()
}

fn root_store(ca: Option<&[u8]>, ca_path: Option<&str>) -> AppResult<RootCertStore> {
    let mut roots = RootCertStore::empty();
    match ca {
        Some(pem) => {
            let path = ca_path.unwrap_or("(unknown)");
            for cert in CertificateDer::pem_slice_iter(pem).flatten() {
                roots.add(cert).map_err(|e| {
                    AppError::new(
                        ErrorKind::Invalid,
                        format!("CA file \"{path}\" holds an unusable certificate: {e}"),
                    )
                })?;
            }
        }
        None => {
            roots.add_parsable_certificates(native_roots());
            if roots.is_empty() {
                roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            }
        }
    }
    Ok(roots)
}

fn tls_err(e: rustls::Error) -> AppError {
    AppError::new(ErrorKind::Invalid, format!("TLS configuration error: {e}"))
}

// The messages of `ErrorKind::CertificateUntrusted`, one per cause (#588). Fixed texts: no
// certificate content, no host name, nothing of the TLS library's own text.
pub const CERT_UNTRUSTED: &str =
    "The server's certificate is not issued by an authority this computer trusts (it may be self-signed).";
pub const CERT_WRONG_HOST: &str = "The server's certificate is valid for another host name.";
pub const CERT_EXPIRED: &str = "The server's certificate has expired.";
pub const CERT_NOT_YET_VALID: &str =
    "The server's certificate is not valid yet (check this computer's date and time).";
pub const CERT_REVOKED: &str = "The server's certificate has been revoked.";
pub const CERT_MALFORMED: &str =
    "The server's certificate is malformed or uses a format TableMax does not support.";
pub const CERT_WRONG_PURPOSE: &str = "The server's certificate is not meant for a server.";
pub const CERT_NOT_VERIFIED: &str = "The server's certificate could not be verified.";

/// The message of `ErrorKind::TlsUnavailable`: the SSL mode asks for TLS and the answer
/// refused it. Anyone on the network path can give that answer (a PostgreSQL "N", a MySQL
/// greeting without `CLIENT_SSL`): the text does not blame the server alone.
pub const TLS_UNAVAILABLE: &str =
    "The server, or something on the network path, refused an encrypted connection (TLS).";

/// A signature that does not verify: the handshake's (CertificateVerify, checked in every mode,
/// Require included) or a certificate's by its issuer. `ErrorKind::Connection`, never a
/// `CertificateUntrusted` that a lower mode could get past: no lower mode skips it.
pub const TLS_SIGNATURE_INVALID: &str =
    "The server's TLS signature is invalid: someone may be intercepting the connection.";

/// A chain through an authority that was explicitly distrusted (webpki `CertDistrusted`, e.g.
/// the emSign keys): `ErrorKind::Connection`, never a `CertificateUntrusted` that offers to
/// lower the verification. No SSL mode gets past a distrusted authority.
pub const CERT_DISTRUSTED: &str =
    "The server's certificate chains to an authority that has been distrusted: the connection is refused.";

pub fn tls_unavailable() -> AppError {
    AppError::new(ErrorKind::TlsUnavailable, TLS_UNAVAILABLE)
}

/// A rustls certificate verification failure as an error: `CertificateUntrusted` with its
/// text, or `Connection` for a signature that does not verify (`TLS_SIGNATURE_INVALID`).
fn certificate_refusal(e: &CertificateError) -> AppError {
    let signature_invalid = || AppError::new(ErrorKind::Connection, TLS_SIGNATURE_INVALID);
    let text = match e {
        // rustls maps webpki's `InvalidSignatureForPublicKey` (a bad handshake signature
        // too) to `BadSignature`.
        CertificateError::BadSignature => return signature_invalid(),
        CertificateError::Other(other)
            if matches!(
                other.0.downcast_ref::<webpki::Error>(),
                Some(webpki::Error::InvalidSignatureForPublicKey)
            ) =>
        {
            return signature_invalid();
        }
        // An authority distrusted on purpose: refused like a forged signature, no prompt.
        CertificateError::Other(other)
            if matches!(
                other.0.downcast_ref::<webpki::Error>(),
                Some(webpki::Error::CertDistrusted)
            ) =>
        {
            return AppError::new(ErrorKind::Connection, CERT_DISTRUSTED);
        }
        cause => certificate_message(cause),
    };
    AppError::new(ErrorKind::CertificateUntrusted, text)
}

/// The text of a rustls certificate verification failure other than a bad signature.
fn certificate_message(e: &CertificateError) -> &'static str {
    use CertificateError as C;
    #[allow(deprecated)]
    match e {
        C::UnknownIssuer => CERT_UNTRUSTED,
        C::NotValidForName | C::NotValidForNameContext { .. } => CERT_WRONG_HOST,
        C::Expired | C::ExpiredContext { .. } => CERT_EXPIRED,
        C::NotValidYet | C::NotValidYetContext { .. } => CERT_NOT_YET_VALID,
        C::Revoked => CERT_REVOKED,
        C::BadEncoding
        | C::UnhandledCriticalExtension
        | C::UnsupportedSignatureAlgorithm
        | C::UnsupportedSignatureAlgorithmContext { .. }
        | C::UnsupportedSignatureAlgorithmForPublicKeyContext { .. } => CERT_MALFORMED,
        C::InvalidPurpose | C::InvalidPurposeContext { .. } => CERT_WRONG_PURPOSE,
        // What rustls's verifier does not name itself is webpki's own error (rustls
        // `webpki::pki_error`): typed, through the crate rustls uses.
        C::Other(other) => other
            .0
            .downcast_ref::<webpki::Error>()
            .map_or(CERT_NOT_VERIFIED, webpki_message),
        _ => CERT_NOT_VERIFIED,
    }
}

/// The text of a webpki error that rustls passes on as `CertificateError::Other`.
fn webpki_message(e: &webpki::Error) -> &'static str {
    use webpki::Error as W;
    match e {
        // A self-signed server certificate with CA:TRUE (Railway's PostgreSQL, many Docker
        // images): webpki ranks the basic constraints before the unknown issuer.
        W::CaUsedAsEndEntity | W::UnknownIssuer => CERT_UNTRUSTED,
        W::BadDer
        | W::BadDerTime
        | W::TrailingData(_)
        | W::EmptyEkuExtension
        | W::ExtensionValueInvalid
        | W::InvalidSerialNumber
        | W::MalformedDnsIdentifier
        | W::MalformedExtensions
        | W::MalformedNameConstraint
        | W::InvalidNetworkMaskConstraint
        | W::SignatureAlgorithmMismatch
        | W::UnsupportedCertVersion
        | W::UnsupportedCriticalExtension
        | W::UnsupportedNameType => CERT_MALFORMED,
        // A chain that breaks a constraint or a limit, revocation data: not verified.
        _ => CERT_NOT_VERIFIED,
    }
}

/// The server certificate verification failure in `e` or one of its sources, as a
/// `CertificateUntrusted` error with a fixed text (`Connection` for a signature that does not
/// verify, see [`TLS_SIGNATURE_INVALID`]); `None` when `e` is no such failure.
///
/// The drivers wrap the typed rustls error: tokio-postgres in its TLS error, mysql_async in
/// its I/O error, both over the `io::Error` tokio-rustls builds around it. An `io::Error`
/// does not list the error it holds among its sources (its `source` is that error's own),
/// so each `io::Error` of the chain is opened with `get_ref`.
pub fn certificate_error(e: &(dyn std::error::Error + 'static)) -> Option<AppError> {
    let mut next = Some(e);
    while let Some(err) = next {
        let held = err
            .downcast_ref::<std::io::Error>()
            .and_then(std::io::Error::get_ref)
            .and_then(|inner| inner.downcast_ref::<rustls::Error>());
        if let Some(rustls::Error::InvalidCertificate(cause)) =
            held.or_else(|| err.downcast_ref::<rustls::Error>())
        {
            return Some(certificate_refusal(cause));
        }
        next = err.source();
    }
    None
}

/// `Prefer` / `Require`: accept any certificate, but still verify the handshake signature.
#[derive(Debug)]
struct NoVerify(Arc<CryptoProvider>);

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(msg, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(msg, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// `VerifyCa`: full chain validation; only a host name mismatch is forgiven.
#[derive(Debug)]
struct VerifyCaOnly(Arc<WebPkiServerVerifier>);

impl ServerCertVerifier for VerifyCaOnly {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        match self
            .0
            .verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
        {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            other => other,
        }
    }

    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(msg, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(msg, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

/// Runs blocking work (file reads, OS root store) off the async runtime.
pub async fn off_runtime<T: Send + 'static>(
    f: impl FnOnce() -> AppResult<T> + Send + 'static,
) -> AppResult<T> {
    // A join error carries the panic message: never forward it to the frontend.
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| AppError::new(ErrorKind::Io, "TLS setup failed"))?
}

/// `rustls_client_config` for async callers: the file reads happen on a blocking thread.
pub async fn rustls_client_config_async(ssl: &SslConfig) -> AppResult<Option<Arc<ClientConfig>>> {
    let ssl = ssl.clone();
    off_runtime(move || rustls_client_config(&ssl)).await
}

/// The rustls client configuration for `ssl`, or `None` for `Disable`.
pub fn rustls_client_config(ssl: &SslConfig) -> AppResult<Option<Arc<ClientConfig>>> {
    if ssl.mode == SslMode::Disable {
        return Ok(None);
    }
    let files = load_files(ssl)?;
    let provider = provider();
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(tls_err)?;
    let builder = match ssl.mode {
        SslMode::Disable | SslMode::Prefer | SslMode::Require => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerify(provider.clone()))),
        SslMode::VerifyCa => {
            let roots = Arc::new(root_store(files.ca.as_deref(), ssl.ca_file.as_deref())?);
            let inner = WebPkiServerVerifier::builder_with_provider(roots, provider.clone())
                .build()
                .map_err(|e| {
                    AppError::new(ErrorKind::Invalid, format!("TLS configuration error: {e}"))
                })?;
            builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(VerifyCaOnly(inner)))
        }
        SslMode::VerifyFull => {
            builder.with_root_certificates(root_store(files.ca.as_deref(), ssl.ca_file.as_deref())?)
        }
    };
    let config = match &files.identity {
        Some((cert, key)) => {
            // Both were validated by `load_files`; only the pairing can still fail.
            let chain = CertificateDer::pem_slice_iter(cert)
                .flatten()
                .collect::<Vec<_>>();
            let key = PrivateKeyDer::from_pem_slice(key).map_err(|_| {
                AppError::new(
                    ErrorKind::Invalid,
                    "client key is not a valid PEM private key",
                )
            })?;
            builder.with_client_auth_cert(chain, key).map_err(|e| {
                AppError::new(
                    ErrorKind::Invalid,
                    format!(
                        "client certificate {} and client key {} are not usable together: {e}",
                        ssl.cert_file.as_deref().unwrap_or("(unknown)"),
                        ssl.key_file.as_deref().unwrap_or("(unknown)"),
                    ),
                )
            })?
        }
        None => builder.with_no_client_auth(),
    };
    Ok(Some(Arc::new(config)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATES: [TlsState; 6] = [
        TlsState::Verified,
        TlsState::VerifiedCa,
        TlsState::Unverified,
        TlsState::Off,
        TlsState::NotApplicable,
        TlsState::Unknown,
    ];

    /// #641: an encrypted `Prefer` session never opens a later connection in clear text;
    /// every other mode already gives the same state on every connection, or fails.
    #[test]
    fn later_connections_of_an_encrypted_prefer_session_require_tls() {
        use SslMode::*;
        assert_eq!(Prefer.pinned(TlsState::Unverified), Require);
        assert_eq!(Prefer.pinned(TlsState::VerifiedCa), Require);
        assert_eq!(Prefer.pinned(TlsState::Verified), Require);
        for state in [TlsState::Off, TlsState::Unknown, TlsState::NotApplicable] {
            assert_eq!(Prefer.pinned(state), Prefer, "{state:?}");
        }
        for mode in [Disable, Require, VerifyCa, VerifyFull] {
            for state in STATES {
                assert_eq!(mode.pinned(state), mode, "{mode:?} {state:?}");
            }
        }
    }

    /// #641: the order the workspace's state keeps (the weakest of its connections).
    #[test]
    fn weakest_state_is_the_one_that_promises_least() {
        use TlsState::*;
        let order = [Off, Unknown, Unverified, VerifiedCa, Verified];
        for (i, a) in order.iter().enumerate() {
            for (j, b) in order.iter().enumerate() {
                let want = if i <= j { *a } else { *b };
                assert_eq!(a.weakest(*b), want, "{a:?} {b:?}");
                assert_eq!(b.is_weaker_than(*a), j < i, "{b:?} < {a:?}");
            }
        }
        // A SQLite file only meets itself.
        assert_eq!(NotApplicable.weakest(NotApplicable), NotApplicable);
        assert!(!NotApplicable.is_weaker_than(NotApplicable));
        // Unknown ranks below any TLS and above known clear text.
        assert!(Unknown.is_weaker_than(Unverified));
        assert!(Off.is_weaker_than(Unknown));
    }

    #[test]
    fn negotiated_state_follows_the_handshake_not_the_mode() {
        use SslMode::*;
        for mode in [Disable, Prefer, Require, VerifyCa, VerifyFull] {
            assert_eq!(TlsState::negotiated(mode, false), TlsState::Off, "{mode:?}");
        }
        assert_eq!(TlsState::negotiated(Prefer, true), TlsState::Unverified);
        assert_eq!(TlsState::negotiated(Require, true), TlsState::Unverified);
        assert_eq!(TlsState::negotiated(VerifyCa, true), TlsState::VerifiedCa);
        assert_eq!(TlsState::negotiated(VerifyFull, true), TlsState::Verified);
        assert_eq!(TlsState::default(), TlsState::Unknown);
        let wire: Vec<_> = [
            TlsState::Verified,
            TlsState::VerifiedCa,
            TlsState::Unverified,
            TlsState::Off,
            TlsState::NotApplicable,
            TlsState::Unknown,
        ]
        .iter()
        .map(|s| serde_json::to_value(s).unwrap())
        .collect();
        assert_eq!(
            wire,
            [
                "verified",
                "verifiedCa",
                "unverified",
                "off",
                "notApplicable",
                "unknown"
            ]
                .map(serde_json::Value::from)
                .to_vec()
        );
    }

    #[test]
    fn disable_has_no_config() {
        assert!(
            rustls_client_config(&SslConfig {
                mode: SslMode::Disable,
                ..Default::default()
            })
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn prefer_without_files_builds_a_config() {
        assert!(
            rustls_client_config(&SslConfig::default())
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn missing_ca_file_is_invalid() {
        let e = rustls_client_config(&SslConfig {
            mode: SslMode::VerifyFull,
            ca_file: Some("/nope/ca.pem".into()),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.contains("CA file"), "{}", e.message);
        assert!(e.message.contains("/nope/ca.pem"), "{}", e.message);
    }

    #[test]
    fn unusable_ca_certificate_names_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad-ca.pem");
        // Valid PEM framing, but the DER inside is not a certificate.
        std::fs::write(
            &path,
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        let p = path.to_str().unwrap().to_string();
        let e = rustls_client_config(&SslConfig {
            mode: SslMode::VerifyFull,
            ca_file: Some(p.clone()),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.contains("unusable certificate"), "{}", e.message);
        assert!(e.message.contains(&p), "{}", e.message);
        assert!(!e.message.contains("AAAA"), "{}", e.message);
    }

    #[test]
    fn cert_without_key_is_invalid() {
        let e = rustls_client_config(&SslConfig {
            mode: SslMode::Require,
            cert_file: Some("/nope/client.pem".into()),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        let e = rustls_client_config(&SslConfig {
            mode: SslMode::Require,
            key_file: Some("/nope/client.key".into()),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
    }

    #[test]
    fn invalid_pem_is_invalid_and_never_echoes_content() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bad.pem");
        std::fs::write(&path, "-----BEGIN CERTIFICATE-----\nSECRETSTUFF!!\n").unwrap();
        let path = path.to_string_lossy().into_owned();
        for (cfg, what) in [
            (
                SslConfig {
                    mode: SslMode::VerifyFull,
                    ca_file: Some(path.clone()),
                    ..Default::default()
                },
                "CA file",
            ),
            (
                SslConfig {
                    mode: SslMode::Require,
                    cert_file: Some(path.clone()),
                    key_file: Some(path.clone()),
                    ..Default::default()
                },
                "client certificate",
            ),
        ] {
            let e = rustls_client_config(&cfg).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert!(e.message.contains(what), "{}", e.message);
            assert!(!e.message.contains("SECRETSTUFF"), "{}", e.message);
        }
    }

    #[test]
    fn invalid_client_key_names_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("client.key");
        std::fs::write(&key, "-----BEGIN PRIVATE KEY-----\nTOPSECRET\n").unwrap();
        // The certificate is checked first: give it a well-formed PEM block (its DER
        // content is only checked later, by rustls) so the key is the one rejected.
        let cert = dir.path().join("client.pem");
        std::fs::write(
            &cert,
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        let e = rustls_client_config(&SslConfig {
            mode: SslMode::Require,
            cert_file: Some(cert.to_string_lossy().into_owned()),
            key_file: Some(key.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.contains("client key"), "{}", e.message);
        assert!(!e.message.contains("TOPSECRET"), "{}", e.message);
    }

    #[test]
    fn ssl_config_serde_default_is_prefer() {
        let c: SslConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(c.mode, SslMode::Prefer);
        let c: SslConfig =
            serde_json::from_str(r#"{"mode":"verifyFull","caFile":"/ca.pem"}"#).unwrap();
        assert_eq!(c.mode, SslMode::VerifyFull);
        assert_eq!(c.ca_file.as_deref(), Some("/ca.pem"));
    }

    #[test]
    fn default_ssl_mode_verifies_remote_direct_hosts_only() {
        for h in ["db.example.com", "10.0.0.5", "0.0.0.0", "pg16"] {
            assert_eq!(default_ssl_mode(h, false), SslMode::VerifyFull, "{h}");
            assert_eq!(default_ssl_mode(h, true), SslMode::Prefer, "{h} over ssh");
        }
        for h in [
            "localhost",
            "LocalHost",
            "127.0.0.1",
            "127.1.2.3",
            "::1",
            "[::1]",
            "/var/run/postgresql",
        ] {
            assert_eq!(default_ssl_mode(h, false), SslMode::Prefer, "{h}");
            assert_eq!(default_ssl_mode(h, true), SslMode::Prefer, "{h} over ssh");
        }
    }
}

/// The mapping of certificate verification failures (#588): typed causes in, fixed texts
/// out, whatever wraps the rustls error.
#[cfg(test)]
mod certificate_tests {
    use super::*;
    use rustls::OtherError;
    use rustls::pki_types::UnixTime;
    use std::time::Duration;

    fn invalid(e: CertificateError) -> rustls::Error {
        rustls::Error::InvalidCertificate(e)
    }

    fn webpki(e: webpki::Error) -> rustls::Error {
        invalid(CertificateError::Other(OtherError(Arc::new(e))))
    }

    /// How tokio-rustls hands a handshake failure over: an `io::Error` holding it.
    fn as_io(e: rustls::Error) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::InvalidData, e)
    }

    /// A driver error over an `io::Error` (tokio-postgres' `Error::tls`, mysql_async's
    /// `Error::Io(IoError::Io(_))`): its text says nothing, its source holds the cause.
    #[derive(Debug)]
    struct Wrapper(Box<dyn std::error::Error + Send + Sync>);

    impl std::fmt::Display for Wrapper {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("error performing TLS handshake")
        }
    }

    impl std::error::Error for Wrapper {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(self.0.as_ref())
        }
    }

    fn mapped(e: rustls::Error) -> AppError {
        let wrapped = Wrapper(Box::new(as_io(e)));
        certificate_error(&wrapped).expect("a certificate failure")
    }

    #[test]
    fn self_signed_ca_certificate_is_untrusted_without_debug_text() {
        // Railway's PostgreSQL: a self-signed certificate with CA:TRUE.
        let e = mapped(webpki(webpki::Error::CaUsedAsEndEntity));
        assert_eq!(e.kind, ErrorKind::CertificateUntrusted);
        assert_eq!(e.message, CERT_UNTRUSTED);
        assert!(!e.message.contains("CaUsedAsEndEntity"), "{}", e.message);
        assert!(!e.message.contains("Other"), "{}", e.message);
        assert_eq!(
            serde_json::to_value(&e).unwrap(),
            serde_json::json!({"kind": "certificateUntrusted", "message": CERT_UNTRUSTED})
        );
    }

    #[test]
    fn each_cause_has_its_fixed_text() {
        let t = UnixTime::since_unix_epoch(Duration::from_secs(1_700_000_000));
        let wrong_host = CertificateError::NotValidForNameContext {
            expected: ServerName::try_from("db.example.com").unwrap(),
            presented: vec!["<evil>\u{202e}.example".into()],
        };
        #[allow(deprecated)]
        let cases = [
            (invalid(CertificateError::UnknownIssuer), CERT_UNTRUSTED),
            (webpki(webpki::Error::UnknownIssuer), CERT_UNTRUSTED),
            (invalid(CertificateError::NotValidForName), CERT_WRONG_HOST),
            (invalid(wrong_host), CERT_WRONG_HOST),
            (invalid(CertificateError::Expired), CERT_EXPIRED),
            (
                invalid(CertificateError::ExpiredContext {
                    time: t,
                    not_after: t,
                }),
                CERT_EXPIRED,
            ),
            (invalid(CertificateError::NotValidYet), CERT_NOT_YET_VALID),
            (
                invalid(CertificateError::NotValidYetContext {
                    time: t,
                    not_before: t,
                }),
                CERT_NOT_YET_VALID,
            ),
            (invalid(CertificateError::Revoked), CERT_REVOKED),
            (invalid(CertificateError::BadEncoding), CERT_MALFORMED),
            (
                invalid(CertificateError::UnhandledCriticalExtension),
                CERT_MALFORMED,
            ),
            (
                invalid(CertificateError::UnsupportedSignatureAlgorithm),
                CERT_MALFORMED,
            ),
            (
                invalid(CertificateError::UnsupportedSignatureAlgorithmContext {
                    signature_algorithm_id: vec![1, 2, 3],
                    supported_algorithms: Vec::new(),
                }),
                CERT_MALFORMED,
            ),
            (webpki(webpki::Error::ExtensionValueInvalid), CERT_MALFORMED),
            (
                webpki(webpki::Error::UnsupportedCriticalExtension),
                CERT_MALFORMED,
            ),
            (invalid(CertificateError::InvalidPurpose), CERT_WRONG_PURPOSE),
            (
                invalid(CertificateError::UnknownRevocationStatus),
                CERT_NOT_VERIFIED,
            ),
            (
                invalid(CertificateError::ApplicationVerificationFailure),
                CERT_NOT_VERIFIED,
            ),
            (webpki(webpki::Error::EndEntityUsedAsCa), CERT_NOT_VERIFIED),
            (
                webpki(webpki::Error::PathLenConstraintViolated),
                CERT_NOT_VERIFIED,
            ),
        ];
        for (error, text) in cases {
            let what = format!("{error:?}");
            let e = mapped(error);
            assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{what}");
            assert_eq!(e.message, text, "{what}");
        }
        // An `Other` that is not webpki's: the generic text, never its own.
        let foreign = invalid(CertificateError::Other(OtherError(Arc::new(
            std::io::Error::other("Debug(Text)"),
        ))));
        assert_eq!(mapped(foreign).message, CERT_NOT_VERIFIED);
    }

    /// A forged signature (the handshake's CertificateVerify, or a certificate's) is never
    /// offered a lower mode: it is a `Connection` error, whatever the SSL mode.
    #[test]
    fn a_bad_signature_is_a_connection_error() {
        for error in [
            invalid(CertificateError::BadSignature),
            webpki(webpki::Error::InvalidSignatureForPublicKey),
        ] {
            let what = format!("{error:?}");
            let e = mapped(error);
            assert_eq!(e.kind, ErrorKind::Connection, "{what}");
            assert_eq!(e.message, TLS_SIGNATURE_INVALID, "{what}");
        }
    }

    /// A chain through a distrusted authority is refused with its own fixed text and is not
    /// a `CertificateUntrusted`: the UI offers no lower mode for it.
    #[test]
    fn a_distrusted_authority_is_a_connection_error() {
        let e = mapped(webpki(webpki::Error::CertDistrusted));
        assert_eq!(e.kind, ErrorKind::Connection);
        assert_eq!(e.message, CERT_DISTRUSTED);
        assert!(!e.message.contains("CertDistrusted"), "{}", e.message);
        assert_eq!(
            serde_json::to_value(&e).unwrap(),
            serde_json::json!({"kind": "connection", "message": CERT_DISTRUSTED})
        );
    }

    #[test]
    fn host_names_stay_out_of_the_message() {
        let e = mapped(invalid(CertificateError::NotValidForNameContext {
            expected: ServerName::try_from("db.example.com").unwrap(),
            presented: vec!["other.example".into()],
        }));
        assert!(!e.message.contains("example"), "{}", e.message);
    }

    #[test]
    fn found_directly_or_through_any_wrapper() {
        let direct = invalid(CertificateError::UnknownIssuer);
        assert_eq!(
            certificate_error(&direct).map(|e| e.message),
            Some(CERT_UNTRUSTED.to_string())
        );
        let io = as_io(invalid(CertificateError::Expired));
        assert_eq!(
            certificate_error(&io).map(|e| e.message),
            Some(CERT_EXPIRED.to_string())
        );
        let twice = Wrapper(Box::new(Wrapper(Box::new(as_io(invalid(
            CertificateError::Revoked,
        ))))));
        assert_eq!(
            certificate_error(&twice).map(|e| e.message),
            Some(CERT_REVOKED.to_string())
        );
    }

    #[test]
    fn tls_unavailable_is_its_own_kind() {
        assert_eq!(
            serde_json::to_value(tls_unavailable()).unwrap(),
            serde_json::json!({"kind": "tlsUnavailable", "message": TLS_UNAVAILABLE})
        );
    }

    #[test]
    fn other_errors_are_not_certificate_failures() {
        let refused = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
        assert!(certificate_error(&refused).is_none());
        // The server refused our client certificate: not about the server's.
        let alert = rustls::Error::AlertReceived(rustls::AlertDescription::BadCertificate);
        assert!(certificate_error(&Wrapper(Box::new(as_io(alert)))).is_none());
        let plain = Wrapper(Box::new(std::io::Error::other("tls handshake eof")));
        assert!(certificate_error(&plain).is_none());
    }
}

#[cfg(test)]
mod sqlserver_tests {
    use super::*;

    #[test]
    fn ssl_modes_for_sql_server() {
        assert_eq!(
            ssl_modes_for(DriverKind::SqlServer),
            [
                SslMode::Disable,
                SslMode::Prefer,
                SslMode::Require,
                SslMode::VerifyFull
            ]
        );
        // A new connection starts with the shared default, which SQL Server offers.
        for (host, over_ssh) in [
            ("localhost", false),
            ("db.example.com", false),
            ("db.example.com", true),
        ] {
            let mode = default_ssl_mode_for(DriverKind::SqlServer, host, over_ssh);
            assert_eq!(mode, default_ssl_mode(host, over_ssh), "{host}");
            assert!(
                ssl_modes_for(DriverKind::SqlServer).contains(&mode),
                "{host}"
            );
        }
    }
}

#[cfg(test)]
mod clickhouse_tests {
    use super::*;

    /// No `Prefer`: HTTP and HTTPS are two ports, there is nothing to fall back to.
    #[test]
    fn ssl_modes_for_clickhouse() {
        assert_eq!(
            ssl_modes_for(DriverKind::ClickHouse),
            [
                SslMode::Disable,
                SslMode::Require,
                SslMode::VerifyCa,
                SslMode::VerifyFull
            ]
        );
    }

    /// The default of a ClickHouse connection is a mode ClickHouse offers: `VerifyFull`
    /// for a remote host reached directly, `Disable` for a local host or through SSH.
    #[test]
    fn default_ssl_mode_for_clickhouse() {
        let k = DriverKind::ClickHouse;
        for (host, over_ssh, expected) in [
            ("ch.example.com", false, SslMode::VerifyFull),
            ("ch.example.com", true, SslMode::Disable),
            ("localhost", false, SslMode::Disable),
            ("127.0.0.1", true, SslMode::Disable),
        ] {
            let mode = default_ssl_mode_for(k, host, over_ssh);
            assert_eq!(mode, expected, "{host} {over_ssh}");
            assert!(ssl_modes_for(k).contains(&mode), "{host} {over_ssh}");
        }
    }
}

#[cfg(test)]
mod mongo_tests {
    use super::*;

    #[test]
    fn ssl_modes_for_mongo() {
        assert_eq!(
            ssl_modes_for(DriverKind::MongoDb),
            [SslMode::Disable, SslMode::Require, SslMode::VerifyFull]
        );
        assert!(ssl_modes_for(DriverKind::Postgres).contains(&SslMode::Prefer));
        assert!(!ssl_modes_for(DriverKind::MySql).contains(&SslMode::VerifyCa));
    }
}

#[cfg(test)]
mod redis_tests {
    use super::*;

    #[test]
    fn ssl_modes_and_defaults_for_redis() {
        assert_eq!(
            ssl_modes_for(DriverKind::Redis),
            [
                SslMode::Disable,
                SslMode::Require,
                SslMode::VerifyCa,
                SslMode::VerifyFull
            ]
        );
        let k = DriverKind::Redis;
        for h in ["cache.example.com", "10.0.0.5", "redis7"] {
            let direct = default_ssl_mode_for(k, h, false);
            assert_eq!(direct, SslMode::VerifyFull, "{h}");
            assert_eq!(default_ssl_mode_for(k, h, true), SslMode::Disable, "{h}");
        }
        for h in ["localhost", "127.0.0.1", "::1", "[::1]"] {
            assert_eq!(default_ssl_mode_for(k, h, false), SslMode::Disable, "{h}");
            assert_eq!(default_ssl_mode_for(k, h, true), SslMode::Disable, "{h}");
        }
        let hosts = [
            ("localhost", false),
            ("db.example.com", false),
            ("db.example.com", true),
        ];
        // Every Redis default is a mode Redis offers.
        for (h, ssh) in hosts {
            let mode = default_ssl_mode_for(k, h, ssh);
            assert!(ssl_modes_for(k).contains(&mode), "{h} {ssh}");
        }
        // The other drivers keep `default_ssl_mode`.
        for kind in [DriverKind::Postgres, DriverKind::MySql, DriverKind::MongoDb] {
            for (h, ssh) in hosts {
                let mode = default_ssl_mode_for(kind, h, ssh);
                assert_eq!(mode, default_ssl_mode(h, ssh), "{kind:?} {h}");
            }
        }
    }
}

/// The CA read must not block the async runtime: the FIFO's writer is a task on the same
/// single-threaded runtime, so it only runs when the read happens on a blocking thread.
#[cfg(all(test, unix))]
mod blocking_tests {
    use super::*;
    use crate::driver::{ConnectParams, DriverKind};

    /// Connects with a FIFO as CA file. The FIFO's writer runs on the (single) runtime
    /// thread, so it only gets to run when the CA read does not block that thread.
    fn connect_with_fifo_ca(kind: Option<DriverKind>, mode: SslMode) -> Result<String, String> {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("ca.pem");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let path = fifo.to_string_lossy().into_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        let p2 = path.clone();
        let wrote = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let wrote2 = wrote.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let r: Result<String, String> = rt.block_on(async move {
                let writer = tokio::spawn({
                    let p = p2.clone();
                    async move {
                        std::fs::write(&p, b"not pem").unwrap();
                        wrote2.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                });
                let ssl = SslConfig {
                    mode,
                    ca_file: Some(p2),
                    ..Default::default()
                };
                let params = ConnectParams {
                    kind: kind.unwrap_or(DriverKind::Postgres),
                    host: "127.0.0.1".into(),
                    port: 1,
                    user: "u".into(),
                    password: None,
                    database: None,
                    sqlite_path: None,
                    ssl: ssl.clone(),
                    tunnel: None,
                    mongo: None,
                    traffic: None,
                };
                let r = match kind {
                    None => rustls_client_config_async(&ssl).await.map(|_| ()),
                    Some(DriverKind::Postgres) => {
                        crate::driver::postgres::connect_postgres(&params).await.map(|_| ())
                    }
                    Some(DriverKind::MySql) => {
                        crate::driver::mysql::connect_mysql(&params).await.map(|_| ())
                    }
                    Some(DriverKind::MongoDb) => {
                        crate::driver::mongo::connect_mongo(&params).await.map(|_| ())
                    }
                    _ => unreachable!(),
                };
                writer.await.unwrap();
                Ok(match r {
                    Ok(()) => "ok".to_string(),
                    Err(e) => e.message,
                })
            });
            let _ = tx.send(r);
        });
        match rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(r) => r,
            Err(_) if wrote.load(std::sync::atomic::Ordering::SeqCst) => {
                Ok("SLOW (CA read did not block the runtime; connect still running)".into())
            }
            Err(_) => {
                // Unblock the stuck reader so its thread can move on.
                let _ = std::fs::write(&path, b"x");
                Err("BLOCKED: the CA read blocked the runtime thread".into())
            }
        }
    }

    fn assert_not_blocked(kind: Option<DriverKind>, mode: SslMode) {
        let r = connect_with_fifo_ca(kind, mode);
        assert!(r.is_ok(), "{kind:?}: {r:?}");
    }

    #[test]
    fn async_config_does_not_block_the_runtime() {
        assert_not_blocked(None, SslMode::VerifyFull);
    }

    #[test]
    fn postgres_connect_does_not_block_the_runtime() {
        assert_not_blocked(Some(DriverKind::Postgres), SslMode::VerifyFull);
    }

    #[test]
    fn mysql_connect_does_not_block_the_runtime() {
        assert_not_blocked(Some(DriverKind::MySql), SslMode::VerifyFull);
    }

    #[test]
    fn mongo_connect_does_not_block_the_runtime() {
        assert_not_blocked(Some(DriverKind::MongoDb), SslMode::Require);
    }
}
