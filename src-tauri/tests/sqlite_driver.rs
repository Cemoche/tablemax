use std::sync::Arc;
use std::time::Duration;

use tablemax_lib::driver::query::{
    Filter, FilterCombine, FilterOp, build_filtered_count, build_page, read_count,
};
use tablemax_lib::driver::sqlite::connect_sqlite;
use tablemax_lib::driver::{
    DbObject, ObjectKind, ObjectRef, PageRequest, ResultSet, RowCount, Session, SortDir,
};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::value::{CellValue, MAX_RESULT_ROWS};

/// One page the way the manager builds it: metadata, `build_page`, `query`.
async fn page(s: &dyn Session, req: PageRequest) -> ResultSet {
    let info = s.table_info(&req.object).await.unwrap();
    let stmt = build_page(s.dialect(), &info, &req).unwrap();
    s.query(&stmt).await.unwrap()
}

async fn open() -> (tempfile::TempDir, Arc<dyn Session>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    // Create the file with rusqlite directly (driver never creates).
    rusqlite::Connection::open(&path).unwrap();
    let s = connect_sqlite(&path).await.unwrap();
    (dir, s)
}

fn obj(name: &str) -> ObjectRef {
    ObjectRef {
        schema: None,
        name: name.into(),
    }
}

#[tokio::test]
async fn lists_tables_and_views() {
    let (_d, s) = open().await;
    s.execute("CREATE TABLE customers (id INTEGER PRIMARY KEY)")
        .await
        .unwrap();
    s.execute("CREATE VIEW big AS SELECT * FROM customers")
        .await
        .unwrap();
    assert_eq!(s.list_schemas().await.unwrap(), vec!["main".to_string()]);
    let objs = s.list_objects(None).await.unwrap();
    assert_eq!(
        objs,
        vec![
            DbObject {
                schema: Some("main".into()),
                name: "big".into(),
                kind: ObjectKind::View
            },
            DbObject {
                schema: Some("main".into()),
                name: "customers".into(),
                kind: ObjectKind::Table
            },
        ]
    );
}

#[tokio::test]
async fn fetch_page_sorts_and_paginates() {
    let (_d, s) = open().await;
    s.execute("CREATE TABLE n (id INTEGER)").await.unwrap();
    s.execute("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM c WHERE x<25) INSERT INTO n SELECT x FROM c")
        .await
        .unwrap();
    let rs = page(
        &*s,
        PageRequest {
            object: obj("n"),
            limit: 10,
            offset: 10,
            sort: Some(("id".into(), SortDir::Desc)),
            filters: vec![],
            combine: FilterCombine::And,
        },
    )
    .await;
    let ids: Vec<_> = rs.rows.iter().map(|r| r[0].clone()).collect();
    let want: Vec<_> = (6..=15).rev().map(CellValue::Int).collect();
    assert_eq!(ids, want);
    assert_eq!(rs.columns[0].type_name, "INTEGER");
    assert!(!rs.truncated);
    assert_eq!(
        s.count_rows(&obj("n"), 500_000).await.unwrap(),
        RowCount::Exact(25)
    );
}

#[tokio::test]
async fn weird_identifier_table_opens() {
    let (_d, s) = open().await;
    s.execute(r#"CREATE TABLE "My ""Table""" (x)"#)
        .await
        .unwrap();
    s.execute(r#"INSERT INTO "My ""Table""" VALUES (1)"#)
        .await
        .unwrap();
    let rs = page(
        &*s,
        PageRequest {
            object: ObjectRef {
                schema: Some("main".into()),
                name: r#"My "Table""#.into(),
            },
            limit: 10,
            offset: 0,
            sort: None,
            filters: vec![],
            combine: FilterCombine::And,
        },
    )
    .await;
    assert_eq!(rs.rows.len(), 1);
}

#[tokio::test]
async fn maps_types_and_null_vs_empty() {
    let (_d, s) = open().await;
    let out = s
        .execute("SELECT NULL, '', 42, 1.5, x'00ff'")
        .await
        .unwrap();
    assert_eq!(out.rows_affected, None);
    let rs = out.result.unwrap();
    assert_eq!(
        rs.rows[0],
        vec![
            CellValue::Null,
            CellValue::Text(String::new()),
            CellValue::Int(42),
            CellValue::Float(1.5),
            CellValue::Bytes {
                len: 2,
                hex_preview: "00ff".into()
            },
        ]
    );
}

#[tokio::test]
async fn long_text_cell_is_truncated() {
    let (_d, s) = open().await;
    s.execute("CREATE TABLE big (t TEXT)").await.unwrap();
    s.execute("INSERT INTO big VALUES (replace(hex(zeroblob(1500000)), '0', 'a'))")
        .await
        .unwrap();
    let rs = page(
        &*s,
        PageRequest {
            object: obj("big"),
            limit: 10,
            offset: 0,
            sort: None,
            filters: vec![],
            combine: FilterCombine::And,
        },
    )
    .await;
    assert!(matches!(
        rs.rows[0][0],
        CellValue::LongText { len: 3_000_000, .. }
    ));
}

#[tokio::test]
async fn execute_ddl_returns_rows_affected_without_result() {
    let (_d, s) = open().await;
    s.execute("CREATE TABLE t (a)").await.unwrap();
    let out = s.execute("INSERT INTO t VALUES (1),(2),(3)").await.unwrap();
    assert!(out.result.is_none());
    assert_eq!(out.rows_affected, Some(3));
}

#[tokio::test]
async fn ddl_after_dml_reports_zero_rows_affected() {
    let (_d, s) = open().await;
    s.execute("CREATE TABLE t (a)").await.unwrap();
    s.execute("INSERT INTO t VALUES (1),(2),(3)").await.unwrap();
    let out = s.execute("CREATE TABLE u (a)").await.unwrap();
    assert_eq!(out.rows_affected, Some(0));
    let out = s.execute("DELETE FROM t WHERE a > 100").await.unwrap();
    assert_eq!(out.rows_affected, Some(0));
}

#[tokio::test]
async fn trigger_rows_are_not_counted() {
    let (_d, s) = open().await;
    s.execute("CREATE TABLE t (a)").await.unwrap();
    s.execute("CREATE TABLE log (x)").await.unwrap();
    s.execute(
        "CREATE TRIGGER tr AFTER INSERT ON t BEGIN INSERT INTO log VALUES (1); INSERT INTO log VALUES (2); END",
    )
    .await
    .unwrap();
    let out = s.execute("INSERT INTO t VALUES (1)").await.unwrap();
    assert_eq!(out.rows_affected, Some(1));
}

#[tokio::test]
async fn cascaded_rows_are_not_counted() {
    let (_d, s) = open().await;
    s.execute("PRAGMA foreign_keys=ON").await.unwrap();
    s.execute("CREATE TABLE p (id INTEGER PRIMARY KEY)")
        .await
        .unwrap();
    s.execute("CREATE TABLE c (pid INTEGER REFERENCES p(id) ON DELETE CASCADE)")
        .await
        .unwrap();
    s.execute("INSERT INTO p VALUES (1)").await.unwrap();
    s.execute("INSERT INTO c VALUES (1),(1),(1)").await.unwrap();
    let out = s.execute("DELETE FROM p WHERE id = 1").await.unwrap();
    assert_eq!(out.rows_affected, Some(1));
}

#[tokio::test]
async fn path_starting_with_file_scheme_is_a_plain_path() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("t.db");
    rusqlite::Connection::open(&real).unwrap();
    // As a URI this would open `real`; as a plain path it does not exist.
    let uri_like = format!("file:{}", real.display());
    let err = connect_sqlite(std::path::Path::new(&uri_like))
        .await
        .err()
        .expect("must not be read as a URI");
    assert_eq!(err.kind, ErrorKind::NotFound);
}

#[tokio::test]
async fn cancel_interrupts_long_query() {
    let (_d, s) = open().await;
    let s2 = s.clone();
    let mut h = tokio::spawn(async move {
        s2.execute(
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM c) SELECT count(*) FROM c",
        )
        .await
    });
    // An interrupt only stops a statement that is already running: re-send it until the
    // query returns (as `SessionManager::cancel` does) rather than guess when it starts.
    let res = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            s.canceller().cancel().await.unwrap();
            if let Ok(joined) = tokio::time::timeout(Duration::from_millis(20), &mut h).await {
                break joined.unwrap();
            }
        }
    })
    .await
    .expect("cancel took too long");
    assert_eq!(res.unwrap_err().kind, ErrorKind::Cancelled);
}

#[tokio::test]
async fn missing_file_is_not_found() {
    let err = connect_sqlite(std::path::Path::new("/nonexistent/x.db"))
        .await
        .err()
        .unwrap();
    assert_eq!(err.kind, ErrorKind::NotFound);
}

#[tokio::test]
async fn integers_beyond_js_safe_range_are_bigint() {
    let (_d, s) = open().await;
    let rs = s
        .execute(
            "SELECT 9007199254740991, 9007199254740992, 9223372036854775807, -9223372036854775808",
        )
        .await
        .unwrap()
        .result
        .unwrap();
    assert_eq!(
        rs.rows[0],
        vec![
            CellValue::Int(9_007_199_254_740_991),
            CellValue::BigInt("9007199254740992".into()),
            CellValue::BigInt("9223372036854775807".into()),
            CellValue::BigInt("-9223372036854775808".into()),
        ]
    );
}

#[tokio::test]
async fn sql_results_are_capped() {
    let (_d, s) = open().await;
    let q = |n: u32| {
        format!(
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < {n}) \
             SELECT x FROM c"
        )
    };
    let big = s.execute(&q(10_005)).await.unwrap().result.unwrap();
    assert_eq!(big.rows.len(), MAX_RESULT_ROWS);
    assert!(big.truncated);
    assert_eq!(big.rows[MAX_RESULT_ROWS - 1][0], CellValue::Int(10_000));
    let exact = s.execute(&q(10_000)).await.unwrap().result.unwrap();
    assert_eq!(exact.rows.len(), MAX_RESULT_ROWS);
    assert!(!exact.truncated);
    let page_src = s.execute("SELECT 1").await.unwrap().result.unwrap();
    assert!(!page_src.truncated);
}

#[tokio::test]
async fn capped_infinite_query_returns_and_stays_cancellable() {
    // An unbounded generator stops at the cap instead of running forever.
    let (_d, s) = open().await;
    let rs = tokio::time::timeout(
        Duration::from_secs(5),
        s.execute(
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT x FROM c",
        ),
    )
    .await
    .expect("capped query must return")
    .unwrap()
    .result
    .unwrap();
    assert_eq!(rs.rows.len(), MAX_RESULT_ROWS);
    assert!(rs.truncated);
}

/// Two filters joined by OR (the filter bar's Apply All OR): a row matching either counts,
/// the raw SQL condition keeps its parentheses, and the capped count agrees with the page.
#[tokio::test]
async fn sqlite_filters_combined_with_or() {
    let (_d, s) = open().await;
    {
        s.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)")
            .await
            .unwrap();
        s.execute("INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd'), (5, 'e')")
            .await
            .unwrap();
        let obj = obj("t");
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

/// The SQLite this build runs is the bundled one, at 3.54.0 or later (RUSTSEC-2026-0459:
/// older versions can return uninitialised memory for a file whose `-wal` has another
/// page size). The library linked at run time must be the one whose header was compiled
/// in: a system SQLite linked instead would fail here.
#[tokio::test]
async fn runs_the_bundled_sqlite_3_54_or_later() {
    let (_d, s) = open().await;
    let rs = s
        .execute("SELECT sqlite_version(), sqlite_source_id()")
        .await
        .unwrap()
        .result
        .unwrap();
    let CellValue::Text(version) = &rs.rows[0][0] else {
        panic!("sqlite_version() is not text: {:?}", rs.rows[0][0]);
    };
    let parts: Vec<u32> = version.split('.').map(|p| p.parse().unwrap()).collect();
    assert!(
        parts[..2] >= [3, 54][..],
        "SQLite {version} is older than 3.54.0"
    );
    assert_eq!(s.server_version(), *version);
    assert_eq!(
        rusqlite::version_number(),
        rusqlite::ffi::SQLITE_VERSION_NUMBER
    );
    let CellValue::Text(source_id) = &rs.rows[0][1] else {
        panic!("sqlite_source_id() is not text");
    };
    let compiled = rusqlite::ffi::SQLITE_SOURCE_ID.to_str().unwrap();
    assert_eq!(
        source_id, compiled,
        "a SQLite other than the bundled one is linked"
    );
}

/// Writes a database in WAL mode with page size `page_size` and rows `<tag>-<n>`; returns
/// the main file once checkpointed (`checkpoint`), or the `-wal` file of later rewrites,
/// still un-checkpointed.
fn wal_mode_file(dir: &std::path::Path, tag: &str, page_size: u32, checkpoint: bool) -> Vec<u8> {
    let path = dir.join(format!("{tag}.db"));
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute_batch(&format!(
        "PRAGMA page_size = {page_size}; PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
         CREATE TABLE t(id INTEGER PRIMARY KEY, v TEXT);"
    ))
    .unwrap();
    let tx = c.unchecked_transaction().unwrap();
    for n in 1..=200 {
        tx.execute(
            "INSERT INTO t(id, v) VALUES (?1, ?2)",
            rusqlite::params![n, format!("{tag}-{n}-{}", "x".repeat(40))],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
    if checkpoint {
        std::fs::read(&path).unwrap()
    } else {
        // Same-length rewrites: the log holds table pages only, never page 1, so the
        // page size in force is the main file's while the log's frames have another.
        c.execute(
            "UPDATE t SET v = upper(substr(v, 1, 5)) || substr(v, 6)",
            [],
        )
        .unwrap();
        // Read while the connection is open: closing would checkpoint and delete it.
        std::fs::read(dir.join(format!("{tag}.db-wal"))).unwrap()
    }
}

/// RUSTSEC-2026-0459: a database opened with a sibling `-wal` whose page size differs.
/// Opening and reading it gives an error or real rows of one of the two files, never
/// other bytes (before SQLite 3.54 they could be uninitialised process memory).
/// Uninitialised memory is not observable on demand: these pairs read the same on 3.53.2
/// (no stray bytes shown), so this pins the outcome on such files and the version test
/// above is the proof of the fix.
#[tokio::test]
async fn a_wal_with_another_page_size_never_reads_stray_memory() {
    for (main_size, wal_size) in [(4096, 1024), (1024, 65536), (65536, 512)] {
        let dir = tempfile::tempdir().unwrap();
        let main = wal_mode_file(dir.path(), "alpha", main_size, true);
        let wal = wal_mode_file(dir.path(), "bravo", wal_size, false);
        let path = dir.path().join("crafted.db");
        std::fs::write(&path, main).unwrap();
        std::fs::write(dir.path().join("crafted.db-wal"), wal).unwrap();
        let Ok(s) = connect_sqlite(&path).await else {
            continue;
        };
        let Ok(out) = s.execute("SELECT id, v FROM t ORDER BY id").await else {
            continue;
        };
        for row in out.result.unwrap().rows {
            let (CellValue::Int(n), CellValue::Text(v)) = (&row[0], &row[1]) else {
                panic!("{main_size}/{wal_size}: unexpected row {row:?}");
            };
            let tail = format!("-{n}-{}", "x".repeat(40));
            assert!(
                ["alpha", "bravo", "BRAVO"]
                    .iter()
                    .any(|t| v == &format!("{t}{tail}")),
                "{main_size}/{wal_size}: row {n} reads stray bytes: {v:?}"
            );
        }
    }
}

/// Issue #668: a UNIQUE index that is the parent key of a foreign key is the only thing
/// that makes the key work. SQLite drops it without a word and every later write of the
/// child fails with "foreign key mismatch" (foreign keys on): the table info names the key
/// (`IndexInfo.owner`, `ForeignKey`) and the structure editor refuses the drop. An index
/// another one can replace, a child-side index and a plain index are not marked.
#[tokio::test]
async fn an_index_a_foreign_key_needs_is_named_and_kept() {
    use tablemax_lib::driver::Dialect;
    use tablemax_lib::driver::ddl::{self, AlterOp};
    use tablemax_lib::driver::meta::{IndexOwner, IndexOwnerKind};
    let (dir, s) = open().await;
    for sql in [
        "CREATE TABLE p (id INTEGER PRIMARY KEY, code int, a int, b int, k int, n int)",
        "CREATE UNIQUE INDEX uc ON p(code)",
        // Composite key, columns in another order than the key's.
        "CREATE UNIQUE INDEX uba ON p(b, a)",
        // Two unique indexes on k: either serves alone.
        "CREATE UNIQUE INDEX uk1 ON p(k)",
        "CREATE UNIQUE INDEX uk2 ON p(k)",
        // A partial unique index cannot be a parent key.
        "CREATE UNIQUE INDEX un_part ON p(n) WHERE n > 0",
        "CREATE UNIQUE INDEX un ON p(n)",
        "CREATE INDEX plain ON p(a)",
        "CREATE TABLE c (id INTEGER PRIMARY KEY, pcode int REFERENCES P(CODE), a int, b int, \
         k int REFERENCES p(k), n int REFERENCES p(n), pid int REFERENCES p, \
         FOREIGN KEY (a, b) REFERENCES p(a, b))",
        "CREATE INDEX c_pcode ON c(pcode)",
        "CREATE TABLE tree (id INTEGER PRIMARY KEY, code int, parent int REFERENCES tree(code))",
        "CREATE UNIQUE INDEX tcode ON tree(code)",
    ] {
        s.execute(sql).await.unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    }
    let owner = |t: Option<&str>, c: &str| {
        Some(IndexOwner {
            kind: IndexOwnerKind::ForeignKey,
            name: c.into(),
            table: t.map(|t| ObjectRef {
                schema: Some("main".into()),
                name: t.into(),
            }),
        })
    };
    let info = s.table_info(&obj("p")).await.unwrap();
    let of = |n: &str| info.indexes.iter().find(|i| i.name == n).unwrap().owner.clone();
    assert_eq!(of("uc"), owner(Some("c"), "c_pcode_fkey"));
    assert_eq!(of("uba"), owner(Some("c"), "c_a_b_fkey"));
    assert_eq!(of("un"), owner(Some("c"), "c_n_fkey"));
    for n in ["uk1", "uk2", "un_part", "plain"] {
        assert_eq!(of(n), None, "{n}");
    }
    // The child side: indexes are optional there.
    let child = s.table_info(&obj("c")).await.unwrap();
    assert!(child.indexes.iter().all(|i| i.owner.is_none()), "{child:?}");
    // A self-reference names the table's own key.
    let tree = s.table_info(&obj("tree")).await.unwrap();
    let tcode = tree.indexes.iter().find(|i| i.name == "tcode").unwrap();
    assert_eq!(tcode.owner, owner(None, "tree_parent_fkey"));

    // The structure editor refuses the drop, naming the key and its table; the others pass.
    let drop = |n: &str| AlterOp::DropIndex { name: n.into() };
    let e = ddl::validate(&info, Dialect::Sqlite, &[drop("uc")]).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert_eq!(
        e.message,
        "change 0: index \"uc\" is needed by the foreign key \"c_pcode_fkey\" of table \"c\""
    );
    let e = ddl::validate(&tree, Dialect::Sqlite, &[drop("tcode")]).unwrap_err();
    assert_eq!(
        e.message,
        "change 0: index \"tcode\" is needed by the foreign key \"tree_parent_fkey\" of this table"
    );
    ddl::validate(&info, Dialect::Sqlite, &[drop("uk1"), drop("plain"), drop("un_part")]).unwrap();

    // Why: SQLite itself takes the drop, and the key then fails at the next write.
    let raw = rusqlite::Connection::open(dir.path().join("t.db")).unwrap();
    raw.execute_batch("PRAGMA foreign_keys = ON; INSERT INTO p (id, code) VALUES (1, 10)")
        .unwrap();
    raw.execute_batch("DROP INDEX uc").unwrap();
    let e = raw
        .execute_batch("INSERT INTO c (id, pcode) VALUES (1, 10)")
        .unwrap_err();
    assert!(e.to_string().contains("foreign key mismatch"), "{e}");
}
