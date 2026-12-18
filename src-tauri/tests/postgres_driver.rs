mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{params_from_url, percent_decode, pg_locale_url, pg_urls, ssl, tls_file, unique_schema};
use tablemax_lib::driver::postgres::connect_postgres;
use tablemax_lib::driver::query::{
    Filter, FilterCombine, FilterOp, SqlParam, Statement, build_filtered_count, build_page,
    read_count,
};
use tablemax_lib::driver::tls::{CERT_UNTRUSTED, CERT_WRONG_HOST, SslConfig, SslMode};
use tablemax_lib::driver::{
    ConnectParams, DbObject, DriverKind, ObjectKind, ObjectRef, PageRequest, ResultSet, RowCount,
    Session, SortDir,
};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::traffic::Traffic;
use tablemax_lib::value::{CellValue, MAX_RESULT_ROWS, TEXT_PREVIEW_CHARS, bytes_value};

/// One page the way the manager builds it: metadata, `build_page`, `query`.
async fn page(s: &dyn Session, req: PageRequest) -> ResultSet {
    let info = s.table_info(&req.object).await.unwrap();
    let stmt = build_page(s.dialect(), &info, &req).unwrap();
    s.query(&stmt).await.unwrap()
}

/// Creates a unique schema and drops it on drop, even when an assertion fails.
struct TestSchema {
    params: ConnectParams,
    name: String,
}

impl Drop for TestSchema {
    fn drop(&mut self) {
        let params = self.params.clone();
        let sql = format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", self.name);
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                if let Ok(s) = connect_postgres(&params).await {
                    let _ = s.execute(&sql).await;
                    let _ = s.close().await;
                }
            });
        })
        .join();
    }
}

async fn open(url: &str) -> (Arc<dyn Session>, TestSchema) {
    let params = params_from_url(url, DriverKind::Postgres);
    let s = connect_postgres(&params).await.unwrap();
    let name = unique_schema();
    s.execute(&format!("CREATE SCHEMA \"{name}\""))
        .await
        .unwrap();
    (s, TestSchema { params, name })
}

fn only(rs: &ResultSet) -> Vec<CellValue> {
    assert_eq!(rs.rows.len(), 1);
    rs.rows[0].clone()
}

#[tokio::test]
async fn pg_maps_types_exactly() {
    for url in pg_urls() {
        let (s, _g) = open(&url).await;
        let out = s
            .execute(
                "select 1::int8, 9223372036854775807::int8, \
                 12345678901234567890.1234567890::numeric(38,10), 'NaN'::float8, true, \
                 '{\"a\":1}'::jsonb, '\\x00ff'::bytea, ''::text, null::text, \
                 '2026-10-16 12:00:00+00'::timestamptz",
            )
            .await
            .unwrap();
        let row = only(out.result.as_ref().unwrap());
        assert_eq!(row[0], CellValue::Int(1));
        // Beyond 2^53 an int travels as exact digits (JS numbers would round it).
        assert_eq!(row[1], CellValue::BigInt("9223372036854775807".into()));
        assert_eq!(
            row[2],
            CellValue::Decimal("12345678901234567890.1234567890".into())
        );
        assert_eq!(row[3], CellValue::Text("NaN".into()));
        assert_eq!(row[4], CellValue::Bool(true));
        assert_eq!(row[5], CellValue::Json(r#"{"a": 1}"#.into()));
        assert_eq!(
            row[6],
            CellValue::Bytes {
                len: 2,
                hex_preview: "00ff".into()
            }
        );
        assert_eq!(row[7], CellValue::Text(String::new()));
        assert_eq!(row[8], CellValue::Null);
        assert!(matches!(row[9], CellValue::Temporal(_)), "{:?}", row[9]);
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn pg_maps_other_types_as_text_and_floats() {
    for url in pg_urls() {
        let (s, _g) = open(&url).await;
        let out = s
            .execute(
                "select 1.5::float8, 0.1::float4, 'Infinity'::float8, 7::int2, \
                 '3f2504e0-4f89-11d3-9a0c-0305e82c3301'::uuid, '10.0.0.1'::inet, \
                 array[1,2]::int4[], interval '1 day', date '2026-10-16', 'ab'::varchar, 'x'::char(3)",
            )
            .await
            .unwrap();
        let row = only(out.result.as_ref().unwrap());
        assert_eq!(row[0], CellValue::Float(1.5));
        assert!(matches!(row[1], CellValue::Float(_)));
        assert_eq!(row[2], CellValue::Text("Infinity".into()));
        assert_eq!(row[3], CellValue::Int(7));
        assert_eq!(
            row[4],
            CellValue::Text("3f2504e0-4f89-11d3-9a0c-0305e82c3301".into())
        );
        assert_eq!(row[5], CellValue::Text("10.0.0.1".into()));
        assert_eq!(row[6], CellValue::Text("{1,2}".into()));
        assert_eq!(row[7], CellValue::Temporal("1 day".into()));
        assert_eq!(row[8], CellValue::Temporal("2026-10-16".into()));
        assert_eq!(row[9], CellValue::Text("ab".into()));
        assert_eq!(row[10], CellValue::Text("x  ".into()));
        assert_eq!(out.result.unwrap().columns[0].type_name, "float8");
    }
}

#[tokio::test]
async fn pg_execute_reports_rows_affected() {
    for url in pg_urls() {
        let (s, g) = open(&url).await;
        let n = &g.name;
        s.execute(&format!("create table \"{n}\".a (id int)"))
            .await
            .unwrap();
        let ins = s
            .execute(&format!(
                "insert into \"{n}\".a select generate_series(1,7)"
            ))
            .await
            .unwrap();
        assert!(ins.result.is_none());
        assert_eq!(ins.rows_affected, Some(7));
        let err = s.execute("selec 1").await.err().unwrap();
        assert_eq!(err.kind, ErrorKind::Query);
    }
}

#[tokio::test]
async fn pg_lists_schemas_and_objects() {
    for url in pg_urls() {
        let (s, g) = open(&url).await;
        let n = &g.name;
        s.execute(&format!("create table \"{n}\".t (id int primary key)"))
            .await
            .unwrap();
        s.execute(&format!("create view \"{n}\".v as select * from \"{n}\".t"))
            .await
            .unwrap();
        let schemas = s.list_schemas().await.unwrap();
        assert!(schemas.contains(n));
        assert!(schemas.contains(&"public".to_string()));
        for hidden in ["pg_catalog", "information_schema"] {
            assert!(!schemas.iter().any(|x| x == hidden));
        }
        assert!(!schemas.iter().any(|x| x.starts_with("pg_toast")));
        let objs = s.list_objects(Some(n)).await.unwrap();
        assert_eq!(
            objs,
            vec![
                DbObject {
                    schema: Some(n.clone()),
                    name: "t".into(),
                    kind: ObjectKind::Table
                },
                DbObject {
                    schema: Some(n.clone()),
                    name: "v".into(),
                    kind: ObjectKind::View
                },
            ]
        );
    }
}

#[tokio::test]
async fn pg_fetch_page_sort_desc_and_count() {
    for url in pg_urls() {
        let (s, g) = open(&url).await;
        let n = &g.name;
        s.execute(&format!("create table \"{n}\".n (id int)"))
            .await
            .unwrap();
        s.execute(&format!(
            "insert into \"{n}\".n select generate_series(1,25)"
        ))
        .await
        .unwrap();
        let obj = ObjectRef {
            schema: Some(n.clone()),
            name: "n".into(),
        };
        let rs = page(
            &*s,
            PageRequest {
                object: obj.clone(),
                limit: 5,
                offset: 0,
                sort: Some(("id".into(), SortDir::Desc)),
                filters: vec![],
                combine: FilterCombine::And,
            },
        )
        .await;
        let ids: Vec<_> = rs.rows.iter().map(|r| r[0].clone()).collect();
        let want: Vec<_> = (21..=25).rev().map(CellValue::Int).collect();
        assert_eq!(ids, want);
        assert!(!rs.truncated);
        assert_eq!(
            s.count_rows(&obj, 500_000).await.unwrap(),
            RowCount::Exact(25)
        );
        // Never analyzed (-1/0) or below threshold: exact. Above threshold after ANALYZE: estimate.
        s.execute(&format!("analyze \"{n}\".n")).await.unwrap();
        assert_eq!(
            s.count_rows(&obj, 10).await.unwrap(),
            RowCount::Estimate(25)
        );
        assert_eq!(s.count_rows(&obj, 25).await.unwrap(), RowCount::Exact(25));
    }
}

/// The startup answer of a server that refuses the login with SQLSTATE 28000, raised from
/// `routine` (what PostgreSQL sends: `ErrorResponse`, severity FATAL, then it closes).
fn refused_login_reply(routine: &str, message: &str) -> Vec<u8> {
    let mut fields = Vec::new();
    for (code, value) in [
        (b'S', "FATAL"),
        (b'V', "FATAL"),
        (b'C', "28000"),
        (b'M', message),
        (b'F', "auth.c"),
        (b'R', routine),
    ] {
        fields.push(code);
        fields.extend_from_slice(value.as_bytes());
        fields.push(0);
    }
    fields.push(0);
    let mut reply = vec![b'E'];
    reply.extend_from_slice(&(fields.len() as u32 + 4).to_be_bytes());
    reply.extend_from_slice(&fields);
    reply
}

/// A server whose `pg_hba.conf` has no line for the client (or a `reject` line) answers
/// the startup with 28000 from `ClientAuthentication`, before any password exchange (#717):
/// a connection error with the server's text and what to check, never the password
/// prompt. A failed authentication method (LDAP, PAM… `auth_failed`) stays `Auth`. The
/// test stack's server cannot be given such a rule without changing the configuration the
/// other tests share, so a fake server answers here; `pg_client_cert_auth` meets a real
/// refusal of the same family (a required client certificate).
#[tokio::test]
async fn pg_access_rule_refusal_is_not_a_password_prompt() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let hba = "no pg_hba.conf entry for host \"172.17.0.1\", user \"app\", database \"shop\", \
               no encryption";
    for (routine, message, kind) in [
        ("ClientAuthentication", hba, ErrorKind::Connection),
        (
            "auth_failed",
            "LDAP authentication failed for user \"app\"",
            ErrorKind::Auth,
        ),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let reply = refused_login_reply(routine, message);
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            // The startup message (TLS off: no SSL request first), then the refusal.
            let len = s.read_u32().await.unwrap();
            let mut body = vec![0u8; len as usize - 4];
            s.read_exact(&mut body).await.unwrap();
            s.write_all(&reply).await.unwrap();
            s.shutdown().await.unwrap();
        });
        let mut p = params_from_url(
            &format!("postgres://app:tablemax@127.0.0.1:{port}/shop"),
            DriverKind::Postgres,
        );
        p.ssl = ssl(SslMode::Disable, None);
        let err = connect_postgres(&p).await.err().expect("must fail");
        server.await.unwrap();
        assert_eq!(err.kind, kind, "{routine}: {}", err.message);
        assert!(err.message.starts_with(message), "{}", err.message);
        if kind == ErrorKind::Connection {
            assert!(err.message.contains("not a password"), "{}", err.message);
        }
    }
}

#[tokio::test]
async fn pg_wrong_password_is_auth_error() {
    for url in pg_urls() {
        let mut params = params_from_url(&url, DriverKind::Postgres);
        params.password = Some("definitely-wrong".into());
        let err = connect_postgres(&params).await.err().expect("must fail");
        assert_eq!(err.kind, ErrorKind::Auth, "{}", err.message);
    }
}

#[tokio::test]
async fn pg_unreachable_host_is_connection_error() {
    let mut params = params_from_url(&pg_urls()[0], DriverKind::Postgres);
    params.port = 1;
    let err = connect_postgres(&params).await.err().expect("must fail");
    assert_eq!(err.kind, ErrorKind::Connection, "{}", err.message);
}

/// Runs `select pg_sleep(30)` and cancels it: must end as `Cancelled` well within 4 s,
/// and the session must stay usable.
async fn assert_sleep_is_cancelled(s: &Arc<dyn Session>) {
    let canceller = s.canceller();
    let start = std::time::Instant::now();
    let s2 = s.clone();
    let task = tokio::spawn(async move { s2.execute("select pg_sleep(30)").await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    // A stale cancel on PG is harmless: keep cancelling until the query returns.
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
    assert_eq!(res.err().unwrap().kind, ErrorKind::Cancelled);
    assert!(start.elapsed() < Duration::from_secs(4));
    assert!(s.execute("select 1").await.is_ok());
}

#[tokio::test]
async fn pg_cancel_long_query() {
    for url in pg_urls() {
        let (s, _g) = open(&url).await;
        assert_sleep_is_cancelled(&s).await;
    }
}

#[tokio::test]
async fn pg_terminated_backend_reports_connection_lost() {
    for url in pg_urls() {
        let (s, _g) = open(&url).await;
        let pid = match &only(
            &s.execute("select pg_backend_pid()")
                .await
                .unwrap()
                .result
                .unwrap(),
        )[0]
        {
            CellValue::Int(p) => *p,
            other => panic!("pid: {other:?}"),
        };
        let admin = connect_postgres(&params_from_url(&url, DriverKind::Postgres))
            .await
            .unwrap();
        admin
            .execute(&format!("select pg_terminate_backend({pid})"))
            .await
            .unwrap();
        let res = tokio::time::timeout(Duration::from_secs(5), s.execute("select 1"))
            .await
            .expect("call hung after backend termination");
        assert_eq!(res.err().unwrap().kind, ErrorKind::ConnectionLost);
        // And it stays lost.
        let again = tokio::time::timeout(Duration::from_secs(5), s.execute("select 1"))
            .await
            .expect("hung");
        assert_eq!(again.err().unwrap().kind, ErrorKind::ConnectionLost);
    }
}

#[tokio::test]
async fn pg_execute_rejects_multiple_statements() {
    for url in pg_urls() {
        let (s, g) = open(&url).await;
        let n = &g.name;
        let e = s.execute("select 1; select 2").await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::Invalid);
        let e = s
            .execute(&format!(
                "create table \"{n}\".x(a int); insert into \"{n}\".x values (1)"
            ))
            .await
            .err()
            .unwrap();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(s.list_objects(Some(n)).await.unwrap().is_empty());
    }
}

/// The refusal of several statements is recognised from the SQLSTATE and the server
/// routine, not from the message text, and a missing table or a syntax error carry their
/// SQLSTATE (#441). The matrix's image (`postgres:16-alpine`) ships no translated message
/// catalogue, so every message here is English: the language independence is proved by
/// [`pg_errors_are_classified_on_a_french_server`] (#715), the classifier's unit tests
/// (`driver::postgres`) cover the codes on their own.
#[tokio::test]
async fn pg_multiple_statements_refusal_is_recognised_by_code_and_routine() {
    for url in pg_urls() {
        let (s, g) = open(&url).await;
        let n = &g.name;
        let missing = s
            .execute(&format!("select * from \"{n}\".nope"))
            .await
            .err()
            .unwrap();
        assert_eq!(missing.kind, ErrorKind::Query);
        assert_eq!(missing.sqlstate.as_deref(), Some("42P01"));

        let e = s.execute("select 1; select 2").await.err().unwrap();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, "execute accepts exactly one statement")
        );
        // A plain syntax error stays the server's own error.
        let e = s.execute("selec 1").await.err().unwrap();
        assert_eq!((e.kind, e.sqlstate.as_deref()), (ErrorKind::Query, Some("42601")));
        let _ = s.close().await;
    }
}

/// The same classification on a server whose messages really are in French (`pg16fr`, #715;
/// skipped with a message when `TABLEMAX_TEST_PG_LOCALE_URL` is not set): the codes and the
/// driver's own wording do not move, the server's text is its own.
#[tokio::test]
async fn pg_errors_are_classified_on_a_french_server() {
    let Some(url) = pg_locale_url() else { return };
    let (s, g) = open(&url).await;
    let n = &g.name;
    // The server really speaks French, else the rest proves nothing.
    let missing = s
        .execute(&format!("select * from \"{n}\".nope"))
        .await
        .err()
        .unwrap();
    assert_eq!(missing.kind, ErrorKind::Query);
    assert_eq!(missing.sqlstate.as_deref(), Some("42P01"));
    assert!(
        missing.message.contains("n'existe pas"),
        "the server answered in English: {}",
        missing.message
    );

    let e = s.execute("select 1; select 2").await.err().unwrap();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Invalid, "execute accepts exactly one statement")
    );
    let e = s.execute("select 1, 2; select 3").await.err().unwrap();
    assert_eq!(e.kind, ErrorKind::Invalid, "{e:?}");

    let e = s.execute("selec 1").await.err().unwrap();
    assert_eq!((e.kind, e.sqlstate.as_deref()), (ErrorKind::Query, Some("42601")));
    assert!(e.message.contains("syntaxe"), "{}", e.message);
    let _ = s.close().await;
}

/// A table the role may not read: the server's refusal (42501) stays a query error, as on
/// MySQL / MariaDB (1142): `Auth` would read as a refused login and ask for the password.
#[tokio::test]
async fn pg_permission_denied_is_a_query_error_with_its_sqlstate() {
    for url in pg_urls() {
        let (s, g) = open(&url).await;
        let n = &g.name;
        let role = format!("{n}_np");
        s.execute(&format!("create table \"{n}\".secret(a int)"))
            .await
            .unwrap();
        s.execute(&format!("create role \"{role}\" nologin"))
            .await
            .unwrap();
        s.execute(&format!("grant usage on schema \"{n}\" to \"{role}\""))
            .await
            .unwrap();
        s.execute(&format!("set role \"{role}\"")).await.unwrap();
        let denied = s
            .execute(&format!("select * from \"{n}\".secret"))
            .await
            .err()
            .unwrap();
        s.execute("reset role").await.unwrap();
        s.execute(&format!("drop owned by \"{role}\"")).await.unwrap();
        s.execute(&format!("drop role \"{role}\"")).await.unwrap();
        assert_eq!(denied.kind, ErrorKind::Query, "{}", denied.message);
        assert_eq!(denied.sqlstate.as_deref(), Some("42501"));
        assert!(!denied.message.is_empty());
        let _ = s.close().await;
    }
}

/// The lookups of a table dropped since the sidebar listed it are `NotFound`. These go
/// through the existence lookups, which already returned `NotFound`: the `NotFound` rule of
/// `map_catalog_err` itself is covered by a unit test (`driver::postgres`), a drop between
/// a lookup and the catalog read being a race a test cannot pin.
#[tokio::test]
async fn pg_lookups_of_a_dropped_table_are_not_found() {
    for url in pg_urls() {
        let (s, g) = open(&url).await;
        let n = &g.name;
        s.execute(&format!("create table \"{n}\".gone(a int)"))
            .await
            .unwrap();
        let obj = ObjectRef {
            schema: Some(n.clone()),
            name: "gone".into(),
        };
        s.table_info(&obj).await.unwrap();
        s.execute(&format!("drop table \"{n}\".gone")).await.unwrap();
        assert_eq!(s.table_info(&obj).await.unwrap_err().kind, ErrorKind::NotFound);
        assert_eq!(s.table_ddl(&obj).await.unwrap_err().kind, ErrorKind::NotFound);
        let e = s.count_rows(&obj, 1000).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
        let _ = s.close().await;
    }
}

/// Whether the session's own backend connection is encrypted.
async fn backend_uses_ssl(s: &Arc<dyn Session>) -> CellValue {
    let out = s
        .execute("select ssl from pg_stat_ssl where pid = pg_backend_pid()")
        .await
        .unwrap();
    only(out.result.as_ref().unwrap())[0].clone()
}

fn pg_params(url: &str, host: &str, ssl: SslConfig) -> ConnectParams {
    let mut p = params_from_url(url, DriverKind::Postgres);
    p.host = host.into();
    p.ssl = ssl;
    p
}

#[tokio::test]
async fn pg_require_encrypts() {
    for url in pg_urls() {
        let s = connect_postgres(&pg_params(&url, "127.0.0.1", ssl(SslMode::Require, None)))
            .await
            .unwrap();
        assert_eq!(backend_uses_ssl(&s).await, CellValue::Bool(true));
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn pg_disable_stays_cleartext() {
    for url in pg_urls() {
        let s = connect_postgres(&pg_params(&url, "127.0.0.1", ssl(SslMode::Disable, None)))
            .await
            .unwrap();
        assert_eq!(backend_uses_ssl(&s).await, CellValue::Bool(false));
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn pg_verify_full_ok_on_localhost() {
    for url in pg_urls() {
        let p = pg_params(&url, "localhost", ssl(SslMode::VerifyFull, Some("ca.pem")));
        let s = connect_postgres(&p).await.unwrap();
        assert_eq!(backend_uses_ssl(&s).await, CellValue::Bool(true));
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn pg_verify_full_rejects_wrong_name() {
    for url in pg_urls() {
        // The test certificate has no IP:127.0.0.1 SAN.
        let p = pg_params(&url, "127.0.0.1", ssl(SslMode::VerifyFull, Some("ca.pem")));
        let e = connect_postgres(&p).await.err().expect("must fail");
        assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{}", e.message);
        assert_eq!(e.message, CERT_WRONG_HOST);
    }
}

/// The test certificate is issued by the stack's private CA: without the CA file, neither
/// the system store nor the bundled roots know it (#588).
#[tokio::test]
async fn pg_verify_full_without_the_ca_file_is_untrusted() {
    for url in pg_urls() {
        let p = pg_params(&url, "localhost", ssl(SslMode::VerifyFull, None));
        let e = connect_postgres(&p).await.err().expect("must fail");
        assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{}", e.message);
        assert_eq!(e.message, CERT_UNTRUSTED);
    }
}

#[tokio::test]
async fn pg_verify_ca_ignores_name() {
    for url in pg_urls() {
        let p = pg_params(&url, "127.0.0.1", ssl(SslMode::VerifyCa, Some("ca.pem")));
        let s = connect_postgres(&p).await.unwrap();
        assert_eq!(backend_uses_ssl(&s).await, CellValue::Bool(true));
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn pg_verify_ca_rejects_foreign_ca() {
    for url in pg_urls() {
        let p = pg_params(
            &url,
            "localhost",
            ssl(SslMode::VerifyCa, Some("foreign-ca.pem")),
        );
        let e = connect_postgres(&p).await.err().expect("must fail");
        assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{}", e.message);
        assert_eq!(e.message, CERT_UNTRUSTED);
    }
}

#[tokio::test]
async fn pg_client_cert_auth() {
    for url in pg_urls() {
        let mut p = pg_params(&url, "localhost", ssl(SslMode::VerifyFull, Some("ca.pem")));
        p.user = "certuser".into();
        p.password = None;
        p.ssl.cert_file = Some(tls_file("client.pem"));
        p.ssl.key_file = Some(tls_file("client.key"));
        let s = connect_postgres(&p).await.unwrap();
        let out = s.execute("select current_user::text").await.unwrap();
        assert_eq!(
            only(out.result.as_ref().unwrap())[0],
            CellValue::Text("certuser".into())
        );
        s.close().await.unwrap();
        // Without the certificate the cert-only role cannot log in: the access rules
        // refuse it (28000), which no password can fix, so not `Auth` (#717).
        p.ssl.cert_file = None;
        p.ssl.key_file = None;
        let err = connect_postgres(&p).await.err().expect("must fail");
        assert_eq!(err.kind, ErrorKind::Connection, "{}", err.message);
        assert!(err.message.contains("pg_hba.conf"), "{}", err.message);
    }
}

#[tokio::test]
async fn pg_cancel_over_tls() {
    for url in pg_urls() {
        let s = connect_postgres(&pg_params(&url, "127.0.0.1", ssl(SslMode::Require, None)))
            .await
            .unwrap();
        assert_eq!(backend_uses_ssl(&s).await, CellValue::Bool(true));
        assert_sleep_is_cancelled(&s).await;
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn pg_multi_statement_never_merges_with_localized_messages() {
    for url in pg_urls() {
        let (s, _g) = open(&url).await;
        // Skip the SET gracefully when the locale is missing in the container.
        let localized = s.execute("SET lc_messages = 'fr_FR.UTF-8'").await.is_ok();
        for sql in ["select 1; select 2", "select 1, 2; select 3"] {
            let res = s.execute(sql).await;
            match res {
                Err(e) => assert!(
                    matches!(e.kind, ErrorKind::Invalid | ErrorKind::Query),
                    "localized={localized}: {e:?}"
                ),
                Ok(o) => panic!("localized={localized}: statements merged: {o:?}"),
            }
        }
    }
}

#[tokio::test]
async fn pg_huge_json_cell_is_truncated() {
    for url in pg_urls() {
        let (s, _g) = open(&url).await;
        let out = s
            .execute("select jsonb_build_object('k', repeat('x', 20000)), '[1]'::json")
            .await
            .unwrap();
        let row = only(out.result.as_ref().unwrap());
        match &row[0] {
            CellValue::LongText { preview, len } => {
                assert_eq!(preview.chars().count(), TEXT_PREVIEW_CHARS);
                assert!(*len > 20_000, "{len}");
            }
            other => panic!("expected LongText, got {other:?}"),
        }
        assert_eq!(row[1], CellValue::Json("[1]".into()));
    }
}

#[tokio::test]
async fn pg_sql_results_are_capped() {
    for url in pg_urls() {
        let (s, _g) = open(&url).await;
        let big = s
            .execute("select g from generate_series(1, 10005) g")
            .await
            .unwrap()
            .result
            .unwrap();
        assert_eq!(big.rows.len(), MAX_RESULT_ROWS);
        assert!(big.truncated);
        assert_eq!(big.rows[MAX_RESULT_ROWS - 1][0], CellValue::Int(10_000));
        let exact = s
            .execute("select g from generate_series(1, 10000) g")
            .await
            .unwrap()
            .result
            .unwrap();
        assert_eq!(exact.rows.len(), MAX_RESULT_ROWS);
        assert!(!exact.truncated);
        // The session stays in sync after a capped result.
        let one = s.execute("select 7").await.unwrap().result.unwrap();
        assert_eq!(only(&one)[0], CellValue::Int(7));
        assert!(!one.truncated);
    }
}

/// Two filters joined by OR (the filter bar's Apply All OR): a row matching either counts,
/// the raw SQL condition keeps its parentheses, and the capped count agrees with the page.
#[tokio::test]
async fn pg_filters_combined_with_or() {
    for url in pg_urls() {
        let (s, g) = open(&url).await;
        let n = &g.name;
        s.execute(&format!(
            "create table \"{n}\".t (id int primary key, name text)"
        ))
        .await
        .unwrap();
        s.execute(&format!(
            "insert into \"{n}\".t values (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd'), (5, 'e')"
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

fn column_names(rs: &ResultSet) -> Vec<&str> {
    rs.columns.iter().map(|c| c.name.as_str()).collect()
}

#[tokio::test]
async fn pg_rows_of_a_statement_prepared_without_columns_are_kept() {
    // An INSERT prepares with no result columns, yet a DO ALSO SELECT rule makes the server
    // send rows with it (as psql shows them).
    for url in pg_urls() {
        let (s, g) = open(&url).await;
        let n = &g.name;
        s.execute(&format!("create table \"{n}\".r (a int)"))
            .await
            .unwrap();
        s.execute(&format!(
            "create rule r_also as on insert to \"{n}\".r do also select 42 as answer"
        ))
        .await
        .unwrap();
        let out = s
            .execute(&format!(
                "insert into \"{n}\".r select generate_series(1, 3)"
            ))
            .await
            .unwrap();
        // The INSERT's own row count stands next to the rule's rows (psql: "INSERT 0 3").
        assert_eq!(out.rows_affected, Some(3));
        let rs = out.result.expect("the rule's rows");
        assert_eq!(column_names(&rs), ["answer"]);
        assert!(!rs.rows.is_empty());
        assert!(
            rs.rows
                .iter()
                .all(|r| r == &vec![CellValue::Text("42".into())]),
            "{:?}",
            rs.rows
        );
    }
}

#[tokio::test]
async fn pg_only_the_first_result_of_a_statement_is_kept() {
    // Two rules of different widths: two result sets for one statement. The first one is
    // kept, the second drained, so every row has the columns of the set it came with.
    for url in pg_urls() {
        let (s, g) = open(&url).await;
        let n = &g.name;
        s.execute(&format!("create table \"{n}\".r (a int)"))
            .await
            .unwrap();
        // Rules run in name order.
        s.execute(&format!(
            "create rule r1 as on insert to \"{n}\".r do also select 1 as one"
        ))
        .await
        .unwrap();
        s.execute(&format!(
            "create rule r2 as on insert to \"{n}\".r do also select 1 as x, 2 as y, 3 as z"
        ))
        .await
        .unwrap();
        let out = s
            .execute(&format!("insert into \"{n}\".r values (1)"))
            .await
            .unwrap();
        assert_eq!(out.rows_affected, Some(1));
        // PostgreSQL keeps the first set only (#413); the extra sets of #36 are MySQL's.
        assert!(out.more.is_empty() && out.sets_dropped == 0);
        let rs = out.result.expect("the first rule's rows");
        assert_eq!(column_names(&rs), ["one"]);
        assert!(!rs.rows.is_empty());
        assert!(
            rs.rows.iter().all(|r| r.len() == rs.columns.len()),
            "{:?}",
            rs.rows
        );
    }
}

#[tokio::test]
async fn pg_close_cancels_a_running_query() {
    for url in pg_urls() {
        let params = params_from_url(&url, DriverKind::Postgres);
        let s = connect_postgres(&params).await.unwrap();
        let admin = connect_postgres(&params).await.unwrap();
        let pid = match &only(
            &s.execute("select pg_backend_pid()")
                .await
                .unwrap()
                .result
                .unwrap(),
        )[0]
        {
            CellValue::Int(p) => *p,
            other => panic!("pid: {other:?}"),
        };
        let active = format!(
            "select count(*) from pg_stat_activity where pid = {pid} and state = 'active'"
        );
        let running = tokio::spawn({
            let s = s.clone();
            async move { s.execute("select pg_sleep(30)").await }
        });
        let started = std::time::Instant::now();
        while only(&admin.execute(&active).await.unwrap().result.unwrap())[0]
            != CellValue::Int(1)
        {
            assert!(started.elapsed() < Duration::from_secs(10), "never ran");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let start = std::time::Instant::now();
        s.close().await.unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "close waited for the query: {:?}",
            start.elapsed()
        );
        let res = tokio::time::timeout(Duration::from_secs(5), running)
            .await
            .expect("the query must end")
            .unwrap();
        assert!(res.is_err(), "{res:?}");
        // The statement no longer runs on the server.
        let gone = std::time::Instant::now();
        while only(&admin.execute(&active).await.unwrap().result.unwrap())[0]
            != CellValue::Int(0)
        {
            assert!(gone.elapsed() < Duration::from_secs(2), "still active");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        admin.close().await.unwrap();
    }
}

#[tokio::test]
async fn pg_empty_select_on_the_text_fallback_keeps_its_columns() {
    // DEALLOCATE ALL also drops the statements tokio-postgres prepared to look types up,
    // so preparing a statement with a type it has not seen yet fails: the statement runs
    // through the text protocol alone (the fallback).
    for url in pg_urls() {
        let (s, g) = open(&url).await;
        let n = &g.name;
        s.execute(&format!("create type \"{n}\".m1 as enum ('a')"))
            .await
            .unwrap();
        s.execute(&format!("create type \"{n}\".m2 as enum ('b')"))
            .await
            .unwrap();
        s.execute(&format!("select 'a'::\"{n}\".m1")).await.unwrap();
        s.execute("deallocate all").await.unwrap();
        let out = s
            .execute(&format!("select 'b'::\"{n}\".m2 as m where false"))
            .await
            .unwrap();
        let rs = out
            .result
            .expect("an empty result set, not a command outcome");
        assert_eq!(column_names(&rs), ["m"]);
        // Untyped: prepare failed, the names come from the server's row description.
        assert_eq!(rs.columns[0].type_name, "");
        assert!(rs.rows.is_empty());
        let out = s
            .execute(&format!("select 'b'::\"{n}\".m2 as m"))
            .await
            .unwrap();
        let rs = out.result.unwrap();
        assert_eq!(column_names(&rs), ["m"]);
        assert_eq!(rs.rows, vec![vec![CellValue::Text("b".into())]]);
    }
}

#[tokio::test]
async fn pg_bytea_decodes_under_escape_output() {
    // The session sets hex output at connect; the user can change it (SET, RESET ALL or
    // DISCARD ALL back to a database or role default).
    for url in pg_urls() {
        let (s, _g) = open(&url).await;
        s.execute("set bytea_output = 'escape'").await.unwrap();
        let want = bytes_value(&[0x00, 0xff, b'\\', b'A']);
        let out = s.execute("select '\\x00ff5c41'::bytea").await.unwrap();
        assert_eq!(only(out.result.as_ref().unwrap())[0], want);
        // The parameterized path (grid pages, cell values) renders through the same output.
        let stmt = Statement {
            sql: "select $1::bytea".into(),
            params: vec![SqlParam::Bytes(vec![0x00, 0xff, b'\\', b'A'])],
        };
        assert_eq!(only(&s.query(&stmt).await.unwrap())[0], want);
        assert_eq!(only(&s.query_full(&stmt).await.unwrap())[0], want);
    }
}

#[tokio::test]
async fn pg_close_ends_the_session_with_terminate() {
    for url in pg_urls() {
        let mut p = params_from_url(&url, DriverKind::Postgres);
        // Cleartext and counted: the bytes written are the protocol messages themselves.
        p.ssl = SslConfig {
            mode: SslMode::Disable,
            ..Default::default()
        };
        let traffic = Arc::new(Traffic::default());
        p.traffic = Some(traffic.clone());
        let s = connect_postgres(&p).await.unwrap();
        s.execute("select 1").await.unwrap();
        let before = traffic.totals().written;
        tokio::time::timeout(Duration::from_secs(5), s.close())
            .await
            .expect("close of an idle session hung")
            .unwrap();
        // Terminate: 'X' and its length (4), not a dropped socket.
        assert_eq!(traffic.totals().written - before, 5);
        assert!(s.is_lost());
        let e = s.execute("select 1").await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
    }
}

#[tokio::test]
async fn pg_count_of_a_missing_table_is_not_found() {
    for url in pg_urls() {
        let (s, g) = open(&url).await;
        for obj in [
            ObjectRef {
                schema: Some(g.name.clone()),
                name: "gone".into(),
            },
            ObjectRef {
                schema: Some(format!("{}_gone", g.name)),
                name: "t".into(),
            },
        ] {
            let e = s.count_rows(&obj, 1000).await.err().unwrap();
            assert_eq!(e.kind, ErrorKind::NotFound, "{obj:?}: {e:?}");
        }
    }
}

#[tokio::test]
async fn pg_huge_numeric_is_capped_except_whole_values() {
    for url in pg_urls() {
        let (s, _g) = open(&url).await;
        let digits = "9".repeat(TEXT_PREVIEW_CHARS + 1);
        let stmt = Statement {
            sql: format!("select repeat('9', {})::numeric", TEXT_PREVIEW_CHARS + 1),
            params: vec![],
        };
        match &only(&s.query(&stmt).await.unwrap())[0] {
            CellValue::LongText { preview, len } => {
                assert_eq!(preview.len(), TEXT_PREVIEW_CHARS);
                assert_eq!(*len, digits.len() as u64);
            }
            other => panic!("expected LongText, got {other:?}"),
        }
        // A value loaded whole (for editing) is the exact number.
        assert_eq!(
            only(&s.query_full(&stmt).await.unwrap())[0],
            CellValue::Decimal(digits)
        );
    }
}

#[test]
fn test_url_decoding_never_panics() {
    assert_eq!(percent_decode("p%40ss%2fw"), "p@ss/w");
    // A `%` not followed by two hex digits stays as it is.
    assert_eq!(percent_decode("%a\u{e9}"), "%a\u{e9}");
    assert_eq!(percent_decode("%+f"), "%+f");
    assert_eq!(percent_decode("50%"), "50%");
    assert_eq!(percent_decode("%4"), "%4");
}
