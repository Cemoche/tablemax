//! SQL Server errors as [`AppError`]s (spec decision 21).
//!
//! - A server error in a session is `Query`: the server's message followed by
//!   "(error N, line L)"; its number is kept in [`AppError::code`] when it fits.
//! - A refused login is `Auth` with a fixed text: the server's own texts are not shown (a
//!   driver never echoes what it sent at login), and the password is never in any message.
//! - A database that cannot be opened at login (4060) is `NotFound`.
//! - The network, TLS and a server that does not speak SQL Server are `Connection` while
//!   connecting; once connected, a broken link is `ConnectionLost` and the session is lost
//!   ([`is_connection_error`]).

use tiberius::error::{Error, IoErrorKind};

use super::guard::{ENCRYPT_OFF, Refusal, Watch};
use crate::driver::tls::{self, SslMode};
use crate::error::{AppError, ErrorKind};

/// Login failed (wrong user name or password, among other causes the server keeps to
/// itself).
pub(crate) const LOGIN_FAILED: u32 = 18456;
/// Cannot open the database named at login.
pub(crate) const CANNOT_OPEN_DATABASE: u32 = 4060;
/// Cannot open the login's default database.
pub(crate) const CANNOT_OPEN_DEFAULT_DATABASE: u32 = 4064;

pub const AUTH_FAILED: &str =
    "SQL Server refused the login: check the user name and the password";
pub const LOGIN_DISABLED: &str = "SQL Server refused the login: this login is disabled";
pub const LOGIN_LOCKED: &str =
    "SQL Server refused the login: this login is locked out after too many failed attempts";
pub const PASSWORD_EXPIRED: &str = "SQL Server refused the login: its password has \
     expired or must be changed; change it with another tool, then connect again";
pub const NO_ENCRYPTION: &str = "the server does not offer encryption, and TableMax \
     never sends a SQL Server login unencrypted: turn on the server's encryption";
pub const LOGIN_ONLY_ENCRYPTION: &str = "the server encrypts the login only: choose the \
     TLS mode disable to connect with the data unencrypted, or turn on the server's encryption";
pub const TOO_MUCH_AT_LOGIN: &str =
    "the server sent more data than a SQL Server login takes: the connection was closed";
pub const CLOSED_WITHOUT_ANSWER: &str =
    "the server closed the connection without answering as SQL Server";
pub const CLOSED_DURING_LOGIN: &str = "the server closed the connection during the login";
pub const NO_ANSWER: &str = "the server did not answer within 15 seconds";
pub const LOGIN_TOO_LONG: &str = "the SQL Server login did not finish within 15 seconds";
pub const LOST: &str = "the connection to SQL Server was lost";

/// What an error while connecting is about.
pub(crate) struct ConnectContext<'a> {
    pub host: &'a str,
    pub port: u16,
    pub database: Option<&'a str>,
    pub mode: SslMode,
    pub ca_file: Option<&'a str>,
    pub watch: &'a Watch,
}

/// Whether `e` leaves the connection unusable: the link broke, or the token stream can no
/// longer be trusted to be in step with the server.
pub(crate) fn is_connection_error(e: &Error) -> bool {
    matches!(
        e,
        Error::Io { .. } | Error::Protocol(_) | Error::Tls(_) | Error::Routing { .. }
    )
}

/// A server error as the user reads it: "message (error N, line L)".
pub(crate) fn server_message(message: &str, code: u32, line: u32) -> String {
    let message = message.trim_end();
    match line {
        0 => format!("{message} (error {code})"),
        line => format!("{message} (error {code}, line {line})"),
    }
}

/// A server error in a session ([`ErrorKind::Query`]).
pub(crate) fn server_error(message: &str, code: u32, line: u32) -> AppError {
    with_server_code(
        AppError::new(ErrorKind::Query, server_message(message, code, line)),
        code,
    )
}

fn with_server_code(e: AppError, code: u32) -> AppError {
    match u16::try_from(code) {
        Ok(code) => e.with_code(code),
        Err(_) => e,
    }
}

/// The connection is gone ([`ErrorKind::ConnectionLost`]).
pub(crate) fn lost() -> AppError {
    AppError::new(ErrorKind::ConnectionLost, LOST)
}

/// An error of a call on a connected session.
pub fn map_error(e: Error) -> AppError {
    match e {
        Error::Server(t) => server_error(t.message(), t.code(), t.line()),
        Error::Io { message, .. } => {
            AppError::new(ErrorKind::ConnectionLost, format!("{LOST}: {message}"))
        }
        Error::Protocol(m) => AppError::new(
            ErrorKind::ConnectionLost,
            format!("{LOST}: the server's answer could not be read ({m})"),
        ),
        Error::Tls(m) => AppError::new(ErrorKind::ConnectionLost, format!("{LOST}: TLS: {m}")),
        Error::Routing { .. } => AppError::new(
            ErrorKind::ConnectionLost,
            format!("{LOST}: the server sent it to another address"),
        ),
        other => AppError::new(
            ErrorKind::Query,
            format!("cannot read a value from SQL Server: {other}"),
        ),
    }
}

/// `host:port` as an error shows it (`[v6]:port` for an IPv6 address).
fn host_port(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn connection(message: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Connection, message)
}

/// A login refused by the server (error `code`, the server's `message`): fixed texts for
/// the login errors, never the server's own.
pub(crate) fn login_refused(code: u32, message: &str, ctx: &ConnectContext<'_>) -> AppError {
    let auth = |text: &str| with_server_code(AppError::new(ErrorKind::Auth, text), code);
    match code {
        LOGIN_FAILED | 18452 => auth(AUTH_FAILED),
        18470 => auth(LOGIN_DISABLED),
        18486 => auth(LOGIN_LOCKED),
        18487 | 18488 => auth(PASSWORD_EXPIRED),
        CANNOT_OPEN_DATABASE => {
            let database = ctx.database.unwrap_or_default();
            with_server_code(
                AppError::new(
                    ErrorKind::NotFound,
                    format!(
                        "cannot open the database \"{database}\": it does not exist or this \
                         login has no access to it"
                    ),
                ),
                code,
            )
        }
        CANNOT_OPEN_DEFAULT_DATABASE => with_server_code(
            AppError::new(
                ErrorKind::NotFound,
                "cannot open this login's default database: name a database in the \
                 connection settings",
            ),
            code,
        ),
        code => with_server_code(
            connection(format!(
                "the server refused the connection: {} (error {code})",
                message.trim_end()
            )),
            code,
        ),
    }
}

/// How rustls 0.23 writes a refused certificate (`Error::InvalidCertificate`'s `Display`).
/// tiberius-ng keeps rustls's errors as text only (`Error::Tls(e.to_string())`, or the text
/// of tokio-rustls's I/O error), so the typed [`tls::certificate_error`] cannot be used:
/// [`certificate_refusal`] reads that text back, and its test formats every rustls
/// `CertificateError` so that a rustls update that changes the text fails a test.
const RUSTLS_INVALID_CERTIFICATE: &str = "invalid peer certificate: ";

/// The leading identifier of `s` (a variant name in a `Debug` text).
fn leading_name(s: &str) -> &str {
    let end = s
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(s.len());
    &s[..end]
}

/// A refused server certificate in a TLS error text, as the other TLS engines report it
/// (#588): `CertificateUntrusted` with one of the fixed `tls::CERT_*` texts (no host name, no
/// file path, nothing of rustls's own text), or `Connection` for a signature that does not
/// verify or a distrusted authority, which no lower mode gets past. `None` when `message`
/// is not a refused certificate.
pub(crate) fn certificate_refusal(message: &str) -> Option<AppError> {
    let at = message.find(RUSTLS_INVALID_CERTIFICATE)?;
    let cause = &message[at + RUSTLS_INVALID_CERTIFICATE.len()..];
    let untrusted = |text: &str| Some(AppError::new(ErrorKind::CertificateUntrusted, text));
    let refused = |text: &str| Some(AppError::new(ErrorKind::Connection, text));
    // The variants rustls writes in words (their `…Context` forms).
    for (start, text) in [
        ("certificate not valid for name", tls::CERT_WRONG_HOST),
        ("certificate expired:", tls::CERT_EXPIRED),
        ("certificate not valid yet:", tls::CERT_NOT_YET_VALID),
        ("certificate does not allow extended key usage", tls::CERT_WRONG_PURPOSE),
        ("certificate revocation list expired", tls::CERT_NOT_VERIFIED),
    ] {
        if cause.starts_with(start) {
            return untrusted(text);
        }
    }
    // The others are written as their `Debug`: the variant's name first.
    match leading_name(cause) {
        "BadSignature" => refused(tls::TLS_SIGNATURE_INVALID),
        "UnknownIssuer" => untrusted(tls::CERT_UNTRUSTED),
        "NotValidForName" | "NotValidForNameContext" => untrusted(tls::CERT_WRONG_HOST),
        "Expired" | "ExpiredContext" => untrusted(tls::CERT_EXPIRED),
        "NotValidYet" | "NotValidYetContext" => untrusted(tls::CERT_NOT_YET_VALID),
        "Revoked" => untrusted(tls::CERT_REVOKED),
        "BadEncoding"
        | "UnhandledCriticalExtension"
        | "UnsupportedSignatureAlgorithm"
        | "UnsupportedSignatureAlgorithmContext"
        | "UnsupportedSignatureAlgorithmForPublicKeyContext" => untrusted(tls::CERT_MALFORMED),
        "InvalidPurpose" | "InvalidPurposeContext" => untrusted(tls::CERT_WRONG_PURPOSE),
        // webpki's own error, which rustls passes on as `Other(OtherError(<its Debug>))`.
        "Other" => {
            let inner = cause.strip_prefix("Other(OtherError(").map_or("", leading_name);
            match inner {
                "InvalidSignatureForPublicKey" => refused(tls::TLS_SIGNATURE_INVALID),
                "CertDistrusted" => refused(tls::CERT_DISTRUSTED),
                "CaUsedAsEndEntity" | "UnknownIssuer" => untrusted(tls::CERT_UNTRUSTED),
                "BadDer"
                | "BadDerTime"
                | "TrailingData"
                | "EmptyEkuExtension"
                | "ExtensionValueInvalid"
                | "InvalidSerialNumber"
                | "MalformedDnsIdentifier"
                | "MalformedExtensions"
                | "MalformedNameConstraint"
                | "InvalidNetworkMaskConstraint"
                | "SignatureAlgorithmMismatch"
                | "UnsupportedCertVersion"
                | "UnsupportedCriticalExtension"
                | "UnsupportedNameType" => untrusted(tls::CERT_MALFORMED),
                _ => untrusted(tls::CERT_NOT_VERIFIED),
            }
        }
        _ => untrusted(tls::CERT_NOT_VERIFIED),
    }
}

/// A TLS failure, with what to do about it for the TLS mode in use. A refused certificate
/// first, in any mode ([`certificate_refusal`]).
fn tls_error(message: &str, ctx: &ConnectContext<'_>) -> AppError {
    if let Some(e) = certificate_refusal(message) {
        return e;
    }
    let lower = message.to_ascii_lowercase();
    if ctx.mode != SslMode::VerifyFull {
        return connection(format!("the TLS handshake with the server failed: {message}"));
    }
    let do_instead = "or choose the TLS mode require to encrypt without verifying the certificate";
    if lower.contains("notvalidforname") || lower.contains("not valid for name") {
        return connection(format!(
            "the server's certificate is not valid for the name \"{}\": connect with a host \
             name the certificate lists, {do_instead}",
            ctx.host
        ));
    }
    if lower.contains("certificate") {
        return connection(match ctx.ca_file {
            Some(path) => format!(
                "the server's certificate could not be verified with the CA file \"{path}\" \
                 ({message}): check that file, {do_instead}"
            ),
            None => format!(
                "the server's certificate is not trusted by this system ({message}): give \
                 the CA file that signed it in the TLS settings, {do_instead}"
            ),
        });
    }
    connection(format!("the TLS handshake with the server failed: {message}"))
}

/// An error of the login (pre-login, TLS, login), read with what the stream guard saw.
pub(crate) fn connect_error(e: Error, ctx: &ConnectContext<'_>) -> AppError {
    match ctx.watch.refusal() {
        Some(Refusal::NotTds) => {
            return connection(format!(
                "the server at {} did not answer as SQL Server: check the host and the port",
                host_port(ctx.host, ctx.port)
            ));
        }
        // `Connection`, not `TlsUnavailable`: that kind offers a lower mode, and no mode of
        // this driver helps (even `disable` encrypts the login, and a login is never sent
        // unencrypted).
        Some(Refusal::NoEncryption) => return connection(NO_ENCRYPTION),
        Some(Refusal::TooMuch) => return connection(TOO_MUCH_AT_LOGIN),
        None => {}
    }
    match e {
        Error::Server(t) => login_refused(t.code(), t.message(), ctx),
        Error::Tls(m) => tls_error(&m, ctx),
        // The TLS handshake's own failures (a certificate refused, an alert) come back from
        // tokio-rustls as I/O errors of this kind.
        Error::Io {
            kind: IoErrorKind::InvalidData,
            message,
        } => tls_error(&message, ctx),
        Error::Io { kind, message } => match kind {
            IoErrorKind::UnexpectedEof
            | IoErrorKind::ConnectionReset
            | IoErrorKind::ConnectionAborted
            | IoErrorKind::BrokenPipe => connection(if ctx.watch.received() == 0 {
                CLOSED_WITHOUT_ANSWER
            } else {
                CLOSED_DURING_LOGIN
            }),
            _ => connection(format!(
                "cannot connect to SQL Server at {}: {message}",
                host_port(ctx.host, ctx.port)
            )),
        },
        Error::Protocol(m)
            if ctx.mode == SslMode::Prefer
                && ctx.watch.server_encryption() == Some(ENCRYPT_OFF) =>
        {
            let _ = m;
            connection(LOGIN_ONLY_ENCRYPTION)
        }
        Error::Protocol(m) => connection(format!(
            "the server's answer is not SQL Server's protocol (TDS): {m}"
        )),
        Error::Routing { host, port } => connection(format!(
            "the server redirects the connection to {} (Azure SQL redirect), which TableMax \
             does not follow yet: use the server's proxy connection policy",
            host_port(&host, port)
        )),
        other => connection(format!("cannot connect to SQL Server: {other}")),
    }
}

/// A connection attempt that ran out of time.
pub(crate) fn timed_out(watch: &Watch) -> AppError {
    connection(if watch.received() == 0 {
        NO_ANSWER
    } else {
        LOGIN_TOO_LONG
    })
}

/// An error of the queries that set up a session after the login.
pub(crate) fn setup_error(e: Error) -> AppError {
    match e {
        Error::Server(t) => with_server_code(
            connection(format!(
                "the SQL Server session could not be set up: {}",
                server_message(t.message(), t.code(), t.line())
            )),
            t.code(),
        ),
        other => {
            let lost = map_error(other);
            connection(format!("the SQL Server session could not be set up: {}", lost.message))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::borrow::Cow;

    fn ctx<'a>(watch: &'a Watch, mode: SslMode, ca: Option<&'a str>) -> ConnectContext<'a> {
        ConnectContext {
            host: "db.example",
            port: 1433,
            database: Some("sales"),
            mode,
            ca_file: ca,
            watch,
        }
    }

    const SECRET: &str = "s3cret-Passw0rd";

    #[test]
    fn server_errors_name_number_and_line() {
        // (`TokenError` has no public constructor: the fake server of `fake.rs` sends real
        // ERROR tokens through tiberius, see `conn::tests`.)
        let e = server_error("Invalid object name 'x'.\n", 208, 2);
        assert_eq!(e.kind, ErrorKind::Query);
        assert_eq!(e.message, "Invalid object name 'x'. (error 208, line 2)");
        assert_eq!(e.code, Some(208));
        let e = server_error("custom", 70_000, 0);
        assert_eq!(e.message, "custom (error 70000)");
        assert_eq!(e.code, None, "a number above u16 is not kept");
        assert!(crate::driver::dml::suggests_schema_change(&server_error(
            "Invalid column name 'gone'.",
            207,
            1
        )));
    }

    #[test]
    fn broken_links_are_lost_sessions() {
        let io = Error::Io {
            kind: IoErrorKind::UnexpectedEof,
            message: "eof".into(),
        };
        for e in [
            io,
            Error::Protocol(Cow::Borrowed("bad token")),
            Error::Tls("alert".into()),
            Error::Routing {
                host: "h".into(),
                port: 1,
            },
        ] {
            assert!(is_connection_error(&e));
            assert_eq!(map_error(e).kind, ErrorKind::ConnectionLost);
        }
        let value = Error::Conversion(Cow::Borrowed("bad value"));
        assert!(!is_connection_error(&value));
        assert_eq!(map_error(value).kind, ErrorKind::Query);
    }

    #[test]
    fn refused_logins_are_auth_with_fixed_texts() {
        let watch = Watch::default();
        let c = ctx(&watch, SslMode::Require, None);
        // The server's text is not shown, whatever it says.
        let said = format!("Login failed for user 'sa'. {SECRET}");
        for (code, text) in [
            (LOGIN_FAILED, AUTH_FAILED),
            (18452, AUTH_FAILED),
            (18470, LOGIN_DISABLED),
            (18486, LOGIN_LOCKED),
            (18487, PASSWORD_EXPIRED),
            (18488, PASSWORD_EXPIRED),
        ] {
            let e = login_refused(code, &said, &c);
            assert_eq!(e.kind, ErrorKind::Auth, "{code}");
            assert_eq!(e.message, text);
            assert!(!format!("{e:?}").contains(SECRET));
        }
        let e = login_refused(CANNOT_OPEN_DATABASE, "x", &c);
        assert_eq!(e.kind, ErrorKind::NotFound);
        assert!(e.message.contains("\"sales\""), "{}", e.message);
        let e = login_refused(CANNOT_OPEN_DEFAULT_DATABASE, "x", &c);
        assert_eq!(e.kind, ErrorKind::NotFound);
        let e = login_refused(40615, "Client with IP …", &c);
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(e.message.contains("(error 40615)"), "{}", e.message);
    }

    #[test]
    fn guard_refusals_come_first() {
        let watch = Watch::default();
        let io = || Error::Io {
            kind: IoErrorKind::UnexpectedEof,
            message: "eof".into(),
        };
        let e = connect_error(io(), &ctx(&watch, SslMode::Require, None));
        assert_eq!(e.message, CLOSED_WITHOUT_ANSWER);
        assert_eq!(timed_out(&watch).message, NO_ANSWER);
    }

    #[test]
    fn tls_failures_say_what_to_do() {
        let watch = Watch::default();
        let unknown = "invalid peer certificate: UnknownIssuer";
        // A refused certificate is `CertificateUntrusted` with a fixed text, however tiberius
        // passes it on (TLS text, or tokio-rustls's I/O error), with or without a CA file.
        for (e, ca) in [
            (Error::Tls(unknown.into()), None),
            (Error::Tls(unknown.into()), Some("/etc/ca.pem")),
            (
                Error::Io {
                    kind: IoErrorKind::InvalidData,
                    message: unknown.into(),
                },
                None,
            ),
        ] {
            let e = connect_error(e, &ctx(&watch, SslMode::VerifyFull, ca));
            assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{}", e.message);
            assert_eq!(e.message, tls::CERT_UNTRUSTED);
        }
        let e = connect_error(
            Error::Tls(
                "invalid peer certificate: certificate not valid for name \"db.example\"; \
                 certificate is only valid for mssql"
                    .into(),
            ),
            &ctx(&watch, SslMode::VerifyFull, Some("/etc/ca.pem")),
        );
        assert_eq!(e.kind, ErrorKind::CertificateUntrusted);
        assert_eq!(e.message, tls::CERT_WRONG_HOST);
        // A forged signature: no prompt, in any mode.
        let e = connect_error(
            Error::Tls("invalid peer certificate: BadSignature".into()),
            &ctx(&watch, SslMode::Require, None),
        );
        assert_eq!(e.kind, ErrorKind::Connection);
        assert_eq!(e.message, tls::TLS_SIGNATURE_INVALID);
        // Another TLS failure keeps its explanation.
        let e = connect_error(
            Error::Tls("peer is incompatible".into()),
            &ctx(&watch, SslMode::Require, None),
        );
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(e.message.starts_with("the TLS handshake"), "{}", e.message);
    }

    /// Every rustls `CertificateError`, written as rustls writes it, is read back to what
    /// the typed reading of the other drivers (`tls::certificate_error`) gives: a rustls
    /// update that changes a text fails here, not at a user's connect.
    #[test]
    #[allow(deprecated)]
    fn rustls_certificate_texts_read_like_the_typed_errors() {
        use rustls::pki_types::{ServerName, UnixTime};
        use rustls::{CertificateError as C, ExtendedKeyPurpose, OtherError};
        use std::sync::Arc;
        use std::time::Duration;
        let t = |s| UnixTime::since_unix_epoch(Duration::from_secs(s));
        let other = |e: webpki::Error| C::Other(OtherError(Arc::new(e)));
        let causes = vec![
            C::BadEncoding,
            C::Expired,
            C::ExpiredContext {
                time: t(2_000),
                not_after: t(1_000),
            },
            C::NotValidYet,
            C::NotValidYetContext {
                time: t(1_000),
                not_before: t(2_000),
            },
            C::Revoked,
            C::UnhandledCriticalExtension,
            C::UnknownIssuer,
            C::UnknownRevocationStatus,
            C::ExpiredRevocationList,
            C::ExpiredRevocationListContext {
                time: t(2_000),
                next_update: t(1_000),
            },
            C::BadSignature,
            C::UnsupportedSignatureAlgorithm,
            C::UnsupportedSignatureAlgorithmContext {
                signature_algorithm_id: vec![1, 2],
                supported_algorithms: Vec::new(),
            },
            C::UnsupportedSignatureAlgorithmForPublicKeyContext {
                signature_algorithm_id: vec![1],
                public_key_algorithm_id: vec![2],
            },
            C::NotValidForName,
            C::NotValidForNameContext {
                expected: ServerName::try_from("db.example").unwrap().to_owned(),
                presented: vec!["mssql".into(), "other".into()],
            },
            C::NotValidForNameContext {
                expected: ServerName::try_from("db.example").unwrap().to_owned(),
                presented: Vec::new(),
            },
            C::InvalidPurpose,
            C::InvalidPurposeContext {
                required: ExtendedKeyPurpose::ServerAuth,
                presented: vec![ExtendedKeyPurpose::ClientAuth],
            },
            C::InvalidOcspResponse,
            C::ApplicationVerificationFailure,
            other(webpki::Error::UnknownIssuer),
            other(webpki::Error::CaUsedAsEndEntity),
            other(webpki::Error::CertDistrusted),
            other(webpki::Error::InvalidSignatureForPublicKey),
            other(webpki::Error::BadDer),
            other(webpki::Error::TrailingData(webpki::DerTypeId::Certificate)),
            other(webpki::Error::UnsupportedNameType),
            other(webpki::Error::MaximumPathDepthExceeded),
        ];
        let watch = Watch::default();
        for cause in causes {
            let typed = rustls::Error::InvalidCertificate(cause.clone());
            let expected = tls::certificate_error(&typed).expect("a certificate error");
            let text = typed.to_string();
            let read = certificate_refusal(&text).unwrap_or_else(|| panic!("not read: {text}"));
            assert_eq!(read.kind, expected.kind, "{text}");
            assert_eq!(read.message, expected.message, "{text}");
            // Through `connect_error` too, in the mode that verifies.
            let e = connect_error(Error::Tls(text.clone()), &ctx(&watch, SslMode::VerifyFull, None));
            assert_eq!(e.message, expected.message, "{text}");
            assert!(!e.message.contains("db.example"), "{text}");
        }
        assert!(certificate_refusal("received fatal alert: HandshakeFailure").is_none());
    }

    #[test]
    fn prefer_against_a_login_only_server_is_explained() {
        let watch = Watch::default();
        let refused = || {
            Error::Protocol(Cow::Borrowed(
                "Server does not allow the requested encryption level.",
            ))
        };
        let e = connect_error(refused(), &ctx(&watch, SslMode::Prefer, None));
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(e.message.contains("TDS"), "unknown flag: generic text");
        watch.saw_encryption(ENCRYPT_OFF);
        let e = connect_error(refused(), &ctx(&watch, SslMode::Prefer, None));
        assert_eq!(e.message, LOGIN_ONLY_ENCRYPTION);
    }

    #[test]
    fn redirects_and_setup_errors() {
        let watch = Watch::default();
        let e = connect_error(
            Error::Routing {
                host: "tr1.example".into(),
                port: 11000,
            },
            &ctx(&watch, SslMode::VerifyFull, None),
        );
        assert!(e.message.contains("tr1.example:11000"), "{}", e.message);
        let e = setup_error(Error::Io {
            kind: IoErrorKind::BrokenPipe,
            message: "pipe".into(),
        });
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(e.message.contains("could not be set up"), "{}", e.message);
    }
}
