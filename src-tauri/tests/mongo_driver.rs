//! MongoDB driver integration tests against the test server(s) (`TABLEMAX_TEST_MONGO_URLS`,
//! user `root`; `TABLEMAX_TEST_MONGO_READER_URL`, user `reader`). The test sshd reaches
//! the server as `mongo7:27017`. Needs `TABLEMAX_EXPERIMENTAL=mongodb` (`test-dbs.sh env`).
mod common;

use std::sync::Arc;

use common::{mongo_params, mongo_reader_url, mongo_urls, ssh_addr, ssl};
use mongodb::bson::{Document, doc};
use tablemax_lib::driver::mongo::bson_value::DocFormat;
use tablemax_lib::driver::mongo::info::{CollectionInfo, IndexInfoDoc, InfoPart};
use tablemax_lib::driver::mongo::options::check_tunnel;
use tablemax_lib::driver::mongo::query::{
    DocumentPage, DocumentQuery, INLINE_DOC_BYTES, MAX_PAGE_BYTES,
};
use tablemax_lib::driver::tls::SslMode;
use tablemax_lib::driver::{
    self, AnySession, ConnectParams, DbObject, DocumentSession, ObjectKind, ObjectRef, RowCount,
};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::ssh::tunnel::{HostKeyPolicy, SshAuthMaterial, SshTarget, open_tunnel};
use tablemax_lib::store::MongoSettings;
use tablemax_lib::value::CellValue;

const DB: &str = "tablemax_test";

async fn connect(p: &ConnectParams) -> AppResult<Arc<dyn DocumentSession>> {
    let s = driver::connect(p).await?;
    assert!(matches!(s, AnySession::Documents(_)));
    Ok(s.documents()?.clone())
}

/// `p` with a short server selection timeout, for connections expected to fail.
fn fail_fast(mut p: ConnectParams) -> ConnectParams {
    p.mongo
        .as_mut()
        .unwrap()
        .options
        .push(("serverSelectionTimeoutMS".into(), "3000".into()));
    p
}

fn obj(db: &str, name: &str) -> ObjectRef {
    ObjectRef {
        schema: Some(db.into()),
        name: name.into(),
    }
}

/// The seeded objects among `objects`: not the collections `t_…` a test of this file may
/// be creating at the same moment ([`Scratch`]).
fn names(objects: &[DbObject]) -> Vec<(String, ObjectKind)> {
    objects
        .iter()
        .filter(|o| !o.name.starts_with("t_"))
        .map(|o| (o.name.clone(), o.kind))
        .collect()
}

fn seeded() -> Vec<(String, ObjectKind)> {
    vec![
        ("customers".into(), ObjectKind::Table),
        ("mixed".into(), ObjectKind::Table),
        ("odd_names".into(), ObjectKind::Table),
        ("orders".into(), ObjectKind::Table),
        ("paid_orders".into(), ObjectKind::View),
        ("shuffled".into(), ObjectKind::Table),
        ("shuffled_view".into(), ObjectKind::View),
        ("typed_ids".into(), ObjectKind::Table),
    ]
}

/// (major, minor) of a version string such as `7.0.14`.
fn major_minor(v: &str) -> (u32, u32) {
    let mut it = v.split('.').map(|n| n.parse::<u32>().unwrap_or(0));
    (it.next().unwrap_or(0), it.next().unwrap_or(0))
}

#[tokio::test]
async fn connects_and_reports_version() {
    for url in mongo_urls() {
        let p = mongo_params(&url);
        let any = driver::connect(&p).await.unwrap();
        assert!(any.sql().is_err(), "a document session has no SQL");
        let s = any.documents().unwrap().clone();
        let v = s.server_version();
        assert!(major_minor(&v) >= (4, 4), "{v}");
        assert!(!s.is_lost());
        s.close().await.unwrap();
        assert!(s.is_lost());
        let e = s.list_schemas().await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
    }
}

#[tokio::test]
async fn lists_databases_collections_and_views() {
    for url in mongo_urls() {
        let s = connect(&mongo_params(&url)).await.unwrap();
        let dbs = s.list_schemas().await.unwrap();
        for db in [DB, "admin"] {
            assert!(dbs.contains(&db.to_string()), "{dbs:?}");
        }
        assert_eq!(s.list_databases().await.unwrap(), dbs);

        let objects = s.list_objects(Some(DB)).await.unwrap();
        assert_eq!(names(&objects), seeded(), "no system.* collection");
        assert!(objects.iter().all(|o| o.schema.as_deref() == Some(DB)));
        // `None`: the connection's database.
        assert_eq!(names(&s.list_objects(None).await.unwrap()), seeded());

        let catalog = s.catalog(Some(DB)).await.unwrap();
        assert_eq!(catalog.schema.as_deref(), Some(DB));
        let tables: Vec<_> = catalog
            .tables
            .iter()
            .filter(|t| !t.name.starts_with("t_"))
            .map(|t| (t.name.clone(), t.kind))
            .collect();
        assert_eq!(tables, seeded());
        assert!(catalog.tables.iter().all(|t| t.columns.is_empty()));

        // A collection: the server's estimate; a view: counted, capped.
        assert_eq!(
            s.count_rows(&obj(DB, "orders"), 1000).await.unwrap(),
            RowCount::Estimate(4)
        );
        assert_eq!(
            s.count_rows(&obj(DB, "paid_orders"), 1000).await.unwrap(),
            RowCount::Exact(2)
        );
        assert_eq!(
            s.count_rows(&obj(DB, "paid_orders"), 1).await.unwrap(),
            RowCount::Estimate(1)
        );
        let e = s.count_rows(&obj(DB, "nope"), 1000).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn restricted_user_lists_authorized_databases() {
    let s = connect(&mongo_params(&mongo_reader_url())).await.unwrap();
    assert_eq!(s.list_schemas().await.unwrap(), vec![DB.to_string()]);
    assert_eq!(names(&s.list_objects(Some(DB)).await.unwrap()), seeded());
    assert_eq!(
        s.count_rows(&obj(DB, "paid_orders"), 1000).await.unwrap(),
        RowCount::Exact(2)
    );
    s.close().await.unwrap();
}

/// TLS connections the server has accepted so far (`serverStatus.transportSecurity`).
async fn tls_connections(url: &str) -> i64 {
    let client = mongodb::Client::with_uri_str(url).await.unwrap();
    let status = client
        .database("admin")
        .run_command(mongodb::bson::doc! { "serverStatus": 1 })
        .await
        .unwrap();
    let ts = status.get_document("transportSecurity").unwrap();
    let total = ts
        .iter()
        .filter_map(|(_, v)| v.as_i64().or(v.as_i32().map(i64::from)))
        .sum();
    client.shutdown().immediate(true).await;
    total
}

#[tokio::test]
async fn tls_verify_full_with_ca_file() {
    for url in mongo_urls() {
        let before = tls_connections(&url).await;
        let mut p = mongo_params(&url);
        p.host = "localhost".into();
        p.ssl = ssl(SslMode::VerifyFull, Some("ca.pem"));
        let s = connect(&p).await.unwrap();
        assert!(s.list_schemas().await.unwrap().contains(&DB.to_string()));
        s.close().await.unwrap();
        assert!(tls_connections(&url).await > before);
    }
}

#[tokio::test]
async fn tls_verify_full_without_ca_fails() {
    for url in mongo_urls() {
        // The Mozilla roots do not know the test CA.
        let mut p = fail_fast(mongo_params(&url));
        p.host = "localhost".into();
        p.ssl = ssl(SslMode::VerifyFull, None);
        let e = connect(&p).await.err().expect("an unknown CA must fail");
        assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
        // With the CA but a name the certificate does not hold.
        let mut p = fail_fast(mongo_params(&url));
        p.ssl = ssl(SslMode::VerifyFull, Some("ca.pem"));
        let e = connect(&p)
            .await
            .err()
            .expect("127.0.0.1 is not in the SAN");
        assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
    }
}

#[tokio::test]
async fn tls_require_accepts_unknown_ca() {
    for url in mongo_urls() {
        let before = tls_connections(&url).await;
        let mut p = mongo_params(&url);
        p.ssl = ssl(SslMode::Require, None);
        let s = connect(&p).await.unwrap();
        assert!(s.list_schemas().await.unwrap().contains(&DB.to_string()));
        s.close().await.unwrap();
        assert!(tls_connections(&url).await > before);
    }
}

#[tokio::test]
async fn through_ssh_tunnel() {
    let (host, port) = ssh_addr();
    let target = SshTarget {
        host,
        port,
        user: "tunnel".into(),
        auth: SshAuthMaterial::Password("tunnel-pass".into()),
    };
    let dir = tempfile::tempdir().unwrap();
    let policy = |accept| HostKeyPolicy {
        known_hosts: KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        },
        accept_fingerprint: accept,
    };
    let tunnel = match open_tunnel(&target, "mongo7", 27017, &policy(None)).await {
        Err(e) if e.kind == ErrorKind::HostKeyUnknown => {
            open_tunnel(&target, "mongo7", 27017, &policy(Some(e.message)))
                .await
                .unwrap()
        }
        other => other.unwrap(),
    };
    for mode in [SslMode::Disable, SslMode::Require] {
        let mut p = mongo_params(&mongo_urls()[0]);
        p.host = "mongo7".into();
        p.port = 27017;
        p.ssl = ssl(mode, None);
        p.tunnel = Some(tunnel.clone());
        let s = connect(&p).await.unwrap();
        assert!(s.list_schemas().await.unwrap().contains(&DB.to_string()));
        assert_eq!(names(&s.list_objects(Some(DB)).await.unwrap()), seeded());
        s.close().await.unwrap();
    }
    let mut p = mongo_params(&mongo_urls()[0]);
    p.ssl = ssl(SslMode::VerifyFull, Some("ca.pem"));
    p.tunnel = Some(tunnel.clone());
    let e = connect(&p)
        .await
        .err()
        .expect("verify-full is refused over SSH");
    assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
    tunnel.close().await;
}

fn settings(p: &mut ConnectParams) -> &mut MongoSettings {
    p.mongo.as_mut().unwrap()
}

#[test]
fn ssh_refuses_verify_full_srv_and_multi_host() {
    let base = || {
        let mut p = mongo_params("mongodb://u:p@db.example:27017/shop");
        p.ssl = ssl(SslMode::Disable, None);
        p
    };
    assert!(check_tunnel(&base()).is_ok());
    let mut p = base();
    p.ssl.mode = SslMode::Require;
    assert!(check_tunnel(&p).is_ok());

    let mut p = base();
    p.ssl.mode = SslMode::VerifyFull;
    let e = check_tunnel(&p).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert!(e.message.contains("verify-full"), "{}", e.message);

    let mut p = base();
    settings(&mut p).srv = true;
    let e = check_tunnel(&p).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert!(e.message.contains("mongodb+srv"), "{}", e.message);

    let mut p = base();
    settings(&mut p).extra_hosts = vec!["b.example:27017".into()];
    let e = check_tunnel(&p).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert!(e.message.contains("replica set"), "{}", e.message);

    let mut p = base();
    settings(&mut p).replica_set = Some("rs0".into());
    let e = check_tunnel(&p).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert!(e.message.contains("replica set"), "{}", e.message);
}

#[tokio::test]
async fn wrong_password_is_auth_error() {
    const WRONG: &str = "wr0ng-s3cret-pw";
    for url in mongo_urls() {
        let mut p = fail_fast(mongo_params(&url));
        p.password = Some(WRONG.into());
        let e = connect(&p).await.err().expect("a wrong password must fail");
        assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
        assert!(!e.message.contains(WRONG), "{}", e.message);
        assert!(!e.message.contains("<redacted>"), "{}", e.message);
    }
    let mut p = fail_fast(mongo_params(&mongo_reader_url()));
    p.password = Some(WRONG.into());
    let e = connect(&p).await.err().expect("a wrong password must fail");
    assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
    assert!(!e.message.contains(WRONG), "{}", e.message);
    assert!(!e.message.contains("<redacted>"), "{}", e.message);
}

#[tokio::test]
async fn cancel_returns_at_once() {
    let s = connect(&mongo_params(&mongo_urls()[0])).await.unwrap();
    let c = s.canceller();
    // Nothing in flight: a cancel is harmless and the next call works.
    c.cancel().await.unwrap();
    assert!(s.list_schemas().await.unwrap().contains(&DB.to_string()));
    s.close().await.unwrap();
}

/// The filters of "Filter by this value" (`input::filter_with`) select the right
/// documents on the server, read by `reader`: fields named `a.b`, `$x` and "" (`$getField`),
/// nested paths, and a regex or an operator-like document compared as values
/// (`tablemax_test.odd_names`, seeded by `tests/docker/mongo-init.js`).
#[tokio::test]
async fn filter_with_reaches_odd_names() {
    use tablemax_lib::driver::mongo::input::{filter_with, parse_object};

    let client = mongodb::Client::with_uri_str(mongo_reader_url())
        .await
        .unwrap();
    let coll = client.database(DB).collection::<Document>("odd_names");
    let cases: [(&[&str], &str, &[i32]); 8] = [
        (&["a.b"], "1", &[1]),
        (&["$x"], r#""$y""#, &[1]),
        (&[""], r#""f""#, &[2]),
        (&["a", "b.c"], "2", &[2]),
        (&["a", "b"], "1", &[1]),
        (
            &["re"],
            r#"{"$regularExpression": {"pattern": "^a", "options": ""}}"#,
            &[1],
        ),
        (&["d"], r#"{"$gt": 1}"#, &[1]),
        (&["d"], "5", &[2]),
    ];
    for (path, value, want) in cases {
        let path: Vec<String> = path.iter().map(|s| s.to_string()).collect();
        let text = filter_with("", &path, value).unwrap();
        let filter = parse_object("filter", &text).unwrap().unwrap();
        let mut cursor = coll.find(filter).sort(doc! {"_id": 1}).await.unwrap();
        let mut ids = Vec::new();
        while cursor.advance().await.unwrap() {
            ids.push(
                cursor
                    .deserialize_current()
                    .unwrap()
                    .get_i32("_id")
                    .unwrap(),
            );
        }
        assert_eq!(ids, want, "{path:?} = {value}: {text}");
    }
    // A second odd name joins the first with $and.
    let once = filter_with("", &["a.b".into()], "2").unwrap();
    for (value, found) in [(r#""z""#, true), (r#""$y""#, false)] {
        let text = filter_with(&once, &["$x".into()], value).unwrap();
        let filter = parse_object("filter", &text).unwrap().unwrap();
        let n = coll.count_documents(filter).await.unwrap();
        assert_eq!(n, u64::from(found), "{text}");
    }
}

// ---- Document reads (`driver::mongo::query`), as `reader` unless a test says otherwise ----

async fn reader() -> Arc<dyn DocumentSession> {
    connect(&mongo_params(&mongo_reader_url())).await.unwrap()
}

fn seed(name: &str) -> ObjectRef {
    obj(DB, name)
}

fn q(filter: &str) -> DocumentQuery {
    DocumentQuery {
        filter: filter.into(),
        ..Default::default()
    }
}

async fn page(
    s: &Arc<dyn DocumentSession>,
    o: &ObjectRef,
    query: &DocumentQuery,
    offset: u64,
    limit: u32,
) -> DocumentPage {
    s.find_page(o, query, offset, limit, &[])
        .await
        .unwrap_or_else(|e| panic!("{}: {query:?}: {}", o.name, e.message))
}

/// The integer `_id`s of a page, read from their canonical Extended JSON.
fn int_ids(p: &DocumentPage) -> Vec<i64> {
    p.ids
        .iter()
        .map(|id| {
            let v: serde_json::Value = serde_json::from_str(id).unwrap();
            v["$numberInt"]
                .as_str()
                .unwrap_or_else(|| panic!("not an int _id: {id}"))
                .parse()
                .unwrap()
        })
        .collect()
}

/// The cell of `column` in row `row`.
fn cell_of<'a>(p: &'a DocumentPage, row: usize, column: &str) -> &'a CellValue {
    let at = p
        .columns
        .iter()
        .position(|c| c == column)
        .unwrap_or_else(|| panic!("no column {column:?} in {:?}", p.columns));
    &p.rows[row][at]
}

fn random_hex() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// A collection `t_<random>_<label>` of tablemax_test that one test writes as `root` (the
/// first server) and drops at the end; `reader` may read it.
struct Scratch {
    client: mongodb::Client,
    name: String,
}

impl Scratch {
    async fn new(label: &str) -> Self {
        let client = mongodb::Client::with_uri_str(&mongo_urls()[0])
            .await
            .unwrap();
        Self {
            client,
            name: format!("t_{}_{label}", random_hex()),
        }
    }

    fn coll(&self) -> mongodb::Collection<Document> {
        self.client.database(DB).collection(&self.name)
    }

    fn obj(&self) -> ObjectRef {
        obj(DB, &self.name)
    }

    async fn remove(self) {
        self.coll().drop().await.unwrap();
        self.client.shutdown().immediate(true).await;
    }
}

#[tokio::test]
async fn pages_follow_id_order_without_sort() {
    let s = reader().await;
    let o = seed("shuffled");
    // Inserted as 3, 1, 2, 5, 4: the pages follow `_id`, whatever the natural order.
    let first = page(&s, &o, &q(""), 0, 2).await;
    assert_eq!(int_ids(&first), [1, 2]);
    assert_eq!(first.columns, ["_id", "n"]);
    assert_eq!(cell_of(&first, 0, "n"), &CellValue::Text("a".into()));
    assert!(!first.truncated && !first.columns_capped);
    assert_eq!(int_ids(&page(&s, &o, &q(""), 2, 2).await), [3, 4]);
    assert_eq!(int_ids(&page(&s, &o, &q(""), 4, 2).await), [5]);
    let past = page(&s, &o, &q(""), 6, 2).await;
    assert!(past.rows.is_empty() && past.docs.is_empty() && past.ids.is_empty());
    // Each document travels as relaxed Extended JSON, with its size.
    let doc0: serde_json::Value =
        serde_json::from_str(first.docs[0].ejson.as_deref().unwrap()).unwrap();
    assert_eq!(doc0, serde_json::json!({"_id": 1, "n": "a"}));
    assert!(first.docs[0].size > 0 && first.docs[0].size < 64);
    // A collection that does not exist says so.
    let e = s
        .find_page(&seed("nope"), &q(""), 0, 2, &[])
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
    s.close().await.unwrap();
}

#[tokio::test]
async fn user_sort_is_sent_as_is() {
    let s = reader().await;
    let o = seed("orders");
    let sorted = |sort: &str| DocumentQuery {
        sort: sort.into(),
        ..Default::default()
    };
    let p = page(&s, &o, &sorted("{total: -1}"), 0, 10).await;
    assert_eq!(int_ids(&p), [1, 4, 2, 3]);
    // Several keys, in the order typed.
    let p = page(&s, &o, &sorted("{status: 1, total: 1}"), 0, 10).await;
    assert_eq!(int_ids(&p), [4, 2, 3, 1]);
    let p = page(&s, &o, &sorted("{status: -1, total: -1}"), 1, 2).await;
    assert_eq!(int_ids(&p), [3, 2]);
    // Natural order is a sort like another.
    let p = page(&s, &seed("shuffled"), &sorted("{$natural: 1}"), 0, 10).await;
    assert_eq!(int_ids(&p), [3, 1, 2, 5, 4]);
    s.close().await.unwrap();
}

#[tokio::test]
async fn filter_projection_collation_hint_skip_limit() {
    let s = reader().await;
    let orders = seed("orders");
    // Filter.
    let p = page(&s, &orders, &q("{status: 'paid'}"), 0, 10).await;
    assert_eq!(int_ids(&p), [1, 3]);
    let p = page(&s, &orders, &q("{total: {$gt: 40, $lt: 120}}"), 0, 10).await;
    assert_eq!(int_ids(&p), [4]);
    // Projection: the columns follow it.
    let project = |project: &str| DocumentQuery {
        project: project.into(),
        ..Default::default()
    };
    let p = page(&s, &orders, &project("{status: 1}"), 0, 10).await;
    assert_eq!(p.columns, ["_id", "status"]);
    assert_eq!(p.rows.len(), 4);
    assert_eq!(cell_of(&p, 0, "status"), &CellValue::Text("paid".into()));
    let p = page(&s, &orders, &project("{_id: 0, total: 1}"), 0, 10).await;
    assert_eq!(p.columns, ["total"]);
    assert_eq!(p.ids, ["", "", "", ""], "no _id to reload by");
    assert_eq!(cell_of(&p, 0, "total"), &CellValue::Float(120.5));
    let p = s
        .find_page(
            &orders,
            &project("{total: 0}"),
            0,
            10,
            &["_id".into(), "customer".into(), "total".into()],
        )
        .await
        .unwrap();
    assert_eq!(p.columns, ["_id", "customer", "status"]);
    // Collation: a case-insensitive match.
    let customers = seed("customers");
    assert!(
        page(&s, &customers, &q("{name: 'ADA'}"), 0, 10)
            .await
            .rows
            .is_empty()
    );
    let folded = DocumentQuery {
        filter: "{name: 'ADA'}".into(),
        collation: "{locale: 'en', strength: 2}".into(),
        ..Default::default()
    };
    assert_eq!(int_ids(&page(&s, &customers, &folded, 0, 10).await), [1]);
    assert_eq!(
        s.count(&customers, &folded, 1000).await.unwrap(),
        RowCount::Exact(1)
    );
    // Hint: an index name, its keys, and one that does not exist (the server's error).
    for hint in ["_id_", "'_id_'", "{_id: 1}"] {
        let hinted = DocumentQuery {
            hint: hint.into(),
            ..Default::default()
        };
        assert_eq!(
            int_ids(&page(&s, &orders, &hinted, 0, 10).await),
            [1, 2, 3, 4]
        );
    }
    let bad = DocumentQuery {
        hint: "no_such_index".into(),
        ..Default::default()
    };
    let e = s.find_page(&orders, &bad, 0, 10, &[]).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
    // Skip and limit of the query bar: the pages are cut inside them.
    let window = DocumentQuery {
        skip: Some(1),
        limit: Some(2),
        ..Default::default()
    };
    assert_eq!(int_ids(&page(&s, &orders, &window, 0, 10).await), [2, 3]);
    assert_eq!(int_ids(&page(&s, &orders, &window, 1, 10).await), [3]);
    assert!(page(&s, &orders, &window, 2, 10).await.rows.is_empty());
    assert_eq!(int_ids(&page(&s, &orders, &window, 0, 1).await), [2]);
    s.close().await.unwrap();
}

#[tokio::test]
async fn heterogeneous_fields_and_odd_names() {
    let s = reader().await;
    let o = seed("mixed");
    let fields = s.sample_fields(&o).await.unwrap();
    assert_eq!(fields, ["_id", "v", "n", "only1", "a.b", "$x", "", "late"]);

    // The sampled columns stay the same from one page to the next.
    let first = s.find_page(&o, &q(""), 0, 2, &fields).await.unwrap();
    let second = s.find_page(&o, &q(""), 2, 2, &fields).await.unwrap();
    assert_eq!(first.columns, fields);
    assert_eq!(second.columns, fields);
    assert_eq!(int_ids(&first), [1, 2]);
    assert_eq!(int_ids(&second), [3, 4]);
    // The same field with four types.
    assert_eq!(cell_of(&first, 0, "v"), &CellValue::Int(1));
    assert_eq!(cell_of(&first, 1, "v"), &CellValue::Text("one".into()));
    assert_eq!(
        cell_of(&second, 0, "v"),
        &CellValue::Json(r#"{"a": 1}"#.into())
    );
    assert_eq!(cell_of(&second, 1, "v"), &CellValue::Json("[1, 2]".into()));
    // null is not absent.
    assert_eq!(cell_of(&first, 0, "n"), &CellValue::Null);
    assert_eq!(cell_of(&first, 1, "n"), &CellValue::Int(5));
    assert_eq!(cell_of(&second, 0, "n"), &CellValue::Absent);
    assert_eq!(cell_of(&first, 0, "only1"), &CellValue::Text("x".into()));
    assert_eq!(cell_of(&first, 1, "only1"), &CellValue::Absent);
    // Odd names are columns of their own.
    assert_eq!(cell_of(&second, 0, "a.b"), &CellValue::Bool(true));
    assert_eq!(cell_of(&second, 0, "$x"), &CellValue::Int(1));
    assert_eq!(cell_of(&second, 0, ""), &CellValue::Int(0));
    for odd in ["a.b", "$x", ""] {
        assert_eq!(cell_of(&first, 0, odd), &CellValue::Absent, "{odd:?}");
    }
    assert_eq!(
        cell_of(&second, 1, "late"),
        &CellValue::Temporal("2024-01-02T03:04:05.678Z".into())
    );

    // Without a sample: a page's own fields, then the next page adds its new ones at the
    // end, without moving the others.
    let first = page(&s, &o, &q(""), 0, 2).await;
    assert_eq!(first.columns, ["_id", "v", "n", "only1"]);
    let second = s.find_page(&o, &q(""), 2, 2, &first.columns).await.unwrap();
    assert_eq!(second.columns, fields);

    // The collection of "Filter by this value": same odd names, as fields and columns.
    let odd = seed("odd_names");
    let names = s.sample_fields(&odd).await.unwrap();
    assert_eq!(names, ["_id", "a.b", "$x", "", "a", "re", "d"]);
    let p = page(&s, &odd, &q(""), 0, 10).await;
    assert_eq!(p.columns, names);
    assert_eq!(cell_of(&p, 0, "$x"), &CellValue::Text("$y".into()));
    assert_eq!(cell_of(&p, 1, ""), &CellValue::Text("f".into()));
    // A regex has no cell of its own: its canonical Extended JSON, as text.
    assert!(
        matches!(cell_of(&p, 0, "re"), CellValue::Text(t) if t.contains("$regularExpression")),
        "{:?}",
        cell_of(&p, 0, "re")
    );
    s.close().await.unwrap();
}

#[tokio::test]
async fn typed_ids_round_trip() {
    let s = reader().await;
    let o = seed("typed_ids");
    let p = page(&s, &o, &q(""), 0, 50).await;
    assert_eq!(p.rows.len(), 10);
    let mut kinds = Vec::new();
    for (i, id) in p.ids.iter().enumerate() {
        let CellValue::Text(kind) = cell_of(&p, i, "kind") else {
            panic!("kind of row {i}");
        };
        kinds.push(kind.as_str());
        // The id a page gives reloads that very document, in every format.
        let relaxed = s
            .get_document(&o, id, DocFormat::RelaxedJson)
            .await
            .unwrap();
        assert_eq!(Some(relaxed.as_str()), p.docs[i].ejson.as_deref(), "{id}");
        let v: serde_json::Value = serde_json::from_str(&relaxed).unwrap();
        assert_eq!(v["kind"], *kind, "{id}");
        let canonical = s
            .get_document(&o, id, DocFormat::CanonicalJson)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&canonical).unwrap();
        assert_eq!(v["kind"], *kind, "{id}");
        let shell = s.get_document(&o, id, DocFormat::Shell).await.unwrap();
        assert!(
            shell.contains(&format!("kind: \"{kind}\"")),
            "{id}: {shell}"
        );
    }
    kinds.sort_unstable();
    assert_eq!(
        kinds,
        [
            "date",
            "decimal",
            "document",
            "document, other order",
            "double",
            "int",
            "long",
            "objectId",
            "string",
            "uuid"
        ]
    );
    // By its typed value, not by how it is displayed: 7 and "7" are two documents.
    let kind_of = |id: &'static str| {
        let (s, o) = (s.clone(), o.clone());
        async move {
            let text = s.get_document(&o, id, DocFormat::RelaxedJson).await?;
            let v: serde_json::Value = serde_json::from_str(&text).unwrap();
            Ok::<_, tablemax_lib::error::AppError>(v["kind"].as_str().unwrap().to_string())
        }
    };
    assert_eq!(kind_of(r#"{"$numberInt": "7"}"#).await.unwrap(), "int");
    assert_eq!(kind_of(r#""7""#).await.unwrap(), "string");
    assert_eq!(
        kind_of(r#"{"$numberDouble": "7.25"}"#).await.unwrap(),
        "double"
    );
    assert_eq!(
        kind_of(r#"{"$numberLong": "9007199254740993"}"#)
            .await
            .unwrap(),
        "long"
    );
    assert_eq!(
        kind_of(r#"{"$numberDecimal": "0.10"}"#).await.unwrap(),
        "decimal"
    );
    assert_eq!(
        kind_of(r#"{"$oid": "65f1a2b3c4d5e6f708091a2b"}"#)
            .await
            .unwrap(),
        "objectId"
    );
    assert_eq!(
        kind_of(r#"{"$binary": {"base64": "Cwx/Xj8KTFOdO2odLD5PUA==", "subType": "04"}}"#)
            .await
            .unwrap(),
        "uuid"
    );
    assert_eq!(
        kind_of(r#"{"$date": {"$numberLong": "1704164645678"}}"#)
            .await
            .unwrap(),
        "date"
    );
    // A document `_id` is matched whole, its fields in order.
    assert_eq!(
        kind_of(r#"{"a": {"$numberInt": "1"}, "b": "x"}"#)
            .await
            .unwrap(),
        "document"
    );
    assert_eq!(
        kind_of(r#"{"b": "x", "a": {"$numberInt": "1"}}"#)
            .await
            .unwrap(),
        "document, other order"
    );
    // Gone, or not an id.
    let e = kind_of(r#"{"$numberInt": "8"}"#).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
    let e = kind_of(r#"{"$gt": ""}"#).await.unwrap_err();
    assert_eq!(
        e.kind,
        ErrorKind::NotFound,
        "an operator is a value here: {}",
        e.message
    );
    for bad in ["", "  ", "{", "{\"$oid\": \"zz\"}"] {
        let e = kind_of(bad).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{bad:?}: {}", e.message);
        assert!(e.message.starts_with("id: "), "{bad:?}: {}", e.message);
    }
    s.close().await.unwrap();
}

#[tokio::test]
async fn oversized_document_is_deferred() {
    const BIG: usize = 15 * 1024 * 1024;
    let scratch = Scratch::new("big").await;
    let big = "x".repeat(BIG);
    scratch
        .coll()
        .insert_one(doc! {"_id": 1, "s": "small"})
        .await
        .unwrap();
    for id in [2, 3, 4] {
        scratch
            .coll()
            .insert_one(doc! {"_id": id, "s": big.as_str(), "tail": id})
            .await
            .unwrap();
    }
    drop(big);
    let s = reader().await;
    let o = scratch.obj();

    // The page arrives, cut at its byte cap: the small document and one large one, not
    // the 45 MiB the collection holds.
    let p = page(&s, &o, &q(""), 0, 300).await;
    assert_eq!(int_ids(&p), [1, 2]);
    assert!(p.truncated, "more documents follow");
    let read: u64 = p.docs.iter().map(|d| d.size).sum();
    assert!(read <= MAX_PAGE_BYTES, "{read}");
    // The small document is whole; the large one is deferred, its cell cut.
    assert!(p.docs[0].ejson.as_deref().unwrap().contains("small"));
    assert!(p.docs[1].size > BIG as u64 && p.docs[1].size > INLINE_DOC_BYTES);
    assert_eq!(p.docs[1].ejson, None);
    assert!(
        matches!(
            cell_of(&p, 1, "s"),
            CellValue::LongText { len, preview } if *len == BIG as u64 && preview.len() == 10_000
        ),
        "a cut cell"
    );
    assert_eq!(cell_of(&p, 1, "tail"), &CellValue::Int(2));
    // Loaded on demand, it comes whole.
    let whole = s
        .get_document(&o, &p.ids[1], DocFormat::RelaxedJson)
        .await
        .unwrap();
    assert!(whole.len() > BIG, "{}", whole.len());
    assert!(
        whole.ends_with("\"tail\": 2\n}"),
        "{}",
        &whole[whole.len() - 40..]
    );
    drop(whole);
    // The next pages go on from where this one stopped, one large document at a time.
    let p = page(&s, &o, &q(""), 2, 300).await;
    assert_eq!(int_ids(&p), [3]);
    assert!(p.truncated);
    let p = page(&s, &o, &q(""), 3, 300).await;
    assert_eq!(int_ids(&p), [4]);
    // The sample reads names only, and stops at the same cap.
    assert_eq!(s.sample_fields(&o).await.unwrap(), ["_id", "s", "tail"]);
    s.close().await.unwrap();
    scratch.remove().await;
}

#[tokio::test]
async fn counts_estimate_then_capped_exact() {
    let s = reader().await;
    let o = seed("orders");
    // No filter: the collection's estimate, whatever the threshold.
    assert_eq!(
        s.count(&o, &q(""), 1000).await.unwrap(),
        RowCount::Estimate(4)
    );
    assert_eq!(
        s.count(&o, &q("{}"), 1).await.unwrap(),
        RowCount::Estimate(4)
    );
    // A filter: exact up to the threshold, "at least" beyond.
    let paid = q("{status: 'paid'}");
    assert_eq!(s.count(&o, &paid, 1000).await.unwrap(), RowCount::Exact(2));
    assert_eq!(s.count(&o, &paid, 2).await.unwrap(), RowCount::Exact(2));
    assert_eq!(s.count(&o, &paid, 1).await.unwrap(), RowCount::Estimate(1));
    assert_eq!(
        s.count(&o, &q("{total: {$gt: 1}}"), 3).await.unwrap(),
        RowCount::Estimate(3)
    );
    assert_eq!(
        s.count(&o, &q("{status: 'nope'}"), 1000).await.unwrap(),
        RowCount::Exact(0)
    );
    // The query bar's skip and limit count too.
    let cut = |filter: &str, skip, limit| DocumentQuery {
        filter: filter.into(),
        skip,
        limit,
        ..Default::default()
    };
    assert_eq!(
        s.count(&o, &cut("", Some(1), None), 1000).await.unwrap(),
        RowCount::Estimate(3)
    );
    assert_eq!(
        s.count(&o, &cut("", Some(1), Some(2)), 1000).await.unwrap(),
        RowCount::Estimate(2)
    );
    assert_eq!(
        s.count(&o, &cut("{status: 'paid'}", Some(1), None), 1000)
            .await
            .unwrap(),
        RowCount::Exact(1)
    );
    assert_eq!(
        s.count(&o, &cut("{total: {$gt: 1}}", None, Some(3)), 1000)
            .await
            .unwrap(),
        RowCount::Exact(3)
    );
    let e = s.count(&seed("nope"), &q(""), 1000).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
    s.close().await.unwrap();
}

#[tokio::test]
async fn view_pages_and_counts() {
    let s = reader().await;
    // A view keeps its natural order (here the insertion order of its collection).
    let view = seed("shuffled_view");
    assert_eq!(int_ids(&page(&s, &view, &q(""), 0, 2).await), [3, 1]);
    assert_eq!(int_ids(&page(&s, &view, &q(""), 2, 2).await), [2, 5]);
    assert_eq!(int_ids(&page(&s, &view, &q(""), 4, 2).await), [4]);
    let sorted = DocumentQuery {
        sort: "{_id: -1}".into(),
        ..Default::default()
    };
    assert_eq!(int_ids(&page(&s, &view, &sorted, 0, 2).await), [5, 4]);
    // A view with a pipeline: filter, count (counted, never estimated), fields, document.
    let paid = seed("paid_orders");
    let p = page(&s, &paid, &q(""), 0, 10).await;
    assert_eq!(p.rows.len(), 2);
    assert_eq!(
        int_ids(&page(&s, &paid, &q("{total: {$gt: 100}}"), 0, 10).await),
        [1]
    );
    assert_eq!(
        s.count(&paid, &q(""), 1000).await.unwrap(),
        RowCount::Exact(2)
    );
    assert_eq!(
        s.count(&paid, &q(""), 1).await.unwrap(),
        RowCount::Estimate(1)
    );
    assert_eq!(
        s.count(&paid, &q("{total: {$gt: 100}}"), 1000)
            .await
            .unwrap(),
        RowCount::Exact(1)
    );
    assert_eq!(
        s.sample_fields(&paid).await.unwrap(),
        ["_id", "customer", "status", "total"]
    );
    let text = s
        .get_document(&paid, r#"{"$numberInt": "3"}"#, DocFormat::Shell)
        .await
        .unwrap();
    assert!(text.contains("total: 15.25"), "{text}");
    // An order the view leaves out is not found through it.
    let e = s
        .get_document(&paid, r#"{"$numberInt": "2"}"#, DocFormat::Shell)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    s.close().await.unwrap();
}

/// A filter that makes every document cost `steps` additions on the server: a read that
/// stays in flight for seconds, without any JavaScript.
fn slow_filter(steps: u32) -> String {
    format!(
        "{{$expr: {{$gte: [{{$reduce: {{input: {{$range: [0, {steps}]}}, initialValue: '$r', \
         in: {{$add: ['$$value', '$$this']}}}}}}, 0]}}}}"
    )
}

/// Fills `scratch` with `n` small documents (`r`: a value without an index).
async fn fill(scratch: &Scratch, n: i32) {
    for chunk in (0..n).collect::<Vec<_>>().chunks(20_000) {
        let docs: Vec<Document> = chunk
            .iter()
            .map(|i| doc! {"_id": *i, "r": (i64::from(*i) * 7919) % 200_003, "pad": "padding"})
            .collect();
        scratch.coll().insert_many(docs).await.unwrap();
    }
}

#[tokio::test]
async fn cancel_slow_find() {
    use std::time::{Duration, Instant};
    let scratch = Scratch::new("slow").await;
    fill(&scratch, 200_000).await;
    let s = reader().await;
    let o = scratch.obj();
    // A sort on a field without an index, over every document.
    let slow = DocumentQuery {
        filter: slow_filter(500),
        sort: "{r: -1}".into(),
        ..Default::default()
    };
    // Once through the collection's own canceller, once through the session's.
    for scoped in [true, false] {
        let read = {
            let (s, o, slow) = (s.clone(), o.clone(), slow.clone());
            tokio::spawn(async move { s.find_page(&o, &slow, 0, 300, &[]).await })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        // Cancelling another collection's reads leaves this one alone.
        s.reads_canceller(&seed("orders")).cancel().await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!read.is_finished(), "the slow find must still be in flight");

        let cancelled_at = Instant::now();
        let canceller = if scoped {
            s.reads_canceller(&o)
        } else {
            s.canceller()
        };
        canceller.cancel().await.unwrap();
        let e = read.await.unwrap().unwrap_err();
        let took = cancelled_at.elapsed();
        assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message);
        assert!(took < Duration::from_secs(1), "cancel took {took:?}");

        // The session is still usable: an ordinary page, a count and a document.
        let p = page(&s, &o, &q("{_id: {$lt: 5}}"), 0, 300).await;
        assert_eq!(int_ids(&p), [0, 1, 2, 3, 4]);
        assert_eq!(
            s.count(&o, &q("{_id: {$lt: 5}}"), 1000).await.unwrap(),
            RowCount::Exact(5)
        );
        assert!(
            s.get_document(&o, &p.ids[0], DocFormat::Shell)
                .await
                .is_ok()
        );
    }
    // A slow count and a slow sample are reads of the collection too.
    let count = {
        let (s, o, slow) = (s.clone(), o.clone(), slow.clone());
        tokio::spawn(async move { s.count(&o, &slow, 1_000_000).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    s.reads_canceller(&o).cancel().await.unwrap();
    let e = tokio::time::timeout(Duration::from_secs(1), count)
        .await
        .expect("a cancelled count returns at once")
        .unwrap()
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message);
    s.close().await.unwrap();
    scratch.remove().await;
}

#[tokio::test]
async fn max_time_ms_expired_is_reported() {
    let scratch = Scratch::new("timed").await;
    fill(&scratch, 20_000).await;
    let s = reader().await;
    let o = scratch.obj();
    let slow = DocumentQuery {
        filter: slow_filter(2_000),
        sort: "{r: -1}".into(),
        max_time_ms: Some(1),
        ..Default::default()
    };
    let e = s.find_page(&o, &slow, 0, 300, &[]).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
    assert!(e.message.contains("maxTimeMS: 1 ms"), "{}", e.message);
    let e = s.count(&o, &slow, 1_000_000).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
    assert!(e.message.contains("maxTimeMS"), "{}", e.message);
    // The same read with the time it needs, then the session goes on.
    let patient = DocumentQuery {
        filter: slow_filter(2),
        limit: Some(3),
        max_time_ms: None,
        ..slow.clone()
    };
    assert_eq!(page(&s, &o, &patient, 0, 300).await.rows.len(), 3);
    s.close().await.unwrap();
    scratch.remove().await;
}

#[tokio::test]
async fn invalid_input_names_the_field() {
    let s = reader().await;
    let o = seed("orders");
    let cases: [(&str, DocumentQuery); 8] = [
        (
            "sort",
            DocumentQuery {
                sort: "[1]".into(),
                ..Default::default()
            },
        ),
        ("filter", q("{status: }")),
        ("filter", q("{$where: 'this.total > 1'}")),
        (
            "project",
            DocumentQuery {
                project: "'status'".into(),
                ..Default::default()
            },
        ),
        (
            "collation",
            DocumentQuery {
                collation: "{strength: 2}".into(),
                ..Default::default()
            },
        ),
        (
            "hint",
            DocumentQuery {
                hint: "[1]".into(),
                ..Default::default()
            },
        ),
        (
            "skip",
            DocumentQuery {
                skip: Some(u64::MAX),
                ..Default::default()
            },
        ),
        (
            "maxTimeMS",
            DocumentQuery {
                max_time_ms: Some(0),
                ..Default::default()
            },
        ),
    ];
    for (field, query) in cases {
        for e in [
            s.find_page(&o, &query, 0, 10, &[]).await.unwrap_err(),
            s.count(&o, &query, 1000).await.unwrap_err(),
        ] {
            assert_eq!(e.kind, ErrorKind::Invalid, "{field}: {}", e.message);
            assert!(
                e.message.starts_with(&format!("{field}: ")),
                "{field}: {}",
                e.message
            );
        }
    }
    // What is not the name of a collection is refused too, before anything is sent.
    for bad in ["", "$cmd", "orders$x"] {
        let e = s
            .find_page(&seed(bad), &q(""), 0, 10, &[])
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{bad:?}: {}", e.message);
    }
    s.close().await.unwrap();
}

/// Whatever is typed, nothing is written: read with `root`, who could write everything.
/// JavaScript operators are refused before anything is sent; what the server would take
/// for a write stage or a command is only ever a filter, a projection or a sort to it.
#[tokio::test]
async fn hostile_input_never_writes() {
    let scratch = Scratch::new("hostile").await;
    let seeded = vec![
        doc! {"_id": 1, "v": "a"},
        doc! {"_id": 2, "v": "b"},
        doc! {"_id": 3, "v": "c"},
    ];
    scratch.coll().insert_many(seeded.clone()).await.unwrap();
    let s = connect(&mongo_params(&mongo_urls()[0])).await.unwrap();
    let o = scratch.obj();
    let target = format!("hacked_{}", random_hex());
    let js =
        format!("function() {{ db.getSiblingDB('{DB}').{target}.insertOne({{}}); return true }}");
    let texts = [
        format!("{{$where: \"{js}\"}}"),
        format!("{{$or: [{{v: 'a'}}, {{$and: [{{$where: \"{js}\"}}]}}]}}"),
        format!("{{$expr: {{$function: {{body: \"{js}\", args: [], lang: 'js'}}}}}}"),
        format!("{{$out: '{target}'}}"),
        format!("{{$merge: {{into: '{target}'}}}}"),
        format!("{{v: {{$out: '{target}'}}}}"),
        format!("{{insert: '{target}', documents: [{{}}]}}"),
        "{$set: {v: 'changed'}}".to_string(),
        format!("{{drop: '{}'}}", scratch.name),
        "{$unset: 'v'}".to_string(),
        "{v: {$exists: true}}, {$set: {v: 'changed'}}".to_string(),
        "{}; db.dropDatabase()".to_string(),
    ];
    let mut refused_before_sending = 0;
    for text in &texts {
        let queries = [
            q(text),
            DocumentQuery {
                project: text.clone(),
                ..Default::default()
            },
            DocumentQuery {
                sort: text.clone(),
                ..Default::default()
            },
            DocumentQuery {
                hint: text.clone(),
                ..Default::default()
            },
            DocumentQuery {
                collation: text.clone(),
                ..Default::default()
            },
        ];
        for query in &queries {
            // Refused or answered: either way, a read.
            if let Err(e) = s.find_page(&o, query, 0, 10, &[]).await {
                assert!(
                    matches!(e.kind, ErrorKind::Invalid | ErrorKind::Query),
                    "{query:?}: {:?} {}",
                    e.kind,
                    e.message
                );
                if text.contains("$where") || text.contains("$function") {
                    assert_eq!(e.kind, ErrorKind::Invalid, "{query:?}: {}", e.message);
                    assert!(e.message.contains("JavaScript"), "{}", e.message);
                    refused_before_sending += 1;
                }
            } else {
                assert!(
                    !text.contains("$where") && !text.contains("$function"),
                    "{query:?} ran"
                );
            }
            let _ = s.count(&o, query, 1000).await;
        }
        let _ = s.get_document(&o, text, DocFormat::Shell).await;
    }
    assert_eq!(refused_before_sending, 3 * 5);
    // Names that are not collections.
    for name in ["$cmd", "$cmd.sys.inprog", "system.$views"] {
        let e = s
            .find_page(&obj(DB, name), &q(""), 0, 10, &[])
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{name}");
        assert!(s.sample_fields(&obj(DB, name)).await.is_err());
        assert!(s.count(&obj(DB, name), &q("{a: 1}"), 10).await.is_err());
        assert!(
            s.get_document(&obj(DB, name), "1", DocFormat::Shell)
                .await
                .is_err()
        );
    }
    s.close().await.unwrap();

    // Nothing changed: the same three documents, and no collection was created.
    let mut cursor = scratch
        .coll()
        .find(doc! {})
        .sort(doc! {"_id": 1})
        .await
        .unwrap();
    let mut found = Vec::new();
    while cursor.advance().await.unwrap() {
        found.push(cursor.deserialize_current().unwrap());
    }
    assert_eq!(found, seeded);
    let collections = scratch
        .client
        .database(DB)
        .list_collection_names()
        .await
        .unwrap();
    assert!(collections.contains(&scratch.name), "{collections:?}");
    assert!(!collections.contains(&target), "{collections:?}");
    scratch.remove().await;
}

/// No error of a read carries the password or a connection string: a wrong password at
/// connect, then every way a read fails, with a user whose password is like no other text.
#[tokio::test]
async fn errors_never_carry_credentials() {
    let root = mongodb::Client::with_uri_str(&mongo_urls()[0])
        .await
        .unwrap();
    let user = format!("u_{}", random_hex());
    let password = format!("Pw-{}-9x", random_hex());
    let wrong = format!("Wrong-{}-7y", random_hex());
    root.database("admin")
        .run_command(doc! {
            "createUser": user.as_str(),
            "pwd": password.as_str(),
            "roles": [{"role": "read", "db": DB}],
        })
        .await
        .unwrap();
    let mut p = mongo_params(&mongo_reader_url());
    p.user = user.clone();
    p.password = Some(password.clone());

    let mut errors = Vec::new();
    // A wrong password.
    let mut bad = fail_fast(p.clone());
    bad.password = Some(wrong.clone());
    let e = connect(&bad)
        .await
        .err()
        .expect("a wrong password must fail");
    assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
    errors.push(e);

    let s = connect(&p).await.unwrap();
    let orders = seed("orders");
    let failing = [
        // Refused by the server.
        s.find_page(&orders, &q("{$bogus: 1}"), 0, 10, &[])
            .await
            .err(),
        s.count(&orders, &q("{total: {$bogus: 1}}"), 10).await.err(),
        s.find_page(
            &orders,
            &DocumentQuery {
                hint: "no_such_index".into(),
                ..Default::default()
            },
            0,
            10,
            &[],
        )
        .await
        .err(),
        // Not allowed: another database.
        s.find_page(&obj("admin", "system.users"), &q(""), 0, 10, &[])
            .await
            .err(),
        s.sample_fields(&obj("admin", "system.users")).await.err(),
        s.count(&obj("admin", "system.users"), &q("{user: 'root'}"), 10)
            .await
            .err(),
        s.get_document(
            &obj("admin", "system.users"),
            "\"admin.root\"",
            DocFormat::Shell,
        )
        .await
        .err(),
        // Not there, not valid.
        s.find_page(&seed("nope"), &q(""), 0, 10, &[]).await.err(),
        s.get_document(&orders, "99", DocFormat::Shell).await.err(),
        s.find_page(&orders, &q("{"), 0, 10, &[]).await.err(),
        s.find_page(&orders, &q("{$where: '1'}"), 0, 10, &[])
            .await
            .err(),
    ];
    for (i, e) in failing.into_iter().enumerate() {
        errors.push(e.unwrap_or_else(|| panic!("read {i} must fail")));
    }
    s.close().await.unwrap();
    errors.push(s.find_page(&orders, &q(""), 0, 10, &[]).await.unwrap_err());

    for e in &errors {
        let shown = format!(
            "{} | {e:?} | {}",
            e.message,
            serde_json::to_string(e).unwrap()
        );
        for secret in [password.as_str(), wrong.as_str()] {
            assert!(!shown.contains(secret), "{shown}");
        }
        assert!(!shown.contains("mongodb://"), "{shown}");
        assert!(!shown.contains("mongodb+srv://"), "{shown}");
        // A refusal does not echo the command either (filter, session id).
        assert!(
            !shown.contains("lsid") && !shown.contains("execute command"),
            "{shown}"
        );
    }
    root.database("admin")
        .run_command(doc! {"dropUser": user.as_str()})
        .await
        .unwrap();
    root.shutdown().immediate(true).await;
}

/// A time series has no count read from metadata: the server's "estimate" unpacks every
/// bucket. Its counts (the sidebar's, a tab's without a filter) are counted up to the
/// threshold and end at their time limit, like a view's.
#[tokio::test]
async fn time_series_counts_are_bounded() {
    use mongodb::bson::DateTime;
    use mongodb::options::TimeseriesOptions;
    const SERIES: i32 = 5_000;
    const TOTAL: i32 = 120_000;
    let scratch = Scratch::new("series").await;
    scratch
        .client
        .database(DB)
        .create_collection(&scratch.name)
        .timeseries(
            TimeseriesOptions::builder()
                .time_field("ts".to_string())
                .meta_field(Some("m".to_string()))
                .build(),
        )
        .await
        .unwrap();
    // 24 measurements in each of 5,000 series: 5,000 buckets to unpack.
    for chunk in (0..TOTAL).collect::<Vec<_>>().chunks(20_000) {
        let docs: Vec<Document> = chunk
            .iter()
            .map(|i| {
                let at = 1_704_067_200_000 + i64::from(*i / SERIES) * 1000;
                doc! {"ts": DateTime::from_millis(at), "m": *i % SERIES, "v": *i}
            })
            .collect();
        scratch.coll().insert_many(docs).await.unwrap();
    }
    let s = reader().await;
    let o = scratch.obj();
    let total = TOTAL as u64;
    // Counted, never the unbounded "estimate": exact under the threshold, "at least" beyond.
    assert_eq!(
        s.count(&o, &q(""), 1_000_000).await.unwrap(),
        RowCount::Exact(total)
    );
    assert_eq!(
        s.count(&o, &q(""), 100).await.unwrap(),
        RowCount::Estimate(100)
    );
    assert_eq!(
        s.count_rows(&o, 1_000_000).await.unwrap(),
        RowCount::Exact(total)
    );
    assert_eq!(
        s.count_rows(&o, 100).await.unwrap(),
        RowCount::Estimate(100)
    );
    // The count without a filter carries the query's time limit.
    let hurried = DocumentQuery {
        max_time_ms: Some(1),
        ..Default::default()
    };
    let e = s.count(&o, &hurried, 10_000_000).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
    assert!(e.message.contains("maxTimeMS: 1 ms"), "{}", e.message);
    // Pages keep the natural order (no `_id` index to sort by), and the fields are sampled.
    let p = page(&s, &o, &q(""), 0, 5).await;
    assert_eq!(p.rows.len(), 5);
    let fields = s.sample_fields(&o).await.unwrap();
    for field in ["_id", "ts", "m", "v"] {
        assert!(fields.contains(&field.to_string()), "{fields:?}");
    }
    assert_eq!(
        s.count(&o, &q("{m: 7}"), 1000).await.unwrap(),
        RowCount::Exact(24)
    );
    s.close().await.unwrap();
    scratch.remove().await;
}

/// A user whose only right is `find` on one collection (no `listCollections`): its pages
/// and its counts work, and what it may not read is refused in one short sentence.
#[tokio::test]
async fn a_user_who_may_only_find_reads_and_counts() {
    let root = mongodb::Client::with_uri_str(&mongo_urls()[0])
        .await
        .unwrap();
    let admin = root.database("admin");
    let role = format!("r_{}", random_hex());
    let user = format!("u_{}", random_hex());
    let password = format!("Pw-{}-9x", random_hex());
    admin
        .run_command(doc! {
            "createRole": role.as_str(),
            "privileges": [
                {"resource": {"db": DB, "collection": "orders"}, "actions": ["find"]},
            ],
            "roles": [],
        })
        .await
        .unwrap();
    admin
        .run_command(doc! {
            "createUser": user.as_str(),
            "pwd": password.as_str(),
            "roles": [{"role": role.as_str(), "db": "admin"}],
        })
        .await
        .unwrap();
    let mut p = mongo_params(&mongo_reader_url());
    p.user = user.clone();
    p.password = Some(password);
    let s = connect(&p).await.unwrap();
    let orders = seed("orders");

    assert_eq!(
        int_ids(&page(&s, &orders, &q(""), 0, 10).await),
        [1, 2, 3, 4]
    );
    assert_eq!(
        s.count(&orders, &q(""), 1000).await.unwrap(),
        RowCount::Estimate(4)
    );
    assert_eq!(
        s.count_rows(&orders, 1000).await.unwrap(),
        RowCount::Estimate(4)
    );
    assert_eq!(
        s.count(&orders, &q("{status: 'paid'}"), 1000)
            .await
            .unwrap(),
        RowCount::Exact(2)
    );
    assert_eq!(
        s.sample_fields(&orders).await.unwrap(),
        ["_id", "customer", "status", "total"]
    );
    assert!(
        s.get_document(&orders, r#"{"$numberInt": "1"}"#, DocFormat::Shell)
            .await
            .is_ok()
    );
    // Another collection: refused, without the command the server echoes.
    let customers = seed("customers");
    for e in [
        s.find_page(&customers, &q("{name: 'Ada'}"), 0, 10, &[])
            .await
            .unwrap_err(),
        s.count(&customers, &q("{name: 'Ada'}"), 10)
            .await
            .unwrap_err(),
        s.count(&customers, &q(""), 10).await.unwrap_err(),
    ] {
        assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
        assert_eq!(
            e.message,
            format!("not authorized on {DB} to run this command (Unauthorized)")
        );
    }
    s.close().await.unwrap();
    admin
        .run_command(doc! {"dropUser": user.as_str()})
        .await
        .unwrap();
    admin
        .run_command(doc! {"dropRole": role.as_str()})
        .await
        .unwrap();
    root.shutdown().immediate(true).await;
}

// ---- Structure (`driver::mongo::info`) ----

/// The index of `info` named `name`.
fn index_named<'a>(info: &'a CollectionInfo, name: &str) -> &'a IndexInfoDoc {
    info.indexes
        .iter()
        .find(|i| i.name == name)
        .unwrap_or_else(|| panic!("no index {name}: {:?}", info.indexes))
}

/// The parts missing from `info`, and whether each was refused.
fn missing(info: &CollectionInfo) -> Vec<(InfoPart, bool)> {
    info.unavailable
        .iter()
        .map(|u| (u.part, u.refused))
        .collect()
}

/// A scratch collection with one index of each kind and property (created as root).
async fn indexed_scratch() -> Scratch {
    let scratch = Scratch::new("indexes").await;
    let docs: Vec<Document> = (0..20)
        .map(|i| {
            doc! {
                "_id": i, "sku": format!("s{i}"), "qty": i, "at": mongodb::bson::DateTime::now(),
                "title": "a title", "body": "a body", "b": i, "a": i, "h": i, "hh": i,
                "loc": {"type": "Point", "coordinates": [2.35, 48.85]}, "name": "Été",
            }
        })
        .collect();
    scratch.coll().insert_many(docs).await.unwrap();
    scratch
        .client
        .database(DB)
        .run_command(doc! {
            "createIndexes": scratch.name.as_str(),
            "indexes": [
                {"key": {"at": 1}, "name": "ttl", "expireAfterSeconds": 3600},
                {"key": {"qty": 1}, "name": "partial", "partialFilterExpression": {"qty": {"$gt": 5}}},
                {"key": {"sku": 1}, "name": "sku_1", "unique": true, "sparse": true},
                {"key": {"title": "text", "body": "text"}, "name": "text"},
                {"key": {"h": 1}, "name": "hidden", "hidden": true},
                {"key": {"b": 1, "a": -1}, "name": "b_1_a_-1"},
                {"key": {"loc": "2dsphere"}, "name": "geo"},
                {"key": {"hh": "hashed"}, "name": "hashed"},
                {"key": {"$**": 1}, "name": "wild"},
                {"key": {"name": 1}, "name": "fr", "collation": {"locale": "fr", "strength": 2}},
                {"key": {"a": 1, "loc": "2dsphere"}, "name": "mixed"},
            ],
        })
        .await
        .unwrap();
    scratch
}

#[tokio::test]
async fn indexes_with_properties_and_usage() {
    let scratch = indexed_scratch().await;
    // Two uses of sku_1, counted by the server that answers `$indexStats`.
    for sku in ["s1", "s2"] {
        let n = scratch
            .coll()
            .count_documents(doc! {"sku": sku})
            .hint(mongodb::options::Hint::Name("sku_1".into()))
            .await
            .unwrap();
        assert_eq!(n, 1);
    }
    for url in mongo_urls() {
        let s = connect(&mongo_params(&url)).await.unwrap();
        let info = s.collection_info(&scratch.obj()).await.unwrap();
        assert_eq!(info.kind, ObjectKind::Table);
        assert!(
            info.unavailable.is_empty(),
            "root reads it all: {:?}",
            info.unavailable
        );
        assert!(!info.indexes_capped);
        let names: Vec<_> = info.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "_id_", "ttl", "partial", "sku_1", "text", "hidden", "b_1_a_-1", "geo", "hashed",
                "wild", "fr", "mixed"
            ],
            "in the server's order"
        );
        let id = index_named(&info, "_id_");
        assert!(id.id_index && !id.unique);
        assert_eq!(
            (id.keys_ejson.as_str(), id.kind.as_str()),
            (r#"{"_id": 1}"#, "regular")
        );
        assert_eq!(index_named(&info, "ttl").ttl_seconds, Some(3600));
        assert_eq!(
            index_named(&info, "partial")
                .partial_filter_ejson
                .as_deref(),
            Some(r#"{"qty": {"$gt": 5}}"#)
        );
        let sku = index_named(&info, "sku_1");
        assert!(sku.unique && sku.sparse && !sku.hidden && !sku.id_index);
        assert!(sku.ops.unwrap() >= 2, "{sku:?}");
        assert!(sku.since.as_deref().unwrap().ends_with('Z'), "{sku:?}");
        assert_eq!(index_named(&info, "text").kind, "text");
        assert!(index_named(&info, "hidden").hidden);
        // A compound index keeps its key order.
        assert_eq!(
            index_named(&info, "b_1_a_-1").keys_ejson,
            r#"{"b": 1, "a": -1}"#
        );
        assert_eq!(index_named(&info, "geo").kind, "2dsphere");
        assert_eq!(index_named(&info, "hashed").kind, "hashed");
        assert_eq!(index_named(&info, "wild").kind, "wildcard");
        assert_eq!(
            index_named(&info, "mixed").kind,
            "compound (regular, 2dsphere)"
        );
        let fr = index_named(&info, "fr").collation_ejson.as_deref().unwrap();
        assert!(fr.contains(r#""locale": "fr""#), "{fr}");
        for i in &info.indexes {
            assert!(i.size_bytes.is_some_and(|n| n > 0), "{i:?}");
            assert!(i.ops.is_some() && !i.cut, "{i:?}");
        }
        let stats = info.stats.clone().unwrap();
        assert_eq!(stats.count, Some(20));
        assert_eq!(stats.nindexes, Some(12));
        assert!(stats.size.is_some_and(|n| n > 0) && stats.avg_obj_size.is_some());
        assert!(stats.storage_size.is_some() && stats.total_index_size.is_some());
        assert!(!stats.capped);
        assert_eq!(info.options_ejson, "{}");
        assert_eq!(
            (info.validator_ejson.as_deref(), info.view_on.as_deref()),
            (None, None)
        );
        s.close().await.unwrap();
    }
    scratch.remove().await;
}

#[tokio::test]
async fn validation_rules_level_and_action() {
    let scratch = Scratch::new("validated").await;
    scratch
        .client
        .database(DB)
        .run_command(doc! {
            "create": scratch.name.as_str(),
            "validator": {"$jsonSchema": {
                "bsonType": "object", "required": ["sku", "qty"],
                "properties": {"qty": {"bsonType": "int", "minimum": 0}},
            }},
            "validationLevel": "moderate",
            "validationAction": "warn",
        })
        .await
        .unwrap();
    let s = reader().await;
    let info = s.collection_info(&scratch.obj()).await.unwrap();
    assert_eq!(info.validation_level.as_deref(), Some("moderate"));
    assert_eq!(info.validation_action.as_deref(), Some("warn"));
    let validator = info.validator_ejson.as_deref().unwrap();
    assert!(
        validator.starts_with("{\n  \"$jsonSchema\": {"),
        "{validator}"
    );
    // Keys in their order, as the server keeps them.
    let at = |k: &str| validator.find(k).unwrap();
    assert!(at("\"bsonType\"") < at("\"required\"") && at("\"required\"") < at("\"properties\""));
    assert!(!info.validator_cut);
    // Shown once: not again in the options.
    assert!(
        !info.options_ejson.contains("jsonSchema"),
        "{}",
        info.options_ejson
    );
    assert!(!info.options_ejson.contains("validationLevel"));
    // `reader` may not read the index usage: that part only, said refused.
    assert_eq!(missing(&info), [(InfoPart::IndexUsage, true)]);
    s.close().await.unwrap();
    scratch.remove().await;
}

#[tokio::test]
async fn view_shows_source_and_pipeline() {
    let s = reader().await;
    let info = s.collection_info(&seed("paid_orders")).await.unwrap();
    assert_eq!(info.kind, ObjectKind::View);
    assert_eq!(info.view_on.as_deref(), Some("orders"));
    let pipeline = info.pipeline_ejson.as_deref().unwrap();
    assert!(pipeline.starts_with('['), "{pipeline}");
    assert!(
        pipeline.contains("\"$match\"") && pipeline.contains("\"paid\""),
        "{pipeline}"
    );
    // A view has no indexes and no statistics of its own: nothing is missing.
    assert!(info.indexes.is_empty() && info.stats.is_none());
    assert!(info.unavailable.is_empty(), "{:?}", info.unavailable);
    assert_eq!(info.options_ejson, "{}");
    s.close().await.unwrap();
}

#[tokio::test]
async fn stats_missing_rights_degrade_gracefully() {
    // `reader` (role `read`): statistics yes, index usage no (`indexStats` is not in `read`).
    let s = reader().await;
    let info = s.collection_info(&seed("orders")).await.unwrap();
    assert_eq!(missing(&info), [(InfoPart::IndexUsage, true)]);
    assert!(info.unavailable[0].message.contains("Unauthorized"));
    assert!(
        !info.unavailable[0].message.contains("lsid"),
        "no echoed command"
    );
    assert_eq!(info.stats.as_ref().unwrap().count, Some(4));
    let id = index_named(&info, "_id_");
    assert!(id.size_bytes.is_some());
    assert_eq!(
        (id.ops, id.since.as_deref()),
        (None, None),
        "unknown, never 0"
    );
    let db = s.database_stats(DB).await.unwrap().unwrap();
    assert!(db.collections.is_some_and(|n| n >= 6), "{db:?}");
    assert!(db.data_size.is_some() && db.storage_size.is_some() && db.indexes.is_some());
    // Another database: refused to `reader`, said as `None`, not as an error.
    assert_eq!(s.database_stats("admin").await.unwrap(), None);
    s.close().await.unwrap();

    // A user who may only `find` in `orders`: every part refused, the call still answers.
    let root = mongodb::Client::with_uri_str(&mongo_urls()[0])
        .await
        .unwrap();
    let admin = root.database("admin");
    let role = format!("r_{}", random_hex());
    let user = format!("u_{}", random_hex());
    let password = format!("Pw-{}-9x", random_hex());
    admin
        .run_command(doc! {
            "createRole": role.as_str(),
            "privileges": [
                {"resource": {"db": DB, "collection": "orders"}, "actions": ["find"]},
            ],
            "roles": [],
        })
        .await
        .unwrap();
    admin
        .run_command(doc! {
            "createUser": user.as_str(),
            "pwd": password.as_str(),
            "roles": [{"role": role.as_str(), "db": "admin"}],
        })
        .await
        .unwrap();
    let mut p = mongo_params(&mongo_reader_url());
    p.user = user.clone();
    p.password = Some(password);
    let s = connect(&p).await.unwrap();
    let info = s.collection_info(&seed("orders")).await.unwrap();
    assert_eq!(
        missing(&info),
        [
            (InfoPart::Options, true),
            (InfoPart::Indexes, true),
            (InfoPart::Stats, true),
            (InfoPart::IndexUsage, true),
        ]
    );
    assert!(info.stats.is_none() && info.indexes.is_empty());
    assert_eq!(info.options_ejson, "", "not shown as no options");
    assert_eq!(s.database_stats(DB).await.unwrap(), None);
    s.close().await.unwrap();
    admin
        .run_command(doc! {"dropUser": user.as_str()})
        .await
        .unwrap();
    admin
        .run_command(doc! {"dropRole": role.as_str()})
        .await
        .unwrap();
    root.shutdown().immediate(true).await;
}

/// Time series, capped and clustered collections are told apart by their options, and
/// none of them breaks the reading of the rest.
#[tokio::test]
async fn special_collections_report_what_they_are() {
    use mongodb::options::TimeseriesOptions;
    let series = Scratch::new("series").await;
    let capped = Scratch::new("capped").await;
    let clustered = Scratch::new("clustered").await;
    let db = series.client.database(DB);
    db.create_collection(&series.name)
        .timeseries(
            TimeseriesOptions::builder()
                .time_field("ts".to_string())
                .meta_field(Some("m".to_string()))
                .build(),
        )
        .await
        .unwrap();
    series
        .coll()
        .insert_one(doc! {"ts": mongodb::bson::DateTime::now(), "m": 1, "v": 2})
        .await
        .unwrap();
    db.run_command(
        doc! {"create": capped.name.as_str(), "capped": true, "size": 65_536, "max": 10},
    )
    .await
    .unwrap();
    capped.coll().insert_one(doc! {"a": 1}).await.unwrap();
    db.run_command(doc! {
        "create": clustered.name.as_str(),
        "clusteredIndex": {"key": {"_id": 1}, "unique": true},
    })
    .await
    .unwrap();
    clustered.coll().insert_one(doc! {"_id": 1}).await.unwrap();

    let s = reader().await;
    let info = s.collection_info(&series.obj()).await.unwrap();
    assert_eq!(info.kind, ObjectKind::Table);
    assert!(
        info.options_ejson.contains("\"timeseries\""),
        "{}",
        info.options_ejson
    );
    assert!(info.options_ejson.contains("\"timeField\": \"ts\""));
    // Whatever this server version says of a time series' statistics, never a failure
    // of the whole view, and never a refusal for `reader` beyond the index usage.
    assert!(
        info.unavailable
            .iter()
            .all(|u| u.part == InfoPart::IndexUsage || !u.refused),
        "{:?}",
        info.unavailable
    );

    let info = s.collection_info(&capped.obj()).await.unwrap();
    assert!(info.stats.as_ref().unwrap().capped);
    assert!(
        info.options_ejson.contains("\"capped\": true"),
        "{}",
        info.options_ejson
    );
    assert!(info.options_ejson.contains("\"max\": 10"));

    let info = s.collection_info(&clustered.obj()).await.unwrap();
    assert!(
        info.options_ejson.contains("\"clusteredIndex\""),
        "{}",
        info.options_ejson
    );
    assert_eq!(info.stats.as_ref().unwrap().count, Some(1));
    s.close().await.unwrap();
    for scratch in [series, capped, clustered] {
        scratch.remove().await;
    }
}

/// Names are data: dots, unicode, long names reach the server as they are; a NUL is
/// refused before anything is sent; a collection that does not exist is `NotFound`.
#[tokio::test]
async fn structure_names_are_data() {
    let mut scratch = Scratch::new("x").await;
    // tablemax_test.<name> stays within the server's 255 bytes for a namespace.
    scratch.name = format!("t_{}_a.b.été 日本 {}", random_hex(), "n".repeat(150));
    assert!(DB.len() + 1 + scratch.name.len() <= 255);
    scratch.coll().insert_one(doc! {"a": 1}).await.unwrap();
    let s = reader().await;
    let info = s.collection_info(&scratch.obj()).await.unwrap();
    assert_eq!(info.stats.as_ref().unwrap().count, Some(1));
    assert_eq!(index_named(&info, "_id_").kind, "regular");

    for (o, kind) in [
        (obj(DB, "nope"), ErrorKind::NotFound),
        (obj(DB, "a\0b"), ErrorKind::Invalid),
        (obj(DB, "$cmd"), ErrorKind::Invalid),
        (obj("tablemax\0test", "orders"), ErrorKind::Invalid),
    ] {
        let e = s.collection_info(&o).await.unwrap_err();
        assert_eq!(e.kind, kind, "{:?}: {}", o.name, e.message);
    }
    for db in ["", "a\0b"] {
        let e = s.database_stats(db).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{db:?}");
    }
    // The `system.*` collections are not listed (Task 3); asked by name, `system.views`
    // (the seed created views) is read like any other or said not found, never a failure.
    match s.collection_info(&seed("system.views")).await {
        Ok(info) => assert_eq!(info.kind, ObjectKind::Table),
        Err(e) => assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message),
    }
    s.close().await.unwrap();
    scratch.remove().await;
}

/// A cancel of the collection's reads stops its structure read; the session stays usable.
#[tokio::test]
async fn structure_read_is_cancelled_with_its_collection() {
    let s = reader().await;
    let orders = seed("orders");
    let canceller = s.reads_canceller(&orders);
    let (read, sent) = tokio::join!(s.collection_info(&orders), async {
        // The read has registered its cancel signal before its first await point.
        tokio::task::yield_now().await;
        canceller.cancel().await
    });
    sent.unwrap();
    match read {
        Err(e) => assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message),
        // Too fast to catch on an idle server: nothing to check then.
        Ok(info) => assert_eq!(info.kind, ObjectKind::Table),
    }
    assert!(s.collection_info(&orders).await.is_ok());
    s.close().await.unwrap();
}
