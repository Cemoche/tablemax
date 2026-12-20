//! SQL Server driver: values, batches and cancel by attention (plan Task 10).
//!
//! Against the test SQL Server 2022 only (`TABLEMAX_TEST_MSSQL_URLS`, login `sa`): each test
//! starts with `let Some(urls) = common::mssql_urls() else { return };` and runs in the SQL
//! Server workflow of the CI (or locally with `TABLEMAX_TEST_SQLSERVER=1 pnpm test:rust`).
//! A test that writes creates its own schema `t_<random>` in `tablemax_test` and drops it;
//! setup statements go through a connection of the test's own ([`raw`]).
mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{mssql_params, mssql_urls, ssl};
use tablemax_lib::driver::query::{SqlParam, Statement};
use tablemax_lib::driver::sqlserver::{self, SqlServerSession};
use tablemax_lib::driver::tls::SslMode;
use tablemax_lib::driver::{ConnectParams, DriverKind, ResultSet, Session, SessionBase};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::value::{CellValue, MAX_RESULT_ROWS, TEXT_PREVIEW_CHARS};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

/// The password of the logins the tests create (fake, documented with the others).
const TEST_PASSWORD: &str = "Tablemax-test-1";

type Raw = tiberius::Client<Compat<TcpStream>>;

fn params(url: &str) -> ConnectParams {
    mssql_params(url, ssl(SslMode::Require, None))
}

async fn connect(p: &ConnectParams) -> Arc<SqlServerSession> {
    sqlserver::connect(p).await.unwrap()
}

/// A connection of the test itself on `tablemax_test`, dialed here, not by the driver.
async fn raw(url: &str) -> Raw {
    let p = common::params_from_url(url, DriverKind::SqlServer);
    let mut config = tiberius::Config::new();
    config.host(&p.host);
    config.port(p.port);
    config.database("tablemax_test");
    config.authentication(tiberius::AuthMethod::sql_server(
        &p.user,
        p.password.as_deref().unwrap_or_default(),
    ));
    config.encryption(tiberius::EncryptionLevel::Required);
    config.trust_cert();
    let tcp = TcpStream::connect((p.host.as_str(), p.port)).await.unwrap();
    tcp.set_nodelay(true).unwrap();
    tiberius::Client::connect(config, tcp.compat_write()).await.unwrap()
}

async fn run(c: &mut Raw, sql: &str) {
    c.simple_query(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .into_results()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// A schema of the test's own, dropped with its tables by [`Schema::drop_all`].
struct Schema {
    name: String,
    admin: Raw,
}

impl Schema {
    async fn new(url: &str) -> Schema {
        let mut admin = raw(url).await;
        let name = format!("t_{}", uuid::Uuid::new_v4().simple());
        run(&mut admin, &format!("CREATE SCHEMA [{name}]")).await;
        Schema { name, admin }
    }

    async fn run(&mut self, sql: &str) {
        run(&mut self.admin, &sql.replace("$s", &format!("[{}]", self.name))).await;
    }

    async fn drop_all(mut self) {
        let name = self.name.clone();
        run(
            &mut self.admin,
            &format!(
                "DECLARE @sql nvarchar(max) = N''; \
                 SELECT @sql = @sql + N'DROP TABLE [{name}].' + QUOTENAME(name) + N'; ' \
                 FROM sys.tables WHERE schema_id = SCHEMA_ID(N'{name}'); \
                 EXEC (@sql); DROP SCHEMA [{name}];"
            ),
        )
        .await;
    }
}

fn first(set: &Option<ResultSet>) -> &[CellValue] {
    &set.as_ref().expect("a result set").rows[0]
}

async fn scalar(s: &SqlServerSession, sql: &str) -> CellValue {
    let out = s.execute(sql).await.unwrap_or_else(|e| panic!("{sql}: {}", e.message));
    first(&out.result)[0].clone()
}

#[tokio::test]
async fn every_type_maps_to_a_cell() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut schema = Schema::new(url).await;
        schema
            .run(
                "CREATE TABLE $s.legacy (t text, nt ntext, i image, rv rowversion, \
                 g geography, h hierarchyid); \
                 INSERT INTO $s.legacy (t, nt, i, g, h) VALUES ('old', N'älter', 0x0A0B, \
                 geography::Point(47.65, -122.34, 4326), hierarchyid::Parse('/1/'))",
            )
            .await;
        let s = connect(&params(url)).await;
        let sql = "SELECT CAST(1 AS bit), CAST(255 AS tinyint), CAST(-32768 AS smallint), \
             CAST(2147483647 AS int), CAST(9223372036854775807 AS bigint), \
             CAST(12345.6789 AS decimal(10,4)), CAST(42 AS numeric(5,0)), \
             CAST(0.1 AS real), CAST(0.1 AS float), \
             CAST(922337203685.4775 AS money), CAST(-214748.3648 AS smallmoney), \
             CAST(N'é' AS nvarchar(10)), CAST('abc' AS varchar(10)), CAST('ab' AS char(3)), \
             CAST('<a>1</a>' AS xml), \
             CAST('6f9619ff-8b86-d011-b42d-00c04fc964ff' AS uniqueidentifier), \
             CAST('2024-01-31' AS date), CAST('10:00:00.1234567' AS time(7)), \
             CAST('2024-01-31T10:00:00.123' AS datetime), \
             CAST('2024-01-31T10:00:00' AS smalldatetime), \
             CAST('2024-01-31T10:00:00.12' AS datetime2(2)), \
             CAST('2024-01-31T10:00:00+01:00' AS datetimeoffset(0)), \
             CAST(0x0102 AS binary(2)), CAST(0x0A AS varbinary(10)), \
             CAST(CAST(5 AS int) AS sql_variant), \
             CAST(CAST(1.5 AS decimal(3,1)) AS sql_variant), \
             REPLICATE(CAST(N'a' AS nvarchar(max)), 20000), CAST(NULL AS int)";
        let out = s.execute(sql).await.unwrap();
        let row = first(&out.result).to_vec();
        let text = |v: &str| CellValue::Text(v.into());
        let temporal = |v: &str| CellValue::Temporal(v.into());
        let decimal = |v: &str| CellValue::Decimal(v.into());
        let expected = vec![
            CellValue::Bool(true),
            CellValue::Int(255),
            CellValue::Int(-32768),
            CellValue::Int(2_147_483_647),
            CellValue::BigInt("9223372036854775807".into()),
            decimal("12345.6789"),
            decimal("42"),
            CellValue::Float(0.1),
            CellValue::Float(0.1),
            decimal("922337203685.4775"),
            decimal("-214748.3648"),
            text("é"),
            text("abc"),
            text("ab "),
            text("<a>1</a>"),
            text("6F9619FF-8B86-D011-B42D-00C04FC964FF"),
            temporal("2024-01-31"),
            temporal("10:00:00.1234567"),
            temporal("2024-01-31 10:00:00.123"),
            temporal("2024-01-31 10:00:00"),
            temporal("2024-01-31 10:00:00.12"),
            temporal("2024-01-31 10:00:00 +01:00"),
            CellValue::Bytes { len: 2, hex_preview: "0102".into() },
            CellValue::Bytes { len: 1, hex_preview: "0a".into() },
            CellValue::Int(5),
            decimal("1.5"),
        ];
        assert_eq!(row[..expected.len()], expected[..]);
        assert!(matches!(
            &row[expected.len()],
            CellValue::LongText { len: 20_000, preview } if preview.chars().count() == TEXT_PREVIEW_CHARS
        ));
        assert_eq!(row[expected.len() + 1], CellValue::Null);
        let types: Vec<&str> = out.result.as_ref().unwrap().columns.iter().map(|c| c.type_name.as_str()).collect();
        assert_eq!(types[9], "money");
        assert_eq!(types[21], "datetimeoffset");

        let legacy = s
            .execute(&format!("SELECT t, nt, i, rv, g, h FROM [{}].legacy", schema.name))
            .await
            .unwrap();
        let row = first(&legacy.result);
        assert_eq!(row[0], text("old"));
        assert_eq!(row[1], text("älter"));
        assert_eq!(row[2], CellValue::Bytes { len: 2, hex_preview: "0a0b".into() });
        assert!(matches!(row[3], CellValue::Bytes { len: 8, .. }), "{:?}", row[3]);
        assert!(matches!(row[4], CellValue::Bytes { len, .. } if len > 0), "{:?}", row[4]);
        assert!(matches!(row[5], CellValue::Bytes { len, .. } if len > 0), "{:?}", row[5]);
        s.close().await.unwrap();
        schema.drop_all().await;
    }
}

#[tokio::test]
async fn batch_returns_every_result_set() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = connect(&params(url)).await;
        let out = s.execute("SELECT 1 AS a; SELECT 2 AS b;").await.unwrap();
        let set = out.result.as_ref().unwrap();
        assert_eq!(set.columns[0].name, "a");
        assert_eq!(set.rows, [[CellValue::Int(1)]]);
        assert_eq!(out.more.len(), 1);
        assert_eq!(out.more[0].columns[0].name, "b");
        assert_eq!(out.more[0].rows, [[CellValue::Int(2)]]);
        assert_eq!(out.rows_affected, None);
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn declare_and_select_in_one_batch() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = connect(&params(url)).await;
        let out = s.execute("DECLARE @x int = 41;\nSET @x += 1;\nSELECT @x AS x;").await.unwrap();
        assert_eq!(first(&out.result), [CellValue::Int(42)]);
        assert!(out.more.is_empty());
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn single_dml_reports_rows_affected() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut schema = Schema::new(url).await;
        schema
            .run("CREATE TABLE $s.t (id int PRIMARY KEY, a int); CREATE TABLE $s.log (x int); \
                  INSERT INTO $s.t VALUES (1, 0), (2, 0), (3, 0);")
            .await;
        schema
            .run("CREATE TRIGGER $s.t_upd ON $s.t AFTER UPDATE AS \
                  INSERT INTO $s.log VALUES (1), (2), (3);")
            .await;
        let s = connect(&params(url)).await;
        let t = format!("[{}].t", schema.name);
        let out = s.execute(&format!("UPDATE {t} SET a = 1 WHERE id IN (1, 2)")).await.unwrap();
        assert_eq!(out.rows_affected, Some(2), "the UPDATE's count, not the trigger's");
        assert!(out.result.is_none());
        let out = s.execute(&format!("DELETE FROM {t} WHERE id = 3")).await.unwrap();
        assert_eq!(out.rows_affected, Some(1));
        let out = s.execute(&format!("INSERT INTO {t} VALUES (4, 0), (5, 0), (6, 0)")).await.unwrap();
        assert_eq!(out.rows_affected, Some(3));
        s.close().await.unwrap();
        schema.drop_all().await;
    }
}

#[tokio::test]
async fn other_batches_report_no_count() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut schema = Schema::new(url).await;
        schema.run("CREATE TABLE $s.t (id int); INSERT INTO $s.t VALUES (1);").await;
        let s = connect(&params(url)).await;
        let t = format!("[{}].t", schema.name);
        let out = s.execute(&format!("UPDATE {t} SET id = 2; SELECT id FROM {t};")).await.unwrap();
        assert_eq!(out.rows_affected, None);
        assert_eq!(first(&out.result), [CellValue::Int(2)]);
        let out = s
            .execute(&format!("DECLARE @n int = 3; UPDATE {t} SET id = @n;"))
            .await
            .unwrap();
        assert_eq!(out.rows_affected, None);
        assert!(out.result.is_none());
        s.close().await.unwrap();
        schema.drop_all().await;
    }
}

#[tokio::test]
async fn result_rows_capped_at_max() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = connect(&params(url)).await;
        let many = |n: usize| {
            format!(
                "SELECT TOP ({n}) 1 AS n FROM sys.all_objects a CROSS JOIN sys.all_objects b"
            )
        };
        let out = s.execute(&many(MAX_RESULT_ROWS + 1)).await.unwrap();
        let set = out.result.as_ref().unwrap();
        assert_eq!(set.rows.len(), MAX_RESULT_ROWS);
        assert!(set.truncated);
        // One budget for the batch: the second set gets what the first left.
        let out = s.execute(&format!("{}; {};", many(6000), many(6000))).await.unwrap();
        let (a, b) = (out.result.as_ref().unwrap(), &out.more[0]);
        assert_eq!((a.rows.len(), a.truncated), (6000, false));
        assert_eq!((b.rows.len(), b.truncated), (MAX_RESULT_ROWS - 6000, true));
        assert!(!s.is_lost());
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn server_error_names_number_and_line() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = connect(&params(url)).await;
        let failed = s.execute_with_received("SELECT 1 AS a;\nSELECT 1/0;").await.unwrap_err();
        assert_eq!(failed.error.kind, ErrorKind::Query);
        assert!(failed.error.message.contains("line 2"), "{}", failed.error.message);
        assert_eq!(failed.error.code, Some(8134));
        let received = failed.received.expect("the set sent before the error");
        assert_eq!(first(&received.result), [CellValue::Int(1)]);
        // The session goes on.
        assert_eq!(scalar(&s, "SELECT 7").await, CellValue::Int(7));
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn temp_table_lives_in_the_session() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = connect(&params(url)).await;
        s.execute("CREATE TABLE #t (a int)").await.unwrap();
        let out = s.execute("INSERT INTO #t VALUES (1), (2)").await.unwrap();
        assert_eq!(out.rows_affected, Some(2));
        assert_eq!(scalar(&s, "SELECT COUNT(*) FROM #t").await, CellValue::Int(2));
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn query_binds_text_and_bytes() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = connect(&params(url)).await;
        let stmt = Statement {
            sql: "SELECT @P1 AS t, @P2 AS b".into(),
            params: vec![
                SqlParam::Text("x'] ; DROP TABLE t --".into()),
                SqlParam::Bytes(vec![0, 1, 255]),
            ],
        };
        let set = s.query(&stmt).await.unwrap();
        assert_eq!(
            set.rows,
            [[
                CellValue::Text("x'] ; DROP TABLE t --".into()),
                CellValue::Bytes { len: 3, hex_preview: "0001ff".into() }
            ]]
        );
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn query_full_returns_whole_text() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = connect(&params(url)).await;
        let stmt = Statement {
            sql: "SELECT REPLICATE(CAST(N'a' AS nvarchar(max)), 20000)".into(),
            params: vec![],
        };
        let full = s.query_full(&stmt).await.unwrap();
        assert_eq!(full.rows[0][0], CellValue::Text("a".repeat(20_000)));
        let cut = s.query(&stmt).await.unwrap();
        assert!(matches!(cut.rows[0][0], CellValue::LongText { len: 20_000, .. }));
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn iso_dates_read_the_same_under_a_french_login() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut schema = Schema::new(url).await;
        let login = format!("fr_{}", &schema.name[2..14]);
        schema
            .run(&format!(
                "CREATE TABLE $s.d (d datetime); INSERT INTO $s.d VALUES ('20240102 10:00:00'); \
                 CREATE LOGIN [{login}] WITH PASSWORD = N'{TEST_PASSWORD}', \
                 DEFAULT_LANGUAGE = French, CHECK_POLICY = OFF; \
                 CREATE USER [{login}] FOR LOGIN [{login}]; \
                 GRANT SELECT ON SCHEMA::$s TO [{login}];"
            ))
            .await;
        let mut p = params(url);
        p.user = login.clone();
        p.password = Some(TEST_PASSWORD.into());
        let s = connect(&p).await;
        let table = format!("[{}].d", schema.name);
        // The grid: January 2.
        let stmt = Statement {
            sql: format!("SELECT d FROM {table} WHERE d = @P1"),
            params: vec![SqlParam::Text("2024-01-02 10:00:00".into())],
        };
        let set = s.query(&stmt).await.unwrap();
        assert_eq!(set.rows, [[CellValue::Temporal("2024-01-02 10:00:00.000".into())]]);
        // A SQL tab of the same login keeps its language: `ydm`, February 1.
        let tab = connect(&p).await;
        let n = scalar(
            &tab,
            &format!("SELECT COUNT(*) FROM {table} WHERE d = '2024-01-02 10:00:00'"),
        )
        .await;
        assert_eq!(n, CellValue::Int(0));
        s.close().await.unwrap();
        tab.close().await.unwrap();
        schema
            .run(&format!(
                "DROP USER [{login}]; \
                 DECLARE @k nvarchar(max) = N''; \
                 SELECT @k = @k + N'KILL ' + CAST(session_id AS nvarchar(10)) + N'; ' \
                 FROM sys.dm_exec_sessions WHERE login_name = N'{login}'; EXEC (@k); \
                 DROP LOGIN [{login}];"
            ))
            .await;
        schema.drop_all().await;
    }
}

/// `sql` is cancelled after `after`: `Cancelled` within `within` of the cancel, and the
/// same session runs `SELECT 1` next.
async fn cancel_then_reuse(s: &Arc<SqlServerSession>, sql: &str, after: Duration, within: Duration) {
    let running = {
        let (s, sql) = (s.clone(), sql.to_owned());
        tokio::spawn(async move { s.execute(&sql).await })
    };
    tokio::time::sleep(after).await;
    let started = Instant::now();
    s.canceller().cancel().await.unwrap();
    let e = running.await.unwrap().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message);
    assert!(started.elapsed() < within, "{:?}", started.elapsed());
    assert!(!s.is_lost());
    assert_eq!(scalar(s, "SELECT 1").await, CellValue::Int(1));
}

#[tokio::test]
async fn cancel_waitfor_returns_within_a_second() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = connect(&params(url)).await;
        let second = Duration::from_secs(1);
        cancel_then_reuse(&s, "WAITFOR DELAY '00:01:00'", Duration::from_millis(300), second).await;
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn cancel_while_streaming_rows() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = connect(&params(url)).await;
        let big = "SELECT TOP (10000000) a.object_id FROM sys.all_objects a \
                   CROSS JOIN sys.all_objects b CROSS JOIN sys.all_objects c";
        // The rows already on their way are decoded before the acknowledgement (their
        // ENVCHANGEs count): within the acknowledgement's bound, not a second.
        let bound = sqlserver::conn::ATTENTION_BOUND;
        cancel_then_reuse(&s, big, Duration::from_millis(500), bound).await;
        s.close().await.unwrap();
    }
}

/// A cancel inside a transaction that `XACT_ABORT` rolls back: the same session goes on
/// outside it (the rollback's ENVCHANGE reached the driver, #330 review).
async fn cancel_in_a_transaction(url: &str, last: &str) {
    let mut schema = Schema::new(url).await;
    schema.run("CREATE TABLE $s.t (id int PRIMARY KEY, a int); INSERT INTO $s.t VALUES (1, 0);").await;
    let s = connect(&params(url)).await;
    s.execute("BEGIN TRAN").await.unwrap();
    assert_eq!(scalar(&s, "SELECT @@TRANCOUNT").await, CellValue::Int(1));
    let running = {
        let (s, sql) = (
            s.clone(),
            format!("SET XACT_ABORT ON; UPDATE [{}].t SET a = 1; {last}", schema.name),
        );
        tokio::spawn(async move { s.execute(&sql).await })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    s.canceller().cancel().await.unwrap();
    let e = running.await.unwrap().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message);
    assert!(!s.is_lost());
    let n = s.execute("SELECT @@TRANCOUNT").await.unwrap_or_else(|e| panic!("{}", e.message));
    assert_eq!(first(&n.result), [CellValue::Int(0)]);
    let a = scalar(&s, &format!("SELECT a FROM [{}].t", schema.name)).await;
    assert_eq!(a, CellValue::Int(0), "the UPDATE was rolled back");
    s.close().await.unwrap();
    schema.drop_all().await;
}

#[tokio::test]
async fn cancel_in_a_transaction_during_waitfor() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        cancel_in_a_transaction(url, "WAITFOR DELAY '00:01:00'").await;
    }
}

#[tokio::test]
async fn cancel_in_a_transaction_while_streaming_rows() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        cancel_in_a_transaction(
            url,
            "SELECT TOP (10000000) a.object_id FROM sys.all_objects a \
             CROSS JOIN sys.all_objects b CROSS JOIN sys.all_objects c",
        )
        .await;
    }
}

/// A grid page blocked by a row lock another connection holds (#946): the page the manager
/// builds, run as `table_page_with_id` runs it (`query_cancellable`), is stopped by its own
/// cancel (an attention) within a second; the session stays usable, a cancel sent after the
/// page ended reaches nothing, and once the lock is released the next page passes. Grid
/// pages have no lock timeout here (`SET LOCK_TIMEOUT -1`).
#[tokio::test]
async fn grid_page_blocked_by_a_lock_is_cancellable() {
    use tablemax_lib::driver::cancel::StatementCancel;
    use tablemax_lib::driver::query::{FilterCombine, build_page};
    use tablemax_lib::driver::{Dialect, ObjectRef, PageRequest};

    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut schema = Schema::new(url).await;
        schema.run("CREATE TABLE $s.t (id int PRIMARY KEY, v int); INSERT INTO $s.t VALUES (1, 1), (2, 2);").await;
        let s = connect(&params(url)).await;
        let obj = ObjectRef {
            schema: Some(schema.name.clone()),
            name: "t".into(),
        };
        let info = s.table_info(&obj).await.unwrap_or_else(|e| panic!("{}", e.message));
        let req = PageRequest {
            object: obj,
            limit: 300,
            offset: 0,
            sort: None,
            filters: vec![],
            combine: FilterCombine::And,
        };
        let page = build_page(Dialect::SqlServer, &info, &req).unwrap();
        // Someone else holds row 1.
        let mut other = raw(url).await;
        run(&mut other, &format!("BEGIN TRAN; UPDATE [{}].t SET v = 10 WHERE id = 1;", schema.name)).await;

        let cancel = StatementCancel::default();
        let running = {
            let (s, page, cancel) = (s.clone(), page.clone(), cancel.clone());
            tokio::spawn(async move { s.query_cancellable(&page, &cancel).await })
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        let waited = !running.is_finished();
        let started = Instant::now();
        cancel.request();
        cancel.send().await.unwrap();
        let res = tokio::time::timeout(Duration::from_secs(10), running).await;
        let took = started.elapsed();
        run(&mut other, "ROLLBACK").await;
        assert!(waited, "the page must wait for the lock");
        let e = res.expect("the cancelled page must end").unwrap().unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message);
        assert!(took < Duration::from_secs(1), "{took:?}");
        assert!(!s.is_lost());
        // A stale cancel (its page ended) reaches nothing; the next page passes.
        cancel.send().await.unwrap();
        let next = StatementCancel::default();
        let rs = s.query_cancellable(&page, &next).await.unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(rs.rows.len(), 2);
        assert_eq!(rs.rows[0][1], CellValue::Int(1));
        s.close().await.unwrap();
        schema.drop_all().await;
    }
}

#[tokio::test]
async fn stale_cancel_is_ignored() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = connect(&params(url)).await;
        s.canceller().cancel().await.unwrap();
        assert_eq!(scalar(&s, "SELECT 1").await, CellValue::Int(1));
        // A cancel after a statement ended does not reach the next one.
        s.canceller().cancel().await.unwrap();
        assert_eq!(scalar(&s, "SELECT 2").await, CellValue::Int(2));
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn killed_session_is_lost() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = connect(&params(url)).await;
        let CellValue::Int(spid) = scalar(&s, "SELECT CAST(@@SPID AS int)").await else {
            panic!("no spid");
        };
        let mut admin = raw(url).await;
        run(&mut admin, &format!("KILL {spid}")).await;
        let e = s.execute("SELECT 1").await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost, "{}", e.message);
        assert!(s.is_lost());
    }
}

