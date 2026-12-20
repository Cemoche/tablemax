//! SQL Server: grid pages, filters and row changes end to end on the driver (plan Task 13).
//!
//! Against the test SQL Server only (`TABLEMAX_TEST_MSSQL_URLS`): each test starts with
//! `let Some(urls) = common::mssql_urls() else { return };` and runs in the SQL Server
//! workflow of the CI (or locally with `TABLEMAX_TEST_SQLSERVER=1 pnpm test:rust`). Each
//! test creates its own schema `t_<random>` in `tablemax_test` and drops it; setup and checks
//! go through a connection of the test's own ([`raw`]).
mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{mssql_params, mssql_urls, ssl};
use tablemax_lib::driver::dml::{self, EditValue, RowChange, RowKey, TableGuard};
use tablemax_lib::driver::meta::TableInfo;
use tablemax_lib::driver::query::{
    Filter, FilterCombine, FilterOp, Statement, build_filtered_count, build_page,
};
use tablemax_lib::driver::sql::quote_ident;
use tablemax_lib::driver::sqlserver::{self, SqlServerSession};
use tablemax_lib::driver::tls::SslMode;
use tablemax_lib::driver::{Dialect, DriverKind, ObjectRef, PageRequest, Session, SessionBase, SortDir};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::value::CellValue;
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

type Raw = tiberius::Client<Compat<TcpStream>>;

const D: Dialect = Dialect::SqlServer;

async fn session(url: &str) -> Arc<SqlServerSession> {
    sqlserver::connect(&mssql_params(url, ssl(SslMode::Require, None)))
        .await
        .unwrap()
}

/// A connection of the test itself on `tablemax_test`.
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
    tiberius::Client::connect(config, tcp.compat_write())
        .await
        .unwrap()
}

async fn run(c: &mut Raw, sql: &str) {
    c.simple_query(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .into_results()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// The first column of the first row, as an integer (`int` or `bigint`).
async fn scalar(c: &mut Raw, sql: &str) -> i64 {
    let row = c
        .simple_query(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .into_row()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .unwrap_or_else(|| panic!("{sql}: no row"));
    match row.try_get::<i32, _>(0) {
        Ok(Some(n)) => n.into(),
        _ => row.get::<i64, _>(0).unwrap(),
    }
}

/// A schema of the test's own (`$s` in the setup texts), dropped with its tables and
/// triggers by [`Fixture::drop_all`].
struct Fixture {
    name: String,
    q: String,
    admin: Raw,
}

impl Fixture {
    async fn new(url: &str) -> Fixture {
        let mut admin = raw(url).await;
        let name = format!("t_{}", uuid::Uuid::new_v4().simple());
        let q = quote_ident(D, &name);
        run(&mut admin, &format!("CREATE SCHEMA {q}")).await;
        Fixture { name, q, admin }
    }

    async fn run(&mut self, sql: &str) {
        let sql = sql.replace("$s", &self.q);
        run(&mut self.admin, &sql).await;
    }

    async fn scalar(&mut self, sql: &str) -> i64 {
        let sql = sql.replace("$s", &self.q);
        scalar(&mut self.admin, &sql).await
    }

    fn obj(&self, table: &str) -> ObjectRef {
        ObjectRef {
            schema: Some(self.name.clone()),
            name: table.into(),
        }
    }

    async fn drop_all(mut self) {
        let name = self.name.clone();
        run(
            &mut self.admin,
            &format!(
                "DECLARE @sql nvarchar(max) = N''; \
                 SELECT @sql = @sql + N'DROP TABLE ' + QUOTENAME(N'{name}') + N'.' + QUOTENAME(name) + N'; ' \
                 FROM sys.tables WHERE schema_id = SCHEMA_ID(N'{name}'); \
                 EXEC (@sql); DROP SCHEMA {};",
                self.q
            ),
        )
        .await;
    }
}

fn page(obj: ObjectRef, filters: Vec<Filter>) -> PageRequest {
    PageRequest {
        object: obj,
        limit: 100,
        offset: 0,
        sort: None,
        filters,
        combine: FilterCombine::And,
    }
}

fn filter(column: Option<&str>, op: FilterOp, values: &[&str]) -> Filter {
    Filter {
        column: column.map(str::to_owned),
        op,
        values: values.iter().map(|v| v.to_string()).collect(),
    }
}

fn int_of(v: &CellValue) -> i64 {
    match v {
        CellValue::Int(n) => *n,
        CellValue::BigInt(s) | CellValue::Decimal(s) | CellValue::Text(s) => s.parse().unwrap(),
        other => panic!("not an integer: {other:?}"),
    }
}

/// The `id` column of a page's rows.
async fn ids(s: &SqlServerSession, info: &TableInfo, req: &PageRequest) -> Vec<i64> {
    let stmt = build_page(D, info, req).unwrap();
    let set = s.query(&stmt).await.unwrap_or_else(|e| panic!("{}: {e:?}", stmt.sql));
    let at = set.columns.iter().position(|c| c.name == "id").unwrap();
    set.rows.iter().map(|r| int_of(&r[at])).collect()
}

fn key(id: i64) -> RowKey {
    RowKey(vec![("id".into(), CellValue::Int(id))])
}

fn text(v: &str) -> EditValue {
    EditValue::Text(v.into())
}

/// Statements, expect-one flags and probes of `changes`, as the manager builds them.
fn built(info: &TableInfo, changes: &[RowChange]) -> (Vec<Statement>, Vec<bool>, Vec<Option<Statement>>) {
    let stmts = changes.iter().map(|c| dml::build_change(D, info, c).unwrap()).collect();
    let expect = changes.iter().map(RowChange::expects_one_row).collect();
    let probes = changes.iter().map(|c| dml::build_probe(D, info, c).unwrap()).collect();
    (stmts, expect, probes)
}

fn guard(info: &TableInfo) -> TableGuard {
    TableGuard {
        object: info.object.clone(),
        identity: info.identity.clone().expect("SQL Server tables have an identity"),
    }
}

const ORDERS: &str = "CREATE TABLE $s.orders (
       id int IDENTITY(1, 1) NOT NULL PRIMARY KEY,
       note nvarchar(20) NULL,
       status nvarchar(10) NOT NULL CONSTRAINT df_status DEFAULT N'new',
       at datetime2(3) NULL,
       amount decimal(12, 2) NULL,
       version rowversion
     );
     INSERT INTO $s.orders (note, at, amount) VALUES
       (N'plain', '2024-01-02T10:00:00', 1.50),
       (N'a[b%_c', '2024-02-03T11:00:00', 2.00),
       (N'percent 100%', NULL, NULL),
       (NULL, '2024-03-04T12:00:00', 10),
       (N'last', '2024-04-05T13:00:00', 20);";

#[tokio::test]
async fn pages_follow_key_order_and_filter_through_the_builders() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run(ORDERS).await;
        let s = session(url).await;
        let info = s.table_info(&f.obj("orders")).await.unwrap();
        let all = |filters| page(f.obj("orders"), filters);

        // Key order, OFFSET … FETCH.
        assert_eq!(ids(&s, &info, &all(vec![])).await, [1, 2, 3, 4, 5]);
        let mut second = all(vec![]);
        second.limit = 2;
        second.offset = 2;
        assert_eq!(ids(&s, &info, &second).await, [3, 4]);
        let mut sorted = all(vec![]);
        sorted.sort = Some(("amount".into(), SortDir::Desc));
        assert_eq!(ids(&s, &info, &sorted).await, [5, 4, 2, 1, 3]);

        // Each operator through the builders.
        let cases: Vec<(Filter, Vec<i64>)> = vec![
            (filter(Some("note"), FilterOp::Eq, &["plain"]), vec![1]),
            (filter(Some("id"), FilterOp::Neq, &["1"]), vec![2, 3, 4, 5]),
            (filter(Some("amount"), FilterOp::Gt, &["2"]), vec![4, 5]),
            (filter(Some("amount"), FilterOp::Lte, &["2"]), vec![1, 2]),
            (filter(Some("id"), FilterOp::In, &["1", "3", "5"]), vec![1, 3, 5]),
            (filter(Some("id"), FilterOp::NotIn, &["1", "3", "5"]), vec![2, 4]),
            (filter(Some("id"), FilterOp::Between, &["2", "4"]), vec![2, 3, 4]),
            (filter(Some("note"), FilterOp::Contains, &["[b%_"]), vec![2]),
            (filter(Some("note"), FilterOp::Contains, &["100%"]), vec![3]),
            (filter(Some("status"), FilterOp::NotContains, &["x"]), vec![1, 2, 3, 4, 5]),
            (filter(Some("note"), FilterOp::Like, &["p%"]), vec![1, 3]),
            (filter(Some("note"), FilterOp::IsNull, &[]), vec![4]),
            (filter(Some("at"), FilterOp::IsNotNull, &[]), vec![1, 2, 4, 5]),
            // Dates read as ISO whatever the login's language (`SET DATEFORMAT ymd`).
            (filter(Some("at"), FilterOp::Gte, &["2024-03-04"]), vec![4, 5]),
            // Any column: the date column is searched as `yyyy-mm-dd hh:mi:ss.mmm` text.
            (filter(None, FilterOp::Contains, &["2024-02-03"]), vec![2]),
            (filter(None, FilterOp::Contains, &["[b"]), vec![2]),
            (filter(Some("id"), FilterOp::Raw, &["[id] % 2 = 0 -- even"]), vec![2, 4]),
        ];
        for (flt, expected) in cases {
            let label = format!("{flt:?}");
            assert_eq!(ids(&s, &info, &all(vec![flt])).await, expected, "{label}");
        }
        // A raw filter that would add a statement is refused before anything is sent.
        let e = build_page(
            D,
            &info,
            &all(vec![filter(None, FilterOp::Raw, &["1=1) DELETE FROM orders SELECT 1 WHERE (1=1"])]),
        )
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert_eq!(f.scalar("SELECT COUNT(*) FROM $s.orders").await, 5);

        // Capped filtered count.
        let none: Vec<Filter> = vec![];
        let count = build_filtered_count(D, &info, &none, FilterCombine::And, 3).unwrap();
        let set = s.query(&count).await.unwrap();
        assert_eq!(int_of(&set.rows[0][0]), 3);
        let count = build_filtered_count(
            D,
            &info,
            &[filter(Some("amount"), FilterOp::Gt, &["2"])],
            FilterCombine::And,
            1000,
        )
        .unwrap();
        assert_eq!(int_of(&s.query(&count).await.unwrap().rows[0][0]), 2);
        f.drop_all().await;
    }
}

#[tokio::test]
async fn heap_pages_without_order() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run("CREATE TABLE $s.heap (id int NULL); INSERT INTO $s.heap VALUES (1), (2), (3);")
            .await;
        let s = session(url).await;
        let info = s.table_info(&f.obj("heap")).await.unwrap();
        assert!(info.row_key.is_none());
        let mut got = ids(&s, &info, &page(f.obj("heap"), vec![])).await;
        got.sort_unstable();
        assert_eq!(got, [1, 2, 3]);
        f.drop_all().await;
    }
}

#[tokio::test]
async fn edits_insert_update_delete_in_one_transaction() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run(ORDERS).await;
        let s = session(url).await;
        let info = s.table_info(&f.obj("orders")).await.unwrap();
        let changes = vec![
            // The identity, the DEFAULT and the rowversion are left to the server.
            RowChange::Insert {
                values: vec![
                    ("note".into(), text("new row")),
                    ("status".into(), EditValue::Default),
                    ("at".into(), text("2024-12-31 23:59:59.123")),
                ],
            },
            RowChange::Update {
                key: key(1),
                set: vec![("note".into(), text("changed")), ("amount".into(), EditValue::Null)],
            },
            RowChange::Delete { key: key(5) },
        ];
        let (stmts, expect, probes) = built(&info, &changes);
        let out = s
            .apply_guarded(&stmts, &expect, &probes, &guard(&info))
            .await
            .unwrap();
        assert!(out.applied, "{out:?}");
        assert_eq!(out.affected, [1, 1, 1]);
        assert_eq!(f.scalar("SELECT COUNT(*) FROM $s.orders").await, 5);
        assert_eq!(
            f.scalar("SELECT COUNT(*) FROM $s.orders WHERE id = 6 AND note = N'new row' AND status = N'new' AND at = '2024-12-31T23:59:59.123'")
                .await,
            1
        );
        assert_eq!(
            f.scalar("SELECT COUNT(*) FROM $s.orders WHERE id = 1 AND note = N'changed' AND amount IS NULL").await,
            1
        );
        assert_eq!(f.scalar("SELECT COUNT(*) FROM $s.orders WHERE id = 5").await, 0);
        // A value for the identity column is refused before anything is sent.
        let refused = dml::build_change(
            D,
            &info,
            &RowChange::Insert {
                values: vec![("id".into(), text("99"))],
            },
        );
        assert_eq!(refused.unwrap_err().kind, ErrorKind::Invalid);
        // The session is still usable and outside any transaction.
        let left = s.execute("SELECT @@TRANCOUNT AS n").await.unwrap();
        assert_eq!(int_of(&left.result.unwrap().rows[0][0]), 0);
        f.drop_all().await;
    }
}

#[tokio::test]
async fn stale_row_rolls_back_everything() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run(ORDERS).await;
        let s = session(url).await;
        let info = s.table_info(&f.obj("orders")).await.unwrap();
        let changes = vec![
            RowChange::Update {
                key: key(1),
                set: vec![("note".into(), text("written?"))],
            },
            RowChange::Delete { key: key(999) },
        ];
        let (stmts, expect, probes) = built(&info, &changes);
        let out = s.apply_probed(&stmts, &expect, &probes).await.unwrap();
        assert!(!out.applied);
        assert_eq!(out.failed_index, Some(1));
        assert_eq!(out.error.unwrap().message, dml::STALE_ROW);
        assert_eq!(f.scalar("SELECT COUNT(*) FROM $s.orders WHERE note = N'written?'").await, 0);
        f.drop_all().await;
    }
}

#[tokio::test]
async fn trigger_counts_do_not_break_expect_one() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run(ORDERS).await;
        f.run("CREATE TABLE $s.audit (id int IDENTITY PRIMARY KEY, what nvarchar(20))").await;
        // A trigger without SET NOCOUNT ON whose LAST statement touches 3 rows: its counts
        // reach the client before the statement's own 1.
        f.run(
            "CREATE TRIGGER $s.orders_audit ON $s.orders AFTER UPDATE, DELETE AS \
             BEGIN \
               UPDATE $s.audit SET what = N'z' WHERE what = N'a'; \
               INSERT INTO $s.audit (what) VALUES (N'a'), (N'b'), (N'c'); \
             END",
        )
        .await;
        // An INSTEAD OF trigger that does nothing.
        f.run("CREATE TABLE $s.frozen (id int NOT NULL PRIMARY KEY, v int)").await;
        f.run("INSERT INTO $s.frozen VALUES (1, 1)").await;
        f.run("CREATE TRIGGER $s.frozen_keep ON $s.frozen INSTEAD OF UPDATE AS BEGIN SET NOCOUNT ON; END")
            .await;
        let s = session(url).await;
        let info = s.table_info(&f.obj("orders")).await.unwrap();
        let changes = vec![
            RowChange::Update {
                key: key(1),
                set: vec![("note".into(), text("x"))],
            },
            RowChange::Delete { key: key(2) },
        ];
        let (stmts, expect, probes) = built(&info, &changes);
        let out = s
            .apply_guarded(&stmts, &expect, &probes, &guard(&info))
            .await
            .unwrap();
        assert!(out.applied, "{out:?}");
        assert_eq!(out.affected, [1, 1]);
        assert_eq!(f.scalar("SELECT COUNT(*) FROM $s.audit").await, 6);

        let frozen = s.table_info(&f.obj("frozen")).await.unwrap();
        let change = [RowChange::Update {
            key: key(1),
            set: vec![("v".into(), text("2"))],
        }];
        let (stmts, expect, probes) = built(&frozen, &change);
        let out = s.apply_probed(&stmts, &expect, &probes).await.unwrap();
        // SQL Server counts the row handed to the INSTEAD OF trigger as touched: the commit
        // is applied although the trigger kept the row as it was (a limit, `apply.rs` docs).
        assert!(out.applied, "{out:?}");
        assert_eq!(out.affected, [1]);
        assert_eq!(f.scalar("SELECT v FROM $s.frozen WHERE id = 1").await, 1);
        f.drop_all().await;
    }
}

#[tokio::test]
async fn nocount_session_does_not_break_edits() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run(ORDERS).await;
        let s = session(url).await;
        // As a SQL statement on the same session would leave it.
        s.execute("SET NOCOUNT ON").await.unwrap();
        let info = s.table_info(&f.obj("orders")).await.unwrap();
        let (stmts, expect, probes) = built(
            &info,
            &[RowChange::Update {
                key: key(3),
                set: vec![("note".into(), text("counted"))],
            }],
        );
        let out = s.apply_probed(&stmts, &expect, &probes).await.unwrap();
        assert!(out.applied, "{out:?}");
        assert_eq!(out.affected, [1]);
        f.drop_all().await;
    }
}

#[tokio::test]
async fn string_too_long_is_an_error_not_truncated() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run(ORDERS).await;
        let s = session(url).await;
        let info = s.table_info(&f.obj("orders")).await.unwrap();
        let (stmts, expect, probes) = built(
            &info,
            &[RowChange::Update {
                key: key(1),
                set: vec![("note".into(), text("far more than twenty characters"))],
            }],
        );
        let out = s.apply_probed(&stmts, &expect, &probes).await.unwrap();
        assert!(!out.applied);
        assert_eq!(out.failed_index, Some(0));
        let e = out.error.unwrap();
        assert_eq!(e.kind, ErrorKind::Query);
        assert!(matches!(e.code, Some(2628) | Some(8152)), "{e:?}");
        assert_eq!(f.scalar("SELECT COUNT(*) FROM $s.orders WHERE id = 1 AND note = N'plain'").await, 1);
        f.drop_all().await;
    }
}

/// A replaced table is refused inside the transaction, before any change (#791).
#[tokio::test]
async fn replaced_table_is_refused() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run(ORDERS).await;
        let s = session(url).await;
        let info = s.table_info(&f.obj("orders")).await.unwrap();
        let (stmts, expect, probes) = built(
            &info,
            &[RowChange::Update {
                key: key(1),
                set: vec![("note".into(), text("written?"))],
            }],
        );
        f.run("DROP TABLE $s.orders").await;
        f.run(ORDERS).await;
        let e = s
            .apply_guarded(&stmts, &expect, &probes, &guard(&info))
            .await
            .unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, dml::TABLE_REPLACED));
        assert_eq!(f.scalar("SELECT COUNT(*) FROM $s.orders WHERE note = N'written?'").await, 0);
        // Gone altogether: the same refusal.
        f.run("DROP TABLE $s.orders").await;
        let e = s
            .apply_guarded(&stmts, &expect, &probes, &guard(&info))
            .await
            .unwrap_err();
        assert_eq!(e.message, dml::TABLE_REPLACED);
        let left = s.execute("SELECT @@TRANCOUNT AS n").await.unwrap();
        assert_eq!(int_of(&left.result.unwrap().rows[0][0]), 0);
        f.drop_all().await;
    }
}

/// Review of #944: the identity covers the column list. Two columns swapped with
/// `sp_rename`, or a column retyped, after the tab read the table: the commit is refused
/// and nothing is written. A new index changes nothing a commit relies on: it goes through.
#[tokio::test]
async fn column_changes_are_refused_index_changes_are_not() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        let create = "CREATE TABLE $s.people (id int NOT NULL PRIMARY KEY, \
                      first_name nvarchar(20) NULL, last_name nvarchar(20) NULL); \
                      INSERT INTO $s.people VALUES (1, N'Ada', N'Lovelace');";
        f.run(create).await;
        let s = session(url).await;
        let edit = |info: &TableInfo| {
            built(
                info,
                &[RowChange::Update {
                    key: key(1),
                    set: vec![("first_name".into(), text("Grace"))],
                }],
            )
        };
        let q = f.q.clone();
        let rename = |from: &str, to: &str| {
            format!("EXEC sp_rename N'{q}.people.{from}', N'{to}', 'COLUMN';")
        };

        // Swapped names: the UPDATE would write the last name.
        let info = s.table_info(&f.obj("people")).await.unwrap();
        let (stmts, expect, probes) = edit(&info);
        f.run(&format!(
            "{} {} {}",
            rename("first_name", "tmp_name"),
            rename("last_name", "first_name"),
            rename("tmp_name", "last_name")
        ))
        .await;
        let e = s.apply_guarded(&stmts, &expect, &probes, &guard(&info)).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, dml::TABLE_REPLACED));
        assert_eq!(f.scalar("SELECT COUNT(*) FROM $s.people WHERE first_name = N'Grace' OR last_name = N'Grace'").await, 0);

        // Retyped under the same name.
        let info = s.table_info(&f.obj("people")).await.unwrap();
        let (stmts, expect, probes) = edit(&info);
        f.run("ALTER TABLE $s.people ALTER COLUMN first_name nvarchar(40) NULL").await;
        let e = s.apply_guarded(&stmts, &expect, &probes, &guard(&info)).await.unwrap_err();
        assert_eq!(e.message, dml::TABLE_REPLACED);

        // A new index: the same table for a commit.
        let info = s.table_info(&f.obj("people")).await.unwrap();
        let (stmts, expect, probes) = edit(&info);
        f.run("CREATE INDEX ix_people_last ON $s.people (last_name)").await;
        let out = s.apply_guarded(&stmts, &expect, &probes, &guard(&info)).await.unwrap();
        assert!(out.applied, "{out:?}");
        assert_eq!(f.scalar("SELECT COUNT(*) FROM $s.people WHERE first_name = N'Grace'").await, 1);
        f.drop_all().await;
    }
}

/// Review of #944, #949: two commits on an empty table both commit (the guard's intent lock
/// does not make either wait for the other, and no lock conversion can deadlock them).
#[tokio::test]
async fn concurrent_commits_on_an_empty_table_both_end() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run("CREATE TABLE $s.empty (id int IDENTITY NOT NULL PRIMARY KEY, note nvarchar(20) NULL)").await;
        let (a, b) = (session(url).await, session(url).await);
        let info = a.table_info(&f.obj("empty")).await.unwrap();
        let insert = |note: &str| {
            built(
                &info,
                &[RowChange::Insert {
                    values: vec![("note".into(), text(note))],
                }],
            )
        };
        let (sa, ea, pa) = insert("a");
        let (sb, eb, pb) = insert("b");
        let g = guard(&info);
        let (ra, rb) = tokio::time::timeout(
            Duration::from_secs(40),
            async {
                tokio::join!(
                    a.apply_guarded(&sa, &ea, &pa, &g),
                    b.apply_guarded(&sb, &eb, &pb, &g)
                )
            },
        )
        .await
        .expect("both commits end");
        for out in [ra.unwrap(), rb.unwrap()] {
            assert!(out.applied, "{out:?}");
        }
        assert_eq!(f.scalar("SELECT COUNT(*) FROM $s.empty").await, 2);
        f.drop_all().await;
    }
}

/// Runs the guard's statement (`sqlserver::guard_sql`) on `c`; the rows it returns (the
/// table's row in `sys.objects`).
async fn run_guard(c: &mut Raw, g: &TableGuard) -> Result<usize, tiberius::error::Error> {
    let (sql, params) = sqlserver::guard_sql(g);
    let bound: Vec<&dyn tiberius::ToSql> = params
        .iter()
        .map(|p| match p {
            tablemax_lib::driver::query::SqlParam::Text(t) => t as &dyn tiberius::ToSql,
            tablemax_lib::driver::query::SqlParam::Bytes(b) => b as &dyn tiberius::ToSql,
        })
        .collect();
    Ok(c.query(sql.as_str(), &bound).await?.into_first_result().await?.len())
}

/// A batch that must stop on a lock wait: error 1222 after `SET LOCK_TIMEOUT 500`.
async fn waits(c: &mut Raw, sql: &str) {
    let done = match c.simple_query(format!("SET LOCK_TIMEOUT 500; {sql}")).await {
        Ok(stream) => stream.into_results().await.map(drop),
        Err(e) => Err(e),
    };
    let e = done.expect_err(sql);
    assert!(e.to_string().contains("1222"), "{sql}: {e}");
}

/// The guard's statement (`sqlserver::guard_sql`), run first in a transaction, holds the
/// table against `DROP` until the transaction ends: with a row and on an empty table (the
/// intent-shared table lock of its `REPEATABLEREAD` read, held even when it reads no row).
#[tokio::test]
async fn guard_holds_the_table_against_drop() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run(ORDERS).await;
        f.run("CREATE TABLE $s.empty (id int NOT NULL PRIMARY KEY)").await;
        let s = session(url).await;
        for table in ["orders", "empty"] {
            let info = s.table_info(&f.obj(table)).await.unwrap();
            let mut guarded = raw(url).await;
            run(&mut guarded, "BEGIN TRANSACTION").await;
            let found = run_guard(&mut guarded, &guard(&info)).await.unwrap();
            assert_eq!(found, 1, "{table}: the table's row in sys.objects");
            let mut other = raw(url).await;
            waits(&mut other, &format!("DROP TABLE {}.{table}", f.q)).await;
            run(&mut guarded, "ROLLBACK TRANSACTION").await;
        }
        f.drop_all().await;
    }
}

/// #949: on an empty table the guard holds only an intent-shared table lock, so a second
/// transaction's guard passes while the first is open, and both then insert and commit.
/// Both guards pass before either changes anything: the interleaving that deadlocked (error
/// 1205) when an empty table made each guard convert its lock to `X`. DROP and ALTER still
/// wait meanwhile.
#[tokio::test]
async fn two_guards_on_an_empty_table_neither_wait_nor_deadlock() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run("CREATE TABLE $s.empty (id int IDENTITY NOT NULL PRIMARY KEY, note nvarchar(20) NULL)").await;
        let s = session(url).await;
        let g = guard(&s.table_info(&f.obj("empty")).await.unwrap());
        let table = format!("{}.empty", f.q);
        let (mut a, mut b) = (raw(url).await, raw(url).await);
        for c in [&mut a, &mut b] {
            run(c, "SET LOCK_TIMEOUT 5000; BEGIN TRANSACTION").await;
        }
        assert_eq!(run_guard(&mut a, &g).await.unwrap(), 1);
        let second = run_guard(&mut b, &g).await;
        assert_eq!(
            second.as_ref().ok(),
            Some(&1),
            "a second guard on an empty table must not wait for the first: {second:?}"
        );
        let object = table.replace('\'', "''");
        for c in [&mut a, &mut b] {
            let modes: Vec<String> = c
                .simple_query(format!(
                    "SELECT request_mode FROM sys.dm_tran_locks WHERE request_session_id = @@SPID \
                     AND resource_type = N'OBJECT' AND resource_database_id = DB_ID() \
                     AND resource_associated_entity_id = OBJECT_ID(N'{object}')"
                ))
                .await
                .unwrap()
                .into_first_result()
                .await
                .unwrap()
                .iter()
                .map(|r| r.get::<&str, _>(0).unwrap_or_default().to_owned())
                .collect();
            assert_eq!(modes, ["IS"], "the guard's table lock on an empty table");
        }
        let mut other = raw(url).await;
        waits(&mut other, &format!("DROP TABLE {table}")).await;
        waits(&mut other, &format!("ALTER TABLE {table} ADD extra int NULL")).await;
        run(&mut a, &format!("INSERT INTO {table} (note) VALUES (N'a')")).await;
        run(&mut b, &format!("INSERT INTO {table} (note) VALUES (N'b')")).await;
        run(&mut a, "COMMIT TRANSACTION").await;
        run(&mut b, "COMMIT TRANSACTION").await;
        assert_eq!(f.scalar("SELECT COUNT(*) FROM $s.empty").await, 2);
        f.drop_all().await;
    }
}

/// The locks `c`'s session holds in the current database, but the database's own, as
/// `(resource_type, request_mode)`, sorted.
async fn held_locks(c: &mut Raw) -> Vec<(String, String)> {
    let mut held: Vec<(String, String)> = c
        .simple_query(
            "SELECT resource_type, request_mode FROM sys.dm_tran_locks \
             WHERE request_session_id = @@SPID AND resource_database_id = DB_ID() \
             AND resource_type <> N'DATABASE'",
        )
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let text = |i: usize| r.get::<&str, _>(i).unwrap_or_default().trim().to_owned();
            (text(0), text(1))
        })
        .collect();
    held.sort();
    held
}

/// Ends `c`'s open transaction with `sql` (an `UPDATE`) then `COMMIT`; the server's error,
/// if any (1205 for a deadlock victim).
async fn change_then_commit(c: &mut Raw, sql: &str) -> Result<(), String> {
    let done = match c.simple_query(format!("{sql}; COMMIT TRANSACTION")).await {
        Ok(stream) => stream.into_results().await.map(drop),
        Err(e) => Err(e),
    };
    done.map_err(|e| format!("{sql}: {e}"))
}

/// #951: on a table with rows the guard holds no row lock, only the table's intent-shared
/// lock: a commit never holds a row it does not change, so two commits that both passed the
/// guard and then change the same row (or each other's first rows) wait for each other
/// instead of deadlocking (error 1205). The reads that held the first row (`S`, then `U`)
/// each deadlocked one of these pairs.
#[tokio::test]
async fn two_guards_then_changes_of_the_same_rows_wait_instead_of_deadlocking() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run(ORDERS).await;
        let s = session(url).await;
        let g = guard(&s.table_info(&f.obj("orders")).await.unwrap());
        let table = format!("{}.orders", f.q);
        for (row_a, row_b) in [(1, 1), (2, 1), (1, 2)] {
            let (mut a, mut b) = (raw(url).await, raw(url).await);
            for c in [&mut a, &mut b] {
                run(c, "SET LOCK_TIMEOUT 20000; BEGIN TRANSACTION").await;
            }
            // Both pass the guard before either changes anything (the barrier).
            assert_eq!(run_guard(&mut a, &g).await.unwrap(), 1);
            let second = run_guard(&mut b, &g).await;
            assert_eq!(second.as_ref().ok(), Some(&1), "the second guard: {second:?}");
            let mut other = raw(url).await;
            waits(&mut other, &format!("DROP TABLE {table}")).await;
            waits(&mut other, &format!("ALTER TABLE {table} ADD extra int NULL")).await;
            let update = |row: i64, note: &str| {
                format!("UPDATE {table} SET note = N'{note}' WHERE id = {row}")
            };
            let (sql_a, sql_b) = (update(row_a, "by a"), update(row_b, "by b"));
            let (ra, rb) = tokio::time::timeout(Duration::from_secs(40), async {
                tokio::join!(
                    change_then_commit(&mut a, &sql_a),
                    change_then_commit(&mut b, &sql_b)
                )
            })
            .await
            .expect("both commits end");
            assert_eq!((ra, rb), (Ok(()), Ok(())), "rows {row_a} and {row_b}");
        }
        f.drop_all().await;
    }
}

/// #951: on a table with rows the guard holds the table's intent-shared lock and no row or
/// page lock, so a first row another transaction holds does not make it wait.
#[tokio::test]
async fn guard_holds_no_row_and_does_not_wait_for_a_held_first_row() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run(ORDERS).await;
        let s = session(url).await;
        let g = guard(&s.table_info(&f.obj("orders")).await.unwrap());
        let mut holder = raw(url).await;
        run(
            &mut holder,
            &format!("BEGIN TRANSACTION; UPDATE {}.orders SET note = N'held' WHERE id = 1", f.q),
        )
        .await;
        let mut guarded = raw(url).await;
        run(&mut guarded, "SET LOCK_TIMEOUT 500; BEGIN TRANSACTION").await;
        let found = run_guard(&mut guarded, &g).await;
        assert_eq!(found.as_ref().ok(), Some(&1), "{found:?}");
        let held = held_locks(&mut guarded).await;
        let rows: Vec<_> = held.iter().filter(|(kind, _)| ["KEY", "RID", "PAGE"].contains(&kind.as_str())).collect();
        assert!(rows.is_empty(), "the guard holds rows or pages: {held:?}");
        let object = format!("{}.orders", f.q).replace('\'', "''");
        let on_table = scalar(
            &mut guarded,
            &format!(
                "SELECT COUNT(*) FROM sys.dm_tran_locks WHERE request_session_id = @@SPID \
                 AND resource_type = N'OBJECT' AND resource_database_id = DB_ID() \
                 AND resource_associated_entity_id = OBJECT_ID(N'{object}') AND request_mode = N'IS'"
            ),
        )
        .await;
        assert_eq!(on_table, 1, "the guard's intent-shared table lock: {held:?}");
        run(&mut guarded, "ROLLBACK TRANSACTION").await;
        run(&mut holder, "ROLLBACK TRANSACTION").await;
        f.drop_all().await;
    }
}

#[tokio::test]
async fn lock_wait_is_bounded_and_cancel_during_apply_rolls_back() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run(ORDERS).await;
        let s = session(url).await;
        let info = s.table_info(&f.obj("orders")).await.unwrap();
        let mut holder = raw(url).await;
        run(&mut holder, &format!("BEGIN TRANSACTION; UPDATE {}.orders SET note = N'held' WHERE id = 4", f.q)).await;
        let changes = vec![
            RowChange::Insert {
                values: vec![("note".into(), text("first"))],
            },
            RowChange::Update {
                key: key(4),
                set: vec![("note".into(), text("blocked"))],
            },
        ];
        let (stmts, expect, probes) = built(&info, &changes);

        // Cancel while the second change waits for the lock: Cancelled, rolled back, and
        // the session is usable and out of the transaction.
        let started = Instant::now();
        let commit = {
            let (s, stmts, expect, probes) = (s.clone(), stmts.clone(), expect.clone(), probes.clone());
            tokio::spawn(async move { s.apply_probed(&stmts, &expect, &probes).await })
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        s.canceller().cancel().await.unwrap();
        let out = tokio::time::timeout(Duration::from_secs(12), commit)
            .await
            .expect("the cancel returns")
            .unwrap();
        assert_eq!(out.unwrap_err().kind, ErrorKind::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
        assert!(!s.is_lost());
        let left = s.execute("SELECT @@TRANCOUNT AS n").await.unwrap();
        assert_eq!(int_of(&left.result.unwrap().rows[0][0]), 0);
        assert_eq!(f.scalar("SELECT COUNT(*) FROM $s.orders WITH (READPAST) WHERE note = N'first'").await, 0);

        // Bounded: past the lock timeout the change fails and nothing is written.
        dml::set_apply_lock_timeout_secs(1);
        let started = Instant::now();
        let out = s.apply_probed(&stmts, &expect, &probes).await;
        dml::set_apply_lock_timeout_secs(dml::APPLY_LOCK_TIMEOUT_SECS);
        let out = out.unwrap();
        assert!(!out.applied);
        assert_eq!(out.failed_index, Some(1));
        assert_eq!(out.error.unwrap().code, Some(1222));
        assert!(started.elapsed() < Duration::from_secs(10));
        run(&mut holder, "ROLLBACK TRANSACTION").await;
        assert_eq!(f.scalar("SELECT COUNT(*) FROM $s.orders WHERE note = N'first'").await, 0);
        // Later grid reads wait for locks again (no 1 s bound left on the session).
        let left = s.execute("SELECT @@LOCK_TIMEOUT AS n").await.unwrap();
        assert_eq!(int_of(&left.result.unwrap().rows[0][0]), -1);
        f.drop_all().await;
    }
}

#[tokio::test]
async fn cell_value_loads_whole_text_by_key() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run(
            "CREATE TABLE $s.docs (
               g uniqueidentifier NOT NULL,
               at datetime2(7) NOT NULL,
               n decimal(20, 6) NOT NULL,
               body nvarchar(max) NULL,
               CONSTRAINT pk_docs PRIMARY KEY (g, at, n)
             );
             INSERT INTO $s.docs VALUES
               ('6F9619FF-8B86-D011-B42D-00C04FC964FF', '2024-05-06T07:08:09.1234567', 12345.678901,
                REPLICATE(CONVERT(nvarchar(max), N'x'), 100000));",
        )
        .await;
        let s = session(url).await;
        let info = s.table_info(&f.obj("docs")).await.unwrap();
        let page_stmt = build_page(D, &info, &page(f.obj("docs"), vec![])).unwrap();
        let set = s.query(&page_stmt).await.unwrap();
        let names: Vec<&str> = set.columns.iter().map(|c| c.name.as_str()).collect();
        let row_key = RowKey(
            ["g", "at", "n"]
                .iter()
                .map(|k| (k.to_string(), set.rows[0][names.iter().position(|c| c == k).unwrap()].clone()))
                .collect(),
        );
        let stmt = dml::build_cell_value(D, &info, &row_key, "body").unwrap();
        let full = s.query_full(&stmt).await.unwrap();
        match &full.rows[0][0] {
            CellValue::Text(t) => assert_eq!(t.chars().count(), 100_000),
            other => panic!("{other:?}"),
        }
        // The same key finds the row for an update.
        let (stmts, expect, probes) = built(
            &info,
            &[RowChange::Update {
                key: row_key,
                set: vec![("body".into(), text("short"))],
            }],
        );
        let out = s.apply_probed(&stmts, &expect, &probes).await.unwrap();
        assert!(out.applied, "{out:?}");
        f.drop_all().await;
    }
}

/// A cell as the grid shows it (`src/features/grid/cellContent.ts`): a float through
/// `shortFloat` (whole numbers up to 2^53 in digits, else 15 significant digits without
/// trailing zeros; only that range is used here), everything else as its text.
fn displayed(v: &CellValue) -> Option<String> {
    Some(match v {
        CellValue::Null => return None,
        CellValue::Int(n) => n.to_string(),
        CellValue::Float(n) if n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0 => {
            format!("{}", *n as i64)
        }
        CellValue::Float(n) => {
            assert!((1e-6..1e15).contains(&n.abs()), "{n} is outside the tested range");
            let rounded: f64 = format!("{n:.14e}").parse().unwrap();
            format!("{rounded}")
        }
        CellValue::BigInt(s) | CellValue::Decimal(s) | CellValue::Text(s) | CellValue::Temporal(s) => {
            s.clone()
        }
        other => panic!("not expected here: {other:?}"),
    })
}

/// #456: a "contains" search over float, real, money, xml, uniqueidentifier and the date
/// types finds the text the grid shows (the server's own CAST keeps 6 float digits and 2
/// money decimals), on one column and over all columns.
#[tokio::test]
async fn contains_finds_the_text_the_grid_shows_for_each_type() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut f = Fixture::new(url).await;
        f.run(
            "CREATE TABLE $s.vals (
               id int NOT NULL PRIMARY KEY,
               f float NULL, r real NULL, m money NULL, sm smallmoney NULL, x xml NULL,
               g uniqueidentifier NULL, sdt smalldatetime NULL, dto datetimeoffset(3) NULL
             );
             INSERT INTO $s.vals VALUES
               (1, 3.14159265358979, 0.1, 1234.5678, 214748.3647, N'<a>hello</a>',
                '6f9619ff-8b86-d011-b42d-00c04fc964ff', '2024-01-31T10:01:00',
                '2024-01-31T10:00:00.123+01:00'),
               (2, 2.675, 1.0000001, -0.0001, 1.5, N'<b x=\"1\">a b</b>', NULL, NULL, NULL),
               (3, 0.1e0 + 0.2e0, 123456789, 3, NULL, CONVERT(xml, N'<c>   </c>', 1), NULL, NULL, NULL),
               (4, 15.3, -2.5, NULL, NULL, NULL, NULL, NULL, NULL),
               (5, -0.000123456789, 16777216, NULL, NULL, NULL, NULL, NULL, NULL),
               (6, 123456789012.345, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
               (7, 9007199254740991, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
               (8, 1.0000000000000002, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
               (9, 0, NULL, NULL, NULL, NULL, NULL, NULL, NULL);",
        )
        .await;
        let s = session(url).await;
        let info = s.table_info(&f.obj("vals")).await.unwrap();
        let all = |filters| page(f.obj("vals"), filters);
        let stmt = build_page(D, &info, &all(vec![])).unwrap();
        let set = s.query(&stmt).await.unwrap();
        let at = |name: &str| set.columns.iter().position(|c| c.name == name).unwrap();

        // What the grid shows for the values of the issue and the tricky ones.
        let shown = |id: usize, col: &str| displayed(&set.rows[id - 1][at(col)]).unwrap();
        assert_eq!(shown(1, "f"), "3.14159265358979");
        assert_eq!(shown(2, "f"), "2.675");
        assert_eq!(shown(3, "f"), "0.3");
        assert_eq!(shown(8, "f"), "1");
        assert_eq!(shown(3, "r"), "123456790");
        assert_eq!(shown(1, "m"), "1234.5678");
        assert_eq!(shown(1, "g"), "6F9619FF-8B86-D011-B42D-00C04FC964FF");
        assert_eq!(shown(1, "sdt"), "2024-01-31 10:01:00");

        // Every cell is found by its whole displayed text and by a part of it, on its
        // column and over all columns.
        for (row, values) in set.rows.iter().enumerate() {
            let id = int_of(&values[at("id")]);
            for col in ["f", "r", "m", "sm", "x", "g", "sdt", "dto"] {
                let Some(text) = displayed(&values[at(col)]) else { continue };
                let chars: Vec<char> = text.chars().collect();
                let mut probes = vec![text.clone()];
                if chars.len() > 2 {
                    probes.push(chars[1..chars.len() - 1].iter().collect());
                }
                for probe in probes {
                    for flt in [
                        filter(Some(col), FilterOp::Contains, &[&probe]),
                        filter(None, FilterOp::Contains, &[&probe]),
                    ] {
                        let label = format!("row {} {col} shows {text:?}: {flt:?}", row + 1);
                        assert!(ids(&s, &info, &all(vec![flt])).await.contains(&id), "{label}");
                    }
                }
            }
        }

        // Only what is on screen: not the server's 17 digits, not its 2 money decimals,
        // and the user's `_` is no wildcard.
        let cases: Vec<(Filter, Vec<i64>)> = vec![
            (filter(Some("f"), FilterOp::Contains, &["3.1415926"]), vec![1]),
            (filter(Some("f"), FilterOp::Contains, &["2.67499"]), vec![]),
            (filter(Some("f"), FilterOp::Contains, &["0.30000000000000004"]), vec![]),
            (filter(Some("f"), FilterOp::Contains, &["e+"]), vec![]),
            (filter(Some("r"), FilterOp::Contains, &["0.100000001"]), vec![]),
            (filter(Some("m"), FilterOp::Contains, &["1234.5678"]), vec![1]),
            (filter(Some("m"), FilterOp::Contains, &["3.0000"]), vec![3]),
            (filter(Some("sm"), FilterOp::Contains, &["1_5"]), vec![]),
            (filter(Some("x"), FilterOp::Contains, &["hello"]), vec![1]),
            (filter(Some("g"), FilterOp::Contains, &["8B86-D011"]), vec![1]),
            (filter(None, FilterOp::Contains, &["1234.5678"]), vec![1]),
            (filter(Some("f"), FilterOp::NotContains, &["3.14"]), vec![2, 3, 4, 5, 6, 7, 8, 9]),
        ];
        for (flt, expected) in cases {
            let label = format!("{flt:?}");
            assert_eq!(ids(&s, &info, &all(vec![flt])).await, expected, "{label}");
        }
        f.drop_all().await;
    }
}
