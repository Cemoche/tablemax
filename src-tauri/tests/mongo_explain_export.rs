//! MongoDB explain and file export (plan `2026-10-19-tablemax-mongodb-01-read.md`, Task 11)
//! against the test server: reads as `reader` (role `read`), or as a user whose only right
//! is `find` on one collection; writes (scratch collections `t_<random>_…`, dropped at the
//! end) and server checks (`$currentOp` of idle cursors) as `root`. Exports run as the
//! `documents_export` command runs them after its save dialog
//! (`transfer::documents::start_job`), into a temporary folder.
//! Needs `TABLEMAX_EXPERIMENTAL=mongodb` and the test stack (`scripts/test-dbs.sh env`).
mod common;

use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{mongo_params, mongo_reader_url, mongo_urls};
use mongodb::bson::spec::BinarySubtype;
use mongodb::bson::{Binary, Bson, DateTime, Decimal128, Document, doc, oid::ObjectId};
use tablemax_lib::driver::mongo::explain::ExplainResult;
use tablemax_lib::driver::mongo::export::{DocExportFormat, ExportScope};
use tablemax_lib::driver::mongo::query::DocumentQuery;
use tablemax_lib::driver::{self, DocumentSession, ObjectRef};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::transfer::documents::{DocExportRequest, start_job};
use tablemax_lib::transfer::jobs::Transfers;
use tablemax_lib::transfer::{EventSink, TransferEvent};
use tokio::sync::mpsc;

const DB: &str = "tablemax_test";
/// Long enough for a slow CI runner to write 200,000 documents.
const WAIT: Duration = Duration::from_secs(120);

async fn reader() -> Arc<dyn DocumentSession> {
    driver::connect(&mongo_params(&mongo_reader_url()))
        .await
        .unwrap()
        .documents()
        .unwrap()
        .clone()
}

fn obj(name: &str) -> ObjectRef {
    ObjectRef {
        schema: Some(DB.into()),
        name: name.into(),
    }
}

fn random_hex() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn q(filter: &str, sort: &str) -> DocumentQuery {
    DocumentQuery {
        filter: filter.into(),
        sort: sort.into(),
        ..Default::default()
    }
}

/// A collection `t_<random>_<label>` written as `root` and dropped at the end.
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
        obj(&self.name)
    }

    /// `{_id: i, a: i, b: i % 7, pad}` for i in 0..n, an index on `a`.
    async fn fill(&self, n: i32) {
        for chunk in (0..n).collect::<Vec<_>>().chunks(20_000) {
            let docs: Vec<Document> = chunk
                .iter()
                .map(|i| doc! {"_id": *i, "a": *i, "b": i % 7, "pad": "padding"})
                .collect();
            self.coll().insert_many(docs).await.unwrap();
        }
        self.client
            .database(DB)
            .run_command(doc! {"createIndexes": self.name.as_str(),
            "indexes": [{"key": {"a": 1}, "name": "a_1"}]})
            .await
            .unwrap();
    }

    /// The cursors left open on the server on this collection, by any user.
    async fn open_cursors(&self) -> usize {
        let ns = format!("{DB}.{}", self.name);
        let mut cursor = self
            .client
            .database("admin")
            .aggregate([
                doc! {"$currentOp": {"allUsers": true, "idleCursors": true}},
                doc! {"$match": {"ns": ns.as_str(), "cursor": {"$exists": true}}},
            ])
            .await
            .unwrap();
        let mut n = 0;
        while cursor.advance().await.unwrap() {
            n += 1;
        }
        n
    }

    /// Waits until no cursor of this collection is open (the driver kills a dropped one in
    /// the background); panics after 10 s.
    async fn no_cursor_left(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let open = self.open_cursors().await;
            if open == 0 {
                return;
            }
            assert!(Instant::now() < deadline, "{open} cursor(s) still open");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn remove(self) {
        self.coll().drop().await.unwrap();
        self.client.shutdown().immediate(true).await;
    }
}

/// The parsed reply of an explain.
fn raw(e: &ExplainResult) -> serde_json::Value {
    serde_json::from_str(e.raw_ejson.as_deref().expect("the reply's JSON")).unwrap()
}

#[tokio::test]
async fn explain_reports_index_or_collscan() {
    let scratch = Scratch::new("explain").await;
    scratch.fill(2000).await;
    let s = reader().await;
    let o = scratch.obj();

    let by_index = s.explain(&o, &q("{a: 5}", ""), 0, 50).await.unwrap();
    assert_eq!(by_index.summary.indexes, ["a_1"], "{:?}", by_index.plan);
    assert!(!by_index.summary.collection_scan);
    assert_eq!(by_index.summary.returned, Some(1));
    assert_eq!(by_index.summary.docs_examined, Some(1));
    assert!(
        by_index
            .plan
            .iter()
            .any(|st| st.stage == "IXSCAN" && st.index.as_deref() == Some("a_1"))
    );

    let scan = s.explain(&o, &q("{b: 3}", "{b: 1}"), 0, 50).await.unwrap();
    assert!(scan.summary.collection_scan, "{:?}", scan.plan);
    assert!(scan.summary.in_memory_sort, "{:?}", scan.plan);
    assert!(scan.summary.indexes.is_empty());
    assert_eq!(scan.summary.docs_examined, Some(2000));
    assert_eq!(scan.summary.returned, Some(50));

    // A sort without an index over the whole collection: the full scan is flagged.
    let sort = s.explain(&o, &q("", "{pad: -1}"), 0, 50).await.unwrap();
    assert!(sort.summary.collection_scan && sort.summary.in_memory_sort);
    assert!(!sort.raw_cut);
    s.close().await.unwrap();
    scratch.remove().await;
}

#[tokio::test]
async fn explain_is_the_sent_query() {
    let scratch = Scratch::new("sent").await;
    scratch.fill(100).await;
    let s = reader().await;
    let o = scratch.obj();
    let query = DocumentQuery {
        filter: "{a: {$gte: 10}}".into(),
        sort: "{a: -1}".into(),
        project: "{a: 1}".into(),
        skip: Some(2),
        max_time_ms: Some(5000),
        ..Default::default()
    };
    let e = s.explain(&o, &query, 10, 5).await.unwrap();
    let command = &raw(&e)["command"];
    assert_eq!(command["find"], scratch.name.as_str());
    assert_eq!(command["filter"], serde_json::json!({"a": {"$gte": 10}}));
    assert_eq!(command["sort"], serde_json::json!({"a": -1}));
    assert_eq!(command["projection"], serde_json::json!({"a": 1}));
    assert_eq!(command["skip"], 12);
    assert_eq!(command["limit"], 5);
    assert_eq!(command["maxTimeMS"], 5000);
    assert_eq!(e.summary.returned, Some(5));
    // The page of the same arguments: the same documents.
    let page = s.find_page(&o, &query, 10, 5, &[]).await.unwrap();
    assert_eq!(page.rows.len(), 5);
    assert_eq!(page.ids[0], r#"{"$numberInt":"87"}"#.replace(':', ": "));
    // Without a sort of the user: the page's `_id` order.
    let e = s.explain(&o, &q("", ""), 0, 20).await.unwrap();
    assert_eq!(raw(&e)["command"]["sort"], serde_json::json!({"_id": 1}));
    // Nothing explained past the query's limit; a refused filter names its field.
    let past = DocumentQuery {
        limit: Some(5),
        ..Default::default()
    };
    assert_eq!(
        s.explain(&o, &past, 10, 5).await.unwrap_err().kind,
        ErrorKind::Invalid
    );
    let e = s
        .explain(&o, &q("{$where: 'true'}", ""), 0, 5)
        .await
        .unwrap_err();
    assert!(e.message.starts_with("filter: "), "{}", e.message);
    s.close().await.unwrap();
    scratch.remove().await;
}

/// The heavy filter of the cancel test: every document costs the server some work.
fn heavy_filter() -> String {
    "{$expr: {$gte: [{$reduce: {input: {$range: [0, 300]}, initialValue: '$a', \
     in: {$add: ['$$value', '$$this']}}}, 0]}}"
        .into()
}

/// The explain's own `maxTimeMS` is enforced by the server: a slow explain stops at it,
/// well before the client's deadline, and leaves no operation running.
#[tokio::test]
async fn explain_stops_at_its_time_limit() {
    let scratch = Scratch::new("explain_time").await;
    scratch.fill(200_000).await;
    let s = reader().await;
    let slow = DocumentQuery {
        filter: heavy_filter(),
        sort: "{b: 1}".into(),
        max_time_ms: Some(30),
        ..Default::default()
    };
    let started = Instant::now();
    let e = s.explain(&scratch.obj(), &slow, 0, 50).await.unwrap();
    let took = started.elapsed();
    // The server stopped the run at its limit and says so; the plan is still there.
    let stopped = e.stopped.as_deref().unwrap_or_default();
    assert!(stopped.contains("time limit"), "{stopped:?}");
    assert!(e.summary.collection_scan && e.summary.in_memory_sort);
    assert!(took < Duration::from_secs(3), "the explain took {took:?}");
    // No explain of this collection left running on the server.
    let ns = format!("{DB}.{}", scratch.name);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut ops = scratch
            .client
            .database("admin")
            .aggregate([
                doc! {"$currentOp": {"allUsers": true}},
                doc! {"$match": {"ns": ns.as_str(), "command.explain": {"$exists": true}}},
            ])
            .await
            .unwrap();
        let mut running = 0;
        while ops.advance().await.unwrap() {
            running += 1;
        }
        if running == 0 {
            break;
        }
        assert!(Instant::now() < deadline, "{running} explain(s) still running");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    s.close().await.unwrap();
    scratch.remove().await;
}

/// A view: the server may answer in the aggregate form; the summary is read from it, or
/// the reply says it could not be.
#[tokio::test]
async fn explain_of_a_view() {
    let s = reader().await;
    let e = s.explain(&obj("paid_orders"), &q("", ""), 0, 50).await.unwrap();
    assert!(e.summary.summarised, "{:?}", e.raw_ejson);
    assert_eq!(e.summary.returned, Some(2));
    assert!(e.summary.collection_scan || !e.summary.indexes.is_empty(), "{:?}", e.plan);
    s.close().await.unwrap();
}

/// A user whose only right is `find` on `orders`: explain and export work there, and are
/// refused elsewhere in one short sentence.
#[tokio::test]
async fn a_find_only_user_explains_and_exports_its_collection() {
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
            "privileges": [{"resource": {"db": DB, "collection": "orders"}, "actions": ["find"]}],
            "roles": [],
        })
        .await
        .unwrap();
    admin
        .run_command(doc! {"createUser": user.as_str(), "pwd": password.as_str(),
        "roles": [{"role": role.as_str(), "db": "admin"}]})
        .await
        .unwrap();
    let mut p = mongo_params(&mongo_reader_url());
    p.user = user.clone();
    p.password = Some(password);
    let s = driver::connect(&p)
        .await
        .unwrap()
        .documents()
        .unwrap()
        .clone();

    let e = s
        .explain(&obj("orders"), &q("{status: 'paid'}", ""), 0, 10)
        .await
        .unwrap();
    assert_eq!(e.summary.returned, Some(2));
    let (tx, mut rx) = mpsc::channel(8);
    let summary = s
        .export(
            &obj("orders"),
            &q("", ""),
            ExportScope::All {},
            &DocExportFormat::JsonRelaxed {},
            tx,
            Arc::default(),
        )
        .await
        .unwrap();
    assert_eq!(summary.documents, 4);
    let mut text = Vec::new();
    while let Some(c) = rx.recv().await {
        text.extend(c);
    }
    assert_eq!(
        serde_json::from_slice::<Vec<serde_json::Value>>(&text)
            .unwrap()
            .len(),
        4
    );

    let customers = obj("customers");
    let refused = s.explain(&customers, &q("", ""), 0, 10).await.unwrap_err();
    let (tx, _rx) = mpsc::channel(8);
    let refused_export = s
        .export(
            &customers,
            &q("{name: 'Ada'}", ""),
            ExportScope::All {},
            &DocExportFormat::JsonRelaxed {},
            tx,
            Arc::default(),
        )
        .await
        .unwrap_err();
    for e in [refused, refused_export] {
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

// ---- File exports through the job ----

/// The events of a job, and a wait for its final one.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<TransferEvent>>>);

impl Events {
    fn sink(&self) -> EventSink {
        let events = self.0.clone();
        Arc::new(move |e| events.lock().unwrap().push(e))
    }

    async fn last(&self) -> TransferEvent {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(e) = self
                .0
                .lock()
                .unwrap()
                .iter()
                .find(|e| !matches!(e, TransferEvent::Progress { .. }))
            {
                return e.clone();
            }
            assert!(Instant::now() < deadline, "no final event");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

/// Exports `query` of `o` to `<dir>/<file>` through the job and returns its final event.
async fn export_file(
    s: &Arc<dyn DocumentSession>,
    o: &ObjectRef,
    query: DocumentQuery,
    scope: ExportScope,
    format: DocExportFormat,
    target: &Path,
) -> TransferEvent {
    let events = Events::default();
    let transfers = Transfers::new();
    let req = DocExportRequest {
        object: o.clone(),
        query,
        scope,
        format,
    };
    start_job(
        &transfers,
        "ws",
        s.clone(),
        req,
        target.to_path_buf(),
        events.sink(),
    )
    .await
    .unwrap();
    events.last().await
}

#[tokio::test]
async fn export_json_all_streams() {
    let scratch = Scratch::new("json_all").await;
    scratch.fill(200_000).await;
    let s = reader().await;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("all.json");
    let done = export_file(
        &s,
        &scratch.obj(),
        q("", ""),
        ExportScope::All {},
        DocExportFormat::JsonCanonical {},
        &target,
    )
    .await;
    let TransferEvent::Finished { rows, bytes, notes } = done else {
        panic!("{done:?}");
    };
    assert_eq!(rows, 200_000);
    assert!(notes.is_empty());
    assert_eq!(names(dir.path()), ["all.json"], "no part file left");
    let text = std::fs::read(&target).unwrap();
    assert_eq!(text.len() as u64, bytes);
    let docs: Vec<serde_json::Value> = serde_json::from_slice(&text).unwrap();
    assert_eq!(docs.len(), 200_000);
    // In `_id` order, every value typed.
    assert_eq!(docs[0]["_id"], serde_json::json!({"$numberInt": "0"}));
    assert_eq!(
        docs[199_999]["a"],
        serde_json::json!({"$numberInt": "199999"})
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "owner-only file: {mode:o}");
    }
    s.close().await.unwrap();
    scratch.no_cursor_left().await;
    scratch.remove().await;
}

#[tokio::test]
async fn export_canonical_round_trips_types() {
    let scratch = Scratch::new("types").await;
    let docs = vec![
        doc! {
            "_id": ObjectId::new(), "i32": 7, "i64": 9_007_199_254_740_993_i64, "f": 0.1,
            "dec": "12345.6789".parse::<Decimal128>().unwrap(), "at": DateTime::from_millis(1_700_000_000_123),
            "bin": Binary { subtype: BinarySubtype::Generic, bytes: vec![0, 1, 255] },
            "uuid": Binary { subtype: BinarySubtype::Uuid, bytes: vec![7; 16] },
            "nested": {"list": [1, {"x": null}], "odd.name": "v", "$dollar": true},
        },
        doc! {"_id": "second", "s": "line\nbreak \u{202E}"},
    ];
    scratch.coll().insert_many(docs).await.unwrap();
    let mut stored = Vec::new();
    let mut cursor = scratch
        .coll()
        .find(doc! {})
        .sort(doc! {"_id": 1})
        .await
        .unwrap();
    while cursor.advance().await.unwrap() {
        stored.push(Bson::Document(cursor.deserialize_current().unwrap()));
    }
    let s = reader().await;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("types.json");
    let done = export_file(
        &s,
        &scratch.obj(),
        q("", ""),
        ExportScope::All {},
        DocExportFormat::JsonCanonical {},
        &target,
    )
    .await;
    assert!(
        matches!(done, TransferEvent::Finished { rows: 2, .. }),
        "{done:?}"
    );
    let values: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
    let back: Vec<Bson> = values
        .into_iter()
        .map(|v| Bson::try_from(v).unwrap())
        .collect();
    assert_eq!(back, stored);
    s.close().await.unwrap();
    scratch.remove().await;
}

#[tokio::test]
async fn export_csv_flattens_and_escapes() {
    let scratch = Scratch::new("csv").await;
    scratch
        .coll()
        .insert_many([
            doc! {"_id": 1, "name": "a, \"b\"\nc", "tags": ["x", 2], "addr": {"city": "Lyon"}, "formula": "=1+1"},
            doc! {"_id": 2, "name": null, "late": "after the header"},
        ])
        .await
        .unwrap();
    let s = reader().await;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.csv");
    let fields = ["_id", "name", "tags", "addr", "formula"]
        .map(String::from)
        .to_vec();
    let done = export_file(
        &s,
        &scratch.obj(),
        q("", ""),
        ExportScope::All {},
        DocExportFormat::Csv { fields },
        &target,
    )
    .await;
    let TransferEvent::Finished { rows: 2, notes, .. } = done else {
        panic!("{done:?}");
    };
    assert_eq!(
        notes,
        ["1 document has fields that are not among the CSV columns: they are not in the file"]
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "_id,name,tags,addr,formula\r\n\
         1,\"a, \"\"b\"\"\nc\",\"[\"\"x\"\", 2]\",\"{\"\"city\"\": \"\"Lyon\"\"}\",=1+1\r\n\
         2,,,,\r\n"
    );
    s.close().await.unwrap();
    scratch.remove().await;
}

#[tokio::test]
async fn export_page_scope() {
    let scratch = Scratch::new("page").await;
    scratch.fill(50).await;
    let s = reader().await;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("page.json");
    let query = DocumentQuery {
        skip: Some(1),
        ..Default::default()
    };
    let done = export_file(
        &s,
        &scratch.obj(),
        query,
        ExportScope::Page {
            offset: 2,
            limit: 3,
        },
        DocExportFormat::JsonRelaxed {},
        &target,
    )
    .await;
    assert!(
        matches!(done, TransferEvent::Finished { rows: 3, .. }),
        "{done:?}"
    );
    let docs: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
    let ids: Vec<i64> = docs.iter().map(|d| d["_id"].as_i64().unwrap()).collect();
    assert_eq!(ids, [3, 4, 5]);
    // A user sort is the file's order, as on the grid.
    let target = dir.path().join("sorted.json");
    let done = export_file(
        &s,
        &scratch.obj(),
        q("{a: {$lt: 10}}", "{a: -1}"),
        ExportScope::Page {
            offset: 0,
            limit: 2,
        },
        DocExportFormat::JsonRelaxed {},
        &target,
    )
    .await;
    assert!(
        matches!(done, TransferEvent::Finished { rows: 2, .. }),
        "{done:?}"
    );
    let docs: Vec<serde_json::Value> =
        serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
    assert_eq!(
        docs.iter()
            .map(|d| d["_id"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [9, 8]
    );
    s.close().await.unwrap();
    scratch.remove().await;
}

#[tokio::test]
async fn export_cancel_leaves_no_file_and_no_cursor() {
    let scratch = Scratch::new("cancel").await;
    scratch.fill(200_000).await;
    let s = reader().await;
    let o = scratch.obj();
    assert_eq!(scratch.open_cursors().await, 0);

    // A reader that stops reading: the export waits with its cursor open on the server…
    let (tx, _held) = mpsc::channel(1);
    let export = {
        let (s, o) = (s.clone(), o.clone());
        tokio::spawn(async move {
            s.export(
                &o,
                &DocumentQuery::default(),
                ExportScope::All {},
                &DocExportFormat::JsonRelaxed {},
                tx,
                Arc::new(AtomicU64::new(0)),
            )
            .await
        })
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while scratch.open_cursors().await == 0 {
        assert!(
            Instant::now() < deadline,
            "the export's cursor never showed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // …and dropping it (the job's cancel) closes that cursor.
    export.abort();
    let _ = export.await;
    scratch.no_cursor_left().await;

    // Through the job: cancelled, no file, no part file, no cursor.
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("cancelled.json");
    let events = Events::default();
    let transfers = Transfers::new();
    let req = DocExportRequest {
        object: o.clone(),
        // Every document costs the server some work: the export reads for seconds.
        query: q(
            "{$expr: {$gte: [{$reduce: {input: {$range: [0, 300]}, initialValue: '$a', \
             in: {$add: ['$$value', '$$this']}}}, 0]}}",
            "",
        ),
        scope: ExportScope::All {},
        format: DocExportFormat::JsonCanonical {},
    };
    let start = start_job(
        &transfers,
        "ws",
        s.clone(),
        req,
        target.clone(),
        events.sink(),
    )
    .await
    .unwrap();
    // Cancelled while it reads, its cursor open.
    let deadline = Instant::now() + Duration::from_secs(10);
    while scratch.open_cursors().await == 0 {
        assert!(Instant::now() < deadline, "the job's cursor never showed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    transfers.cancel(&start.job_id).await.unwrap();
    let done = events.last().await;
    assert!(matches!(done, TransferEvent::Cancelled { .. }), "{done:?}");
    assert!(names(dir.path()).is_empty(), "{:?}", names(dir.path()));
    scratch.no_cursor_left().await;

    // The session is still usable.
    let page = s.find_page(&o, &q("{a: 1}", ""), 0, 10, &[]).await.unwrap();
    assert_eq!(page.rows.len(), 1);
    s.close().await.unwrap();
    scratch.remove().await;
}
