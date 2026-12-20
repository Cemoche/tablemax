//! File export of a document collection's query (MongoDB, plan
//! `2026-10-19-tablemax-mongodb-01-read.md`, Task 11): every document the query selects, or
//! the page the table view shows, as JSON (relaxed or canonical Extended JSON) or CSV, to
//! the file the user chose in the native save dialog. The reading and the text are the
//! driver's (`DocumentSession::export`, `driver::mongo::export`); this is the job around
//! them, on the model of the table export ([`super::export`]): [`check`] refuses before the
//! dialog, the job ([`super::jobs`]) writes a hidden part file ([`FileSink`]) that becomes
//! the chosen file only once every document was written, any error or cancel
//! (`transfer_cancel`, workspace close, app exit) abandons it (no file under the chosen
//! name, the part removed), and exactly one final event is sent, even after a panic.
//!
//! The job reads on the workspace's browse connection (a MongoDB client is a pool: the
//! export has its own connection from it while the grid goes on), not as one of the
//! collection's reads: `documents_cancel` of the tab does not stop it. Cancel drops the
//! read, which closes the server's cursor. Progress counts the documents written and the
//! bytes handed to the file.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

use serde::Deserialize;
use tokio::sync::mpsc;

use super::dialog::SaveKind;
use super::export::{
    CANCEL_POLL, FinalEvent, abandon, cancelled, failed, strict, write_unless_cancelled,
};
use super::file::{CHUNK_QUEUE, FileSink};
use super::jobs::{Job, JobKind, TOO_MANY_JOBS, Throttle, Transfers};
use super::{EventSink, MAX_JOBS_PER_WORKSPACE, TransferEvent, TransferStart};
use crate::driver::mongo::export::{DocExportFormat, ExportScope, ExportSummary, check_format};
use crate::driver::mongo::query::{DocumentQuery, collection_name};
use crate::driver::{DocumentSession, ObjectRef};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::manager::SessionManager;

/// An export of documents as the export dialog asks for it (`documents_export`). No path:
/// the file is chosen in the save dialog Rust opens. Unknown fields are refused.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocExportRequest {
    #[serde(deserialize_with = "strict::object")]
    pub object: ObjectRef,
    /// The query bar's query, as typed (checked like a page's).
    pub query: DocumentQuery,
    pub scope: ExportScope,
    pub format: DocExportFormat,
}

/// The note of a CSV export that left fields out.
fn other_fields_note(n: u64) -> String {
    if n == 1 {
        "1 document has fields that are not among the CSV columns: they are not in the file".into()
    } else {
        format!(
            "{n} documents have fields that are not among the CSV columns: they are not in the file"
        )
    }
}

/// The request alone: a collection name, a query that compiles, a format the writer
/// honours. Nothing is sent.
fn check_request(req: &DocExportRequest) -> AppResult<()> {
    collection_name(&req.object)?;
    check_format(&req.format)?;
    if let ExportScope::Page { limit: 0, .. } = req.scope {
        return Err(AppError::new(ErrorKind::Invalid, "the page is empty"));
    }
    req.query.compile().map(|_| ())
}

/// Refuses, before the save dialog opens, what the export would refuse: a connection
/// without documents, a full job list, a bad collection name, a query the page would
/// refuse, a CSV without columns or with one twice.
pub async fn check(
    mgr: &SessionManager,
    workspace_id: &str,
    req: &DocExportRequest,
) -> AppResult<()> {
    mgr.browse_any(workspace_id).await?.documents()?;
    if mgr.transfers().running(workspace_id) >= MAX_JOBS_PER_WORKSPACE {
        return Err(AppError::new(ErrorKind::Invalid, TOO_MANY_JOBS));
    }
    let req = req.clone();
    tokio::task::spawn_blocking(move || check_request(&req))
        .await
        .map_err(AppError::from)?
}

/// The name the save dialog proposes (the collection's) and the file kind.
pub fn suggested(req: &DocExportRequest) -> (String, SaveKind) {
    let kind = match req.format {
        DocExportFormat::Csv { .. } => SaveKind::Csv,
        _ => SaveKind::Json,
    };
    (req.object.name.clone(), kind)
}

/// Starts the export of `req` to `target` (chosen in the save dialog) on the workspace's
/// browse connection: see [`start_job`].
pub async fn start_export(
    mgr: &SessionManager,
    workspace_id: &str,
    req: DocExportRequest,
    target: PathBuf,
    sink: EventSink,
) -> AppResult<TransferStart> {
    let docs = mgr.browse_any(workspace_id).await?.documents()?.clone();
    start_job(&mgr.transfers(), workspace_id, docs, req, target, sink).await
}

/// Registers the job (`Invalid` past [`MAX_JOBS_PER_WORKSPACE`]), checks the request again
/// and creates the part file next to `target`; each of these errors leaves nothing behind.
/// The rest runs in the job's task, which reports on `sink`.
pub async fn start_job(
    transfers: &Transfers,
    workspace_id: &str,
    docs: Arc<dyn DocumentSession>,
    req: DocExportRequest,
    target: PathBuf,
    sink: EventSink,
) -> AppResult<TransferStart> {
    check_request(&req)?;
    let job = transfers.begin(workspace_id, JobKind::Export)?;
    let file = FileSink::create(target.clone(), &job).await?;
    let start = TransferStart {
        job_id: job.id.clone(),
        file_name: file_name(&target),
        path: target.to_string_lossy().into_owned(),
    };
    let rows = Arc::new(AtomicU64::new(0));
    let last = FinalEvent::new(job, sink.clone(), rows.clone());
    tokio::spawn(run_job(last, docs, req, file, sink, rows));
    Ok(start)
}

fn file_name(target: &Path) -> String {
    target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The job's task: the documents read and written, then the file committed or abandoned,
/// then the job unregistered, then its one final event.
async fn run_job(
    last: FinalEvent,
    docs: Arc<dyn DocumentSession>,
    req: DocExportRequest,
    file: FileSink,
    sink: EventSink,
    rows: Arc<AtomicU64>,
) {
    let job = last.job();
    let outcome = read_and_write(job, &*docs, &req, &file, &sink, &rows).await;
    let done = rows.load(SeqCst);
    let event = match outcome {
        Ok(summary) if !job.is_cancelled() => match file.commit().await {
            Ok(bytes) => TransferEvent::Finished {
                rows: summary.documents,
                bytes,
                notes: if summary.documents_with_other_fields > 0 {
                    vec![other_fields_note(summary.documents_with_other_fields)]
                } else {
                    Vec::new()
                },
                log: Vec::new(),
            },
            Err(e) => failed(done, e),
        },
        Err(e) if e.kind != ErrorKind::Cancelled && !job.is_cancelled() => {
            abandon(file).await;
            failed(done, e)
        }
        _ => {
            abandon(file).await;
            TransferEvent::Cancelled { rows: done }
        }
    };
    last.send(event);
}

/// Runs the driver's export and hands its chunks to the file, until both are done, either
/// fails, or the job is cancelled (then the export's future is dropped: its cursor closes).
async fn read_and_write(
    job: &Job,
    docs: &dyn DocumentSession,
    req: &DocExportRequest,
    file: &FileSink,
    sink: &EventSink,
    rows: &Arc<AtomicU64>,
) -> AppResult<ExportSummary> {
    if job.is_cancelled() {
        return Err(cancelled());
    }
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(CHUNK_QUEUE);
    let export = docs.export(
        &req.object,
        &req.query,
        req.scope,
        &req.format,
        tx,
        rows.clone(),
    );
    let write = async {
        let mut bytes = 0_u64;
        let mut throttle = Throttle::new();
        while let Some(chunk) = rx.recv().await {
            bytes += chunk.len() as u64;
            write_unless_cancelled(job, file, chunk, None).await?;
            if throttle.due() {
                sink(TransferEvent::Progress {
                    rows: rows.load(SeqCst),
                    bytes,
                    total_bytes: None,
                    step: None,
                });
            }
        }
        Ok::<_, AppError>(bytes)
    };
    let both = async { tokio::try_join!(export, write).map(|(summary, _)| summary) };
    let watch = async {
        while !job.is_cancelled() {
            tokio::time::sleep(CANCEL_POLL).await;
        }
    };
    tokio::select! {
        biased;
        _ = watch => Err(cancelled()),
        done = both => done,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(json: serde_json::Value) -> serde_json::Result<DocExportRequest> {
        serde_json::from_value(json)
    }

    #[test]
    fn requests_take_no_path_and_are_checked() {
        let ok = request(serde_json::json!({
            "object": {"schema": "db", "name": "orders"},
            "query": {"filter": "{a: 1}"},
            "scope": {"kind": "all"},
            "format": {"kind": "csv", "fields": ["_id", "a"]},
        }))
        .unwrap();
        assert!(check_request(&ok).is_ok());
        assert_eq!(suggested(&ok), ("orders".to_string(), SaveKind::Csv));
        for extra in [
            serde_json::json!({"object": {"name": "orders"}, "query": {}, "scope": {"kind": "all"},
                "format": {"kind": "jsonRelaxed"}, "path": "/tmp/x.json"}),
            serde_json::json!({"object": {"name": "orders", "path": "/tmp"}, "query": {},
                "scope": {"kind": "all"}, "format": {"kind": "jsonRelaxed"}}),
            serde_json::json!({"object": {"name": "orders"}, "query": {"target": "/tmp"},
                "scope": {"kind": "all"}, "format": {"kind": "jsonRelaxed"}}),
        ] {
            assert!(request(extra.clone()).is_err(), "{extra}");
        }
        let refused = |json: serde_json::Value| {
            let e = check_request(&request(json).unwrap()).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
            e.message
        };
        let base =
            |object: &str, filter: &str, scope: serde_json::Value, format: serde_json::Value| {
                serde_json::json!({"object": {"name": object}, "query": {"filter": filter},
                "scope": scope, "format": format})
            };
        let json = serde_json::json!({"kind": "jsonCanonical"});
        let all = serde_json::json!({"kind": "all"});
        assert!(refused(base("$cmd", "", all.clone(), json.clone())).contains("collection"));
        assert!(
            refused(base("c", "{$where: 'x'}", all.clone(), json.clone())).starts_with("filter: ")
        );
        assert!(
            refused(base(
                "c",
                "",
                all.clone(),
                serde_json::json!({"kind": "csv", "fields": []})
            ))
            .contains("field")
        );
        assert!(
            refused(base(
                "c",
                "",
                serde_json::json!({"kind": "page", "offset": 0, "limit": 0}),
                json.clone()
            ))
            .contains("empty")
        );
        let json_kind = request(base("c", "", all, json)).unwrap();
        assert_eq!(suggested(&json_kind).1, SaveKind::Json);
    }

    #[test]
    fn notes_say_how_many() {
        assert!(other_fields_note(1).starts_with("1 document has"));
        assert!(other_fields_note(3).starts_with("3 documents have"));
    }
}
