//! The ClickHouse test stack itself (`docker-compose.test.yml`, service `clickhouse25`): the
//! HTTP port answers, the user `reader` is read-only, and the HTTPS port presents the test
//! certificate. HTTP/1.1 is written by hand on a `TcpStream`: the driver's own transport
//! has its own tests.
mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use common::{clickhouse_reader_url, clickhouse_tls_port, clickhouse_urls, ssl};
use rustls::pki_types::ServerName;
use tablemax_lib::driver::tls::{SslMode, install_crypto_provider, rustls_client_config};

const IO_TIMEOUT: Duration = Duration::from_secs(10);

/// What a test URL (`http://user:password@host:port/database`) says.
struct Server {
    host: String,
    port: u16,
    user: String,
    password: String,
    database: String,
}

fn server(url: &str) -> Server {
    let u = url::Url::parse(url).unwrap_or_else(|e| panic!("bad test url {url}: {e}"));
    assert_eq!(u.scheme(), "http", "{url}");
    Server {
        host: u.host_str().expect("url host").to_string(),
        port: u.port().expect("url port"),
        user: u.username().to_string(),
        password: u.password().expect("url password").to_string(),
        database: u.path().trim_start_matches('/').to_string(),
    }
}

fn tcp(host: &str, port: u16) -> TcpStream {
    let stream = TcpStream::connect((host, port))
        .unwrap_or_else(|e| panic!("cannot connect to {host}:{port}: {e}"));
    stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
    stream
}

/// Status code and body of an HTTP/1.1 response read to the end of the connection.
struct Response {
    status: u16,
    body: String,
}

fn parse_response(raw: &[u8]) -> Response {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("a full response head");
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|l| l.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("bad status line in {head:?}"));
    let chunked = lines.any(|l| {
        l.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("transfer-encoding")
                && value.trim().eq_ignore_ascii_case("chunked")
        })
    });
    let body = &raw[split + 4..];
    let body = if chunked {
        dechunk(body)
    } else {
        body.to_vec()
    };
    Response {
        status,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}

/// The payload of a `Transfer-Encoding: chunked` body (ClickHouse answers that way).
fn dechunk(mut rest: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let eol = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .expect("a chunk size line");
        let size_line = std::str::from_utf8(&rest[..eol]).expect("an ASCII chunk size");
        let size_hex = size_line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_hex, 16).expect("a hexadecimal chunk size");
        if size == 0 {
            return out;
        }
        let data = eol + 2;
        out.extend_from_slice(&rest[data..data + size]);
        rest = &rest[data + size + 2..];
    }
}

/// Sends `request` and reads until the server closes the connection (`Connection: close`).
fn exchange(stream: &mut (impl Read + Write), request: &[u8]) -> Response {
    stream.write_all(request).unwrap();
    let mut raw = Vec::new();
    // A TLS peer may close without close_notify: what was read before that still counts.
    if let Err(e) = stream.read_to_end(&mut raw) {
        assert_eq!(e.kind(), std::io::ErrorKind::UnexpectedEof, "{e}");
    }
    parse_response(&raw)
}

fn ping_request(host: &str) -> Vec<u8> {
    format!("GET /ping HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").into_bytes()
}

/// Runs `sql` as the user of `url`, credentials in the `X-ClickHouse-*` headers.
fn query(url: &str, sql: &str) -> Response {
    let s = server(url);
    let request = format!(
        "POST /?database={} HTTP/1.1\r\nHost: {}:{}\r\nX-ClickHouse-User: {}\r\n\
         X-ClickHouse-Key: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sql}",
        s.database,
        s.host,
        s.port,
        s.user,
        s.password,
        sql.len(),
    );
    exchange(&mut tcp(&s.host, s.port), request.as_bytes())
}

#[test]
fn stack_answers_ping() {
    for url in clickhouse_urls() {
        let s = server(&url);
        let response = exchange(&mut tcp(&s.host, s.port), &ping_request(&s.host));
        assert_eq!(response.status, 200, "{url}");
        assert_eq!(response.body, "Ok.\n", "{url}");
        // The read/write user of the URL reaches its database.
        let db = query(&url, "SELECT currentDatabase()");
        assert_eq!(
            (db.status, db.body.as_str()),
            (200, "tablemax_test\n"),
            "{url}"
        );
    }
}

#[test]
fn reader_is_readonly_one() {
    let reader = clickhouse_reader_url();
    let level = query(&reader, "SELECT getSetting('readonly')");
    assert_eq!((level.status, level.body.as_str()), (200, "1\n"));
    // What `readonly = 1` means for the driver: this user cannot even change a setting.
    let setting = query(&reader, "SELECT 1 SETTINGS max_threads = 1");
    assert_ne!(setting.status, 200, "{}", setting.body);
    assert!(setting.body.contains("READONLY"), "{}", setting.body);
    // It reads tablemax_test and writes nothing there.
    let tables = query(
        &reader,
        "SELECT count() >= 0 FROM system.tables WHERE database = 'tablemax_test'",
    );
    assert_eq!((tables.status, tables.body.as_str()), (200, "1\n"));
    let write = query(
        &reader,
        "CREATE TABLE tablemax_test.reader_must_not_write (id UInt8) ENGINE = Memory",
    );
    assert_ne!(write.status, 200, "{}", write.body);
    // The user of the main URL is not restricted.
    let owner = query(&clickhouse_urls()[0], "SELECT getSetting('readonly')");
    assert_eq!((owner.status, owner.body.as_str()), (200, "0\n"));
}

/// A blocking TLS handshake with the HTTPS port, then `GET /ping` inside it. `ca` is a file
/// of the test TLS material; `name` is the host name the certificate must carry.
fn https_ping(ca: &str, name: &'static str) -> std::io::Result<Response> {
    install_crypto_provider();
    let config = rustls_client_config(&ssl(SslMode::VerifyFull, Some(ca)))
        .unwrap()
        .expect("a TLS configuration for verify-full");
    let server_name = ServerName::try_from(name).unwrap();
    let mut tls = rustls::ClientConnection::new(config, server_name).unwrap();
    let host = server(&clickhouse_urls()[0]).host;
    let mut stream = tcp(&host, clickhouse_tls_port());
    while tls.is_handshaking() {
        tls.complete_io(&mut stream)?;
    }
    let mut channel = rustls::Stream::new(&mut tls, &mut stream);
    Ok(exchange(&mut channel, &ping_request(name)))
}

#[test]
fn https_port_presents_the_test_certificate() {
    // Signed by the test CA, for `localhost` (the host port) and for `clickhouse25` (the
    // name the test sshd reaches it by).
    for name in ["localhost", "clickhouse25"] {
        let response = https_ping("ca.pem", name).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(response.status, 200, "{name}");
        assert_eq!(response.body, "Ok.\n", "{name}");
    }
    // Not for another name, and not signed by an unrelated CA.
    let other_name = https_ping("ca.pem", "clickhouse.invalid");
    assert!(
        other_name.is_err(),
        "the certificate must not match any name"
    );
    let other_ca = https_ping("foreign-ca.pem", "localhost");
    assert!(
        other_ca.is_err(),
        "the certificate must come from the test CA"
    );
}
