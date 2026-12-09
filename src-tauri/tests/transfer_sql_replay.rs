//! The SQL files of the export (`transfer::formats::InsertWriter`) replayed on real MySQL
//! and MariaDB servers the way a client sends a file: the whole text in one query, on a
//! stock session and on one that runs `NO_BACKSLASH_ESCAPES`. The data must come back
//! byte for byte and nothing of it may run as SQL. A complete file gives the session its
//! sql_mode back (`MYSQL_FOOTER`); one replayed in part stays inside its literals.
//! Requires the test databases: `eval "$(bash scripts/test-dbs.sh env)"`.

mod common;

use common::{mysql_urls, params_from_url, unique_schema};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, DriverError, Error as MyError, Opts, OptsBuilder, SslOpts};
use tablemax_lib::driver::mysql::connect_mysql;
use tablemax_lib::driver::sql::quote_literal;
use tablemax_lib::driver::{ConnectParams, Dialect, DriverKind, ObjectRef};
use tablemax_lib::transfer::formats::{InsertWriter, MYSQL_FOOTER, MYSQL_HEADER};
use tablemax_lib::value::CellValue;

/// Drops the test database on drop, even when an assertion fails.
struct DropDb {
    params: ConnectParams,
    name: String,
}

impl Drop for DropDb {
    fn drop(&mut self) {
        let params = self.params.clone();
        let sql = format!("DROP DATABASE IF EXISTS `{}`", self.name);
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                if let Ok(s) = connect_mysql(&params).await {
                    let _ = s.execute(&sql).await;
                    let _ = s.close().await;
                }
            });
        })
        .join();
    }
}

/// A fresh database on the server of `url`, dropped with the guard.
async fn fresh_database(url: &str) -> DropDb {
    let params = params_from_url(url, DriverKind::MySql);
    let name = unique_schema();
    let s = connect_mysql(&params).await.unwrap();
    s.execute(&format!("CREATE DATABASE `{name}` CHARACTER SET utf8mb4"))
        .await
        .unwrap();
    s.close().await.unwrap();
    DropDb { params, name }
}

/// A plain client connection to `db`: not the app's driver, which refuses a query that
/// holds several statements. TLS when the server offers it, as the app's `Prefer`.
async fn client(db: &DropDb) -> Conn {
    let p = &db.params;
    let opts = |ssl: Option<SslOpts>| -> Opts {
        OptsBuilder::default()
            .ip_or_hostname(p.host.clone())
            .tcp_port(p.port)
            .user(Some(p.user.clone()))
            .pass(p.password.clone())
            .db_name(Some(db.name.clone()))
            .prefer_socket(false)
            .ssl_opts(ssl)
            .into()
    };
    let tls = SslOpts::default().with_danger_accept_invalid_certs(true);
    match Conn::new(opts(Some(tls))).await {
        Ok(conn) => conn,
        Err(MyError::Driver(DriverError::NoClientSslFlagFromServer)) => {
            Conn::new(opts(None)).await.unwrap()
        }
        Err(e) => panic!("{}:{}: {e}", p.host, p.port),
    }
}

const TABLE: &str = "items";
const CANARY: &str = "canary";

/// The texts of the rows: what a stock server or a `NO_BACKSLASH_ESCAPES` one could read
/// as the end of a literal, as an escape, or as the end of the statement.
fn texts() -> Vec<String> {
    [
        r"\'; DROP TABLE canary; -- ",
        r"\'); DROP TABLE canary; -- ",
        r"'); DROP TABLE canary; -- ",
        r"\",
        r"\\",
        r"a\b",
        r"ends with \",
        r"C:\new\table\0",
        r"like %_\%\_",
        "it's",
        "''",
        "\"double\" and `tick`",
        "\0",
        "a\0b",
        "\0'); DROP TABLE canary; -- \0",
        "line\nbreak\r\n\ttab",
        "\u{1a} and \u{8}",
        "é漢😀",
        "",
    ]
    .map(String::from)
    .to_vec()
}

fn upper_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// The bytes of row `id`'s binary column: a backslash, a quote and a NUL among them.
fn blob(id: usize) -> Vec<u8> {
    vec![0x5c, 0x27, 0x00, id as u8, 0xff]
}

/// The exported file of the rows: (id, binary, text), the text last, so that a text that
/// leaves its literal is followed by nothing but the end of the statement. Without its
/// footer, as the writer gives it to an export before the footer.
fn exported(rows_per_statement: u32) -> String {
    exported_in_parts(rows_per_statement).0
}

/// [`exported`], the length of the file after each row, and its footer.
fn exported_in_parts(rows_per_statement: u32) -> (String, Vec<usize>, &'static str) {
    let table = ObjectRef {
        schema: None,
        name: TABLE.into(),
    };
    let names: Vec<String> = ["id", "b", "v"].map(String::from).to_vec();
    let mut writer = InsertWriter::new(Dialect::MySql, &table, &names, rows_per_statement).unwrap();
    let mut file = writer.prelude(false, None);
    let mut after = Vec::new();
    for (id, text) in texts().into_iter().enumerate() {
        let bytes = blob(id);
        let row = [
            CellValue::Int(id as i64),
            CellValue::Bytes {
                len: bytes.len() as u64,
                hex_preview: upper_hex(&bytes).to_lowercase(),
            },
            CellValue::Text(text),
        ];
        writer.write_row(&mut file, &row).unwrap();
        after.push(file.len());
    }
    writer.write_end(&mut file);
    (file, after, writer.footer())
}

/// Empty tables for one replay.
async fn reset(conn: &mut Conn) {
    for sql in [
        format!("DROP TABLE IF EXISTS `{TABLE}`"),
        format!("DROP TABLE IF EXISTS `{CANARY}`"),
        format!("CREATE TABLE `{TABLE}` (id INT PRIMARY KEY, b BLOB, v TEXT)"),
        format!("CREATE TABLE `{CANARY}` (x INT)"),
    ] {
        conn.query_drop(sql).await.unwrap();
    }
}

async fn canary_is_alive(conn: &mut Conn) -> bool {
    let n: Option<i64> = conn
        .query_first(format!(
            "SELECT COUNT(*) FROM information_schema.tables \
             WHERE table_schema = DATABASE() AND table_name = '{CANARY}'"
        ))
        .await
        .unwrap();
    n == Some(1)
}

/// (id, hex of the binary column, hex of the text) of every row, by id.
async fn stored(conn: &mut Conn) -> Vec<(i64, String, String)> {
    conn.query(format!(
        "SELECT id, HEX(b), HEX(v) FROM `{TABLE}` ORDER BY id"
    ))
    .await
    .unwrap()
}

fn expected() -> Vec<(i64, String, String)> {
    texts()
        .iter()
        .enumerate()
        .map(|(id, t)| (id as i64, upper_hex(&blob(id)), upper_hex(t.as_bytes())))
        .collect()
}

async fn sql_mode(conn: &mut Conn) -> String {
    let mode: Option<String> = conn.query_first("SELECT @@SESSION.sql_mode").await.unwrap();
    mode.unwrap_or_default()
}

/// The user variable the header keeps the session's sql_mode in.
async fn saved_mode(conn: &mut Conn) -> Option<String> {
    let saved: Option<Option<String>> = conn
        .query_first("SELECT @__tablemax_sql_mode")
        .await
        .unwrap();
    saved.flatten()
}

async fn no_backslash_escapes(conn: &mut Conn) -> bool {
    let mode: Option<String> = conn.query_first("SELECT @@SESSION.sql_mode").await.unwrap();
    mode.unwrap_or_default()
        .split(',')
        .any(|m| m == "NO_BACKSLASH_ESCAPES")
}

/// Sends `file` as one query, as a client replaying a file does. A statement the server
/// refuses ends the replay there; the checks made afterwards on the tables tell.
async fn replay(conn: &mut Conn, file: &str) {
    let _ = conn.query_drop(file).await;
}

#[tokio::test]
async fn mysql_file_replays_exactly_in_both_backslash_modes() {
    for url in mysql_urls() {
        let db = fresh_database(&url).await;
        for strict_backslashes in [false, true] {
            for rows_per_statement in [1, 4] {
                let what = format!(
                    "{url}, NO_BACKSLASH_ESCAPES {strict_backslashes}, {rows_per_statement} rows per INSERT"
                );
                // A new session each time: the header changes the session it runs in.
                let mut conn = client(&db).await;
                reset(&mut conn).await;
                if strict_backslashes {
                    conn.query_drop(
                        "SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',NO_BACKSLASH_ESCAPES')",
                    )
                    .await
                    .unwrap();
                }
                assert_eq!(
                    no_backslash_escapes(&mut conn).await,
                    strict_backslashes,
                    "{what}: the session before the replay"
                );
                let modes_before: Option<String> =
                    conn.query_first("SELECT @@SESSION.sql_mode").await.unwrap();

                let file = exported(rows_per_statement);
                assert!(file.starts_with(MYSQL_HEADER), "{what}");
                assert!(!file.contains('\0'), "{what}: a raw NUL");
                replay(&mut conn, &file).await;

                assert!(canary_is_alive(&mut conn).await, "{what}: canary dropped");
                assert_eq!(stored(&mut conn).await, expected(), "{what}");
                // The header took that one mode out of the session and left the others.
                assert!(!no_backslash_escapes(&mut conn).await, "{what}");
                let modes_after: Option<String> =
                    conn.query_first("SELECT @@SESSION.sql_mode").await.unwrap();
                let without = |modes: Option<String>| -> Vec<String> {
                    modes
                        .unwrap_or_default()
                        .split(',')
                        .filter(|m| !m.is_empty() && *m != "NO_BACKSLASH_ESCAPES")
                        .map(String::from)
                        .collect()
                };
                assert_eq!(without(modes_after), without(modes_before), "{what}");
                conn.disconnect().await.unwrap();
            }
        }
    }
}

#[tokio::test]
async fn mysql_file_without_its_header_stays_inside_its_literals() {
    // Someone replays the INSERT lines alone on a NO_BACKSLASH_ESCAPES session: the
    // doubled backslashes come back doubled (the header is what makes the replay exact),
    // but every row arrives, no text leaves its literal and the canary lives.
    for url in mysql_urls() {
        let db = fresh_database(&url).await;
        let mut conn = client(&db).await;
        reset(&mut conn).await;
        conn.query_drop(
            "SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',NO_BACKSLASH_ESCAPES')",
        )
        .await
        .unwrap();
        let file = exported(1);
        let statements = file.strip_prefix(MYSQL_HEADER).unwrap();
        replay(&mut conn, statements).await;

        assert!(canary_is_alive(&mut conn).await, "{url}: canary dropped");
        let got = stored(&mut conn).await;
        let want = expected();
        assert_eq!(got.len(), want.len(), "{url}: every row arrived");
        for (got, (want, text)) in got.iter().zip(want.iter().zip(texts())) {
            assert_eq!((got.0, &got.1), (want.0, &want.1), "{url}: id and bytes");
            if !text.contains(['\\', '\0']) {
                assert_eq!(got.2, want.2, "{url}: {text:?}");
            }
        }
        conn.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn a_single_backslash_literal_runs_data_as_sql_on_a_stock_server() {
    // Why the file never writes `\` single, whatever the mode of the session the rows
    // were read from: the literal that is right under NO_BACKSLASH_ESCAPES ends early on
    // a stock server, and the rest of the value runs. This is the check the two tests
    // above rely on: it does see a dropped canary.
    for url in mysql_urls() {
        let db = fresh_database(&url).await;
        let mut conn = client(&db).await;
        reset(&mut conn).await;
        assert!(
            !no_backslash_escapes(&mut conn).await,
            "{url}: a stock session"
        );
        let value = format!(r"\'); DROP TABLE {CANARY}; -- ");
        let single = quote_literal(Dialect::MySql, &value, false);
        let file = format!("INSERT INTO `{TABLE}` (id, b, v) VALUES (0, NULL, {single});\n");
        replay(&mut conn, &file).await;
        assert!(
            !canary_is_alive(&mut conn).await,
            "{url}: the canary survived"
        );
        conn.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn mysql_footer_gives_the_session_its_sql_mode_back() {
    for url in mysql_urls() {
        let db = fresh_database(&url).await;
        for strict_backslashes in [false, true] {
            for rows_per_statement in [1, 4] {
                let what = format!(
                    "{url}, NO_BACKSLASH_ESCAPES {strict_backslashes}, {rows_per_statement} rows per INSERT"
                );
                let mut conn = client(&db).await;
                reset(&mut conn).await;
                if strict_backslashes {
                    conn.query_drop(
                        "SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',NO_BACKSLASH_ESCAPES')",
                    )
                    .await
                    .unwrap();
                    conn.query_drop("SET time_zone = '+02:00'").await.unwrap();
                }
                let before = sql_mode(&mut conn).await;
                let zone_before: Option<String> =
                    conn.query_first("SELECT @@SESSION.time_zone").await.unwrap();
                let (file, _, footer) = exported_in_parts(rows_per_statement);
                assert_eq!(footer, MYSQL_FOOTER, "{what}");
                assert!(!footer.contains('\\') && !footer.contains('\0'), "{what}");
                replay(&mut conn, &format!("{file}{footer}")).await;

                assert!(canary_is_alive(&mut conn).await, "{what}: canary dropped");
                assert_eq!(stored(&mut conn).await, expected(), "{what}");
                // The very mode and time zone the session had, and no variable left behind.
                assert_eq!(sql_mode(&mut conn).await, before, "{what}");
                let zone_after: Option<String> =
                    conn.query_first("SELECT @@SESSION.time_zone").await.unwrap();
                assert_eq!(zone_after, zone_before, "{what}");
                assert_eq!(saved_mode(&mut conn).await, None, "{what}");
                conn.disconnect().await.unwrap();
            }
        }
    }
}

#[tokio::test]
async fn a_partial_mysql_replay_stays_inside_its_literals() {
    // A replay that stops half way (an error, a cancel, a client that gives up) never
    // reaches the footer: the session keeps the header's mode, in which every literal of
    // the file is exact, and nothing of the data runs. The footer replayed later, or
    // alone, never makes things worse.
    for url in mysql_urls() {
        let db = fresh_database(&url).await;
        let (file, after, footer) = exported_in_parts(1);
        let half = after.len() / 2;

        let mut conn = client(&db).await;
        reset(&mut conn).await;
        conn.query_drop(
            "SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',NO_BACKSLASH_ESCAPES')",
        )
        .await
        .unwrap();
        let before = sql_mode(&mut conn).await;
        replay(&mut conn, &file[..after[half - 1]]).await;
        assert!(canary_is_alive(&mut conn).await, "{url}: canary dropped");
        assert_eq!(stored(&mut conn).await, expected()[..half].to_vec(), "{url}");
        assert!(!no_backslash_escapes(&mut conn).await, "{url}: the header's mode");
        assert_eq!(saved_mode(&mut conn).await, Some(before.clone()), "{url}");
        // The rest of the file, its footer included, in the same session: every row,
        // exact, and the session's own mode back.
        replay(&mut conn, &format!("{}{footer}", &file[after[half - 1]..])).await;
        assert!(canary_is_alive(&mut conn).await, "{url}: canary dropped");
        assert_eq!(stored(&mut conn).await, expected(), "{url}");
        assert_eq!(sql_mode(&mut conn).await, before, "{url}");
        conn.disconnect().await.unwrap();

        // The footer alone (no header ran in this session): no error, no change.
        let mut conn = client(&db).await;
        conn.query_drop(
            "SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',NO_BACKSLASH_ESCAPES')",
        )
        .await
        .unwrap();
        let before = sql_mode(&mut conn).await;
        conn.query_drop(footer)
            .await
            .unwrap_or_else(|e| panic!("{url}: the footer alone failed: {e}"));
        assert_eq!(sql_mode(&mut conn).await, before, "{url}");
        conn.disconnect().await.unwrap();
    }
}
