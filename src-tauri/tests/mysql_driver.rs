mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{mysql_urls, params_from_url, ssl, tls_file, unique_schema};
use mysql_async::prelude::Queryable;
use tablemax_lib::driver::catalog::{CatalogColumn, CatalogTable, RoutineKind};
use tablemax_lib::driver::mysql::{ReadParam, connect_mysql, integer_type, one_database_reads};
use tablemax_lib::driver::query::{
    Filter, FilterCombine, FilterOp, SqlParam, Statement, build_filtered_count, build_page,
    read_count,
};
use tablemax_lib::driver::tls::{CERT_UNTRUSTED, CERT_WRONG_HOST, SslConfig, SslMode};
use tablemax_lib::driver::{
    ConnectParams, DbObject, DriverKind, ObjectKind, ObjectRef, PageRequest, ResultSet, RowCount,
    Session, SortDir, StatementOutcome,
};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::value::{CellValue, MAX_RESULT_ROWS, MAX_RESULT_SETS, TEXT_PREVIEW_CHARS};

/// One page the way the manager builds it: metadata, `build_page`, `query`.
async fn page(s: &dyn Session, req: PageRequest) -> ResultSet {
    let info = s.table_info(&req.object).await.unwrap();
    let stmt = build_page(s.dialect(), &info, &req).unwrap();
    s.query(&stmt).await.unwrap()
}

/// URL order from `scripts/test-dbs.sh env`: MySQL 8 first, MariaDB 11 second.
fn kind_for(index: usize) -> DriverKind {
    if index == 0 {
        DriverKind::MySql
    } else {
        DriverKind::MariaDb
    }
}

fn targets() -> Vec<(String, DriverKind)> {
    mysql_urls()
        .into_iter()
        .enumerate()
        .map(|(i, u)| (u, kind_for(i)))
        .collect()
}

/// Creates a unique database and drops it on drop, even when an assertion fails.
struct TestDb {
    params: ConnectParams,
    name: String,
}

impl Drop for TestDb {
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

async fn open(url: &str, kind: DriverKind) -> (Arc<dyn Session>, TestDb) {
    let params = params_from_url(url, kind);
    let s = connect_mysql(&params).await.unwrap();
    let name = unique_schema();
    s.execute(&format!("CREATE DATABASE `{name}`"))
        .await
        .unwrap();
    (s, TestDb { params, name })
}

fn only(rs: &ResultSet) -> Vec<CellValue> {
    assert_eq!(rs.rows.len(), 1);
    rs.rows[0].clone()
}

#[tokio::test]
async fn mysql_server_version_identifies_flavor() {
    for (i, (url, kind)) in targets().into_iter().enumerate() {
        let (s, _g) = open(&url, kind).await;
        let v = s.server_version();
        assert_eq!(v.contains("MariaDB"), i == 1, "{v}");
        assert_eq!(s.dialect(), tablemax_lib::driver::Dialect::MySql);
    }
}

#[tokio::test]
async fn mysql_dispatch_routes_both_kinds() {
    for (url, kind) in targets() {
        let s = tablemax_lib::driver::connect(&params_from_url(&url, kind))
            .await
            .unwrap();
        let s = s.sql().unwrap();
        assert!(s.execute("select 1").await.is_ok());
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn mysql_maps_types_exactly() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!(
            "create table `{n}`.t (u bigint unsigned, i bigint, d decimal(38,10), j json, \
             b blob, s varchar(20), nul varchar(20), dt datetime, f double, e enum('a','b'), \
             y year, tm time, bt bit(8), vb varbinary(4), ti tinyint(1), tx text)"
        ))
        .await
        .unwrap();
        s.execute(&format!(
            "insert into `{n}`.t values (18446744073709551615, -9223372036854775807, \
             12345678901234567890.1234567890, '{{\"a\":1}}', 0x00FF, '', NULL, \
             '2026-10-16 12:00:00', 1.5, 'b', 2026, '12:34:56', b'10000001', 0x0102, 1, 'héllo')"
        ))
        .await
        .unwrap();
        let out = s
            .execute(&format!(
                "select u, i, d, j, b, s, nul, dt, f, e, y, tm, bt, vb, ti, tx from `{n}`.t"
            ))
            .await
            .unwrap();
        let rs = out.result.unwrap();
        let row = only(&rs);
        assert_eq!(row[0], CellValue::BigInt("18446744073709551615".into()));
        // Beyond 2^53 an int travels as exact digits (JS numbers would round it).
        assert_eq!(row[1], CellValue::BigInt("-9223372036854775807".into()));
        assert_eq!(
            row[2],
            CellValue::Decimal("12345678901234567890.1234567890".into())
        );
        assert!(
            matches!(row[3], CellValue::Json(_)),
            "{kind:?} {:?}",
            row[3]
        );
        assert_eq!(
            row[4],
            CellValue::Bytes {
                len: 2,
                hex_preview: "00ff".into()
            }
        );
        assert_eq!(row[5], CellValue::Text(String::new()));
        assert_eq!(row[6], CellValue::Null);
        assert_eq!(row[7], CellValue::Temporal("2026-10-16 12:00:00".into()));
        assert_eq!(row[8], CellValue::Float(1.5));
        assert_eq!(row[9], CellValue::Text("b".into()));
        assert_eq!(row[10], CellValue::Temporal("2026".into()));
        assert_eq!(row[11], CellValue::Temporal("12:34:56".into()));
        assert_eq!(
            row[12],
            CellValue::Bytes {
                len: 1,
                hex_preview: "81".into()
            }
        );
        assert_eq!(
            row[13],
            CellValue::Bytes {
                len: 2,
                hex_preview: "0102".into()
            }
        );
        assert_eq!(row[14], CellValue::Int(1));
        assert_eq!(row[15], CellValue::Text("héllo".into()));
        // Small unsigned values stay Int; type names are exposed.
        let small = s.execute("select cast(5 as unsigned)").await.unwrap();
        assert_eq!(only(small.result.as_ref().unwrap())[0], CellValue::Int(5));
        assert!(!rs.columns[0].type_name.is_empty());
    }
}

#[tokio::test]
async fn mysql_non_utf8_text_becomes_bytes() {
    for (url, kind) in targets() {
        let (s, _g) = open(&url, kind).await;
        // latin1 literal converted to binary-charset-free text then forced invalid via CAST AS BINARY
        let out = s
            .execute("select convert(0xff using latin1)")
            .await
            .unwrap();
        let row = only(out.result.as_ref().unwrap());
        // Server converts to the connection charset, so this must be valid text.
        assert!(matches!(row[0], CellValue::Text(_)), "{:?}", row[0]);
        let out = s.execute("select cast(0xff as binary)").await.unwrap();
        assert!(matches!(
            only(out.result.as_ref().unwrap())[0],
            CellValue::Bytes { len: 1, .. }
        ));
    }
}

#[tokio::test]
async fn mysql_execute_reports_rows_affected() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("create table `{n}`.a (id int)"))
            .await
            .unwrap();
        let ins = s
            .execute(&format!("insert into `{n}`.a values (1),(2),(3)"))
            .await
            .unwrap();
        assert!(ins.result.is_none());
        assert_eq!(ins.rows_affected, Some(3));
        let err = s.execute("selec 1").await.err().unwrap();
        assert_eq!(err.kind, ErrorKind::Query);
    }
}

#[tokio::test]
async fn mysql_lists_databases_and_objects() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("create table `{n}`.t (id int primary key)"))
            .await
            .unwrap();
        s.execute(&format!("create view `{n}`.v as select * from `{n}`.t"))
            .await
            .unwrap();
        let schemas = s.list_schemas().await.unwrap();
        assert!(schemas.contains(n));
        for hidden in ["mysql", "information_schema", "performance_schema", "sys"] {
            assert!(!schemas.iter().any(|x| x == hidden), "{hidden}");
        }
        let mut sorted = schemas.clone();
        sorted.sort();
        assert_eq!(schemas, sorted);
        let want = vec![
            DbObject {
                schema: Some(n.clone()),
                name: "t".into(),
                kind: ObjectKind::Table,
            },
            DbObject {
                schema: Some(n.clone()),
                name: "v".into(),
                kind: ObjectKind::View,
            },
        ];
        assert_eq!(s.list_objects(Some(n)).await.unwrap(), want);
        // None = current database.
        s.execute(&format!("use `{n}`")).await.unwrap();
        assert_eq!(s.list_objects(None).await.unwrap(), want);
    }
}

/// #545: a MariaDB system-versioned table (`TABLE_TYPE = 'SYSTEM VERSIONED'`) is a table
/// in the object list, `table_info` and the completion catalog; a sequence
/// (`TABLE_TYPE = 'SEQUENCE'`) stays out of all three. MySQL has neither: its list is
/// unchanged.
#[tokio::test]
async fn mysql_system_versioned_table_is_a_table_and_a_sequence_is_not() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("USE {}", quoted(n))).await.unwrap();
        s.execute("CREATE TABLE plain (id INT PRIMARY KEY)")
            .await
            .unwrap();
        s.execute("CREATE VIEW v AS SELECT id FROM plain")
            .await
            .unwrap();
        let mariadb = kind == DriverKind::MariaDb;
        if mariadb {
            s.execute("CREATE TABLE hist (id INT PRIMARY KEY, h INT) WITH SYSTEM VERSIONING")
                .await
                .unwrap();
            s.execute("CREATE SEQUENCE seq").await.unwrap();
        }
        let obj = |name: &str, kind| DbObject {
            schema: Some(n.clone()),
            name: name.into(),
            kind,
        };
        let mut want = vec![obj("plain", ObjectKind::Table), obj("v", ObjectKind::View)];
        if mariadb {
            want.insert(0, obj("hist", ObjectKind::Table));
        }
        assert_eq!(s.list_objects(Some(n)).await.unwrap(), want, "{kind:?}");

        let catalog = s.catalog(Some(n)).await.unwrap();
        let listed: Vec<(&str, ObjectKind)> = catalog
            .tables
            .iter()
            .map(|t| (t.name.as_str(), t.kind))
            .collect();
        let want_listed: Vec<(&str, ObjectKind)> =
            want.iter().map(|o| (o.name.as_str(), o.kind)).collect();
        assert_eq!(listed, want_listed, "{kind:?}");

        if mariadb {
            let at = |name: &str| ObjectRef {
                schema: Some(n.clone()),
                name: name.into(),
            };
            let info = s.table_info(&at("hist")).await.unwrap();
            assert_eq!(info.kind, ObjectKind::Table);
            let cols: Vec<&str> = info.columns.iter().map(|c| c.name.as_str()).collect();
            assert_eq!(cols, ["id", "h"]);
            let e = s.table_info(&at("seq")).await.err().unwrap();
            assert_eq!(e.kind, ErrorKind::NotFound);
        }
    }
}

#[tokio::test]
async fn mysql_list_objects_without_database_is_invalid() {
    for (url, kind) in targets() {
        let mut params = params_from_url(&url, kind);
        params.database = None;
        let s = connect_mysql(&params).await.unwrap();
        let e = s.list_objects(None).await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::Invalid);
    }
}

#[tokio::test]
async fn mysql_reserved_word_table() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("create table `{n}`.`order` (id int)"))
            .await
            .unwrap();
        s.execute(&format!("insert into `{n}`.`order` values (1),(2),(3)"))
            .await
            .unwrap();
        let rs = page(
            &*s,
            PageRequest {
                object: ObjectRef {
                    schema: Some(n.clone()),
                    name: "order".into(),
                },
                limit: 2,
                offset: 0,
                sort: Some(("id".into(), SortDir::Desc)),
                filters: vec![],
                combine: FilterCombine::And,
            },
        )
        .await;
        let ids: Vec<_> = rs.rows.iter().map(|r| r[0].clone()).collect();
        assert_eq!(ids, vec![CellValue::Int(3), CellValue::Int(2)]);
    }
}

#[tokio::test]
async fn mysql_count_rows_exact_and_estimate() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("create table `{n}`.n (id int) engine=InnoDB"))
            .await
            .unwrap();
        let values: Vec<String> = (1..=25).map(|i| format!("({i})")).collect();
        s.execute(&format!("insert into `{n}`.n values {}", values.join(",")))
            .await
            .unwrap();
        s.execute(&format!("create view `{n}`.vn as select * from `{n}`.n"))
            .await
            .unwrap();
        let obj = ObjectRef {
            schema: Some(n.clone()),
            name: "n".into(),
        };
        assert_eq!(
            s.count_rows(&obj, 500_000).await.unwrap(),
            RowCount::Exact(25)
        );
        s.execute(&format!("analyze table `{n}`.n")).await.unwrap();
        // Above the threshold the cached estimate is returned (InnoDB: approximate).
        match s.count_rows(&obj, 5).await.unwrap() {
            RowCount::Estimate(e) => assert!(e > 5, "{e}"),
            other => panic!("expected estimate, got {other:?}"),
        }
        // Views have NULL TABLE_ROWS: exact.
        let view = ObjectRef {
            schema: Some(n.clone()),
            name: "vn".into(),
        };
        assert_eq!(s.count_rows(&view, 5).await.unwrap(), RowCount::Exact(25));
        // Missing table is a query error, not a panic.
        let missing = ObjectRef {
            schema: Some(n.clone()),
            name: "nope".into(),
        };
        assert_eq!(
            s.count_rows(&missing, 5).await.err().unwrap().kind,
            ErrorKind::Query
        );
    }
}

#[tokio::test]
async fn mysql_wrong_password_is_auth_error() {
    for (url, kind) in targets() {
        let mut params = params_from_url(&url, kind);
        params.password = Some("definitely-wrong".into());
        let err = connect_mysql(&params).await.err().expect("must fail");
        assert_eq!(err.kind, ErrorKind::Auth, "{}", err.message);
        assert!(!err.message.contains("definitely-wrong"));
    }
}

#[tokio::test]
async fn mysql_unknown_database_is_not_found() {
    for (url, kind) in targets() {
        let mut params = params_from_url(&url, kind);
        params.database = Some("does_not_exist_zz".into());
        let err = connect_mysql(&params).await.err().expect("must fail");
        assert_eq!(err.kind, ErrorKind::NotFound, "{}", err.message);
    }
}

/// #714: a server refusal met while connecting is a `Connection` error, not a `Query`: a
/// user over its `MAX_USER_CONNECTIONS` (1203 on MySQL, 1226 on MariaDB), and an account
/// with no right on the database it connects to (1044). Only the throwaway account is
/// limited: the global `max_connections` is shared with every other test, so 1040 is
/// covered by the unit tests and the fake server (`mysql_auth_plugins.rs`).
#[tokio::test]
async fn mysql_refusals_while_connecting_are_connection_errors() {
    for (url, kind) in targets() {
        let root = connect_mysql(&params_from_url(&url, kind)).await.unwrap();
        let user = TestUser {
            root: params_from_url(&url, kind),
            name: format!("l_{}", &unique_schema()[2..14]),
        };
        root.execute(&format!(
            "CREATE USER '{}'@'%' IDENTIFIED BY 'limit-pass-1' WITH MAX_USER_CONNECTIONS 1",
            user.name
        ))
        .await
        .unwrap();
        let mut p = params_from_url(&url, kind);
        let database = p.database.clone();
        p.user = user.name.clone();
        p.password = Some("limit-pass-1".into());
        p.database = None;
        let first = connect_mysql(&p).await.unwrap();
        let second = connect_mysql(&p).await.err().expect("over the limit");
        assert_eq!(second.kind, ErrorKind::Connection, "{}", second.message);
        assert!(
            matches!(second.code, Some(1203 | 1226)),
            "{:?} {}",
            second.code,
            second.message
        );
        first.close().await.unwrap();
        // The same account, no longer over its limit, has no right on the test database.
        p.database = database;
        let denied = connect_mysql(&p).await.err().expect("no grant");
        assert_eq!(denied.kind, ErrorKind::Connection, "{}", denied.message);
        assert_eq!(denied.code, Some(1044), "{}", denied.message);
        // Its password is right: a wrong one is still an authentication error.
        p.password = Some("definitely-wrong".into());
        let wrong = connect_mysql(&p).await.err().expect("wrong password");
        assert_eq!(wrong.kind, ErrorKind::Auth, "{}", wrong.message);
        root.close().await.unwrap();
    }
}

#[tokio::test]
async fn mysql_unreachable_host_is_connection_error() {
    let (url, kind) = targets().remove(0);
    let mut params = params_from_url(&url, kind);
    params.port = 1;
    let err = connect_mysql(&params).await.err().expect("must fail");
    assert_eq!(err.kind, ErrorKind::Connection, "{}", err.message);
}

/// Runs `select sleep(30)` and cancels it: must end as `Cancelled` within 4 s, and the
/// session must stay usable.
async fn assert_sleep_is_cancelled(s: &Arc<dyn Session>) {
    let canceller = s.canceller();
    let start = std::time::Instant::now();
    let s2 = s.clone();
    let task = tokio::spawn(async move { s2.execute("select sleep(30)").await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let res = tokio::time::timeout(Duration::from_secs(3), async {
        let mut task = task;
        loop {
            canceller.cancel().await.unwrap();
            tokio::select! {
                r = &mut task => break r.unwrap(),
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
    })
    .await
    .expect("cancel timed out");
    // MySQL reports sleep() interruption as a successful row (1) in some versions.
    assert_eq!(res.err().unwrap().kind, ErrorKind::Cancelled);
    assert!(start.elapsed() < Duration::from_secs(4));
    assert!(s.execute("select 1").await.is_ok());
}

/// The server can send an interrupted `SLEEP()`'s row (MySQL answers it with a normal
/// result, not error 1317) before the `KILL QUERY` reply reaches the canceller: the
/// statement must still report `Cancelled`. Several sessions at once widen that window.
#[tokio::test]
async fn mysql_cancel_reported_even_when_the_result_beats_the_kill_reply() {
    for (url, kind) in targets() {
        let mut rounds = Vec::new();
        for _ in 0..6 {
            let url = url.clone();
            rounds.push(tokio::spawn(async move {
                let (s, _g) = open(&url, kind).await;
                let admin = connect_mysql(&params_from_url(&url, kind)).await.unwrap();
                let id = connection_id(&s).await;
                for round in 0..5 {
                    let canceller = s.canceller();
                    let s2 = s.clone();
                    let task = tokio::spawn(async move { s2.execute("select sleep(30)").await });
                    // A KILL sent before the statement reaches the server is lost.
                    wait_running(&admin, id, "sleep(30)").await;
                    canceller.cancel().await.unwrap();
                    let res = tokio::time::timeout(Duration::from_secs(4), task)
                        .await
                        .expect("cancel timed out")
                        .unwrap();
                    match res {
                        Err(e) => assert_eq!(e.kind, ErrorKind::Cancelled, "{url} round {round}"),
                        Ok(out) => panic!("{url} round {round}: cancelled sleep returned {:?}", out.result),
                    }
                    assert!(s.execute("select 1").await.is_ok());
                }
                admin.close().await.unwrap();
            }));
        }
        for r in rounds {
            r.await.unwrap();
        }
    }
}

#[tokio::test]
async fn mysql_cancel_long_query() {
    for (url, kind) in targets() {
        let (s, _g) = open(&url, kind).await;
        assert_sleep_is_cancelled(&s).await;
    }
}

/// The session's `Ssl_cipher` (empty when the connection is not encrypted).
async fn ssl_cipher(s: &Arc<dyn Session>) -> CellValue {
    let out = s
        .execute("SHOW SESSION STATUS LIKE 'Ssl_cipher'")
        .await
        .unwrap();
    only(out.result.as_ref().unwrap())[1].clone()
}

fn assert_encrypted(cipher: &CellValue) {
    match cipher {
        CellValue::Text(c) => assert!(!c.is_empty(), "connection is not encrypted"),
        other => panic!("Ssl_cipher: {other:?}"),
    }
}

fn my_params(url: &str, kind: DriverKind, host: &str, ssl: SslConfig) -> ConnectParams {
    let mut p = params_from_url(url, kind);
    p.host = host.into();
    p.ssl = ssl;
    p
}

#[tokio::test]
async fn mysql_require_encrypts() {
    for (url, kind) in targets() {
        let p = my_params(&url, kind, "127.0.0.1", ssl(SslMode::Require, None));
        let s = connect_mysql(&p).await.unwrap();
        assert_encrypted(&ssl_cipher(&s).await);
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn mysql_disable_stays_cleartext() {
    for (url, kind) in targets() {
        let p = my_params(&url, kind, "127.0.0.1", ssl(SslMode::Disable, None));
        let s = connect_mysql(&p).await.unwrap();
        assert_eq!(ssl_cipher(&s).await, CellValue::Text(String::new()));
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn mysql_verify_full_ok_on_localhost() {
    for (url, kind) in targets() {
        let p = my_params(
            &url,
            kind,
            "localhost",
            ssl(SslMode::VerifyFull, Some("ca.pem")),
        );
        let s = connect_mysql(&p).await.unwrap();
        assert_encrypted(&ssl_cipher(&s).await);
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn mysql_verify_full_rejects_wrong_name() {
    for (url, kind) in targets() {
        // The test certificate has no IP:127.0.0.1 SAN.
        let p = my_params(
            &url,
            kind,
            "127.0.0.1",
            ssl(SslMode::VerifyFull, Some("ca.pem")),
        );
        let e = connect_mysql(&p).await.err().expect("must fail");
        assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{}", e.message);
        assert_eq!(e.message, CERT_WRONG_HOST);
    }
}

/// Without the stack's CA file, the server's certificate has no trusted issuer (#588).
#[tokio::test]
async fn mysql_verify_full_without_the_ca_file_is_untrusted() {
    for (url, kind) in targets() {
        let p = my_params(&url, kind, "localhost", ssl(SslMode::VerifyFull, None));
        let e = connect_mysql(&p).await.err().expect("must fail");
        assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{kind:?}: {}", e.message);
        assert_eq!(e.message, CERT_UNTRUSTED, "{kind:?}");
    }
}

#[tokio::test]
async fn mysql_verify_full_rejects_foreign_ca() {
    for (url, kind) in targets() {
        let p = my_params(
            &url,
            kind,
            "localhost",
            ssl(SslMode::VerifyFull, Some("foreign-ca.pem")),
        );
        let e = connect_mysql(&p).await.err().expect("must fail");
        assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{}", e.message);
        assert_eq!(e.message, CERT_UNTRUSTED);
    }
}

#[tokio::test]
async fn mysql_verify_ca_is_not_supported() {
    for (url, kind) in targets() {
        let p = my_params(
            &url,
            kind,
            "localhost",
            ssl(SslMode::VerifyCa, Some("ca.pem")),
        );
        let e = connect_mysql(&p).await.err().expect("must fail");
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        assert!(
            e.message.contains("verify-ca is not supported"),
            "{}",
            e.message
        );
    }
}

#[tokio::test]
async fn mysql_client_cert_is_presented() {
    for (url, kind) in targets() {
        let root = connect_mysql(&params_from_url(&url, kind)).await.unwrap();
        let user = format!("x_{}", &unique_schema()[2..14]);
        root.execute(&format!("CREATE USER '{user}'@'%' REQUIRE X509"))
            .await
            .unwrap();
        let mut p = my_params(
            &url,
            kind,
            "localhost",
            ssl(SslMode::VerifyFull, Some("ca.pem")),
        );
        p.user = user.clone();
        p.password = None;
        // The throwaway user has no grants on the test database.
        p.database = None;
        let without = connect_mysql(&p).await.map(|_| ());
        p.ssl.cert_file = Some(tls_file("client.pem"));
        p.ssl.key_file = Some(tls_file("client.key"));
        let with = connect_mysql(&p).await;
        let _ = root
            .execute(&format!("DROP USER IF EXISTS '{user}'@'%'"))
            .await;
        root.close().await.unwrap();
        assert!(
            without.is_err(),
            "REQUIRE X509 user logged in without a cert"
        );
        let s = with.unwrap();
        assert_encrypted(&ssl_cipher(&s).await);
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn mysql_cancel_over_tls() {
    for (url, kind) in targets() {
        let p = my_params(&url, kind, "127.0.0.1", ssl(SslMode::Require, None));
        let s = connect_mysql(&p).await.unwrap();
        assert_encrypted(&ssl_cipher(&s).await);
        assert_sleep_is_cancelled(&s).await;
        s.close().await.unwrap();
    }
}

/// An account created for one test, dropped on drop (even when an assertion fails).
struct TestUser {
    root: ConnectParams,
    name: String,
}

impl Drop for TestUser {
    fn drop(&mut self) {
        let root = self.root.clone();
        let sql = format!("DROP USER IF EXISTS '{}'@'%'", self.name);
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                if let Ok(s) = connect_mysql(&root).await {
                    let _ = s.execute(&sql).await;
                    let _ = s.close().await;
                }
            });
        })
        .join();
    }
}

/// Installs MariaDB's `ed25519` server plugin unless it is active (the image ships
/// `auth_ed25519.so`). It stays installed: it changes nothing for the other accounts.
async fn ensure_ed25519(root: &Arc<dyn Session>) {
    let active = root
        .execute(
            "SELECT COUNT(*) FROM information_schema.PLUGINS \
             WHERE PLUGIN_NAME = 'ed25519' AND PLUGIN_STATUS = 'ACTIVE'",
        )
        .await
        .unwrap();
    if only(active.result.as_ref().unwrap())[0] == CellValue::Int(1) {
        return;
    }
    // Another run may have installed it meanwhile (ER_PLUGIN_INSTALLED).
    if let Err(e) = root.execute("INSTALL SONAME 'auth_ed25519'").await {
        assert!(e.message.contains("already"), "{}", e.message);
    }
}

/// #520: the server picks the authentication plugin. An account that takes MariaDB's
/// ed25519 first (then mysql_native_password) logs in with its ed25519 password; any
/// other password is an error (the server then switches plugins a second time, which
/// mysql_async does not follow), never a panic of the driver.
#[tokio::test]
async fn mariadb_ed25519_account_logs_in() {
    for (url, kind) in targets() {
        if kind != DriverKind::MariaDb {
            eprintln!("skipped on {kind:?}: ed25519 authentication is MariaDB's");
            continue;
        }
        let root = connect_mysql(&params_from_url(&url, kind)).await.unwrap();
        ensure_ed25519(&root).await;
        let user = TestUser {
            root: params_from_url(&url, kind),
            name: format!("e_{}", &unique_schema()[2..14]),
        };
        root.execute(&format!(
            "CREATE USER '{}'@'%' IDENTIFIED VIA ed25519 USING PASSWORD('ed-pass-1') \
             OR mysql_native_password USING PASSWORD('native-pass-1')",
            user.name
        ))
        .await
        .unwrap();
        root.close().await.unwrap();
        let mut p = params_from_url(&url, kind);
        p.user = user.name.clone();
        p.database = None;
        p.password = Some("ed-pass-1".into());
        let s = connect_mysql(&p).await.unwrap();
        s.close().await.unwrap();
        for other in ["native-pass-1", "wrong-pass-1"] {
            p.password = Some(other.into());
            let e = connect_mysql(&p).await.err().expect("must fail");
            assert_eq!(e.kind, ErrorKind::Auth, "{other}: {}", e.message);
            assert!(!e.message.contains(other), "{}", e.message);
        }
    }
}

/// caching_sha2_password's full authentication without TLS (a new account: the server
/// has no cached hash for it yet) goes through the server's RSA key and logs in (#520).
#[tokio::test]
async fn mysql_caching_sha2_full_auth_without_tls() {
    for (url, kind) in targets() {
        if kind != DriverKind::MySql {
            eprintln!("skipped on {kind:?}: caching_sha2_password is MySQL's default");
            continue;
        }
        let root = connect_mysql(&params_from_url(&url, kind)).await.unwrap();
        let user = TestUser {
            root: params_from_url(&url, kind),
            name: format!("h_{}", &unique_schema()[2..14]),
        };
        root.execute(&format!(
            "CREATE USER '{}'@'%' IDENTIFIED WITH caching_sha2_password BY 'sha2-pass-1'",
            user.name
        ))
        .await
        .unwrap();
        root.close().await.unwrap();
        let mut p = my_params(&url, kind, "127.0.0.1", ssl(SslMode::Disable, None));
        p.user = user.name.clone();
        p.database = None;
        p.password = Some("sha2-pass-1".into());
        let s = connect_mysql(&p).await.unwrap();
        assert_eq!(ssl_cipher(&s).await, CellValue::Text(String::new()));
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn mysql_killed_connection_reports_connection_lost() {
    for (url, kind) in targets() {
        let (s, _g) = open(&url, kind).await;
        let id = match &only(
            &s.execute("select connection_id()")
                .await
                .unwrap()
                .result
                .unwrap(),
        )[0]
        {
            CellValue::Int(p) => *p,
            other => panic!("id: {other:?}"),
        };
        let admin = connect_mysql(&params_from_url(&url, kind)).await.unwrap();
        admin.execute(&format!("kill {id}")).await.unwrap();
        let res = tokio::time::timeout(Duration::from_secs(5), s.execute("select 1"))
            .await
            .expect("call hung after kill");
        assert_eq!(res.err().unwrap().kind, ErrorKind::ConnectionLost);
        let again = tokio::time::timeout(Duration::from_secs(5), s.execute("select 1"))
            .await
            .expect("hung");
        assert_eq!(again.err().unwrap().kind, ErrorKind::ConnectionLost);
    }
}

#[tokio::test]
async fn mysql_execute_rejects_multiple_statements() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        let e = s.execute("select 1; select 2").await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::Invalid);
        let e = s
            .execute(&format!(
                "create table `{n}`.x(a int); insert into `{n}`.x values (1)"
            ))
            .await
            .err()
            .unwrap();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(s.list_objects(Some(n)).await.unwrap().is_empty());
        // Evasion attempts: executable comments and trailing noise.
        for sql in [
            format!("select 1 /*!; create table `{n}`.y(a int) */"),
            format!("select 1 ;\n -- c\n create table `{n}`.y(a int)"),
            "select 1;;".to_string(),
        ] {
            let e = s.execute(&sql).await.err().unwrap();
            assert_eq!(e.kind, ErrorKind::Invalid, "{sql}");
        }
        assert!(s.list_objects(Some(n)).await.unwrap().is_empty());
        // Semicolons inside literals/comments and a single trailing ';' are fine.
        assert!(
            s.execute("select 'a;b', \"c;d\", `e;f` from (select 1 as `e;f`) t")
                .await
                .is_ok()
        );
        assert!(s.execute("select 1 /* ; */ ; -- trailing").await.is_ok());
        assert!(s.execute("select 1;").await.is_ok());
        // A real syntax error stays a Query error.
        assert_eq!(
            s.execute("selec 1").await.err().unwrap().kind,
            ErrorKind::Query
        );
    }
}

#[tokio::test]
async fn mysql_lexer_follows_session_sql_mode() {
    for (url, kind) in targets() {
        let (s, _g) = open(&url, kind).await;
        let text = |o: tablemax_lib::driver::StatementOutcome| match &only(&o.result.unwrap())[0] {
            CellValue::Text(t) => t.clone(),
            other => panic!("{other:?}"),
        };
        // Default: the escaped quote keeps the literal open, so this is ONE statement.
        let o = s.execute(r"select 'a\'; select 2'").await.unwrap();
        assert_eq!(text(o), "a'; select 2");
        // The SQL preview follows the mode too (#44).
        assert!(s.backslash_escapes().await);

        s.execute("SET sql_mode=CONCAT(@@sql_mode, ',NO_BACKSLASH_ESCAPES')")
            .await
            .unwrap();
        assert!(!s.backslash_escapes().await);
        // Backslash is now literal: one statement, and the bypass attempt is rejected.
        let o = s.execute(r"select 'a\'").await.unwrap();
        assert_eq!(text(o), r"a\");
        for sql in [r"select 'a\'; select 2; select '", r"select 'a\'; select 2"] {
            let e = s.execute(sql).await.err().unwrap();
            assert_eq!(e.kind, ErrorKind::Invalid, "{sql}");
        }
        s.execute("SET sql_mode=REPLACE(@@sql_mode, 'NO_BACKSLASH_ESCAPES', '')")
            .await
            .unwrap();
        let o = s.execute(r"select 'a\'; select 2'").await.unwrap();
        assert_eq!(text(o), "a'; select 2");

        s.execute("SET sql_mode=CONCAT(@@sql_mode, ',ANSI_QUOTES')")
            .await
            .unwrap();
        // "..." is an identifier with no backslash escapes.
        assert!(s.execute(r#"select 1 as "a\""#).await.is_ok());
        let e = s
            .execute(r#"select 1 as "a\"; drop table t; -- ""#)
            .await
            .err()
            .unwrap();
        assert_eq!(e.kind, ErrorKind::Invalid);
    }
}

/// After `SET NAMES gbk` (and the other client charsets whose multi-byte characters can
/// end with a 0x5C byte) the server reads `\'` after such a character as the end of the
/// string, so the lexer would miss a second statement: every statement is refused until
/// the charset is back to a safe one (an ASCII SET is still accepted to get there).
#[tokio::test]
async fn mysql_refuses_multibyte_unsafe_client_charsets() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("create table `{n}`.t(a int)"))
            .await
            .unwrap();
        // UTF-8 `中` is E4 B8 AD: read as gbk, `AD 5C` is one character and eats the `\`.
        let payload = format!("select '中\\'; drop table `{n}`.t; -- '");
        for set in [
            "SET NAMES gbk",
            "set character set big5",
            "SET character_set_client = sjis",
            "SET NAMES cp932",
            "SET NAMES gb18030",
        ] {
            if set.contains("gb18030") && kind == DriverKind::MariaDb {
                continue; // MariaDB has no gb18030.
            }
            s.execute(set).await.unwrap();
            for sql in [payload.as_str(), "select 1"] {
                let e = s.execute(sql).await.err().unwrap();
                assert_eq!(e.kind, ErrorKind::Invalid, "{set}: {sql}");
                assert!(
                    e.message.contains("client character set")
                        && e.message.contains("SET NAMES utf8mb4"),
                    "{set}: {}",
                    e.message
                );
            }
            s.execute("SET NAMES utf8mb4").await.unwrap();
            assert_eq!(s.list_objects(Some(n)).await.unwrap().len(), 1, "{set}");
            // Back to normal: the same text is one statement (a string literal).
            assert!(s.execute(&payload).await.is_ok(), "{set}");
        }
        // A failing statement that changes nothing is followed by a re-read too.
        s.execute("SET NAMES gbk").await.unwrap();
        assert!(s.execute("SET NAMES no_such_charset").await.is_err());
        assert_eq!(
            s.execute("select 1").await.err().unwrap().kind,
            ErrorKind::Invalid
        );
        s.execute("SET NAMES utf8mb4").await.unwrap();
        assert!(s.execute("select 1").await.is_ok());
    }
}

/// Grid commits (`apply`) go through the same session guard as `execute`: refused while
/// the client charset is unsafe, accepted again once it is back.
#[tokio::test]
async fn mysql_apply_refused_under_an_unsafe_client_charset() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("create table `{n}`.t(a int)"))
            .await
            .unwrap();
        let insert = [tablemax_lib::driver::query::Statement {
            sql: format!("insert into `{n}`.t values (1)"),
            params: vec![],
        }];
        s.execute("SET NAMES gbk").await.unwrap();
        let e = s.apply(&insert, &[false]).await.expect_err("refused");
        assert_eq!(e.kind, ErrorKind::Invalid, "{url}");
        assert!(e.message.contains("client character set"), "{}", e.message);
        s.execute("SET NAMES utf8mb4").await.unwrap();
        assert!(s.apply(&insert, &[false]).await.unwrap().applied);
        let rs = s
            .execute(&format!("select count(*) from `{n}`.t"))
            .await
            .unwrap();
        assert_eq!(only(rs.result.as_ref().unwrap())[0], CellValue::Int(1), "{url}");
    }
}

/// MySQL 9 JavaScript routines (`AS $$ … $$`) hide their body from the lexer: refused.
#[tokio::test]
async fn mysql_refuses_dollar_quoted_bodies() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        for sql in [
            format!("create function `{n}`.f() returns int language javascript as $$ return 1; $$"),
            format!(
                "create function `{n}`.f() returns int language javascript as $js$ return 1 $js$"
            ),
            format!(
                "create function `{n}`.f() returns int language javascript as $$ ' $$; drop database `{n}`; -- '"
            ),
        ] {
            let e = s.execute(&sql).await.err().unwrap();
            assert_eq!(e.kind, ErrorKind::Invalid, "{sql}");
            assert!(e.message.contains("dollar-quoted"), "{}", e.message);
        }
        // `$` inside identifiers is not a dollar quote.
        assert!(s.execute("select 1 as a$b, 2 as `$$`").await.is_ok());
    }
}

/// The modes are re-read after a failing statement as well: a MariaDB anonymous block
/// keeps a `SET NAMES` it ran before failing. (Stored routines, and these blocks for
/// sql_mode, restore the caller's values when they return.)
#[tokio::test]
async fn mysql_modes_are_reread_after_an_error() {
    for (url, kind) in targets() {
        if kind != DriverKind::MariaDb {
            continue;
        }
        let (s, _g) = open(&url, kind).await;
        let e = s
            .execute("BEGIN NOT ATOMIC SET NAMES gbk; SIGNAL SQLSTATE '45000'; END")
            .await
            .err()
            .unwrap();
        assert_eq!(e.kind, ErrorKind::Query);
        let e = s.execute("select 1").await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(
            e.message.contains("client character set gbk"),
            "{}",
            e.message
        );
        s.execute("SET NAMES utf8mb4").await.unwrap();
        assert!(s.execute("select 1").await.is_ok());
    }
}

/// The session modes are re-read after EVERY statement: a comment-prefixed or
/// executable-comment EXECUTE (or MariaDB EXECUTE IMMEDIATE on a built string) changes
/// the charset / sql_mode without any keyword the driver could spot.
#[tokio::test]
async fn mysql_modes_changed_by_disguised_statements_are_seen() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("create table `{n}`.t(a int)"))
            .await
            .unwrap();
        let payload = format!("select '中\\'; drop table `{n}`.t; -- '");
        s.execute("PREPARE cs FROM 'SET NAMES gbk'").await.unwrap();
        let mut switches = vec![
            "/* x */ EXECUTE cs",
            "/*! EXECUTE cs */",
            "-- c\nEXECUTE cs",
        ];
        if kind == DriverKind::MariaDb {
            switches.push("-- c\nEXECUTE IMMEDIATE CONCAT('SET NA','MES gbk')");
        }
        for switch in switches {
            s.execute(switch).await.unwrap();
            let e = s.execute(&payload).await.err().unwrap();
            assert_eq!(e.kind, ErrorKind::Invalid, "{switch}");
            assert!(
                e.message.contains("client character set gbk"),
                "{switch}: {}",
                e.message
            );
            s.execute("SET NAMES utf8mb4").await.unwrap();
            assert_eq!(s.list_objects(Some(n)).await.unwrap().len(), 1, "{switch}");
        }
        // Same for NO_BACKSLASH_ESCAPES.
        s.execute(
            "PREPARE nb FROM 'SET SESSION sql_mode = CONCAT(@@sql_mode, '',NO_BACKSLASH_ESCAPES'')'",
        )
        .await
        .unwrap();
        s.execute("/* x */ EXECUTE nb").await.unwrap();
        let e = s
            .execute(&format!(r"select 'a\'; drop table `{n}`.t; -- '"))
            .await
            .err()
            .unwrap();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert_eq!(s.list_objects(Some(n)).await.unwrap().len(), 1);
    }
}

/// Objects of the test database, counted from a fresh session (the test session's
/// sql_select_limit would also limit this metadata read).
async fn table_count_elsewhere(g: &TestDb) -> usize {
    let admin = connect_mysql(&g.params).await.unwrap();
    let count = admin.list_objects(Some(&g.name)).await.unwrap().len();
    admin.close().await.unwrap();
    count
}

/// `sql_select_limit = 0` must not blind the session-state re-read (an empty answer was
/// once taken as "default modes, safe charset").
#[tokio::test]
async fn mysql_sql_select_limit_does_not_hide_the_session_state() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("create table `{n}`.t(a int)"))
            .await
            .unwrap();
        s.execute("SET SESSION sql_select_limit = 0").await.unwrap();
        s.execute("SET NAMES gbk").await.unwrap();
        let e = s
            .execute(&format!("select '中\\'; drop table `{n}`.t; -- '"))
            .await
            .err()
            .unwrap();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        assert!(
            e.message.contains("client character set gbk"),
            "{}",
            e.message
        );
        assert_eq!(table_count_elsewhere(&g).await, 1);
        s.execute("SET NAMES utf8mb4").await.unwrap();
        s.execute("SET SESSION sql_mode = CONCAT(@@sql_mode, ',NO_BACKSLASH_ESCAPES')")
            .await
            .unwrap();
        let e = s
            .execute(&format!(r"select 'a\'; drop table `{n}`.t; -- '"))
            .await
            .err()
            .unwrap();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        assert_eq!(table_count_elsewhere(&g).await, 1);
    }
}

#[tokio::test]
async fn mysql_failed_cancel_does_not_report_cancelled() {
    for (url, kind) in targets() {
        let root = connect_mysql(&params_from_url(&url, kind)).await.unwrap();
        let user = format!("c_{}", &unique_schema()[2..14]);
        root.execute(&format!("CREATE USER '{user}'@'%' IDENTIFIED BY 'pw1'"))
            .await
            .unwrap();
        root.execute(&format!("GRANT ALL ON *.* TO '{user}'@'%'"))
            .await
            .unwrap();
        let mut params = params_from_url(&url, kind);
        params.user = user.clone();
        params.password = Some("pw1".into());
        let result = async {
            let s = connect_mysql(&params).await.unwrap();
            // The canceller reuses the stored password: break it so the KILL cannot be sent.
            root.execute(&format!("ALTER USER '{user}'@'%' IDENTIFIED BY 'pw2'"))
                .await
                .unwrap();
            // Held until released below: the cancel surely finds it running.
            let lock = unique_schema();
            hold_lock(&root, &lock).await;
            let id = connection_id(&s).await;
            let canceller = s.canceller();
            let s2 = s.clone();
            let sql = format!("select get_lock('{lock}', 60)");
            let task = tokio::spawn(async move { s2.execute(&sql).await });
            wait_running(&root, id, &lock).await;
            let cancel = canceller.cancel().await;
            release_lock(&root, &lock).await;
            let out = task.await.unwrap();
            (cancel, out)
        }
        .await;
        let _ = root
            .execute(&format!("DROP USER IF EXISTS '{user}'@'%'"))
            .await;
        let (cancel, out) = result;
        assert_eq!(cancel.err().unwrap().kind, ErrorKind::Auth);
        assert_got_lock(out, "statement must keep its real result");
        // Idle cancel is a no-op success even with broken credentials.
    }
}

/// `n` rows numbered 1..=n, without recursion limits (MySQL caps CTE depth at 1000).
fn numbers(n: u32) -> String {
    let d = "(select 0 n union all select 1 union all select 2 union all select 3 \
             union all select 4 union all select 5 union all select 6 union all select 7 \
             union all select 8 union all select 9)";
    format!(
        "select a.n + 10*b.n + 100*c.n + 1000*d.n + 10000*e.n + 1 as g \
         from {d} a, {d} b, {d} c, {d} d, {d} e \
         where a.n + 10*b.n + 100*c.n + 1000*d.n + 10000*e.n < {n} order by g"
    )
}

#[tokio::test]
async fn mysql_huge_json_cell_is_truncated() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("create table `{n}`.j (j json)"))
            .await
            .unwrap();
        s.execute(&format!(
            "insert into `{n}`.j values (json_object('k', repeat('x', 20000))), ('[1]')"
        ))
        .await
        .unwrap();
        let rs = s
            .execute(&format!("select j from `{n}`.j"))
            .await
            .unwrap()
            .result
            .unwrap();
        assert_eq!(rs.rows.len(), 2);
        let mut seen_long = false;
        for row in &rs.rows {
            match &row[0] {
                CellValue::LongText { preview, len } => {
                    assert_eq!(preview.chars().count(), TEXT_PREVIEW_CHARS, "{kind:?}");
                    assert!(*len > 20_000, "{kind:?} {len}");
                    seen_long = true;
                }
                CellValue::Json(s) => assert_eq!(s, "[1]", "{kind:?}"),
                other => panic!("{kind:?}: unexpected {other:?}"),
            }
        }
        assert!(seen_long, "{kind:?}");
    }
}

#[tokio::test]
async fn mysql_sql_results_are_capped() {
    for (url, kind) in targets() {
        let (s, _g) = open(&url, kind).await;
        let big = s.execute(&numbers(10_005)).await.unwrap().result.unwrap();
        assert_eq!(big.rows.len(), MAX_RESULT_ROWS, "{kind:?}");
        assert!(big.truncated, "{kind:?}");
        assert_eq!(big.rows[MAX_RESULT_ROWS - 1][0], CellValue::Int(10_000));
        let exact = s.execute(&numbers(10_000)).await.unwrap().result.unwrap();
        assert_eq!(exact.rows.len(), MAX_RESULT_ROWS, "{kind:?}");
        assert!(!exact.truncated, "{kind:?}");
        // The connection stays in sync after a capped result.
        let one = s.execute("select 7").await.unwrap().result.unwrap();
        assert_eq!(only(&one)[0], CellValue::Int(7));
        assert!(!one.truncated);
    }
}

/// Two filters joined by OR (the filter bar's Apply All OR): a row matching either counts,
/// the raw SQL condition keeps its parentheses, and the capped count agrees with the page.
#[tokio::test]
async fn mysql_filters_combined_with_or() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!(
            "create table `{n}`.t (id int primary key, name varchar(10))"
        ))
        .await
        .unwrap();
        s.execute(&format!(
            "insert into `{n}`.t values (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd'), (5, 'e')"
        ))
        .await
        .unwrap();
        let obj = ObjectRef {
            schema: Some(n.clone()),
            name: "t".into(),
        };
        let filters = vec![
            Filter {
                column: Some("name".into()),
                op: FilterOp::Eq,
                values: vec!["b".into()],
            },
            Filter {
                column: None,
                op: FilterOp::Raw,
                values: vec!["id > 3 -- the user's own SQL".into()],
            },
        ];
        let req = PageRequest {
            object: obj.clone(),
            limit: 10,
            offset: 0,
            sort: Some(("id".into(), SortDir::Asc)),
            filters: filters.clone(),
            combine: FilterCombine::Or,
        };
        let ids: Vec<_> = page(&*s, req.clone())
            .await
            .rows
            .iter()
            .map(|r| r[0].clone())
            .collect();
        assert_eq!(
            ids,
            vec![CellValue::Int(2), CellValue::Int(4), CellValue::Int(5)]
        );
        // AND narrows to nothing: no row is both "b" and above 3.
        let and = PageRequest {
            combine: FilterCombine::And,
            ..req
        };
        assert!(page(&*s, and).await.rows.is_empty());
        let info = s.table_info(&obj).await.unwrap();
        let stmt =
            build_filtered_count(s.dialect(), &info, &filters, FilterCombine::Or, 11).unwrap();
        assert_eq!(
            read_count(&s.query(&stmt).await.unwrap(), 11).unwrap(),
            RowCount::Exact(3)
        );
    }
}

/// Holds the connections of a [`start_proxy`] after the first one (the cancel connections)
/// until the test opens it, and counts those waiting: a slow cancel connection without
/// guessing how slow.
struct Gate {
    open: tokio::sync::watch::Sender<bool>,
    arrived: tokio::sync::watch::Sender<usize>,
}

impl Gate {
    fn new() -> Arc<Self> {
        Arc::new(Gate {
            open: tokio::sync::watch::channel(false).0,
            arrived: tokio::sync::watch::channel(0).0,
        })
    }

    /// Waits until `n` connections are held.
    async fn arrived(&self, n: usize) {
        let mut arrived = self.arrived.subscribe();
        arrived.wait_for(|a| *a >= n).await.unwrap();
    }

    fn open(&self) {
        self.open.send_modify(|open| *open = true);
    }

    /// Counts one connection, then waits until the gate is open.
    async fn pass(&self) {
        let mut open = self.open.subscribe();
        self.arrived.send_modify(|a| *a += 1);
        open.wait_for(|open| *open).await.unwrap();
    }
}

/// Faults injected by [`start_proxy`] (default: none).
#[derive(Clone, Default)]
struct Faults {
    /// Connections after the first one wait for this gate before reaching the server.
    gate: Option<Arc<Gate>>,
    /// The connection with this index (0 = the first, the session's) is closed at once (a
    /// cancel attempt that fails to connect).
    refuse: Option<usize>,
    /// A client packet holding `KILL QUERY` reaches the server this late (cleartext only).
    hold_kill: Duration,
    /// Once a client packet holding this text went through, the server's next packet is
    /// forwarded and the connection closed: a link that dies right after a statement ran
    /// (cleartext only).
    cut: Option<&'static str>,
}

/// A TCP proxy in front of a test server, for faults the server cannot be asked for. The
/// listener stops when the returned task is aborted (dropped with the test).
async fn start_proxy(
    upstream: String,
    faults: Faults,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let mut index = 0;
        while let Ok((client, _)) = listener.accept().await {
            let upstream = upstream.clone();
            let gate = faults.gate.clone().filter(|_| index > 0);
            let refused = faults.refuse == Some(index);
            index += 1;
            if refused {
                drop(client);
                continue;
            }
            let faults = faults.clone();
            tokio::spawn(async move {
                if let Some(gate) = gate {
                    gate.pass().await;
                }
                if let Ok(server) = tokio::net::TcpStream::connect(&upstream).await {
                    pipe(client, server, faults).await;
                }
            });
        }
    });
    (addr, task)
}

/// Forwards both ways until either side closes (see [`Faults`]).
async fn pipe(client: tokio::net::TcpStream, server: tokio::net::TcpStream, faults: Faults) {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let holds = |buf: &[u8], text: &str| buf.windows(text.len()).any(|w| w == text.as_bytes());
    let (mut cr, mut cw) = client.into_split();
    let (mut sr, mut sw) = server.into_split();
    let armed = Arc::new(AtomicBool::new(false));
    let armed_up = armed.clone();
    let up = async move {
        let mut buf = vec![0u8; 64 * 1024];
        while let Ok(n @ 1..) = cr.read(&mut buf).await {
            if faults.cut.is_some_and(|m| holds(&buf[..n], m)) {
                // Before forwarding: the answer cannot arrive unarmed.
                armed_up.store(true, SeqCst);
            }
            if holds(&buf[..n], "KILL QUERY") {
                tokio::time::sleep(faults.hold_kill).await;
            }
            if sw.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
    };
    let down = async move {
        let mut chunk = vec![0u8; 64 * 1024];
        let mut held = Vec::new();
        while let Ok(n @ 1..) = sr.read(&mut chunk).await {
            if !armed.load(SeqCst) {
                if cw.write_all(&chunk[..n]).await.is_err() {
                    return;
                }
                continue;
            }
            // One whole packet: 3-byte little-endian length, sequence id, payload.
            held.extend_from_slice(&chunk[..n]);
            if held.len() >= 4 {
                let len = u32::from_le_bytes([held[0], held[1], held[2], 0]) as usize;
                if held.len() >= 4 + len {
                    let _ = cw.write_all(&held[..4 + len]).await;
                    return;
                }
            }
        }
    };
    // Whichever ends first drops the other, closing both sockets.
    tokio::select! {
        _ = up => {}
        _ = down => {}
    }
}

/// Runs `test` on every target at once (MySQL and MariaDB in parallel: the cancel tests
/// mostly wait).
async fn on_all_targets<F, Fut>(test: F)
where
    F: Fn(String, DriverKind) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let runs: Vec<_> = targets()
        .into_iter()
        .map(|(url, kind)| tokio::spawn(test(url, kind)))
        .collect();
    for run in runs {
        run.await.unwrap();
    }
}

/// The server-side id of the session's connection.
async fn connection_id(s: &Arc<dyn Session>) -> i64 {
    let rs = s
        .execute("select connection_id()")
        .await
        .unwrap()
        .result
        .unwrap();
    match only(&rs)[0] {
        CellValue::Int(id) => id,
        ref other => panic!("connection id: {other:?}"),
    }
}

/// Waits until connection `id` runs a statement holding `needle` (no quote or `%`), as
/// `admin` sees it in the processlist: a cancel sent then finds the statement running.
async fn wait_running(admin: &Arc<dyn Session>, id: i64, needle: &str) {
    let sql = format!(
        "select count(*) from information_schema.PROCESSLIST \
         where ID = {id} and INFO like '%{needle}%'"
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let rs = admin.execute(&sql).await.unwrap().result.unwrap();
        if only(&rs)[0] == CellValue::Int(1) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "`{needle}` never showed up in the processlist"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Takes the user lock `name` on `admin`'s session: another session's
/// `select get_lock(name, ..)` then waits until [`release_lock`].
async fn hold_lock(admin: &Arc<dyn Session>, name: &str) {
    let rs = admin
        .execute(&format!("select get_lock('{name}', 0)"))
        .await
        .unwrap()
        .result
        .unwrap();
    assert_eq!(only(&rs)[0], CellValue::Int(1), "lock {name} is free");
}

async fn release_lock(admin: &Arc<dyn Session>, name: &str) {
    let rs = admin
        .execute(&format!("select release_lock('{name}')"))
        .await
        .unwrap()
        .result
        .unwrap();
    assert_eq!(only(&rs)[0], CellValue::Int(1), "lock {name} was held");
}

/// `select get_lock(..)` must have waited for its lock and got it: NULL, 0 or an error
/// means a KILL interrupted it.
fn assert_got_lock(out: AppResult<StatementOutcome>, what: &str) {
    match out {
        Ok(out) => assert_eq!(
            only(out.result.as_ref().unwrap())[0],
            CellValue::Int(1),
            "{what}: did not get its lock"
        ),
        Err(e) => panic!("{what}: failed: {e:?}"),
    }
}

/// `select sleep(..)` must have slept to its end: 1 (or an error) means a KILL hit it.
fn assert_slept(out: AppResult<StatementOutcome>, what: &str) {
    match out {
        Ok(out) => assert_eq!(
            only(out.result.as_ref().unwrap())[0],
            CellValue::Int(0),
            "{what}: interrupted by a KILL QUERY"
        ),
        Err(e) => panic!("{what}: failed: {e:?}"),
    }
}

/// Params reaching the server of `url` through a proxy listening on `addr`.
fn via_proxy(url: &str, kind: DriverKind, addr: std::net::SocketAddr) -> ConnectParams {
    let mut p = params_from_url(url, kind);
    p.host = addr.ip().to_string();
    p.port = addr.port();
    p
}

fn upstream_of(url: &str, kind: DriverKind) -> String {
    let p = params_from_url(url, kind);
    format!("{}:{}", p.host, p.port)
}

/// The canceller connects without a database: cancelling still works after the session's
/// database was dropped.
#[tokio::test]
async fn mysql_cancel_works_after_the_session_database_is_dropped() {
    for (url, kind) in targets() {
        let (admin, g) = open(&url, kind).await;
        let mut p = params_from_url(&url, kind);
        p.database = Some(g.name.clone());
        let s = connect_mysql(&p).await.unwrap();
        admin
            .execute(&format!("DROP DATABASE `{}`", g.name))
            .await
            .unwrap();
        assert_sleep_is_cancelled(&s).await;
        s.close().await.unwrap();
    }
}

/// `KILL QUERY` targets the connection, not the statement: a cancel whose connection
/// opens only after its statement returned must not send it, or it interrupts whatever
/// runs next on the session. No timing involved: the proxy holds the cancel connection
/// until the test opens it, and each statement waits on a user lock the test releases.
#[tokio::test]
async fn mysql_late_cancel_does_not_hit_the_next_statement() {
    on_all_targets(|url, kind| async move {
        let gate = Gate::new();
        let faults = Faults {
            gate: Some(gate.clone()),
            ..Faults::default()
        };
        let (addr, proxy) = start_proxy(upstream_of(&url, kind), faults).await;
        let s = connect_mysql(&via_proxy(&url, kind, addr)).await.unwrap();
        let admin = connect_mysql(&params_from_url(&url, kind)).await.unwrap();
        let id = connection_id(&s).await;
        let tag = unique_schema();
        let (first_lock, next_lock) = (format!("{tag}_first"), format!("{tag}_next"));
        hold_lock(&admin, &first_lock).await;
        hold_lock(&admin, &next_lock).await;
        let s2 = s.clone();
        let sql = format!("select get_lock('{first_lock}', 60)");
        let first = tokio::spawn(async move { s2.execute(&sql).await });
        wait_running(&admin, id, &first_lock).await;
        let canceller = s.canceller();
        let cancel = tokio::spawn(async move { canceller.cancel().await });
        // Held by the proxy: the cancel already found the first statement running.
        gate.arrived(1).await;
        release_lock(&admin, &first_lock).await;
        assert_got_lock(first.await.unwrap(), &format!("{kind:?} first statement"));
        let s2 = s.clone();
        let sql = format!("select get_lock('{next_lock}', 60)");
        let next = tokio::spawn(async move { s2.execute(&sql).await });
        wait_running(&admin, id, &next_lock).await;
        assert!(!cancel.is_finished(), "{kind:?}: the cancel connection is held");
        // The cancel connection opens while the next statement runs.
        gate.open();
        tokio::time::timeout(Duration::from_secs(20), cancel)
            .await
            .expect("the late cancel returns")
            .unwrap()
            .unwrap();
        release_lock(&admin, &next_lock).await;
        assert_got_lock(next.await.unwrap(), &format!("{kind:?} next statement"));
        s.close().await.unwrap();
        admin.close().await.unwrap();
        proxy.abort();
    })
    .await;
}

/// The manager re-sends a cancel every 100 ms: after an attempt that failed to connect,
/// a later one whose KILL is still on its way when the statement returns is waited for,
/// so it never reaches the next statement.
#[tokio::test]
async fn mysql_kill_in_flight_after_a_failed_attempt_is_awaited() {
    on_all_targets(|url, kind| async move {
        let faults = Faults {
            refuse: Some(1),
            hold_kill: Duration::from_millis(1500),
            ..Faults::default()
        };
        let (addr, proxy) = start_proxy(upstream_of(&url, kind), faults).await;
        // Cleartext, so the proxy can see the KILL.
        let mut p = via_proxy(&url, kind, addr);
        p.ssl = ssl(SslMode::Disable, None);
        let s = connect_mysql(&p).await.unwrap();
        let admin = connect_mysql(&params_from_url(&url, kind)).await.unwrap();
        let id = connection_id(&s).await;
        let s2 = s.clone();
        let first = tokio::spawn(async move { s2.execute("select sleep(0.5)").await });
        wait_running(&admin, id, "sleep(0.5)").await;
        let failed = s
            .canceller()
            .cancel()
            .await
            .expect_err("refused connection");
        assert_eq!(failed.kind, ErrorKind::Connection, "{kind:?}");
        let canceller = s.canceller();
        let resent = tokio::spawn(async move { canceller.cancel().await });
        // Ends before its KILL arrives; reported cancelled or not, it must not let the
        // session move on while that KILL is on its way.
        let _ = first.await.unwrap();
        assert_slept(
            s.execute("select sleep(2)").await,
            &format!("{kind:?} next statement"),
        );
        resent.await.unwrap().unwrap();
        s.close().await.unwrap();
        admin.close().await.unwrap();
        proxy.abort();
    })
    .await;
}

/// `apply` waits for a KILL in flight too: the KILL of a cancelled commit that reaches
/// the server after the transaction ended never interrupts the next statement.
#[tokio::test]
async fn mysql_kill_in_flight_after_apply_is_awaited() {
    on_all_targets(|url, kind| async move {
        let (admin, g) = open(&url, kind).await;
        let n = g.name.clone();
        admin
            .execute(&format!("create table `{n}`.t(id int primary key, a int)"))
            .await
            .unwrap();
        admin
            .execute(&format!("insert into `{n}`.t values (1, 0)"))
            .await
            .unwrap();
        let faults = Faults {
            hold_kill: Duration::from_millis(1500),
            ..Faults::default()
        };
        let (addr, proxy) = start_proxy(upstream_of(&url, kind), faults).await;
        let mut p = via_proxy(&url, kind, addr);
        p.ssl = ssl(SslMode::Disable, None);
        let s = connect_mysql(&p).await.unwrap();
        let id = connection_id(&s).await;
        let change = Statement {
            sql: format!("update `{n}`.t set a = 1 where id = 1 and sleep(0.5) = 0"),
            params: vec![],
        };
        let s2 = s.clone();
        let apply = tokio::spawn(async move { s2.apply(&[change], &[true]).await });
        wait_running(&admin, id, "sleep(0.5)").await;
        let canceller = s.canceller();
        let cancel = tokio::spawn(async move { canceller.cancel().await });
        let e = apply.await.unwrap().expect_err("cancelled commit");
        assert_eq!(e.kind, ErrorKind::Cancelled, "{kind:?}");
        assert_slept(
            s.execute("select sleep(2)").await,
            &format!("{kind:?} next statement"),
        );
        cancel.await.unwrap().unwrap();
        let rs = admin
            .execute(&format!("select a from `{n}`.t"))
            .await
            .unwrap()
            .result
            .unwrap();
        assert_eq!(only(&rs)[0], CellValue::Int(0), "{kind:?}: rolled back");
        s.close().await.unwrap();
        proxy.abort();
    })
    .await;
}

/// The link dies right after a write ran, before the session-state re-read: the write's
/// own outcome is reported (it is applied), and the session is lost from then on.
#[tokio::test]
async fn mysql_link_lost_after_a_write_keeps_its_outcome() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("create table `{n}`.t(a int)"))
            .await
            .unwrap();
        s.execute(&format!("insert into `{n}`.t values (1)"))
            .await
            .unwrap();
        let faults = Faults {
            cut: Some("cut-here"),
            ..Faults::default()
        };
        let (addr, proxy) = start_proxy(upstream_of(&url, kind), faults).await;
        // Cleartext, so the proxy can see the statement.
        let mut p = via_proxy(&url, kind, addr);
        p.ssl = ssl(SslMode::Disable, None);
        let cut = connect_mysql(&p).await.unwrap();
        let out = cut
            .execute(&format!("update `{n}`.t set a = 2 /* cut-here */"))
            .await;
        let out = match out {
            Ok(out) => out,
            Err(e) => panic!("{kind:?}: the applied update was reported as {e:?}"),
        };
        assert_eq!(out.rows_affected, Some(1), "{kind:?}");
        let e = cut.execute("select 1").await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::ConnectionLost, "{kind:?}");
        let rs = s
            .execute(&format!("select a from `{n}`.t"))
            .await
            .unwrap()
            .result
            .unwrap();
        assert_eq!(only(&rs)[0], CellValue::Int(2), "{kind:?}");
        proxy.abort();
    }
}

/// The column type of `j` in `select j from <table>` (MariaDB: JSON from the cached
/// CHECK constraints).
async fn j_type(s: &Arc<dyn Session>, table: &str) -> String {
    let rs = s
        .execute(&format!("select j from {table}"))
        .await
        .unwrap()
        .result
        .unwrap();
    assert!(
        matches!(only(&rs)[0], CellValue::Json(_)),
        "{table}: {:?}",
        rs.rows
    );
    rs.columns[0].type_name.clone()
}

/// A JSON column added after the table's columns were cached is seen: the cache does not
/// survive a statement that may change a table, whatever hides its keyword (leading
/// comment, prepared statement, procedure).
#[tokio::test]
async fn mysql_json_columns_follow_disguised_ddl() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        let add = |t: &str| format!("alter table `{n}`.{t} add column j json default ('[1]')");
        for t in ["t1", "t2", "t3", "t4"] {
            s.execute(&format!("create table `{n}`.{t}(id int, s text)"))
                .await
                .unwrap();
            s.execute(&format!("insert into `{n}`.{t} values (1, 'x')"))
                .await
                .unwrap();
        }
        s.execute(&format!(
            "PREPARE a3 FROM '{}'",
            add("t3").replace('\'', "''")
        ))
        .await
        .unwrap();
        s.execute(&format!("create procedure `{n}`.p4() {}", add("t4")))
            .await
            .unwrap();
        let disguised = [
            ("t1", format!("/* c */ {}", add("t1"))),
            ("t2", format!("-- c\n{}", add("t2"))),
            ("t3", "EXECUTE a3".to_string()),
            ("t4", format!("CALL `{n}`.p4()")),
        ];
        for (t, ddl) in disguised {
            // Caches the table's JSON columns (none yet: `s` is text).
            s.execute(&format!("select * from `{n}`.{t}"))
                .await
                .unwrap();
            s.execute(&ddl).await.unwrap();
            assert_eq!(
                j_type(&s, &format!("`{n}`.{t}")).await,
                "json",
                "{kind:?} {ddl}"
            );
        }
    }
}

/// A JSON column added by another connection is seen once the table's structure is
/// read again (`table_info`, what a refresh does).
#[tokio::test]
async fn mysql_json_columns_follow_a_structure_refresh() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("create table `{n}`.t(id int, s text)"))
            .await
            .unwrap();
        s.execute(&format!("insert into `{n}`.t values (1, 'x')"))
            .await
            .unwrap();
        s.execute(&format!("select * from `{n}`.t")).await.unwrap();
        let other = connect_mysql(&g.params).await.unwrap();
        other
            .execute(&format!(
                "alter table `{n}`.t add column j json default ('[1]')"
            ))
            .await
            .unwrap();
        other.close().await.unwrap();
        let obj = ObjectRef {
            schema: Some(n.clone()),
            name: "t".into(),
        };
        let info = s.table_info(&obj).await.unwrap();
        let j = info.columns.iter().find(|c| c.name == "j").unwrap();
        assert_eq!(j.type_name, "json", "{kind:?}");
        assert_eq!(j_type(&s, &format!("`{n}`.t")).await, "json", "{kind:?}");
    }
}

fn column_names(rs: &ResultSet) -> Vec<&str> {
    rs.columns.iter().map(|c| c.name.as_str()).collect()
}

/// The single cell of a one-row, one-column set.
fn cell(rs: &ResultSet) -> CellValue {
    let row = only(rs);
    assert_eq!(row.len(), 1, "{:?}", rs.columns);
    row[0].clone()
}

/// Every SELECT a procedure runs sends its own result set, then the CALL's final status
/// (#36): all of them come back, the first where a one-set statement has its set, the
/// others in `more`, in order. One statement in, several sets out: the single-statement
/// guard is unchanged.
#[tokio::test]
async fn mysql_call_returns_every_result_set() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("create table `{n}`.t (a int)"))
            .await
            .unwrap();
        s.execute(&format!(
            "create procedure `{n}`.two_sets() begin select 1 as a; select 2 as b, 'x' as c; end"
        ))
        .await
        .unwrap();
        let out = s.execute(&format!("call `{n}`.two_sets()")).await.unwrap();
        let first = out.result.as_ref().expect("the first set");
        assert_eq!(column_names(first), ["a"], "{kind:?}");
        assert_eq!(cell(first), CellValue::Int(1), "{kind:?}");
        assert_eq!(out.more.len(), 1, "{kind:?}: {:?}", out.more);
        assert_eq!(column_names(&out.more[0]), ["b", "c"], "{kind:?}");
        assert_eq!(
            only(&out.more[0]),
            [CellValue::Int(2), CellValue::Text("x".into())],
            "{kind:?}"
        );
        assert!(!first.truncated && !out.more[0].truncated, "{kind:?}");
        assert_eq!(out.sets_dropped, 0, "{kind:?}");
        assert_eq!(out.rows_affected, None, "{kind:?}");

        // A statement with one set: nothing more, as before.
        let one = s.execute("select 1").await.unwrap();
        assert!(one.more.is_empty() && one.sets_dropped == 0, "{kind:?}");

        // A procedure that writes after its SELECT: the final status keeps the count.
        s.execute(&format!(
            "create procedure `{n}`.select_then_write() \
             begin select 1 as a; insert into `{n}`.t values (1), (2); end"
        ))
        .await
        .unwrap();
        let out = s
            .execute(&format!("call `{n}`.select_then_write()"))
            .await
            .unwrap();
        assert_eq!(cell(out.result.as_ref().unwrap()), CellValue::Int(1));
        assert!(out.more.is_empty(), "{kind:?}");
        assert_eq!(out.rows_affected, Some(2), "{kind:?}");

        // A procedure without SELECT: no set, its count, as before.
        s.execute(&format!(
            "create procedure `{n}`.write_only() begin insert into `{n}`.t values (3); end"
        ))
        .await
        .unwrap();
        let out = s
            .execute(&format!("call `{n}`.write_only()"))
            .await
            .unwrap();
        assert!(out.result.is_none() && out.more.is_empty(), "{kind:?}");
        assert_eq!(out.rows_affected, Some(1), "{kind:?}");

        // The guard still refuses a second statement after a CALL: nothing reaches the server.
        let e = s
            .execute(&format!("call `{n}`.two_sets(); drop table `{n}`.t"))
            .await
            .err()
            .unwrap();
        assert_eq!(e.kind, ErrorKind::Invalid, "{kind:?}");
        let count = s
            .execute(&format!("select count(*) from `{n}`.t"))
            .await
            .unwrap();
        assert_eq!(cell(count.result.as_ref().unwrap()), CellValue::Int(3));
    }
}

/// Bounds (#36): `MAX_RESULT_ROWS` holds for the whole statement, not per set, and at most
/// `MAX_RESULT_SETS` sets are kept. What is cut says so (each cut set is `truncated`, the
/// sets past the limit are counted), and the rest is read to the end: the session stays
/// in sync.
#[tokio::test]
async fn mysql_call_result_sets_are_bounded() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!(
            "create procedure `{n}`.big() begin {}; {}; {}; select 1 as e from dual where false; end",
            numbers(MAX_RESULT_ROWS as u32 - 5),
            numbers(10),
            numbers(3),
        ))
        .await
        .unwrap();
        let out = s.execute(&format!("call `{n}`.big()")).await.unwrap();
        let first = out.result.as_ref().unwrap();
        assert_eq!(first.rows.len(), MAX_RESULT_ROWS - 5, "{kind:?}");
        assert!(!first.truncated, "{kind:?}");
        assert_eq!(out.more.len(), 3, "{kind:?}");
        // The second set reaches the limit: its first 5 rows, cut.
        assert_eq!(out.more[0].rows.len(), 5, "{kind:?}");
        assert_eq!(out.more[0].rows[4][0], CellValue::Int(5));
        assert!(out.more[0].truncated, "{kind:?}");
        // The third had rows, none kept: cut too, its columns still there.
        assert!(out.more[1].rows.is_empty() && out.more[1].truncated, "{kind:?}");
        assert_eq!(column_names(&out.more[1]), ["g"], "{kind:?}");
        // The last one had no row: nothing was cut.
        assert!(out.more[2].rows.is_empty() && !out.more[2].truncated, "{kind:?}");
        assert_eq!(out.sets_dropped, 0, "{kind:?}");

        s.execute(&format!(
            "create procedure `{n}`.many(k int) begin declare i int default 0; \
             while i < k do select i as i; set i = i + 1; end while; end"
        ))
        .await
        .unwrap();
        let out = s
            .execute(&format!("call `{n}`.many({})", MAX_RESULT_SETS + 20))
            .await
            .unwrap();
        assert_eq!(1 + out.more.len(), MAX_RESULT_SETS, "{kind:?}");
        assert_eq!(out.sets_dropped, 20, "{kind:?}");
        assert_eq!(cell(out.result.as_ref().unwrap()), CellValue::Int(0));
        let last = out.more.last().unwrap();
        assert_eq!(cell(last), CellValue::Int(MAX_RESULT_SETS as i64 - 1));
        // In sync after the sets that were read and dropped.
        let seven = s.execute("select 7").await.unwrap();
        assert_eq!(cell(seven.result.as_ref().unwrap()), CellValue::Int(7));
        assert!(seven.more.is_empty());
    }
}

/// A procedure that raises an error after sending sets (#36): the statement fails with
/// the server's error, and the SQL tab's call (`execute_with_received`) also returns the
/// sets received before it, as the mysql client prints them before the error. An error
/// before any set has nothing received.
#[tokio::test]
async fn mysql_call_error_after_a_set_keeps_what_was_received() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!(
            "create procedure `{n}`.sets_then_fail() begin select 1 as a; select 2 as b; \
             signal sqlstate '45000' set message_text = 'boom after two sets'; end"
        ))
        .await
        .unwrap();
        s.execute(&format!(
            "create procedure `{n}`.fail_first() begin \
             signal sqlstate '45000' set message_text = 'boom first'; select 1 as a; end"
        ))
        .await
        .unwrap();
        let call = format!("call `{n}`.sets_then_fail()");
        let e = s.execute(&call).await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::Query, "{kind:?}");
        assert!(e.message.contains("boom after two sets"), "{e:?}");

        let f = s.execute_with_received(&call).await.err().unwrap();
        assert_eq!(f.error.kind, ErrorKind::Query, "{kind:?}");
        assert!(f.error.message.contains("boom after two sets"), "{f:?}");
        let got = f.received.expect("the sets sent before the error");
        assert_eq!(cell(got.result.as_ref().unwrap()), CellValue::Int(1));
        assert_eq!(got.more.len(), 1, "{kind:?}");
        assert_eq!(cell(&got.more[0]), CellValue::Int(2));

        let f = s
            .execute_with_received(&format!("call `{n}`.fail_first()"))
            .await
            .err()
            .unwrap();
        assert!(f.error.message.contains("boom first"), "{f:?}");
        assert!(f.received.is_none(), "{kind:?}");
        let seven = s.execute("select 7").await.unwrap();
        assert_eq!(cell(seven.result.as_ref().unwrap()), CellValue::Int(7));
    }
}

/// Waits until connection `id` is in processlist state `state`, as `admin` sees it.
async fn wait_state(admin: &Arc<dyn Session>, id: i64, state: &str) {
    let sql = format!(
        "select count(*) from information_schema.PROCESSLIST where ID = {id} and STATE = '{state}'"
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let rs = admin.execute(&sql).await.unwrap().result.unwrap();
        if only(&rs)[0] == CellValue::Int(1) {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "connection {id} never reached state `{state}`"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// `KILL QUERY` while a procedure runs its second SELECT, its first set already sent
/// (#36): `Cancelled` (nothing received is kept with a cancel), and the session runs the
/// next statement. No timing: the second SELECT waits on a user lock the test holds.
#[tokio::test]
async fn mysql_cancel_during_the_second_result_set() {
    on_all_targets(|url, kind| async move {
        let (s, g) = open(&url, kind).await;
        let n = g.name.clone();
        let admin = connect_mysql(&params_from_url(&url, kind)).await.unwrap();
        s.execute(&format!(
            "create procedure `{n}`.wait_second(l varchar(64)) \
             begin select 1 as a; select get_lock(l, 60) as b; select 3 as c; end"
        ))
        .await
        .unwrap();
        let lock = format!("{}_second", unique_schema());
        hold_lock(&admin, &lock).await;
        let id = connection_id(&s).await;
        let s2 = s.clone();
        let sql = format!("call `{n}`.wait_second('{lock}')");
        let task = tokio::spawn(async move { s2.execute_with_received(&sql).await });
        wait_state(&admin, id, "User lock").await;
        s.canceller().cancel().await.unwrap();
        let res = tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("the cancelled CALL returns")
            .unwrap();
        match res {
            Err(f) => {
                assert_eq!(f.error.kind, ErrorKind::Cancelled, "{kind:?}: {f:?}");
                assert!(f.received.is_none(), "{kind:?}");
            }
            Ok(out) => panic!("{kind:?}: the cancelled CALL returned {out:?}"),
        }
        release_lock(&admin, &lock).await;
        let seven = s.execute("select 7").await.unwrap();
        assert_eq!(cell(seven.result.as_ref().unwrap()), CellValue::Int(7));
        s.close().await.unwrap();
        admin.close().await.unwrap();
    })
    .await;
}

// ---- information_schema reads of one database (#523) ----

/// The completion catalog statement before #523: `TABLES LEFT JOIN COLUMNS`. On MariaDB the
/// database constant did not reach the inner side of the outer join, so the server read
/// the columns of every database for it. The driver's read must give the same catalog.
const CATALOG_BEFORE_523: &str = "SELECT CAST(t.TABLE_NAME AS CHAR), CAST(t.TABLE_TYPE AS CHAR), \
     CAST(c.COLUMN_NAME AS CHAR), CAST(c.COLUMN_TYPE AS CHAR) \
     FROM information_schema.TABLES t \
     LEFT JOIN information_schema.COLUMNS c \
     ON c.TABLE_SCHEMA = t.TABLE_SCHEMA AND c.TABLE_NAME = t.TABLE_NAME \
     AND BINARY c.TABLE_NAME = BINARY t.TABLE_NAME \
     AND BINARY c.TABLE_SCHEMA = BINARY t.TABLE_SCHEMA \
     WHERE t.TABLE_SCHEMA = ? AND BINARY t.TABLE_SCHEMA = BINARY ? \
     AND t.TABLE_TYPE IN ('BASE TABLE', 'VIEW') \
     ORDER BY BINARY t.TABLE_NAME, c.ORDINAL_POSITION";

/// The foreign key statement of `table_info` before #523: on MariaDB the inner join's
/// `REFERENTIAL_CONSTRAINTS` side read the keys of every database. Same rows wanted.
const FOREIGN_KEYS_BEFORE_523: &str = "SELECT CAST(k.CONSTRAINT_NAME AS CHAR), \
     CAST(k.COLUMN_NAME AS CHAR), \
     CAST(k.REFERENCED_TABLE_SCHEMA AS CHAR), CAST(k.REFERENCED_TABLE_NAME AS CHAR), \
     CAST(k.REFERENCED_COLUMN_NAME AS CHAR), CAST(r.UPDATE_RULE AS CHAR), \
     CAST(r.DELETE_RULE AS CHAR) \
     FROM information_schema.KEY_COLUMN_USAGE k \
     JOIN information_schema.REFERENTIAL_CONSTRAINTS r \
     ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA \
     AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME AND r.TABLE_NAME = k.TABLE_NAME \
     WHERE k.TABLE_SCHEMA = ? AND k.TABLE_NAME = ? \
     AND k.REFERENCED_TABLE_NAME IS NOT NULL \
     ORDER BY k.CONSTRAINT_NAME, k.ORDINAL_POSITION";

fn quoted(ident: &str) -> String {
    format!("`{}`", ident.replace('`', "``"))
}

/// The driver's statement named `name` for the server `s`, its parameters bound to `db`
/// and `table`.
fn driver_read(s: &dyn Session, name: &str, db: &str, table: &str) -> Statement {
    let (_, sql, params) = one_database_reads(&s.server_version())
        .into_iter()
        .find(|(n, _, _)| *n == name)
        .unwrap_or_else(|| panic!("no read named {name}"));
    Statement {
        sql,
        params: params
            .into_iter()
            .map(|p| match p {
                ReadParam::Database => SqlParam::Text(db.to_string()),
                ReadParam::Table => SqlParam::Text(table.to_string()),
            })
            .collect(),
    }
}

fn text_or_null(v: &CellValue) -> Option<String> {
    match v {
        CellValue::Text(s) => Some(s.clone()),
        CellValue::Null => None,
        other => panic!("unexpected cell {other:?}"),
    }
}

/// The reference statement's rows, grouped as the driver groups its own: a table per
/// name, its columns in order with their types as the driver shows them, a table without
/// columns kept (one row with NULLs).
fn catalog_of(rs: &ResultSet) -> Vec<CatalogTable> {
    let mut out: Vec<CatalogTable> = Vec::new();
    for row in &rs.rows {
        let name = text_or_null(&row[0]).expect("table name");
        let kind = if text_or_null(&row[1]).as_deref() == Some("VIEW") {
            ObjectKind::View
        } else {
            ObjectKind::Table
        };
        if out.last().is_none_or(|t| t.name != name) {
            out.push(CatalogTable {
                name,
                kind,
                columns: Vec::new(),
            });
        }
        if let Some(column) = text_or_null(&row[2]) {
            out.last_mut().unwrap().columns.push(CatalogColumn {
                name: column,
                type_name: integer_type(&text_or_null(&row[3]).unwrap_or_default()),
            });
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[tokio::test]
async fn mysql_catalog_matches_the_outer_join_it_replaced() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("USE {}", quoted(n))).await.unwrap();
        let mut ddl = vec![
            "CREATE TABLE plain (id INT PRIMARY KEY, zeta TEXT, alpha INT)".to_string(),
            "CREATE TABLE gen (a INT, b INT AS (a * 2) VIRTUAL, c INT AS (a + 1) STORED)".into(),
            // Names that differ only by case are two tables here (lower_case_table_names 0).
            "CREATE TABLE `Mixed` (id INT)".into(),
            "CREATE TABLE `mixed` (id INT, x INT)".into(),
            "CREATE TABLE `we``ird` (`a.b` INT, `Mixed Case` INT, `col``q` INT)".into(),
            "CREATE TABLE `a.b` (`dot.col` INT)".into(),
            "CREATE TABLE `line\nbreak` (`col\nnl` INT, `ünï çödé` INT)".into(),
            // Four-byte UTF-8 in a column type (identifiers are three-byte on MariaDB).
            "CREATE TABLE four (id INT, e ENUM('\u{1F600}', '\u{1D518}', 'x''y') \
             CHARACTER SET utf8mb4)"
                .into(),
            "CREATE VIEW v AS SELECT id, zeta FROM plain".into(),
            // A view whose base table is gone has no columns: the reason the read keeps
            // objects without columns.
            "CREATE TABLE gone (id INT, x INT)".into(),
            "CREATE VIEW broken AS SELECT id, x FROM gone".into(),
            "DROP TABLE gone".into(),
            // MariaDB lists a session's temporary tables in `TABLES` (type `TEMPORARY`),
            // one of them under the name of a base table here; MySQL does not list them.
            "CREATE TEMPORARY TABLE tmp_only (q INT)".into(),
            "CREATE TEMPORARY TABLE mixed (z INT)".into(),
        ];
        if kind == DriverKind::MariaDb {
            // Neither a table nor a view for the catalog; their columns go nowhere.
            ddl.push("CREATE SEQUENCE seq".into());
            ddl.push("CREATE TABLE hist (id INT, h INT) WITH SYSTEM VERSIONING".into());
        } else {
            // MySQL 8.4 takes a four-byte character in a table name (and stores it as `?`).
            ddl.push("CREATE TABLE `emoji \u{1F600}` (id INT)".into());
        }
        for sql in &ddl {
            s.execute(sql)
                .await
                .unwrap_or_else(|e| panic!("{kind:?} {sql}: {e:?}"));
        }
        let before = s
            .query_full(&Statement {
                sql: CATALOG_BEFORE_523.into(),
                params: vec![SqlParam::Text(n.clone()), SqlParam::Text(n.clone())],
            })
            .await
            .unwrap();
        let want = catalog_of(&before);
        let got = s.catalog(Some(n)).await.unwrap();
        assert_eq!(got.schema.as_deref(), Some(n.as_str()), "{kind:?}");
        // The statement it replaced left out the system-versioned table (#545): the same
        // catalog apart from that one.
        let without_hist: Vec<CatalogTable> =
            got.tables.iter().filter(|t| t.name != "hist").cloned().collect();
        assert_eq!(without_hist, want, "{kind:?}");
        assert_eq!(s.catalog(None).await.unwrap(), got, "{kind:?}");

        // The comparison covers the cases it is meant to.
        let table = |name: &str| {
            got.tables
                .iter()
                .find(|t| t.name == name)
                .unwrap_or_else(|| panic!("{kind:?}: {name} missing in {:?}", got.tables))
        };
        let names = |t: &CatalogTable| t.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(table("plain")), ["id", "zeta", "alpha"], "{kind:?}");
        assert_eq!(names(table("gen")), ["a", "b", "c"], "{kind:?}");
        assert_eq!(names(table("mixed")), ["id", "x"], "{kind:?}");
        assert_eq!(names(table("Mixed")), ["id"], "{kind:?}");
        assert_eq!(names(table("line\nbreak")), ["col\nnl", "ünï çödé"], "{kind:?}");
        assert_eq!(names(table("we`ird")), ["a.b", "Mixed Case", "col`q"], "{kind:?}");
        assert!(table("four").columns[1].type_name.starts_with("enum("), "{kind:?}");
        assert_eq!(table("v").kind, ObjectKind::View, "{kind:?}");
        assert_eq!(table("broken").kind, ObjectKind::View, "{kind:?}");
        assert!(table("broken").columns.is_empty(), "{kind:?}");
        for absent in ["seq", "tmp_only"] {
            assert!(got.tables.iter().all(|t| t.name != absent), "{kind:?} {absent}");
        }
        // A system-versioned table is a table, with its declared columns only (#545).
        if kind == DriverKind::MariaDb {
            assert_eq!(table("hist").kind, ObjectKind::Table, "{kind:?}");
            assert_eq!(names(table("hist")), ["id", "h"], "{kind:?}");
        } else {
            assert!(got.tables.iter().all(|t| t.name != "hist"), "{kind:?}");
        }
    }
}

#[tokio::test]
async fn mysql_foreign_keys_match_the_join_they_replaced() {
    for (url, kind) in targets() {
        // Another database with a key of the same name on a table of the same name: a read
        // that looked beyond `n` would pick it up. Declared first, so that `n`, whose table
        // `r` references this one, is dropped before it.
        let other = TestDb {
            params: params_from_url(&url, kind),
            name: unique_schema(),
        };
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        let o = &other.name;
        s.execute(&format!("CREATE DATABASE {}", quoted(o)))
            .await
            .unwrap();
        let ddl = [
            format!("CREATE TABLE {}.t2 (id INT PRIMARY KEY)", quoted(o)),
            format!(
                "CREATE TABLE {}.c (id INT PRIMARY KEY, x INT, \
                 CONSTRAINT aa FOREIGN KEY (x) REFERENCES t2 (id))",
                quoted(o)
            ),
            format!("USE {}", quoted(n)),
            "CREATE TABLE p (id INT, k INT, PRIMARY KEY (id, k))".into(),
            "CREATE TABLE q (id INT PRIMARY KEY)".into(),
            "CREATE TABLE c (id INT PRIMARY KEY, p1 INT, p2 INT, q1 INT, s INT, \
             CONSTRAINT zz FOREIGN KEY (p1, p2) REFERENCES p (id, k) ON DELETE CASCADE, \
             CONSTRAINT aa FOREIGN KEY (q1) REFERENCES q (id) ON UPDATE SET NULL, \
             CONSTRAINT `self` FOREIGN KEY (s) REFERENCES c (id))"
                .into(),
            format!(
                "CREATE TABLE r (id INT PRIMARY KEY, y INT, \
                 CONSTRAINT r_other FOREIGN KEY (y) REFERENCES {}.t2 (id))",
                quoted(o)
            ),
            "CREATE TABLE `o``dd.x\ny` (id INT PRIMARY KEY, `p.1` INT, \
             CONSTRAINT `k``e.y` FOREIGN KEY (`p.1`) REFERENCES q (id) ON DELETE SET NULL)"
                .into(),
        ];
        for sql in &ddl {
            s.execute(sql)
                .await
                .unwrap_or_else(|e| panic!("{kind:?} {sql}: {e:?}"));
        }
        for table in ["c", "r", "o`dd.x\ny", "p", "no_such_table"] {
            let before = s
                .query_full(&Statement {
                    sql: FOREIGN_KEYS_BEFORE_523.into(),
                    params: vec![SqlParam::Text(n.clone()), SqlParam::Text(table.into())],
                })
                .await
                .unwrap();
            let now = s
                .query_full(&driver_read(&*s, "foreign keys", n, table))
                .await
                .unwrap();
            assert_eq!(now.rows, before.rows, "{kind:?} {table}");
            let expected = match table {
                "c" => 4,
                "r" | "o`dd.x\ny" => 1,
                _ => 0,
            };
            assert_eq!(now.rows.len(), expected, "{kind:?} {table}: {:?}", now.rows);
        }
    }
}

/// The plan guard of #523: MariaDB's `EXPLAIN` says how many databases it reads for each
/// `information_schema` view ("Scanned 0 databases" for one table, "Scanned 1 database",
/// "Scanned all databases"). None of the driver's one-database reads may read them all.
/// MySQL 8 reads its data dictionary through indexes and says nothing of the kind: there
/// the statements are only checked to run with their parameters.
#[tokio::test]
async fn mysql_one_database_reads_scan_that_database_only() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("USE {}", quoted(n))).await.unwrap();
        s.execute("CREATE TABLE p (id INT PRIMARY KEY)").await.unwrap();
        s.execute(
            "CREATE TABLE c (id INT PRIMARY KEY, p_id INT, j LONGTEXT CHECK (json_valid(j)), \
             CONSTRAINT c_p FOREIGN KEY (p_id) REFERENCES p (id))",
        )
        .await
        .unwrap();
        let mariadb = kind == DriverKind::MariaDb;
        let reads = one_database_reads(&s.server_version());
        assert!(reads.len() >= 8, "{kind:?}");
        for (name, sql, _) in &reads {
            let read = driver_read(&*s, name, n, "c");
            let plan = s
                .query(&Statement {
                    sql: format!("EXPLAIN {}", read.sql),
                    params: read.params,
                })
                .await
                .unwrap_or_else(|e| panic!("{kind:?} {name}: {e:?}"));
            assert!(!plan.rows.is_empty(), "{kind:?} {name}");
            if !mariadb {
                continue;
            }
            let notes: Vec<String> = plan
                .rows
                .iter()
                .filter_map(|row| match row.last() {
                    Some(CellValue::Text(extra)) => Some(extra.clone()),
                    _ => None,
                })
                .collect();
            assert!(
                notes.iter().all(|e| !e.contains("Scanned all databases")),
                "{name}: {notes:?}"
            );
            // `ROUTINES` is read from `mysql.proc` and says nothing of databases; sorted by
            // the server (a filesort), it reads every row of `mysql.proc` (#545, counted in
            // `mysql_routines_read_that_database_only`).
            if sql.contains("information_schema.ROUTINES") {
                assert!(notes.iter().all(|e| !e.contains("filesort")), "{name}: {notes:?}");
            }
            // Each view says how far it looks, so the check above is not empty.
            let views = sql.matches("information_schema.").count()
                - sql.matches("information_schema.ROUTINES").count();
            let scoped = notes
                .iter()
                .filter(|e| e.contains("Scanned 0 databases") || e.contains("Scanned 1 database"))
                .count();
            assert_eq!(scoped, views, "{name}: {notes:?}");
        }
        if !mariadb {
            eprintln!(
                "{kind:?}: no database scan reported in EXPLAIN (data dictionary): \
                 plans not checked, statements run"
            );
        }
    }
}

/// The `Handler_read_%` counters of the session `s` that are not zero, by name.
async fn handler_reads(s: &dyn Session) -> Vec<(String, u64)> {
    let rs = s
        .query(&Statement {
            sql: "SHOW SESSION STATUS LIKE 'Handler_read%'".into(),
            params: vec![],
        })
        .await
        .unwrap();
    rs.rows
        .iter()
        .filter_map(|r| {
            let name = text_or_null(&r[0])?;
            let value: u64 = text_or_null(&r[1])?.parse().ok()?;
            (value > 0).then_some((name, value))
        })
        .collect()
}

/// #545: `list_routines` reads the routines of its database, not those of the server. Two
/// other databases hold 40 procedures each, one sorted before and one after; the read may
/// step through the rows of its own database only. No timing: the server's own counters.
#[tokio::test]
async fn mysql_routines_read_that_database_only() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        let others: Vec<TestDb> = [format!("s{n}"), format!("{n}z")]
            .into_iter()
            .map(|name| TestDb {
                params: params_from_url(&url, kind),
                name,
            })
            .collect();
        for o in &others {
            s.execute(&format!("CREATE DATABASE {}", quoted(&o.name)))
                .await
                .unwrap();
            for k in 0..40 {
                s.execute(&format!("CREATE PROCEDURE {}.pr{k}() SELECT 1", quoted(&o.name)))
                    .await
                    .unwrap();
            }
        }
        s.execute(&format!("USE {}", quoted(n))).await.unwrap();
        s.execute("CREATE PROCEDURE p_one() SELECT 1").await.unwrap();
        s.execute("CREATE FUNCTION f_one() RETURNS INT DETERMINISTIC RETURN 1")
            .await
            .unwrap();

        s.execute("FLUSH STATUS").await.unwrap();
        let routines = s.list_routines(Some(n)).await.unwrap();
        let reads = handler_reads(&*s).await;
        let names: Vec<&str> = routines.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["f_one", "p_one"], "{kind:?}");
        let count = |name: &str| {
            reads
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map_or(0, |(_, v)| *v)
        };
        // MariaDB: one key lookup, then the rows of `n` (before #545: a full index scan,
        // `Handler_read_first` and a `Handler_read_next` per routine of the server).
        // MySQL 8: index reads in its data dictionary, a few rows either way.
        assert!(count("Handler_read_next") < 10, "{kind:?}: {reads:?}");
        if kind == DriverKind::MariaDb {
            assert_eq!(count("Handler_read_first"), 0, "{kind:?}: {reads:?}");
            assert_eq!(count("Handler_read_key"), 1, "{kind:?}: {reads:?}");
        }
    }
}

/// #701: a MariaDB package and its body each add a `ROUTINES` row (`PACKAGE`, `PACKAGE BODY`);
/// neither is a function or a procedure, so `list_routines` leaves them out. Created through
/// `mysql_async` under `sql_mode=ORACLE` set for that connection only (the single-statement
/// guard of `execute` refuses the package syntax).
#[tokio::test]
async fn mariadb_packages_are_not_listed_as_routines() {
    let Some((url, kind)) = targets().into_iter().find(|(_, k)| *k == DriverKind::MariaDb) else {
        return;
    };
    let (s, g) = open(&url, kind).await;
    let n = &g.name;
    let p = params_from_url(&url, kind);
    let opts = mysql_async::OptsBuilder::default()
        .ip_or_hostname(p.host.clone())
        .tcp_port(p.port)
        .user(Some(p.user.clone()))
        .pass(p.password.clone())
        .db_name(Some(n.clone()))
        .prefer_socket(false);
    let mut conn = mysql_async::Conn::new(opts).await.unwrap();
    conn.query_drop("SET SESSION sql_mode = 'ORACLE'").await.unwrap();
    conn.query_drop("CREATE PACKAGE pk AS FUNCTION one RETURN INT; END")
        .await
        .unwrap();
    conn.query_drop("CREATE PACKAGE BODY pk AS FUNCTION one RETURN INT AS BEGIN RETURN 1; END; END")
        .await
        .unwrap();
    conn.query_drop("CREATE PROCEDURE p_one() AS BEGIN NULL; END").await.unwrap();
    conn.disconnect().await.unwrap();
    s.execute(&format!("USE {}", quoted(n))).await.unwrap();
    s.execute("CREATE FUNCTION f_one() RETURNS INT DETERMINISTIC RETURN 1")
        .await
        .unwrap();

    // The server does list both rows: the test would pass for nothing otherwise.
    let rs = s
        .execute(&format!(
            "SELECT ROUTINE_TYPE FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = '{n}' \
             AND ROUTINE_NAME = 'pk' ORDER BY ROUTINE_TYPE"
        ))
        .await
        .unwrap()
        .result
        .unwrap();
    assert_eq!(rs.rows.len(), 2, "{:?}", rs.rows);

    let got: Vec<(String, RoutineKind)> = s
        .list_routines(Some(n))
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.name, r.kind))
        .collect();
    assert_eq!(
        got,
        [
            ("f_one".to_string(), RoutineKind::Function),
            ("p_one".to_string(), RoutineKind::Procedure)
        ]
    );
}

/// Open InnoDB transactions of connection `id`, as `admin` sees them
/// (`information_schema.innodb_trx`, on both servers).
async fn open_transactions(admin: &Arc<dyn Session>, id: i64) -> CellValue {
    let sql = format!(
        "select count(*) from information_schema.innodb_trx where trx_mysql_thread_id = {id}"
    );
    only(&admin.execute(&sql).await.unwrap().result.unwrap())[0].clone()
}

/// What `retry::until_through` and the drivers' rollbacks rely on, checked on the servers
/// (#815): a `KILL QUERY` never refuses a `ROLLBACK`. Sent to the idle connection just
/// before it, the `ROLLBACK` goes through; landing while a long `ROLLBACK` runs (its undo
/// is not interruptible), the `ROLLBACK` still answers OK once done, and no transaction
/// is left. Only a cancel that reaches a statement doing work gets 1317.
#[tokio::test]
async fn mysql_kill_query_never_refuses_a_rollback() {
    on_all_targets(|url, kind| async move {
        let (admin, g) = open(&url, kind).await;
        let mut p = params_from_url(&url, kind);
        p.database = Some(g.name.clone());
        let s = connect_mysql(&p).await.unwrap();
        s.execute("create table t (id int primary key auto_increment, v char(200)) engine=InnoDB")
            .await
            .unwrap();
        let id = connection_id(&s).await;

        // Sent while the connection is idle inside the transaction.
        s.execute("start transaction").await.unwrap();
        s.execute("insert into t (v) values ('a')").await.unwrap();
        admin.execute(&format!("KILL QUERY {id}")).await.unwrap();
        s.execute("ROLLBACK").await.unwrap();
        assert_eq!(open_transactions(&admin, id).await, CellValue::Int(0), "{kind:?}");

        // Landing while a long ROLLBACK runs (2^17 rows to take back).
        s.execute("start transaction").await.unwrap();
        s.execute("insert into t (v) values (repeat('x', 200))").await.unwrap();
        for _ in 0..17 {
            s.execute("insert into t (v) select v from t").await.unwrap();
        }
        let s2 = s.clone();
        let rollback = tokio::spawn(async move { s2.execute("ROLLBACK").await });
        wait_running(&admin, id, "ROLLBACK").await;
        admin.execute(&format!("KILL QUERY {id}")).await.unwrap();
        let out = rollback.await.unwrap();
        assert!(out.is_ok(), "{kind:?}: {:?}", out.map(|_| ()));
        assert_eq!(open_transactions(&admin, id).await, CellValue::Int(0), "{kind:?}");
        let rows = s.execute("select count(*) from t").await.unwrap();
        assert_eq!(only(&rows.result.unwrap())[0], CellValue::Int(0), "{kind:?}");
        assert!(!s.is_lost());
        s.close().await.unwrap();
    })
    .await;
}

/// A grid commit whose lock-wait restore fails for good (here the saved value was
/// overwritten with text the server refuses, 1232, twice): the session would keep the
/// commit's short `innodb_lock_wait_timeout` for the user's later statements, so it is
/// flagged lost and its connection dropped (#815), the commit's own outcome kept.
#[tokio::test]
async fn mysql_apply_with_a_failed_lock_wait_restore_loses_the_session() {
    for (url, kind) in targets() {
        let (_admin, g) = open(&url, kind).await;
        let mut p = params_from_url(&url, kind);
        p.database = Some(g.name.clone());
        let s = connect_mysql(&p).await.unwrap();
        let spoil = Statement {
            sql: "set @__tablemax_lock_wait = 'not a number'".into(),
            params: vec![],
        };
        let out = s.apply(&[spoil], &[false]).await.unwrap();
        assert!(out.applied, "{kind:?}: {out:?}");
        assert!(s.is_lost(), "{kind:?}: kept with the commit's lock wait");
        let e = s.execute("select 1").await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost, "{kind:?}");
    }
}

/// `completion_type` turns a plain `COMMIT` / `ROLLBACK` into `AND CHAIN` (1: a new
/// transaction opens at once) or `RELEASE` (2: the server closes the session). A grid
/// commit ends its own transaction whatever the session's value: the session is left
/// outside any transaction and open, after a `COMMIT` and after a `ROLLBACK` (#820).
#[tokio::test]
async fn mysql_apply_ignores_completion_type() {
    for (url, kind) in targets() {
        let (s, g) = open(&url, kind).await;
        let n = &g.name;
        s.execute(&format!("create table `{n}`.t(a int primary key)"))
            .await
            .unwrap();
        let insert = |v: i64| tablemax_lib::driver::query::Statement {
            sql: format!("insert into `{n}`.t values ({v})"),
            params: vec![],
        };
        // The probe sees an open transaction.
        s.execute("START TRANSACTION").await.unwrap();
        assert!(mysql_in_transaction(s.as_ref(), kind).await, "{url}");
        s.execute("ROLLBACK").await.unwrap();
        assert!(!mysql_in_transaction(s.as_ref(), kind).await, "{url}");
        for completion_type in [0, 1, 2] {
            let label = format!("{url} completion_type = {completion_type}");
            s.execute(&format!("SET SESSION completion_type = {completion_type}"))
                .await
                .unwrap_or_else(|e| panic!("{label}: {}", e.message));
            // COMMIT.
            let fresh = 10 * completion_type;
            assert!(s.apply(&[insert(fresh)], &[false]).await.unwrap().applied, "{label}");
            assert!(!s.is_lost(), "{label}: commit");
            assert!(!mysql_in_transaction(s.as_ref(), kind).await, "{label}: commit");
            // ROLLBACK: the second row is a duplicate.
            let out = s
                .apply(&[insert(fresh + 1), insert(fresh)], &[false, false])
                .await;
            assert!(!out.is_ok_and(|o| o.applied), "{label}: duplicate");
            assert!(!s.is_lost(), "{label}: rollback");
            assert!(!mysql_in_transaction(s.as_ref(), kind).await, "{label}: rollback");
        }
        let rs = s
            .execute(&format!("select count(*) from `{n}`.t"))
            .await
            .unwrap();
        assert_eq!(only(rs.result.as_ref().unwrap())[0], CellValue::Int(3), "{url}");
    }
}

/// Whether the session is inside a transaction, asked on the session itself. MariaDB has
/// `@@in_transaction`. MySQL refuses to change the characteristics of the next transaction
/// while one is open (error 1568); outside one, `SET TRANSACTION ISOLATION LEVEL
/// REPEATABLE READ` only restates the default. (`information_schema.innodb_trx` does not
/// list a transaction that wrote nothing.)
async fn mysql_in_transaction(s: &dyn Session, kind: DriverKind) -> bool {
    let mariadb = kind == DriverKind::MariaDb;
    let sql = if mariadb {
        "SELECT @@in_transaction"
    } else {
        "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ"
    };
    match s.execute(sql).await {
        Ok(rs) if mariadb => only(rs.result.as_ref().unwrap())[0] != CellValue::Int(0),
        Ok(_) => false,
        Err(e) if e.message.contains("while a transaction is in progress") => true,
        Err(e) => panic!("{sql}: {}", e.message),
    }
}
