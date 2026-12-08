//! The ClickHouse test stack itself (`docker-compose.test.yml`, service `clickhouse25`): the
//! HTTP port answers, the user `reader` is read-only and sees `tablemax_test` only, and the
//! HTTPS port presents the test certificate. HTTP/1.1 is written by hand on a `TcpStream`: the driver's own transport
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

/// The body of a statement that must succeed.
fn ok(url: &str, sql: &str) -> String {
    let response = query(url, sql);
    assert_eq!(response.status, 200, "{sql}: {}", response.body);
    response.body
}

/// ClickHouse error codes, as the body of a refused statement names them.
const READONLY: (u16, &str) = (164, "READONLY");
const ACCESS_DENIED: (u16, &str) = (497, "ACCESS_DENIED");

/// `sql` must be refused with this error and no other.
fn refused(url: &str, sql: &str, (code, name): (u16, &str)) {
    let response = query(url, sql);
    assert_ne!(response.status, 200, "{sql}: {}", response.body);
    assert!(
        response.body.starts_with(&format!("Code: {code}. "))
            && response.body.contains(&format!("({name})")),
        "{sql}: expected {name} ({code}), got {}",
        response.body
    );
}

/// Statements the owner runs when the test ends, passed or not.
struct Cleanup {
    owner: String,
    statements: Vec<String>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        for sql in &self.statements {
            let response = query(&self.owner, sql);
            if response.status != 200 && !std::thread::panicking() {
                panic!("{sql}: {}", response.body);
            }
        }
    }
}

#[test]
fn reader_is_readonly_one() {
    let reader = clickhouse_reader_url();
    assert_eq!(ok(&reader, "SELECT getSetting('readonly')"), "1\n");
    // What `readonly = 1` means for the driver: this user cannot change any setting, in a
    // statement or for the session.
    refused(&reader, "SELECT 1 SETTINGS max_threads = 1", READONLY);
    refused(&reader, "SET max_threads = 1", READONLY);
    // The user of the main URL is not restricted.
    let owner = &clickhouse_urls()[0];
    assert_eq!(ok(owner, "SELECT getSetting('readonly')"), "0\n");
}

#[test]
fn reader_reads_tablemax_test_and_nothing_else() {
    let owner = clickhouse_urls().remove(0);
    let reader = clickhouse_reader_url();
    let name = common::unique_schema();
    let table = format!("tablemax_test.{name}");
    let other_db = format!("other_{name}");
    let _cleanup = Cleanup {
        owner: owner.clone(),
        statements: vec![
            format!("DROP TABLE IF EXISTS {table}"),
            format!("DROP DATABASE IF EXISTS {other_db}"),
        ],
    };
    ok(
        &owner,
        &format!("CREATE TABLE {table} (id UInt64) ENGINE = MergeTree ORDER BY id"),
    );
    ok(
        &owner,
        &format!("INSERT INTO {table} VALUES (1), (2), (39)"),
    );
    ok(&owner, &format!("CREATE DATABASE {other_db}"));
    ok(
        &owner,
        &format!("CREATE TABLE {other_db}.secret (id UInt64) ENGINE = MergeTree ORDER BY id"),
    );
    let rows = format!("SELECT count(), sum(id) FROM {table}");

    // It reads the rows and the catalog of tablemax_test.
    assert_eq!(ok(&reader, &rows), "3\t42\n");
    let listed = format!(
        "SELECT name FROM system.tables WHERE database = 'tablemax_test' AND name = '{name}'"
    );
    assert_eq!(ok(&reader, &listed), format!("{name}\n"));

    // Another database: not readable, and absent from its catalog.
    refused(
        &reader,
        &format!("SELECT count() FROM {other_db}.secret"),
        ACCESS_DENIED,
    );
    assert_eq!(
        ok(&reader, "SELECT name FROM system.databases ORDER BY name"),
        "tablemax_test\n"
    );
    let hidden = format!("SELECT count() FROM system.tables WHERE database = '{other_db}'");
    assert_eq!(ok(&reader, &hidden), "0\n");
    assert_eq!(ok(&owner, &hidden), "1\n");

    // System tables about the server and the other users: not readable.
    for system_table in ["processes", "query_log", "users"] {
        refused(
            &reader,
            &format!("SELECT count() FROM system.{system_table}"),
            ACCESS_DENIED,
        );
    }

    // No write: the missing grant is reported (ACCESS_DENIED) before the read-only profile
    // is (READONLY).
    for write in [
        format!("INSERT INTO {table} VALUES (4)"),
        format!("ALTER TABLE {table} DELETE WHERE 1"),
        format!("TRUNCATE TABLE {table}"),
        format!("DROP TABLE {table}"),
        format!("CREATE TABLE tablemax_test.{name}_by_reader (id UInt8) ENGINE = Memory"),
    ] {
        refused(&reader, &write, ACCESS_DENIED);
    }
    assert_eq!(ok(&owner, &rows), "3\t42\n");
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
