//! MongoDB explain and file export (plan `2026-10-19-tablemax-mongodb-01-read.md`, Task 11)
//! against the test server: reads as `reader` (role `read`), or as a user whose only right
//! is `find` on one collection; writes (scratch collections `t_<random>_…`, dropped at the
//! end) and server checks (`$currentOp` of idle cursors) as `root`. Exports run as the
//! `documents_export` command runs them after its save dialog
//! (`transfer::documents::start_job`), into a temporary folder.
//! Needs the test stack (`scripts/test-dbs.sh env`).
mod common;

use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{mongo_params, mongo_reader_url, mongo_urls};
use mongodb::bson::spec::BinarySubtype;
use mongodb::bson::{Binary, Bson, DateTime, Decimal128, Document, doc, oid::ObjectId};
use tablemax_lib::driver::mongo::explain::ExplainResult;
use tablemax_lib::driver::mongo::export::{DocExportFormat, ExportScope, ExportSummary};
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

    /// The cursors left open on the server on this collection, by any user: their
    /// `$currentOp` entries.
    async fn cursors(&self) -> Vec<Document> {
        cursors_on(&self.client, &self.name).await
    }

    async fn open_cursors(&self) -> usize {
        self.cursors().await.len()
    }

    /// Waits until a `find` on this collection runs on the server (so it was sent); panics
    /// after 10 s.
    async fn find_running(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !find_running_on(&self.client, &self.name).await {
            assert!(Instant::now() < deadline, "the export's find never ran");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Waits until no cursor of this collection is open (the driver kills a dropped one in
    /// the background); panics after 10 s, naming what is left and `step`.
    async fn no_cursor_left(&self, step: &str) {
        let start = Instant::now();
        loop {
            let open = self.cursors().await;
            if open.is_empty() {
                eprintln!("{step}: no cursor left after {:?}", start.elapsed());
                return;
            }
            if start.elapsed() > Duration::from_secs(10) {
                let seen: Vec<String> = open.iter().map(describe).collect();
                panic!("{step}: {} cursor(s) still open: {seen:#?}", open.len());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn remove(self) {
        self.coll().drop().await.unwrap();
        self.client.shutdown().immediate(true).await;
    }
}

/// Whether a `find` on `DB.name` runs on the server, seen by `client` (`root`).
async fn find_running_on(client: &mongodb::Client, name: &str) -> bool {
    let ns = format!("{DB}.{name}");
    let mut ops = client
        .database("admin")
        .aggregate([
            doc! {"$currentOp": {"allUsers": true}},
            doc! {"$match": {"ns": ns.as_str(), "command.find": {"$exists": true}}},
        ])
        .await
        .unwrap();
    ops.advance().await.unwrap()
}

/// The `$currentOp` entries of the cursors open on `DB.name`, by any user, seen by `client`
/// (`root`).
async fn cursors_on(client: &mongodb::Client, name: &str) -> Vec<Document> {
    let ns = format!("{DB}.{name}");
    let mut cursor = client
        .database("admin")
        .aggregate([
            doc! {"$currentOp": {"allUsers": true, "idleCursors": true}},
            doc! {"$match": {"ns": ns.as_str(), "cursor": {"$exists": true}}},
        ])
        .await
        .unwrap();
    let mut found = Vec::new();
    while cursor.advance().await.unwrap() {
        found.push(cursor.deserialize_current().unwrap());
    }
    found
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
    let TransferEvent::Finished {
        rows, bytes, notes, ..
    } = done
    else {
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
    scratch.no_cursor_left("finished export").await;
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
    scratch.no_cursor_left("aborted export").await;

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
    scratch.no_cursor_left("cancelled job").await;

    // The session is still usable.
    let page = s.find_page(&o, &q("{a: 1}", ""), 0, 10, &[]).await.unwrap();
    assert_eq!(page.rows.len(), 1);
    s.close().await.unwrap();
    scratch.remove().await;
}

/// The identifying fields of a `$currentOp` cursor entry, for a failure message.
fn describe(op: &Document) -> String {
    let pick = |k: &str| op.get(k).map(|v| v.to_string()).unwrap_or_default();
    let cursor = op.get_document("cursor").ok();
    let from_cursor = |k: &str| {
        cursor
            .and_then(|c| c.get(k))
            .map(|v| v.to_string())
            .unwrap_or_default()
    };
    format!(
        "type {} active {} opid {} client {} appName {} users {} cursorId {} \
         nDocsReturned {} lastAccess {} command {} originatingCommand {}",
        pick("type"),
        pick("active"),
        pick("opid"),
        pick("client"),
        pick("appName"),
        pick("effectiveUsers"),
        from_cursor("cursorId"),
        from_cursor("nDocsReturned"),
        from_cursor("lastAccessDate"),
        pick("command"),
        from_cursor("originatingCommand"),
    )
}

/// An export that stops reading (its channel is drained elsewhere) of `scratch` for `query`.
fn spawn_export(
    s: &Arc<dyn DocumentSession>,
    o: &ObjectRef,
    query: &DocumentQuery,
) -> tokio::task::JoinHandle<tablemax_lib::error::AppResult<ExportSummary>> {
    let (tx, mut rx) = mpsc::channel(1);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let (s, o, query) = (s.clone(), o.clone(), query.clone());
    tokio::spawn(async move {
        s.export(
            &o,
            &query,
            ExportScope::All {},
            &DocExportFormat::JsonRelaxed {},
            tx,
            Arc::new(AtomicU64::new(0)),
        )
        .await
    })
}

/// `$expr` costing the server `n` additions per document: a slow first batch.
fn slow_query(n: u32) -> DocumentQuery {
    q(
        &format!(
            "{{$expr: {{$gte: [{{$reduce: {{input: {{$range: [0, {n}]}}, initialValue: '$a', \
             in: {{$add: ['$$value', '$$this']}}}}}}, 0]}}}}"
        ),
        "",
    )
}

/// Cancelled before the driver holds its cursor (#912): there is then no cursor for the
/// driver to kill, while the server may finish the `find` (it stops one whose connection
/// closed only if it notices in time) and open the cursor anyway, left for the server's
/// ten-minute timeout. The export's
/// session kill (`killSessions`) stops the `find` and closes any cursor it opened.
///
/// The kill is sent in the background: the cursor may show until it lands, which can be
/// after the `find`'s end on a loaded machine (#983,
/// `export_killed_after_its_find_answered_leaves_no_cursor`). What must hold is that none is
/// left once the `find` would have ended.
#[tokio::test]
async fn export_cancelled_before_its_cursor_leaves_no_cursor() {
    let scratch = Scratch::new("early").await;
    scratch.fill(20_000).await;
    let s = reader().await;
    let o = scratch.obj();

    // While the `find` runs on the server (its first batch takes about a second here).
    let export = spawn_export(&s, &o, &slow_query(3000));
    scratch.find_running().await;
    export.abort();
    let _ = export.await;
    // Long enough for the `find` to have finished and opened its cursor, were it left alone.
    tokio::time::sleep(Duration::from_secs(4)).await;
    scratch.no_cursor_left("cancelled during its find").await;

    // The moment its `find` answers (the cursor shows on the server, the answer still on
    // its way): a window a few milliseconds wide, tried several times.
    let quick = slow_query(300);
    for _ in 0..10 {
        let export = spawn_export(&s, &o, &quick);
        let deadline = Instant::now() + Duration::from_secs(10);
        while scratch.open_cursors().await == 0 {
            if export.is_finished() {
                panic!("the export ended first: {:?}", export.await.unwrap());
            }
            assert!(Instant::now() < deadline, "the export's cursor never showed");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        export.abort();
        let _ = export.await;
        scratch.no_cursor_left("cancelled as its find answers").await;
    }
    s.close().await.unwrap();
    scratch.remove().await;
}

/// Cancelled during its `find`, the export's kill reaching the server only once the `find`
/// has answered and opened its cursor (#983: on a loaded CI runner the kill, which runs on
/// the test's thread, landed after the end of the `find`). The reply is never read, so the
/// driver holds no cursor to kill: only the session kill closes it, and it must.
#[tokio::test]
async fn export_killed_after_its_find_answered_leaves_no_cursor() {
    let scratch = Scratch::new("late").await;
    scratch.fill(20_000).await;
    let s = reader().await;
    let o = scratch.obj();

    // The server also stops a `find` itself once it notices its client went away
    // (`ClientDisconnect`, seen here about half a second into a `find`): then no cursor
    // opens and the round proves nothing. So the `find` is a short one (a fifth of a second
    // here), and rounds are tried until one has it answer before the kill.
    let short = slow_query(1000);
    let mut rounds = 0;
    loop {
        rounds += 1;
        assert!(rounds <= 20, "no round had the find answer before the kill");
        let export = spawn_export(&s, &o, &short);
        scratch.find_running().await;
        export.abort();
        let _ = export.await;
        // This test's runtime has a single thread, which also runs the kill the cancel
        // spawned (and the driver's tasks that connect it): blocking that thread until
        // another one sees how the `find` ended makes the kill land after it.
        let name = scratch.name.clone();
        let answered = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let root = mongodb::Client::with_uri_str(&mongo_urls()[0])
                    .await
                    .unwrap();
                let deadline = Instant::now() + Duration::from_secs(30);
                let answered = loop {
                    if !cursors_on(&root, &name).await.is_empty() {
                        break true;
                    }
                    if !find_running_on(&root, &name).await {
                        // Ended between the two reads, or stopped without a cursor.
                        break !cursors_on(&root, &name).await.is_empty();
                    }
                    assert!(Instant::now() < deadline, "the find never ended");
                    tokio::time::sleep(Duration::from_millis(20)).await;
                };
                root.shutdown().immediate(true).await;
                answered
            })
        })
        .join()
        .unwrap();
        scratch.no_cursor_left("killed after its find answered").await;
        if answered {
            break;
        }
    }
    eprintln!("the find answered before the kill in round {rounds}");
    s.close().await.unwrap();
    scratch.remove().await;
}

/// A replica set started on demand (#915), without authentication:
/// `TABLEMAX_TEST_MONGO_RS` = `<set name>/<host:port>,<host:port>,…`. Unset or empty: `None`,
/// with a message (the test skips; the test stack has no replica set). Set to anything else
/// that is not of that shape: a panic, so a run that asked for the replica set never passes
/// without it.
fn mongo_rs() -> Option<(String, Vec<String>)> {
    mongo_rs_from(std::env::var("TABLEMAX_TEST_MONGO_RS").ok().as_deref())
}

fn mongo_rs_from(raw: Option<&str>) -> Option<(String, Vec<String>)> {
    let raw = raw.unwrap_or_default().trim();
    if raw.is_empty() {
        eprintln!(
            "skipped: TABLEMAX_TEST_MONGO_RS is not set (a replica set started by hand, \
             `<set>/<host:port>,…`, members reachable under those names)"
        );
        return None;
    }
    let shape = "`<set name>/<host:port>,<host:port>,…`";
    let (set, hosts) = raw
        .split_once('/')
        .unwrap_or_else(|| panic!("TABLEMAX_TEST_MONGO_RS='{raw}' is not {shape}"));
    let hosts: Vec<String> = hosts.split(',').map(|h| h.trim().to_string()).collect();
    let well_formed = |h: &String| {
        h.rsplit_once(':')
            .is_some_and(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok())
    };
    assert!(
        !set.is_empty() && hosts.len() >= 2 && hosts.iter().all(well_formed),
        "TABLEMAX_TEST_MONGO_RS='{raw}' is not {shape} (two members or more)"
    );
    Some((set.to_string(), hosts))
}

#[test]
fn the_replica_set_variable_skips_only_when_unset() {
    assert!(mongo_rs_from(None).is_none());
    assert!(mongo_rs_from(Some("")).is_none());
    let (set, hosts) = mongo_rs_from(Some("rs0/h1.test:27017,h2.test:27018")).unwrap();
    assert_eq!((set.as_str(), hosts.len()), ("rs0", 2));
    for bad in ["1", "rs0", "rs0/h1.test", "/h1.test:1,h2.test:2", "rs0/h1.test:x,h2.test:2"] {
        let raw = bad.to_string();
        assert!(
            std::panic::catch_unwind(move || mongo_rs_from(Some(&raw))).is_err(),
            "{bad} must panic"
        );
    }
}

/// The vendored driver's `TableMax (#915)` hunk, which the export's kill relies on: a session
/// records the server of its latest operation. Runs on the ordinary stack (a standalone).
#[tokio::test]
async fn a_session_records_the_server_of_its_find() {
    let scratch = Scratch::new("session_server").await;
    scratch.fill(10).await;
    let mut session = scratch.client.start_session().await.unwrap();
    assert!(session.tablemax_last_server().is_none(), "nothing sent yet");
    let mut cursor = scratch
        .coll()
        .find(doc! {})
        .batch_size(2)
        .session(&mut session)
        .await
        .unwrap();
    let url = url::Url::parse(&mongo_urls()[0]).unwrap();
    let expected = mongodb::options::ServerAddress::Tcp {
        host: url.host_str().unwrap().to_string(),
        port: url.port(),
    };
    assert_eq!(session.tablemax_last_server(), Some(&expected), "after the find");
    // Its `getMore`s go to the same server: still that one.
    while cursor.advance(&mut session).await.unwrap() {}
    assert_eq!(session.tablemax_last_server(), Some(&expected), "after its getMores");
    drop(cursor);
    drop(session);
    scratch.remove().await;
}

/// The `$currentOp` entries on `ns` of one member (connected to directly): its operations
/// in progress and its idle cursors.
async fn ops_on(member: &mongodb::Client, ns: &str) -> Vec<Document> {
    let mut cursor = member
        .database("admin")
        .aggregate([
            doc! {"$currentOp": {"allUsers": true, "idleCursors": true}},
            doc! {"$match": {"ns": ns}},
        ])
        .await
        .unwrap();
    let mut found = Vec::new();
    while cursor.advance().await.unwrap() {
        found.push(cursor.deserialize_current().unwrap());
    }
    found
}

/// On a replica set read with `readPreference=secondary` (#915): the `find` of an export runs
/// on one of the two secondaries; cancelled while it runs, its `killSessions` must reach that
/// member, not whichever secondary the read preference picks again (one time in two, before
/// #915, the kill killed nothing and the cursor stayed for ten minutes).
#[tokio::test]
async fn replica_set_export_cancel_kills_on_the_finds_member() {
    let Some((set, hosts)) = mongo_rs() else {
        return;
    };
    let seeds = hosts.join(",");
    let writer = mongodb::Client::with_uri_str(format!(
        "mongodb://{seeds}/?replicaSet={set}&w={}",
        hosts.len()
    ))
    .await
    .unwrap();
    let name = format!("t_{}_rs", random_hex());
    let ns = format!("{DB}.{name}");
    let coll = writer.database(DB).collection::<Document>(&name);
    let docs: Vec<Document> = (0..20_000)
        .map(|i| doc! {"_id": i, "a": i, "pad": "padding"})
        .collect();
    coll.insert_many(docs).await.unwrap();
    let mut members = Vec::new();
    for h in &hosts {
        let c = mongodb::Client::with_uri_str(format!("mongodb://{h}/?directConnection=true"))
            .await
            .unwrap();
        members.push((h.clone(), c));
    }

    let (first, rest) = hosts[0].rsplit_once(':').unwrap();
    let mut p = common::mongo_params(&format!("mongodb://{first}:{rest}/"));
    if let Some(m) = p.mongo.as_mut() {
        m.extra_hosts = hosts[1..].to_vec();
        m.replica_set = Some(set.clone());
        m.options = vec![("readPreference".into(), "secondary".into())];
    }
    let s = driver::connect(&p).await.unwrap().documents().unwrap().clone();
    let o = obj(&name);

    let mut ran_on = std::collections::BTreeSet::new();
    for round in 0..8 {
        let export = spawn_export(&s, &o, &slow_query(3000));
        // Wait until the `find` runs on some member, then cancel it there.
        let deadline = Instant::now() + Duration::from_secs(10);
        let member = 'found: loop {
            for (h, c) in &members {
                if !ops_on(c, &ns).await.is_empty() {
                    break 'found h.clone();
                }
            }
            if export.is_finished() {
                panic!("the export ended first: {:?}", export.await.unwrap());
            }
            assert!(Instant::now() < deadline, "the export's find never showed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        export.abort();
        let _ = export.await;
        ran_on.insert(member.clone());
        // Long enough for the `find` to have finished and opened its cursor, were it left
        // alone (its first batch takes about a second), and for the driver's own
        // `killCursors` of a cursor it built just before the cancel.
        tokio::time::sleep(Duration::from_secs(4)).await;
        for (h, c) in &members {
            let left: Vec<String> = ops_on(c, &ns).await.iter().map(describe).collect();
            assert!(
                left.is_empty(),
                "round {round}: find on {member}, left on {h}: {left:#?}"
            );
        }
    }
    eprintln!("the export's finds ran on {ran_on:?}");
    // `secondary`: never on the primary (the first member, priority 2 in the test set).
    let primary = writer
        .database("admin")
        .run_command(doc! {"hello": 1})
        .await
        .unwrap();
    let primary = primary.get_str("primary").unwrap().to_string();
    assert!(!ran_on.contains(&primary), "a find ran on the primary {primary}");
    s.close().await.unwrap();
    coll.drop().await.unwrap();
    writer.shutdown().immediate(true).await;
    for (_, c) in members {
        c.shutdown().immediate(true).await;
    }
}
