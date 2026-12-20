//! Tauri commands: thin async wrappers over [`SessionManager`]. Names and parameter
//! names are the frontend contract (Tauri exposes snake_case params as camelCase).

use std::path::PathBuf;
use std::sync::Arc;

use serde::Deserialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;

use crate::backup::{self, BackupPreview, BackupRequest, BackupState, BackupToolsState};
use crate::boards::{Board, BoardSaveOutcome, BoardSummary};
use crate::driver::accounts::{AccountDetail, AccountList, AccountRef};
use crate::driver::catalog::{Catalog, DbRoutine};
use crate::driver::ddl::{AlterOp, StructureOutcome, StructurePreview, TableAction};
use crate::driver::dml::{ApplyOutcome, RowChange, RowKey};
use crate::driver::graph::SchemaGraph;
use crate::driver::keyvalue::{DbKeyspace, KeyInfo, KeyScan, KeyScanPage};
use crate::driver::meta::TableInfo;
use crate::driver::mongo::bson_value::DocFormat;
use crate::driver::mongo::explain::ExplainResult;
use crate::driver::mongo::info::{CollectionInfo, DbStats};
use crate::driver::mongo::query::{DocumentPage, DocumentQuery};
use crate::driver::processes::{KillAction, KillOutcome, KillStatement, KillTarget, ProcessList};
use crate::driver::query::{Filter, FilterCombine, TablePage, WherePreview};
use crate::driver::{DbObject, ObjectRef, PageRequest, RowCount};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::history::HistoryEntry;
use crate::import::{ImportPreview, ImportResult};
use crate::manager::{ExecEvent, SessionManager, TabPlace, WorkspaceInfo};
use crate::mongo_queries::SavedMongoQuery;
use crate::saved_queries::SavedQuery;
use crate::settings::{self, Settings, UpdateCheck};
use crate::updates::{self, UpdateEvent, UpdateInfo, UpdateManager, UpdateStatus};
use crate::store::ConnectionConfig;
use crate::traffic::Throughput;
use crate::transfer::documents::{self, DocExportRequest};
use crate::transfer::csv_in::{CsvPreview, CsvReadOptions};
use crate::transfer::export::{self, ExportRequest};
use crate::transfer::import;
use crate::transfer::{EventSink, TransferEvent, TransferStart, dialog};
use crate::value::CellValue;

#[tauri::command]
pub async fn connections_list(
    state: State<'_, SessionManager>,
) -> AppResult<Vec<ConnectionConfig>> {
    state.list_connections().await
}

/// The one-time notice of the start-up repair of saved connections holding a password (#483).
#[tauri::command]
pub async fn connections_repair_notice(
    state: State<'_, SessionManager>,
) -> AppResult<crate::store::RepairNotice> {
    state.repair_notice().await
}

/// The notice of a data folder that could not be written at start (#593): `None` when it is
/// writable; the same answer every time it is asked.
#[tauri::command]
pub fn data_folder_notice(state: State<'_, SessionManager>) -> Option<crate::store::DataFolderNotice> {
    state.data_folder_notice()
}

#[tauri::command]
pub async fn connection_save(
    state: State<'_, SessionManager>,
    config: ConnectionConfig,
    password: Option<String>,
    ssh_secret: Option<String>,
) -> AppResult<ConnectionConfig> {
    state.save_connection(config, password, ssh_secret).await
}

/// The experimental features switched on for this run (`TABLEMAX_EXPERIMENTAL`).
#[tauri::command]
pub fn app_flags() -> crate::flags::AppFlags {
    crate::flags::app_flags()
}

#[tauri::command]
pub async fn connection_delete(state: State<'_, SessionManager>, id: String) -> AppResult<()> {
    state.delete_connection(&id).await
}

#[tauri::command]
pub async fn connection_test(
    state: State<'_, SessionManager>,
    config: ConnectionConfig,
    password: Option<String>,
    ssh_secret: Option<String>,
    accept_fingerprint: Option<String>,
) -> AppResult<String> {
    state
        .test_connection(&config, password, ssh_secret, accept_fingerprint)
        .await
}

/// Opens a workspace for the calling window, which then owns it: the window is the one
/// Tauri resolved the call from, never a label sent by a page. `OpenInOtherWindow` when
/// another window holds the connection (nothing is read or connected then).
#[tauri::command]
pub async fn workspace_open(
    window: tauri::Window,
    state: State<'_, SessionManager>,
    connection_id: String,
    password: Option<String>,
    ssh_secret: Option<String>,
    accept_fingerprint: Option<String>,
) -> AppResult<WorkspaceInfo> {
    state
        .open_workspace_for(
            window.label(),
            &connection_id,
            password,
            ssh_secret,
            accept_fingerprint,
        )
        .await
}

/// Cancels the calling window's opens of `connection_id` in flight (Cancel of a Connect,
/// #608): each ends with `Cancelled` and leaves nothing open. Never another window's.
#[tauri::command]
pub async fn workspace_open_cancel(
    window: tauri::Window,
    state: State<'_, SessionManager>,
    connection_id: String,
) -> AppResult<()> {
    state.cancel_open(window.label(), &connection_id);
    Ok(())
}

/// Concrete host aliases of `~/.ssh/config` (suggestions for the SSH host field).
#[tauri::command]
pub async fn ssh_hosts_list(state: State<'_, SessionManager>) -> AppResult<Vec<String>> {
    state.ssh_hosts().await
}

/// What a file is picked for; decides the dialog's filters and starting folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FilePurpose {
    CaCert,
    ClientCert,
    ClientKey,
    SshKey,
    TableplusExport,
    /// A SQLite database to open (the welcome pane's Open SQLite file…, #117).
    Sqlite,
}

/// A dialog filter: its name and the extensions it shows (`"*"`: any file).
type PickerFilter = (&'static str, &'static [&'static str]);

/// Dialog filters (none = any file; the first one is the default) and whether the
/// dialog starts in `~/.ssh`.
fn picker_spec(purpose: FilePurpose) -> (&'static [PickerFilter], bool) {
    const CERTS: &[PickerFilter] = &[("Certificates", &["pem", "crt", "cer"])];
    match purpose {
        FilePurpose::CaCert | FilePurpose::ClientCert => (CERTS, false),
        FilePurpose::ClientKey => (&[("Private keys", &["pem", "key"])], false),
        FilePurpose::SshKey => (&[], true),
        FilePurpose::TableplusExport => (&[("TablePlus export", &["tableplusconnection"])], false),
        // "*" is "*" for the XDG portal and "*.*" for GTK and Windows (rfd): under GTK a
        // file without an extension is reached by typing its path.
        FilePurpose::Sqlite => (
            &[
                ("SQLite databases", &["sqlite", "sqlite3", "db", "db3"]),
                ("All files", &["*"]),
            ],
            false,
        ),
    }
}

/// Opens the native file picker (from Rust: the webview has no dialog/fs permission)
/// and returns the chosen path, or `None` when cancelled.
#[tauri::command]
pub async fn file_pick(app: AppHandle, purpose: FilePurpose) -> AppResult<Option<String>> {
    pick_file(&app, purpose).await
}

/// Reads a TablePlus export with `password` (`None` when the picker is cancelled). The
/// file comes from the native picker, or with `reuse_pick` (a retry after a wrong
/// password) from the last pick, remembered server-side. Secrets stay in the backend
/// until `import_tableplus_commit`.
#[tauri::command]
pub async fn import_tableplus_preview(
    app: AppHandle,
    state: State<'_, SessionManager>,
    password: String,
    reuse_pick: bool,
) -> AppResult<Option<ImportPreview>> {
    let pick = || async {
        let path = pick_file(&app, FilePurpose::TableplusExport).await?;
        Ok(path.map(PathBuf::from))
    };
    state
        .import_tableplus_preview_picked(password, reuse_pick, pick)
        .await
}

/// Closes the import dialog: drops the previewed import that will not be committed (its
/// secrets with it, none when `import_id` is null) and forgets the remembered export file.
#[tauri::command]
pub async fn import_tableplus_discard(
    state: State<'_, SessionManager>,
    import_id: Option<String>,
) -> AppResult<()> {
    state.import_tableplus_discard(import_id.as_deref());
    Ok(())
}

/// Saves the previewed entries at `indexes` (positions in the preview's `items`).
#[tauri::command]
pub async fn import_tableplus_commit(
    state: State<'_, SessionManager>,
    import_id: String,
    indexes: Vec<usize>,
) -> AppResult<ImportResult> {
    state.import_tableplus_commit(&import_id, &indexes).await
}

/// The native file picker, run off the async threads; `None` when cancelled.
async fn pick_file(app: &AppHandle, purpose: FilePurpose) -> AppResult<Option<String>> {
    let (filters, in_ssh_dir) = picker_spec(purpose);
    let mut dialog = app.dialog().file();
    for (name, extensions) in filters {
        dialog = dialog.add_filter(*name, extensions);
    }
    if in_ssh_dir && let Ok(home) = app.path().home_dir() {
        let ssh = home.join(".ssh");
        if ssh.is_dir() {
            dialog = dialog.set_directory(ssh);
        }
    }
    let picked = tokio::task::spawn_blocking(move || dialog.blocking_pick_file())
        .await
        .map_err(AppError::from)?;
    picked
        .map(|p| {
            p.into_path()
                .map(|p| p.to_string_lossy().into_owned())
                .map_err(|e| AppError::new(ErrorKind::Io, format!("unusable file path: {e}")))
        })
        .transpose()
}

#[tauri::command]
pub async fn workspace_close(
    state: State<'_, SessionManager>,
    workspace_id: String,
) -> AppResult<()> {
    state.close_workspace(&workspace_id).await
}

/// Reconnect (#123): closes the workspace's connections (SQL sessions, browse connection,
/// SSH tunnel) and opens new ones with the same parameters, under the same workspace id.
#[tauri::command]
pub async fn workspace_reconnect(
    state: State<'_, SessionManager>,
    workspace_id: String,
) -> AppResult<WorkspaceInfo> {
    state.reconnect_workspace(&workspace_id).await
}

/// Bytes per second moved by the workspace's network connections (#112), polled by the
/// status pill; `null` when not counted (SQLite, MongoDB) or not known yet. Counts only.
#[tauri::command]
pub async fn workspace_throughput(
    state: State<'_, SessionManager>,
    workspace_id: String,
) -> AppResult<Option<Throughput>> {
    state.workspace_throughput(&workspace_id)
}

#[tauri::command]
pub async fn schemas_list(
    state: State<'_, SessionManager>,
    workspace_id: String,
) -> AppResult<Vec<String>> {
    state
        .on_browse_any(
            &workspace_id,
            |b| async move { b.base().list_schemas().await },
        )
        .await
}

#[tauri::command]
pub async fn objects_list(
    state: State<'_, SessionManager>,
    workspace_id: String,
    schema: Option<String>,
) -> AppResult<Vec<DbObject>> {
    let schema = schema.as_deref();
    state
        .on_browse_any(&workspace_id, |b| async move {
            b.base().list_objects(schema).await
        })
        .await
}

/// With a `page_id`, `table_page_cancel` can stop the page (#946).
#[tauri::command]
pub async fn table_page(
    state: State<'_, SessionManager>,
    workspace_id: String,
    request: PageRequest,
    page_id: Option<String>,
) -> AppResult<TablePage> {
    state
        .table_page_with_id(&workspace_id, &request, page_id.as_deref())
        .await
}

/// Stops the page started with `page_id` (`table_page`): it fails with `Cancelled`. The
/// browse connection is kept when the server confirms, rebuilt by the next call when not.
/// `Ok` when no such page runs.
#[tauri::command]
pub async fn table_page_cancel(
    state: State<'_, SessionManager>,
    workspace_id: String,
    page_id: String,
) -> AppResult<()> {
    state.table_page_cancel(&workspace_id, &page_id).await
}

/// `filters` may be omitted (no filter), `combine` too (AND). The exact count threshold
/// comes from the user's settings (`exact_count_threshold`), read at each call. With a
/// `count_id`, `table_count_cancel` can stop the count.
#[tauri::command]
pub async fn table_count(
    app: AppHandle,
    state: State<'_, SessionManager>,
    workspace_id: String,
    object: ObjectRef,
    filters: Option<Vec<Filter>>,
    combine: Option<FilterCombine>,
    count_id: Option<String>,
) -> AppResult<RowCount> {
    let path = settings_path(&app)?;
    let settings = tokio::task::spawn_blocking(move || settings::load(&path))
        .await
        .map_err(AppError::from)?;
    state
        .table_count_with_id(
            &workspace_id,
            &object,
            &filters.unwrap_or_default(),
            combine.unwrap_or_default(),
            settings.exact_count_threshold,
            count_id.as_deref(),
        )
        .await
}

/// Stops the count started with `count_id` (`table_count`): it fails with `Cancelled`, the
/// browse connection stays usable. `Ok` when no such count runs.
#[tauri::command]
pub async fn table_count_cancel(
    state: State<'_, SessionManager>,
    workspace_id: String,
    count_id: String,
) -> AppResult<()> {
    state.table_count_cancel(&workspace_id, &count_id).await
}

/// The WHERE clause the grid's filters give, with placeholders (`sql`) and, for display
/// only, with the values written as literals (`display`): the filter bar's read-only SQL
/// preview. Nothing of it is executed. `combine` may be omitted (AND).
#[tauri::command]
pub async fn filters_preview_sql(
    state: State<'_, SessionManager>,
    workspace_id: String,
    object: ObjectRef,
    filters: Vec<Filter>,
    combine: Option<FilterCombine>,
) -> AppResult<WherePreview> {
    state
        .filters_preview_sql(
            &workspace_id,
            &object,
            &filters,
            combine.unwrap_or_default(),
        )
        .await
}

/// The query bar's filter with "the field at `path` equals `value`" added (`value` in
/// Extended JSON): "Filter by this value" of a document collection. Nothing is run.
/// Parsed off the async runtime: a value can be a large part of a document.
#[tauri::command]
pub async fn documents_filter_with(
    filter: String,
    path: Vec<String>,
    value: String,
) -> AppResult<String> {
    tokio::task::spawn_blocking(move || {
        crate::driver::mongo::input::filter_with(&filter, &path, &value)
    })
    .await
    .map_err(AppError::from)?
}

/// One page of a collection or view of documents: `limit` documents from `offset` of what
/// `query` (the query bar, parsed as data) selects; `known_columns` are the columns the
/// table view already shows. Reads only; stopped by `documents_cancel`.
#[tauri::command]
pub async fn documents_page(
    state: State<'_, SessionManager>,
    workspace_id: String,
    object: ObjectRef,
    query: DocumentQuery,
    offset: u64,
    limit: u32,
    known_columns: Vec<String>,
) -> AppResult<DocumentPage> {
    state
        .documents_page(
            &workspace_id,
            &object,
            &query,
            offset,
            limit,
            &known_columns,
        )
        .await
}

/// How many documents `query` selects: the collection's estimate without a filter, counted
/// up to the exact count threshold of the settings (read at each call) with one.
#[tauri::command]
pub async fn documents_count(
    app: AppHandle,
    state: State<'_, SessionManager>,
    workspace_id: String,
    object: ObjectRef,
    query: DocumentQuery,
) -> AppResult<RowCount> {
    let path = settings_path(&app)?;
    let settings = tokio::task::spawn_blocking(move || settings::load(&path))
        .await
        .map_err(AppError::from)?;
    state
        .documents_count(
            &workspace_id,
            &object,
            &query,
            settings.exact_count_threshold,
        )
        .await
}

/// Top-level field names of a sample of the collection, `_id` first.
#[tauri::command]
pub async fn documents_fields(
    state: State<'_, SessionManager>,
    workspace_id: String,
    object: ObjectRef,
) -> AppResult<Vec<String>> {
    state.documents_fields(&workspace_id, &object).await
}

/// The logical databases of a key-value workspace (`db0`…) and their key counts.
#[tauri::command]
pub async fn keyspace_list(
    state: State<'_, SessionManager>,
    workspace_id: String,
) -> AppResult<Vec<DbKeyspace>> {
    state.keyspace_list(&workspace_id).await
}

/// One bounded `SCAN` step of `schema` (`db<n>`): go on with the page's cursor until
/// `"0"`. Never `KEYS`.
#[tauri::command]
pub async fn keys_scan(
    state: State<'_, SessionManager>,
    workspace_id: String,
    schema: String,
    scan: KeyScan,
) -> AppResult<KeyScanPage> {
    state.keys_scan(&workspace_id, &schema, &scan).await
}

/// Type, TTL, size, encoding and memory of a key (`object.name`: the escaped key).
#[tauri::command]
pub async fn key_info(
    state: State<'_, SessionManager>,
    workspace_id: String,
    object: ObjectRef,
) -> AppResult<KeyInfo> {
    state.key_info(&workspace_id, &object).await
}

/// Deletes one key (`UNLINK`) under safe mode; `false` when it did not exist.
#[tauri::command]
pub async fn key_delete(
    state: State<'_, SessionManager>,
    workspace_id: String,
    object: ObjectRef,
    confirmed: bool,
) -> AppResult<bool> {
    state.key_delete(&workspace_id, &object, confirmed).await
}

/// The whole document whose `_id` is `id` (canonical Extended JSON, as a page's `ids`
/// gives it), written in `format`.
#[tauri::command]
pub async fn document_get(
    state: State<'_, SessionManager>,
    workspace_id: String,
    object: ObjectRef,
    id: String,
    format: DocFormat,
) -> AppResult<String> {
    state
        .document_get(&workspace_id, &object, &id, format)
        .await
}

/// The structure of a collection or view: indexes with their size and usage, validation
/// rules, options or view definition, statistics. Reads only; a part the account may not
/// read is listed in `unavailable`. Stopped by `documents_cancel` of `object`.
#[tauri::command]
pub async fn collection_info(
    state: State<'_, SessionManager>,
    workspace_id: String,
    object: ObjectRef,
) -> AppResult<CollectionInfo> {
    state.collection_info(&workspace_id, &object).await
}

/// The statistics of a database; `null` when the account may not read them. Stopped by
/// `documents_cancel` of `{schema: database, name: ""}`.
#[tauri::command]
pub async fn database_stats(
    state: State<'_, SessionManager>,
    workspace_id: String,
    database: String,
) -> AppResult<Option<DbStats>> {
    state.database_stats(&workspace_id, &database).await
}

/// How the server runs the page `documents_page(object, query, offset, limit)` reads: the
/// `explain` (executionStats) of that same `find`, summarised (index used or full scan,
/// in-memory sort, documents examined and returned) with its plan and its reply. Reads
/// only; stopped by `documents_cancel` of `object`.
#[tauri::command]
pub async fn documents_explain(
    state: State<'_, SessionManager>,
    workspace_id: String,
    object: ObjectRef,
    query: DocumentQuery,
    offset: u64,
    limit: u32,
) -> AppResult<ExplainResult> {
    state
        .documents_explain(&workspace_id, &object, &query, offset, limit)
        .await
}

/// Exports the documents of a query (all, or the page shown) as JSON or CSV to a file
/// chosen in the native save dialog, which this command opens (no path ever comes from the
/// webview). Refused before the dialog when the export would refuse it
/// (`transfer::documents::check`); `None` when the dialog is cancelled. Otherwise the job
/// has started: its events arrive on `on_event`, and `transfer_cancel(jobId)` stops it.
#[tauri::command]
pub async fn documents_export(
    app: AppHandle,
    state: State<'_, SessionManager>,
    workspace_id: String,
    request: DocExportRequest,
    on_event: Channel<TransferEvent>,
) -> AppResult<Option<TransferStart>> {
    documents::check(&state, &workspace_id, &request).await?;
    let (stem, kind) = documents::suggested(&request);
    let Some(target) = dialog::pick_save(&app, &stem, kind).await? else {
        return Ok(None);
    };
    let sink: EventSink = Arc::new(move |event| {
        // A closed webview just drops the event; the job still ends and cleans up.
        let _ = on_event.send(event);
    });
    documents::start_export(&state, &workspace_id, request, target, sink)
        .await
        .map(Some)
}

/// Cancels the document reads in flight on `object` (they reject with `cancelled`); a
/// no-op when there is none. An error when a read still runs after 5 s.
#[tauri::command]
pub async fn documents_cancel(
    state: State<'_, SessionManager>,
    workspace_id: String,
    object: ObjectRef,
) -> AppResult<()> {
    state.documents_cancel(&workspace_id, &object).await
}

/// The recent and favorite queries of `collection` in `database`, most recently used
/// first. `workspace_id` must be open on `connection_id` (else `Invalid`): a workspace
/// reaches the queries of its own connection only.
#[tauri::command]
pub async fn mongo_queries_list(
    state: State<'_, SessionManager>,
    workspace_id: String,
    connection_id: String,
    database: String,
    collection: String,
) -> AppResult<Vec<SavedMongoQuery>> {
    state
        .mongo_queries_list(&workspace_id, &connection_id, &database, &collection)
        .await
}

/// Names saved query `id` as a favorite (saved or renamed), or makes it a recent query
/// again with no name. Same workspace rule as `mongo_queries_list`.
#[tauri::command]
pub async fn mongo_query_favorite(
    state: State<'_, SessionManager>,
    workspace_id: String,
    connection_id: String,
    id: i64,
    name: Option<String>,
) -> AppResult<()> {
    state
        .mongo_query_favorite(&workspace_id, &connection_id, id, name)
        .await
}

/// Deletes the recent queries of `collection` in `database`; favorites stay. Same
/// workspace rule as `mongo_queries_list`.
#[tauri::command]
pub async fn mongo_queries_clear(
    state: State<'_, SessionManager>,
    workspace_id: String,
    connection_id: String,
    database: String,
    collection: String,
) -> AppResult<()> {
    state
        .mongo_queries_clear(&workspace_id, &connection_id, &database, &collection)
        .await
}

/// Cached per workspace; `refresh` re-reads it from the database.
#[tauri::command]
pub async fn table_info(
    state: State<'_, SessionManager>,
    workspace_id: String,
    object: ObjectRef,
    refresh: bool,
) -> AppResult<TableInfo> {
    if refresh {
        state.invalidate_table_info(&workspace_id, &object);
    }
    Ok(TableInfo::clone(
        &*state.table_info(&workspace_id, &object).await?,
    ))
}

#[tauri::command]
pub async fn table_ddl(
    state: State<'_, SessionManager>,
    workspace_id: String,
    object: ObjectRef,
) -> AppResult<String> {
    let object = &object;
    state
        .on_browse(&workspace_id, |b| async move { b.table_ddl(object).await })
        .await
}

/// One SQL text per change, values as escaped literals: for display, never executed.
/// `Invalid` "change <index>: …" (0-based) for the first change that cannot be built.
/// `tab`: where the table tab was opened (`WorkspaceInfo.database` and `.target` then);
/// `Invalid` (`manager::TAB_ON_OTHER_DATABASE`) when the workspace switched to another
/// database since, (`manager::TAB_ON_OTHER_TARGET`) when it reaches another server now (#768).
#[tauri::command]
pub async fn changes_preview(
    state: State<'_, SessionManager>,
    workspace_id: String,
    tab: TabPlace,
    object: ObjectRef,
    changes: Vec<RowChange>,
) -> AppResult<Vec<String>> {
    state
        .changes_preview_on(&workspace_id, &tab, &object, &changes)
        .await
}

/// All changes in one transaction on the browse connection (all or nothing). Without
/// `confirmed`, refused with `ConfirmationRequired` on a connection whose safe mode wants
/// writes confirmed (nothing built or run); `Invalid` while another commit of the
/// workspace runs. `tab`: where the table tab was opened; `Invalid`
/// (`manager::TAB_ON_OTHER_DATABASE`, nothing built or run) when the workspace switched to
/// another database since, where the connection switches database (#725), and
/// (`manager::TAB_ON_OTHER_TARGET`) when it reaches another server now (#768). `identity`:
/// the `TableInfo.identity` the tab read when its changes began; `Invalid`
/// (`dml::TABLE_REPLACED`, nothing written) when the table is no longer that one (#791), and
/// (`dml::SERVER_CHANGED`) when the connection reaches another server, or another SQLite
/// file, than the one it was read on (the server identity it carries, #790).
#[tauri::command]
pub async fn changes_apply(
    state: State<'_, SessionManager>,
    workspace_id: String,
    tab: TabPlace,
    object: ObjectRef,
    changes: Vec<RowChange>,
    confirmed: bool,
    identity: Option<String>,
) -> AppResult<ApplyOutcome> {
    state
        .changes_apply_on(
            &workspace_id,
            &tab,
            &object,
            &changes,
            confirmed,
            identity.as_deref(),
        )
        .await
}

/// Cancels the workspace's commit in flight (no-op when none): rolled back, `Cancelled`.
#[tauri::command]
pub async fn changes_cancel(
    state: State<'_, SessionManager>,
    workspace_id: String,
) -> AppResult<()> {
    state.changes_cancel(&workspace_id).await
}

/// The exact SQL a structure commit of `ops` would run on the table as it is now, planned
/// by the backend; never executed. `Invalid` "change <index>: …" (0-based) for the first
/// change that does not apply. `tab`: as for `changes_preview`.
#[tauri::command]
pub async fn structure_preview(
    state: State<'_, SessionManager>,
    workspace_id: String,
    tab: TabPlace,
    object: ObjectRef,
    ops: Vec<AlterOp>,
) -> AppResult<StructurePreview> {
    state
        .structure_preview_on(&workspace_id, &tab, &object, &ops)
        .await
}

/// Plans `ops` again on the table as it is now and runs them on the browse connection.
/// Without `confirmed`, refused with `ConfirmationRequired` on a connection whose safe mode
/// wants writes confirmed (nothing read or run). `approved`: the preview the user was shown
/// (`structure_preview`, sent back whole: statements, notes, transactional); when the
/// preview planned now differs in any field, `Invalid` (`manager::STRUCTURE_CHANGED`) and
/// nothing runs. Required, confirmed or not (`Invalid` `manager::STRUCTURE_APPROVAL_MISSING`
/// before anything is read, #560). `Invalid` while another commit of the
/// workspace runs, while it reconnects or switches database; cancelled by `changes_cancel`.
/// `tab`: as for `changes_apply` (nothing read or run for another database or server).
#[tauri::command]
pub async fn structure_apply(
    state: State<'_, SessionManager>,
    workspace_id: String,
    tab: TabPlace,
    object: ObjectRef,
    ops: Vec<AlterOp>,
    confirmed: bool,
    approved: Option<StructurePreview>,
) -> AppResult<StructureOutcome> {
    state
        .structure_apply_on(
            &workspace_id,
            &tab,
            &object,
            &ops,
            confirmed,
            approved.as_ref(),
        )
        .await
}

/// The exact SQL that truncating or dropping the table would run now, planned by the
/// backend from the table's name as the database reports it; never executed. `Invalid` for
/// a view, a system table or an option the engine does not have.
#[tauri::command]
pub async fn table_action_preview(
    state: State<'_, SessionManager>,
    workspace_id: String,
    tab: TabPlace,
    object: ObjectRef,
    action: TableAction,
) -> AppResult<StructurePreview> {
    state
        .table_action_preview_on(&workspace_id, &tab, &object, &action)
        .await
}

/// Truncates or drops the table on the browse connection. `approved`: the preview the
/// dialog showed (`table_action_preview`, sent back whole), required: when the preview
/// planned now differs in any field, `Invalid` (`manager::STRUCTURE_CHANGED`) and nothing
/// runs. Without `confirmed`, refused with `ConfirmationRequired` on a connection whose safe
/// mode wants writes confirmed (nothing read or run). `Invalid` while another commit of the
/// workspace runs or while it reconnects; cancelled by `changes_cancel`. `tab`: where the
/// table tab (or the sidebar, when the dialog opened) was; nothing is read or run when the
/// workspace is on another database or reaches another target (#725, #768), preview and
/// apply alike. `identity`: the `TableInfo.identity` the tab read, required (`Invalid`
/// `manager::TABLE_NOT_IDENTIFIED`); `Invalid` (`dml::TABLE_REPLACED`, or
/// `dml::DATABASE_STRUCTURE_CHANGED` on SQLite) when the table is no longer that one, dropped
/// and created again included, and (`dml::SERVER_CHANGED`) when the connection reaches another
/// server than the one it was read on (#791, #790), as for `changes_apply`; checked before the
/// safe mode question and again against the table the plan is made from.
// The wire arguments are flat, like `changes_apply`'s.
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn table_action_apply(
    state: State<'_, SessionManager>,
    workspace_id: String,
    tab: TabPlace,
    object: ObjectRef,
    action: TableAction,
    confirmed: bool,
    identity: Option<String>,
    approved: Option<StructurePreview>,
) -> AppResult<StructureOutcome> {
    state
        .table_action_apply_on(
            &workspace_id,
            &tab,
            &object,
            &action,
            confirmed,
            identity.as_deref(),
            approved.as_ref(),
        )
        .await
}

/// The whole value of a cell (text/JSON never cut), found by its row key.
#[tauri::command]
pub async fn cell_value(
    state: State<'_, SessionManager>,
    workspace_id: String,
    object: ObjectRef,
    key: RowKey,
    column: String,
) -> AppResult<CellValue> {
    state
        .cell_value(&workspace_id, &object, &key, &column)
        .await
}

#[tauri::command]
pub async fn sql_session_open(
    state: State<'_, SessionManager>,
    workspace_id: String,
    database: Option<String>,
) -> AppResult<String> {
    // `database` (PostgreSQL): the query tab's own database, see `open_sql_session_on`.
    state
        .open_sql_session_on(&workspace_id, database.as_deref())
        .await
}

#[tauri::command]
pub async fn sql_session_close(
    state: State<'_, SessionManager>,
    session_id: String,
) -> AppResult<()> {
    state.close_sql_session(&session_id).await
}

/// Streams [`ExecEvent`]s on `on_event`; resolves once `BatchFinished` was sent.
/// Rejects with `ConfirmationRequired` (no event, nothing run) when the connection's
/// safe mode wants the batch confirmed and `confirmed` is false.
#[tauri::command]
pub async fn sql_execute(
    state: State<'_, SessionManager>,
    session_id: String,
    statements: Vec<String>,
    confirmed: bool,
    on_event: Channel<ExecEvent>,
) -> AppResult<()> {
    // `confirmed`: the user confirmed this batch in the safe mode dialog. Which
    // statements need it is decided by the backend from the stored connection.
    state
        .execute_batch(&session_id, statements, confirmed, move |event| {
            // A closed webview just drops the event; the batch still runs to completion.
            let _ = on_event.send(event);
        })
        .await
}

#[tauri::command]
pub async fn sql_cancel(state: State<'_, SessionManager>, session_id: String) -> AppResult<()> {
    state.cancel(&session_id).await
}

/// Cancels a file transfer (export or import): re-sends its driver cancel until it ends,
/// for at most `CANCEL_TIMEOUT`. An unknown or finished job is a no-op. The job reports
/// `cancelled` on its own event channel.
#[tauri::command]
pub async fn transfer_cancel(state: State<'_, SessionManager>, job_id: String) -> AppResult<()> {
    state.transfers().cancel(&job_id).await
}

/// The "Backup tools" settings: the folders the user added and every dump tool a new scan
/// finds (backup plan Task 6).
#[tauri::command]
pub async fn backup_tools(backup: State<'_, BackupState>) -> AppResult<BackupToolsState> {
    backup.tools_state().await
}

/// Opens the native folder dialog (from Rust: no path comes from the webview) over the
/// calling window; the folder picked is added when it holds a dump tool (`Invalid`
/// otherwise), then everything is scanned again. `None` when the dialog is cancelled.
#[tauri::command]
pub async fn backup_tools_add_folder(
    window: tauri::Window,
    backup: State<'_, BackupState>,
) -> AppResult<Option<BackupToolsState>> {
    // Before the dialog: without the run folder no tool can be probed.
    backup.run_dir()?;
    let Some(dir) = dialog::pick_folder(&window).await? else {
        return Ok(None);
    };
    backup.add_folder(dir).await.map(Some)
}

/// Removes the added folder at `index` (`NotFound` when there is none), then scans again.
#[tauri::command]
pub async fn backup_tools_remove_folder(
    backup: State<'_, BackupState>,
    index: usize,
) -> AppResult<BackupToolsState> {
    backup.remove_folder(index).await
}

/// What a backup of `workspace_id` would do (`backup::preview`): the tool picked, the
/// warnings, the command line (placeholders, no secret, the session's pinned TLS mode) and
/// the proposed file name. Reads no keyring and starts nothing.
#[tauri::command]
pub async fn backup_preview(
    state: State<'_, SessionManager>,
    backup: State<'_, BackupState>,
    workspace_id: String,
    request: BackupRequest,
) -> AppResult<BackupPreview> {
    backup::preview::preview(&state, &backup, &workspace_id, &request).await
}

/// Backs up a database to a file chosen in the native save dialog, which this command
/// opens (backup plan Task 7). In order: safe mode (`backup_guard`: an unconfirmed backup
/// of a protected connection is `ConfirmationRequired` before the dialog, any keyring read
/// or process), the request and its tool (`backup_preview`: refusals, and `NotFound` naming
/// the missing tool), the dialog (`None` when cancelled), then the job
/// (`backup::job::start`), whose events arrive on `on_event`.
#[tauri::command]
pub async fn backup_start(
    window: tauri::Window,
    state: State<'_, SessionManager>,
    backup: State<'_, BackupState>,
    workspace_id: String,
    request: BackupRequest,
    confirmed: bool,
    on_event: Channel<TransferEvent>,
) -> AppResult<Option<TransferStart>> {
    state.backup_guard(&workspace_id, confirmed).await?;
    let preview = backup::preview::preview(&state, &backup, &workspace_id, &request).await?;
    if let Some(missing) = &preview.missing {
        return Err(backup::job::missing_error(missing));
    }
    // The job runs exactly this tool, or refuses.
    let shown_tool = preview.tool.as_ref().map(|t| t.id.clone()).unwrap_or_default();
    let kind = backup::preview::save_kind(&request);
    let suffix = format!(".{}", kind.extension());
    let stem = preview.file_name.strip_suffix(&suffix).unwrap_or(&preview.file_name);
    let Some(target) = dialog::pick_save_over(&window, stem, kind).await? else {
        return Ok(None);
    };
    let sink: EventSink = Arc::new(move |event| {
        // A closed webview just drops the event; the job still ends and cleans up.
        let _ = on_event.send(event);
    });
    backup::job::start(&state, &backup, &workspace_id, request, &shown_tool, target, sink)
        .await
        .map(Some)
}

/// Exports rows to a file chosen in the native save dialog, which this command opens (no
/// path ever comes from the webview). The request is refused before the dialog when the
/// export would refuse it (`transfer::export::check`); `None` when the dialog is
/// cancelled. Otherwise the job has started: its events arrive on `on_event`, and
/// `transfer_cancel(jobId)` stops it. `confirmed`: for the export of a SQL result (a table
/// export is a read and never needs one).
#[tauri::command]
pub async fn export_start(
    app: AppHandle,
    state: State<'_, SessionManager>,
    workspace_id: String,
    request: ExportRequest,
    confirmed: bool,
    on_event: Channel<TransferEvent>,
) -> AppResult<Option<TransferStart>> {
    // The database the export is asked on: a switch while the dialog is open (#542) does
    // not change what is exported.
    let database = state.workspace_database(&workspace_id)?;
    export::check(&state, &workspace_id, &request, confirmed).await?;
    let (stem, kind) = export::suggested(&request);
    let Some(target) = dialog::pick_save(&app, &stem, kind).await? else {
        return Ok(None);
    };
    let sink: EventSink = Arc::new(move |event| {
        // A closed webview just drops the event; the job still ends and cleans up.
        let _ = on_event.send(event);
    });
    export::start_export(&state, &workspace_id, request, database, confirmed, target, sink)
        .await
        .map(Some)
}

/// Opens the native open dialog (from Rust: no path ever comes from the webview) for a CSV
/// file to import into a table of `workspace_id`, and previews it with the detected
/// options. The path stays in the backend behind `importId`, usable by this workspace's
/// window only, for `transfer::jobs::PICK_TTL`. Refused before the dialog when the
/// connection cannot import; `None` when the dialog is cancelled.
#[tauri::command]
pub async fn import_csv_pick(
    app: AppHandle,
    state: State<'_, SessionManager>,
    workspace_id: String,
) -> AppResult<Option<import::CsvPick>> {
    let dialect = import::check_workspace(&state, &workspace_id).await?;
    // The database the file is picked on: the preview, the confirmation and the import
    // are refused once the workspace is on another one.
    let database = state.workspace_database_name(&workspace_id)?;
    let Some(path) = dialog::pick_open(&app).await? else {
        return Ok(None);
    };
    import::pick_preview(&state.transfers(), &workspace_id, dialect, database, path)
        .await
        .map(Some)
}

/// The preview of the picked file read with `options`. `NotFound` when the pick expired.
#[tauri::command]
pub async fn import_csv_preview(
    state: State<'_, SessionManager>,
    workspace_id: String,
    import_id: String,
    options: CsvReadOptions,
) -> AppResult<CsvPreview> {
    let dialect = import::check_workspace(&state, &workspace_id).await?;
    import::preview_again(&state.transfers(), &workspace_id, dialect, &import_id, options).await
}

/// The SQL the import's confirmation shows: its first `INSERT` (the file's first record),
/// then a comment for the other rows. For display only.
#[tauri::command]
pub async fn import_csv_sql_preview(
    state: State<'_, SessionManager>,
    workspace_id: String,
    import_id: String,
    request: import::ImportRequest,
) -> AppResult<Vec<String>> {
    import::sql_preview(&state, &workspace_id, &import_id, &request).await
}

/// Imports the picked file into a table, in one transaction on the job's own connection.
/// Refused before anything when the request is invalid, and with `ConfirmationRequired`
/// (`"0"`) on a connection whose safe mode confirms writes unless `confirmed`. Otherwise the
/// job has started: its events arrive on `on_event`, and `transfer_cancel(jobId)` stops it
/// (nothing written).
#[tauri::command]
pub async fn import_csv_start(
    state: State<'_, SessionManager>,
    workspace_id: String,
    import_id: String,
    request: import::ImportRequest,
    confirmed: bool,
    on_event: Channel<TransferEvent>,
) -> AppResult<TransferStart> {
    let sink: EventSink = Arc::new(move |event| {
        // A closed webview just drops the event; the job still ends and cleans up.
        let _ = on_event.send(event);
    });
    import::start_import(&state, &workspace_id, &import_id, request, confirmed, sink).await
}

/// Forgets the picked file (the import window closed without importing). An unknown or
/// expired id is a no-op.
#[tauri::command]
pub async fn import_csv_discard(
    state: State<'_, SessionManager>,
    workspace_id: String,
    import_id: String,
) -> AppResult<()> {
    import::discard(&state.transfers(), &workspace_id, &import_id);
    Ok(())
}

/// Refuses diagram commands while they are experimental (`enabled` is
/// `experimental("diagrams")`); the plan's Task 15 removes this guard.
fn ensure_diagrams_enabled(enabled: bool) -> AppResult<()> {
    if enabled {
        Ok(())
    } else {
        Err(AppError::new(
            ErrorKind::Invalid,
            format!(
                "ER diagrams are experimental and switched off; set {}=diagrams to use them",
                crate::flags::ENV_VAR
            ),
        ))
    }
}

/// The ER graph of `schema` (`None` = the engine's default), read on the dedicated SQL
/// session `session_id` as its batch: `sql_cancel` stops it. Catalog reads only: no
/// history, no safe mode. `Invalid` while `TABLEMAX_EXPERIMENTAL` does not name `diagrams`.
#[tauri::command]
pub async fn schema_graph(
    state: State<'_, SessionManager>,
    session_id: String,
    schema: Option<String>,
) -> AppResult<SchemaGraph> {
    ensure_diagrams_enabled(crate::flags::experimental("diagrams"))?;
    state.schema_graph(&session_id, schema.as_deref()).await
}

/// Saves a diagram image the webview rendered (PNG or SVG bytes) to a file chosen in the
/// native save dialog, which this command opens over the calling window: the webview
/// sends the bytes as the raw body and, in headers, the format (`x-tablemax-format`:
/// `png` | `svg`) and a suggested name (`x-tablemax-name`, percent-encoded), never a path.
/// The image is checked before the dialog opens (`transfer::image::check_image`); `None`
/// when the dialog is cancelled; one dialog at a time per window. `Invalid` while
/// `TABLEMAX_EXPERIMENTAL` does not name `diagrams`.
#[tauri::command]
pub async fn diagram_export_save(
    window: tauri::Window,
    request: tauri::ipc::Request<'_>,
) -> AppResult<Option<crate::transfer::image::SavedFile>> {
    use crate::transfer::{dialog, image};
    ensure_diagrams_enabled(crate::flags::experimental("diagrams"))?;
    let bytes = image::raw_body(request.body())?;
    let (format, name) = image::parse_headers(request.headers())?;
    // Before the body is copied: a call while this window's dialog is open, or a body out
    // of bounds, costs nothing. `save_image` then checks the content, once.
    let open = image::SAVE_DIALOGS.open(window.label())?;
    image::check_size(bytes)?;
    let pick = move |kind, stem: String| async move {
        let _open = open;
        dialog::pick_save_over(&window, &stem, kind).await
    };
    image::save_image(format, &name, bytes.to_vec(), pick).await
}

// ---- Process List: on a dedicated SQL session (`sql_session_open`), never the browse one.

/// The server's processes, without the list's own session (`Invalid` on SQLite).
#[tauri::command]
pub async fn processes_list(
    state: State<'_, SessionManager>,
    session_id: String,
) -> AppResult<ProcessList> {
    state.processes_list(&session_id).await
}

/// The exact statements `processes_kill` would send for `targets`, for the confirmation
/// (nothing is sent).
#[tauri::command]
pub async fn processes_kill_sql(
    state: State<'_, SessionManager>,
    session_id: String,
    targets: Vec<KillTarget>,
    action: KillAction,
) -> AppResult<Vec<KillStatement>> {
    state
        .processes_kill_sql(&session_id, &targets, action)
        .await
}

/// Kills `targets`, each independently, behind the safe mode guard; `approved` is the
/// statements the confirmation showed (`processes_kill_sql`'s `sql`, in order).
#[tauri::command]
pub async fn processes_kill(
    state: State<'_, SessionManager>,
    session_id: String,
    targets: Vec<KillTarget>,
    action: KillAction,
    confirmed: bool,
    approved: Option<Vec<String>>,
) -> AppResult<Vec<KillOutcome>> {
    state
        .processes_kill(&session_id, &targets, action, confirmed, approved.as_deref())
        .await
}

fn settings_path(app: &AppHandle) -> AppResult<PathBuf> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))?;
    Ok(dir.join("settings.json"))
}

#[tauri::command]
pub async fn settings_get(app: AppHandle) -> AppResult<Settings> {
    let path = settings_path(&app)?;
    tokio::task::spawn_blocking(move || settings::load(&path))
        .await
        .map_err(AppError::from)
}

/// Saves the settings and returns the stored value (out-of-range numbers clamped, an
/// unsafe editor font family reset to "", keymap entries with an unknown action id or an
/// invalid shortcut dropped: see `Settings::clamped`).
#[tauri::command]
pub async fn settings_set(app: AppHandle, settings: Settings) -> AppResult<Settings> {
    let path = settings_path(&app)?;
    tokio::task::spawn_blocking(move || {
        let clamped = settings.clamped();
        settings::save(&path, &clamped)?;
        Ok(clamped)
    })
    .await
    .map_err(AppError::from)?
}

/// The app version, from the package info.
#[tauri::command]
pub fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

// ---- Updates (updates.rs): the plugin is called from Rust only ----

/// The update policy saved in the settings.
async fn update_policy(app: &AppHandle) -> AppResult<UpdateCheck> {
    let path = settings_path(app)?;
    Ok(tokio::task::spawn_blocking(move || settings::load(&path).update_check).await?)
}

/// The policy, the last check, whether to ask about automatic checks now, the running
/// version. No request is made.
#[tauri::command]
pub async fn update_status(app: AppHandle, updates: State<'_, Arc<UpdateManager>>) -> AppResult<UpdateStatus> {
    let policy = update_policy(&app).await?;
    Ok(updates.status(policy).await)
}

/// `manual`: the user asked ("Check Now"): reads the manifest whatever the policy, a
/// failure rejects with `connection`, a skipped version is returned. Otherwise only when
/// an automatic check is due (policy `auto`, last check a day old): no request under
/// `ask` or `off`, failures logged, `null`. `null` also when TableMax is up to date.
#[tauri::command]
pub async fn update_check(
    app: AppHandle,
    updates: State<'_, Arc<UpdateManager>>,
    manual: bool,
) -> AppResult<Option<UpdateInfo>> {
    if manual {
        return updates.check(true, updates::now_ms()).await;
    }
    let policy = update_policy(&app).await?;
    Ok(updates.auto_check(policy, updates::now_ms()).await)
}

/// Downloads the update the last check found (an install that updates in place only),
/// verified against the public key before it is kept; events on `on_event`. Resolves after
/// the last one (`ready`, `failed` or `cancelled`); rejects with `invalid` (no event) when
/// there is nothing to download or a download runs.
#[tauri::command]
pub async fn update_download(updates: State<'_, Arc<UpdateManager>>, on_event: Channel<UpdateEvent>) -> AppResult<()> {
    updates
        .download(move |event| {
            // A closed webview just drops the event.
            let _ = on_event.send(event);
        })
        .await
}

/// Stops the running update download (it reports `cancelled`); nothing when none runs.
#[tauri::command]
pub fn update_cancel(updates: State<'_, Arc<UpdateManager>>) {
    updates.cancel();
}

/// Installs the downloaded update (its signature checked again), then restarts the app on
/// Linux and macOS; on Windows the installer closes the app and starts it again. Rejects
/// with `invalid` when no update is downloaded or this install cannot update itself. The
/// page warns about pending work and flushes its session before it calls this. On Windows
/// the running transfers are shut down (part files removed) right before the installer
/// starts, as an exit would.
#[tauri::command]
pub async fn update_install(app: AppHandle, updates: State<'_, Arc<UpdateManager>>) -> AppResult<()> {
    let updates = Arc::clone(&updates);
    let before = app.clone();
    tokio::task::spawn_blocking(move || {
        updates.install(move || {
            // Windows: the installer ends the process with `exit(0)`, without `RunEvent::Exit`
            // (`lib::on_run_event`): no partial export file may outlive the app.
            if cfg!(windows)
                && let Some(manager) = before.try_state::<SessionManager>()
            {
                manager.transfers().shutdown();
            }
        })
    })
    .await??;
    #[cfg(not(windows))]
    app.request_restart();
    #[cfg(windows)]
    let _ = app;
    Ok(())
}

/// Automatic checks no longer announce `version` (a manual check still shows it).
#[tauri::command]
pub async fn update_skip(updates: State<'_, Arc<UpdateManager>>, version: String) -> AppResult<()> {
    updates.skip(version).await
}

/// Sets the title of the calling window (`TableMax — <connection> [PROD]`). Done here
/// rather than from JS so the capabilities stay at `core:default`.
#[tauri::command]
pub fn window_set_title(window: tauri::WebviewWindow, title: String) -> AppResult<()> {
    window
        .set_title(&title)
        .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))
}

/// Sets the interface size: the native zoom of the calling window's webview, so the canvas
/// grid, menus and popovers all follow without converting sizes in CSS. `scale` is brought
/// within `settings::INTERFACE_SCALE` (1.0 = 100 %). Done here so the capabilities stay at
/// `core:default` (the JS zoom API needs `core:webview:allow-set-webview-zoom`).
#[tauri::command]
pub fn window_set_zoom(window: tauri::WebviewWindow, scale: f64) -> AppResult<()> {
    window
        .set_zoom(f64::from(settings::clamp_interface_scale(scale as f32)))
        .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))
}

/// The page of the calling window flushed its session: really close that window (see
/// `close_gate`). Does nothing when no close of it is pending (a stray call never lets later
/// closes through unasked). Like the two commands below it acts on the window Tauri resolved
/// the call from, never on a label sent by a page: a window cannot confirm, hold or cancel
/// the close of another one.
#[tauri::command]
pub fn window_close_confirmed(window: tauri::Window) {
    crate::close_gate::confirm_close(&window);
}

/// The page of the calling window asks its user before the pending close (pending grid
/// changes): the 2 s fallback no longer closes that window, which is brought back and focused
/// (closed from the taskbar while minimized, the question would otherwise show where nobody
/// sees it). False when no close of it is pending (or it already went through).
#[tauri::command]
pub fn window_close_hold(window: tauri::Window) -> bool {
    let held = crate::close_gate::hold_close(&window);
    if held {
        // Best effort: the question shows either way.
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
    held
}

/// The user kept the calling window open: its pending close is dropped, the next one asks
/// again.
#[tauri::command]
pub fn window_close_cancelled(window: tauri::Window) {
    crate::close_gate::cancel_close(&window);
}

// ---- Windows and the connections they hold ----

/// What a page learns when it loads (`window_ready`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowReady {
    /// The label of the page's window.
    pub label: String,
    /// The connection the window was opened for: always `None` until windows are opened
    /// on a connection (multi-window plan, Task 3).
    pub open_connection: Option<String>,
}

/// The page of the calling window loaded: it holds nothing yet, so whatever the backend
/// still holds for that window was opened by a page that is gone (a reload, a crashed
/// webview) and is closed first: workspaces, SQL sessions, transfers, tunnels. Call it
/// once per page load, before anything opens a workspace (`src/lib/pageLoad.ts`). The
/// backend already released the window when the new page started (`lib.rs`,
/// `on_page_load`), so this closes only what the gone page's last requests opened after
/// that; it is also how the page learns its window.
#[tauri::command]
pub async fn window_ready(
    window: tauri::Window,
    state: State<'_, SessionManager>,
) -> AppResult<WindowReady> {
    // First: the window was built hidden and shows now that its page runs (#804), not after
    // the closes below.
    crate::window_show::page_ready(&window);
    // From now on a close of this window waits for its page or its user, never closed unasked
    // by the short fallback (#795).
    if let Some(gate) = window.try_state::<crate::close_gate::CloseGate>() {
        gate.page_script_started(window.label());
    }
    // Every close is attempted and bounded; a failed one has nobody left to be shown to,
    // and its workspace is out of the manager either way.
    let _ = state.close_owned_by(window.label()).await;
    // The page script runs and its calls arrive (not more: `main.tsx` sends this before React
    // mounts). A smoke test reads it to tell a blank webview from a page that did not answer
    // its close request (#607).
    crate::stderr::notice(&crate::close_gate::page_script_notice(
        window.label(),
        crate::close_gate::since_app_start(),
    ));
    Ok(WindowReady {
        label: window.label().to_string(),
        open_connection: None,
    })
}

/// Sent to the window that holds a connection another window asked for; payload
/// [`WorkspaceShow`].
pub const WORKSPACE_SHOW_EVENT: &str = "workspace-show";

/// Payload of [`WORKSPACE_SHOW_EVENT`]: the connection whose workspace to show. An id the
/// page already lists, nothing else.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceShow {
    pub connection_id: String,
}

/// Who holds a connection, for `window_show_connection`.
#[derive(Debug, PartialEq, Eq)]
enum Holder {
    /// No window holds it.
    Nobody,
    /// This open window does.
    Window(String),
    /// It is held for a label that has no window any more.
    Gone(String),
}

/// `owner`: the label the manager holds the connection for; `is_open`: whether a window
/// has that label. A label is only ever compared: an unknown one is a window that is gone.
fn holder(owner: Option<String>, is_open: impl Fn(&str) -> bool) -> Holder {
    match owner {
        None => Holder::Nobody,
        Some(label) if is_open(&label) => Holder::Window(label),
        Some(label) => Holder::Gone(label),
    }
}

/// Brings forward the window that holds the connection (un-minimized, focused) and tells
/// its page which one (`workspace-show`, to that window only). False when no window holds
/// it. A connection still held for a window that no longer exists is released first (its
/// workspaces are closed), and the answer is false: opening it again then works.
#[tauri::command]
pub async fn window_show_connection(
    app: AppHandle,
    state: State<'_, SessionManager>,
    connection_id: String,
) -> AppResult<bool> {
    use tauri::{Emitter, EventTarget};
    let owner = state.owner_of_connection(&connection_id);
    // The owner is a window label. Every window of the app is a webview window, whose
    // webview carries the window's label, so this is the lookup by window label
    // (`Manager::get_window` exists only with tauri's `unstable` feature).
    match holder(owner, |label| app.get_webview_window(label).is_some()) {
        Holder::Nobody => Ok(false),
        Holder::Gone(label) => {
            let _ = state.close_owned_by(&label).await;
            Ok(false)
        }
        Holder::Window(label) => {
            // Best effort: the event goes out either way.
            if let Some(window) = app.get_webview_window(&label) {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
            let _ = app.emit_to(
                EventTarget::webview_window(label),
                WORKSPACE_SHOW_EVENT,
                WorkspaceShow { connection_id },
            );
            Ok(true)
        }
    }
}

// ---- Frameless window (toolbar title bar) ----
//
// The main window has no system decorations (tauri.conf.json; unless the settings ask for
// the system title bar, see `main_window_config`); the toolbar moves, maximizes, minimizes,
// closes and resizes it through these commands rather than the JS window API, so the
// capabilities stay at `core:default` (that API needs `core:window:allow-start-dragging`
// and friends).

/// The edge or corner a resize starts from (`window_start_resize`), as the frontend names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
pub enum ResizeDirection {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

/// `direction` as the runtime's own `ResizeDirection`, which tauri does not re-export: it
/// derives `Deserialize` with the same variant names, so it is read back from ours.
fn runtime_direction<T: serde::de::DeserializeOwned>(direction: ResizeDirection) -> AppResult<T> {
    serde_json::to_value(direction)
        .and_then(serde_json::from_value)
        .map_err(|e| AppError::new(ErrorKind::Invalid, e.to_string()))
}

fn window_error(e: tauri::Error) -> AppError {
    AppError::new(ErrorKind::Io, e.to_string())
}

#[tauri::command]
pub fn window_minimize(window: tauri::Window) -> AppResult<()> {
    window.minimize().map_err(window_error)
}

/// Maximizes the window, or restores it when it is maximized (toolbar double-click).
/// Returns whether the window is now maximized.
#[tauri::command]
pub fn window_toggle_maximize(window: tauri::Window) -> AppResult<bool> {
    if window.is_maximized().map_err(window_error)? {
        window.unmaximize().map_err(window_error)?;
        Ok(false)
    } else {
        window.maximize().map_err(window_error)?;
        Ok(true)
    }
}

/// Whether the window is maximized (the toolbar's Restore label, no resize grips then).
#[tauri::command]
pub fn window_is_maximized(window: tauri::Window) -> AppResult<bool> {
    window.is_maximized().map_err(window_error)
}

/// Whether the window is in full screen. macOS hides the traffic lights there, so the toolbar
/// takes back the room it leaves for them (`WindowFrame::TrafficLights`).
#[tauri::command]
pub fn window_is_fullscreen(window: tauri::Window) -> AppResult<bool> {
    window.is_fullscreen().map_err(window_error)
}

/// Starts moving the window with the mouse button held on the toolbar.
#[tauri::command]
pub fn window_start_drag(window: tauri::Window) -> AppResult<()> {
    window.start_dragging().map_err(window_error)
}

/// Starts resizing the window from `direction` with the mouse button held on a resize handle.
#[tauri::command]
pub fn window_start_resize(window: tauri::Window, direction: ResizeDirection) -> AppResult<()> {
    window
        .start_resize_dragging(runtime_direction(direction)?)
        .map_err(window_error)
}

/// Asks the window to close, exactly like the system close: `CloseRequested` goes through
/// `close_gate` (session flush) before the window really closes.
#[tauri::command]
pub fn window_close(window: tauri::Window) -> AppResult<()> {
    window.close().map_err(window_error)
}

/// The config `setup` builds the main window from (#153): the shipped one (`"create": false`
/// in tauri.conf.json, so Tauri does not build it first), with the title bar the settings ask
/// for (`apply_title_bar`). Built that way the window has its title bar from its first frame,
/// instead of `set_decorations(true)` after it shows. On Wayland that is more than a flash:
/// tao gives a window built undecorated an empty client-side titlebar widget
/// (`platform_impl/linux/window.rs`), which a later `set_decorated(true)` keeps.
pub fn main_window_config(
    windows: &[tauri::utils::config::WindowConfig],
    settings: &Settings,
) -> Option<tauri::utils::config::WindowConfig> {
    main_window_config_for(windows, settings, cfg!(target_os = "macos"))
}

/// `main_window_config` for a given system (`macos`: a parameter, so the tests cover both
/// branches wherever they run).
pub fn main_window_config_for(
    windows: &[tauri::utils::config::WindowConfig],
    settings: &Settings,
    macos: bool,
) -> Option<tauri::utils::config::WindowConfig> {
    let mut config = windows.iter().find(|w| w.label == "main")?.clone();
    apply_title_bar(&mut config, settings, macos);
    Some(config)
}

// ---- Title bar of a window, per system (#153, macOS: #158) ----

/// Height of the toolbar at interface size 100 %, in points: `h-13` of
/// `src/features/chrome/AppToolbar.tsx` (pinned by `toolbar_height_matches_the_frontend`).
pub const TOOLBAR_HEIGHT: f64 = 52.0;

/// macOS: left edge of the close button, in points from the window's left edge. With the
/// three buttons 20 points apart they end 74 points in; the toolbar keeps that side free
/// (`TRAFFIC_LIGHTS_INSET` in `src/features/chrome/toolbarStyles.ts`).
pub const TRAFFIC_LIGHTS_X: f64 = 20.0;

/// macOS: height of the frame AppKit gives a traffic light button, in points.
const TRAFFIC_LIGHT_HEIGHT: f64 = 16.0;

/// macOS: where the traffic lights go so that they sit in the middle of the toolbar drawn at
/// interface size `scale` (the webview's zoom: the toolbar is `TOOLBAR_HEIGHT * scale` points
/// high, the lights keep their size). tao makes the title bar `y` points higher than the
/// buttons and AppKit centres them in it (`inset_traffic_lights` in tao's
/// `platform_impl/macos/view.rs`), so `y` is the toolbar's height minus a button's, rounded
/// to half a point: (20, 36) at 100 %, which `tauri.macos.conf.json` repeats.
pub fn traffic_light_position(scale: f32) -> tauri::utils::config::LogicalPosition {
    let toolbar = TOOLBAR_HEIGHT * f64::from(settings::clamp_interface_scale(scale));
    tauri::utils::config::LogicalPosition {
        x: TRAFFIC_LIGHTS_X,
        y: ((toolbar - TRAFFIC_LIGHT_HEIGHT) * 2.0).round() / 2.0,
    }
}

/// Gives `config` the title bar the settings ask for. Every window must be built from a
/// config that went through here (`main_window_config` does it; a window opened later starts
/// from that config, or calls this on its own), so that all of them get the same frame.
/// Applying it twice changes nothing:
/// - Linux and Windows: no decorations, the toolbar is the title bar and draws the window
///   buttons; with "Use system title bar", the system decorations.
/// - macOS: always decorated, because a window without decorations has no traffic lights.
///   The title bar is an overlay on the toolbar, without its title, and the traffic lights
///   sit in the toolbar (`traffic_light_position`, for the saved interface size: a size
///   changed later moves the toolbar's middle, the lights follow at the next start); with
///   "Use system title bar", the standard title bar.
///
/// `macos` is a parameter so the tests cover both branches on every system.
pub fn apply_title_bar(config: &mut tauri::utils::config::WindowConfig, settings: &Settings, macos: bool) {
    if !macos {
        config.decorations = settings.use_system_title_bar;
        return;
    }
    config.decorations = true;
    if settings.use_system_title_bar {
        config.title_bar_style = tauri::TitleBarStyle::Visible;
        config.hidden_title = false;
        config.traffic_light_position = None;
    } else {
        config.title_bar_style = tauri::TitleBarStyle::Overlay;
        config.hidden_title = true;
        config.traffic_light_position = Some(traffic_light_position(settings.interface_scale));
    }
}

/// What frames a window built from a config, as its page must know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowFrame {
    /// No decorations: the toolbar is the title bar and draws the window buttons.
    Frameless,
    /// The system title bar: the toolbar is only a toolbar.
    SystemTitleBar,
    /// macOS: the toolbar is the title bar, under the native traffic lights it leaves room for.
    TrafficLights,
}

/// The frame `config` gives its window. The title bar style only counts on macOS (`macos`):
/// the other systems ignore it.
pub fn window_frame(config: &tauri::utils::config::WindowConfig, macos: bool) -> WindowFrame {
    if !config.decorations {
        WindowFrame::Frameless
    } else if macos && config.title_bar_style == tauri::TitleBarStyle::Overlay {
        WindowFrame::TrafficLights
    } else {
        WindowFrame::SystemTitleBar
    }
}

/// The page-side name of the title bar a window was built with (`title_bar_script`), read by
/// `src/lib/windowFrame.ts` (pinned by `title_bar_global_matches_the_frontend`).
pub const TITLE_BAR_GLOBAL: &str = "__TABLEMAX_SYSTEM_TITLE_BAR__";

/// The initialization script that tells a window's page, before any of its scripts runs,
/// whether the window has the system title bar: the page draws its own title bar only
/// without one, from its first frame, whatever its settings load does.
pub fn title_bar_script(system_title_bar: bool) -> String {
    format!("Object.defineProperty(window, {TITLE_BAR_GLOBAL:?}, {{ value: {system_title_bar} }});")
}

/// The page-side name set on a window built with the native traffic lights over its toolbar
/// (`traffic_lights_script`), read by `src/lib/windowFrame.ts` (pinned by
/// `traffic_lights_global_matches_the_frontend`).
pub const TRAFFIC_LIGHTS_GLOBAL: &str = "__TABLEMAX_TRAFFIC_LIGHTS__";

/// The initialization script of a window built with the native traffic lights
/// (`WindowFrame::TrafficLights`): its page draws no window buttons and keeps the toolbar's
/// left side free for them. The other windows get no such script, and their pages read "no".
pub fn traffic_lights_script() -> String {
    format!("Object.defineProperty(window, {TRAFFIC_LIGHTS_GLOBAL:?}, {{ value: true }});")
}

/// The initialization scripts of a window with `frame`: what its page reads to draw the
/// right title bar from its first frame (`src/lib/windowFrame.ts`).
pub fn window_frame_scripts(frame: WindowFrame) -> Vec<String> {
    let mut scripts = vec![title_bar_script(frame == WindowFrame::SystemTitleBar)];
    if frame == WindowFrame::TrafficLights {
        scripts.push(traffic_lights_script());
    }
    scripts
}

/// Builds a window from `config`, its page told which frame it has (`window_frame_scripts`).
/// Every window goes through here, so none shows two title bars or none at all (#153), nor
/// our window buttons beside the traffic lights (#158), and none navigates away from the
/// app's page nor opens another window (`navigation`, #748; refusals logged). It is built
/// hidden and shown when its page script reports in (`window_ready`), or by the fallback
/// with a frame that can be closed (`window_show`, #804): never a white frameless window
/// without a close button.
pub fn build_window<R: tauri::Runtime, M: Manager<R>>(
    manager: &M,
    config: &tauri::utils::config::WindowConfig,
) -> tauri::Result<tauri::WebviewWindow<R>> {
    build_window_watched(manager, config, std::sync::Arc::new(crate::navigation::log_refusal))
}

/// [`build_window`], with `watch` told every navigation decision of the window (the
/// real-runtime test records them; `build_window` logs the refusals).
pub fn build_window_watched<R: tauri::Runtime, M: Manager<R>>(
    manager: &M,
    config: &tauri::utils::config::WindowConfig,
    watch: crate::navigation::Watcher,
) -> tauri::Result<tauri::WebviewWindow<R>> {
    let mut config = config.clone();
    // Without the gate (an app that does not manage it) nothing would ever show the window:
    // it is then built as configured.
    let gate = manager.try_state::<crate::window_show::ShowGate>();
    if let Some(gate) = &gate {
        config.visible = false;
        // Before the build: the page may report in before `build` returns.
        gate.created(&config.label, window_frame(&config, cfg!(target_os = "macos")) == WindowFrame::Frameless);
    }
    let origins = crate::navigation::AppOrigins::for_window(manager.config(), &config);
    let mut builder = tauri::WebviewWindowBuilder::from_config(manager, &config)?;
    for script in window_frame_scripts(window_frame(&config, cfg!(target_os = "macos"))) {
        builder = builder.initialization_script(script);
    }
    match crate::navigation::guard(builder, origins, watch).build() {
        Ok(window) => {
            if gate.is_some() {
                crate::window_show::arm_fallback(manager.app_handle(), &config.label);
            }
            Ok(window)
        }
        Err(e) => {
            if let Some(gate) = &gate {
                gate.forget(&config.label);
            }
            Err(e)
        }
    }
}

/// At startup, before the page shows: the saved interface size (no visible zoom jump; the
/// frontend still applies later changes with `window_set_zoom`).
pub fn apply_window_zoom(window: &tauri::WebviewWindow, settings: &Settings) {
    if let Err(e) = window.set_zoom(f64::from(settings::clamp_interface_scale(settings.interface_scale))) {
        crate::stderr::notice(&format!("tablemax: could not apply the interface size: {e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The webview chooses the bytes, never the place: the command takes the calling
    /// window (Tauri resolves it, a page cannot name another) and the raw request, no
    /// path and no other argument; it is behind the diagrams flag and opens its dialog
    /// over that window, one at a time.
    #[test]
    fn diagram_export_save_takes_no_path() {
        let source = include_str!("commands.rs");
        let from = source
            .find("pub async fn diagram_export_save(")
            .expect("diagram_export_save");
        let command = &source[from..from + source[from..].find("\n}\n").unwrap()];
        let params = &command[command.find('(').unwrap() + 1..command.find(") ->").unwrap()];
        let params: Vec<&str> = params.split(',').map(str::trim).filter(|p| !p.is_empty()).collect();
        assert_eq!(params, ["window: tauri::Window", "request: tauri::ipc::Request<'_>"]);
        for call in [
            "ensure_diagrams_enabled(crate::flags::experimental(\"diagrams\"))?",
            "image::SAVE_DIALOGS.open(window.label())?",
            "dialog::pick_save_over(&window, &stem, kind)",
        ] {
            assert!(command.contains(call), "diagram_export_save must call {call}");
        }
        // The slot is taken and the size checked before the body is copied.
        let at = |what: &str| command.find(what).unwrap_or_else(|| panic!("{what}"));
        assert!(at("SAVE_DIALOGS.open(") < at("check_size(bytes)?"));
        assert!(at("check_size(bytes)?") < at("bytes.to_vec()"));
    }

    #[test]
    fn schema_graph_needs_the_diagrams_flag() {
        assert!(ensure_diagrams_enabled(true).is_ok());
        let err = ensure_diagrams_enabled(false).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(
            err.message,
            "ER diagrams are experimental and switched off; set TABLEMAX_EXPERIMENTAL=diagrams to use them"
        );
    }

    #[test]
    fn file_purpose_serde_names() {
        let p = |s: &str| serde_json::from_value::<FilePurpose>(serde_json::json!(s)).unwrap();
        assert_eq!(p("caCert"), FilePurpose::CaCert);
        assert_eq!(p("clientCert"), FilePurpose::ClientCert);
        assert_eq!(p("clientKey"), FilePurpose::ClientKey);
        assert_eq!(p("sshKey"), FilePurpose::SshKey);
        assert_eq!(p("tableplusExport"), FilePurpose::TableplusExport);
        assert_eq!(p("sqlite"), FilePurpose::Sqlite);
    }

    #[test]
    fn resize_direction_serde() {
        let all = [
            ("North", ResizeDirection::North),
            ("South", ResizeDirection::South),
            ("East", ResizeDirection::East),
            ("West", ResizeDirection::West),
            ("NorthEast", ResizeDirection::NorthEast),
            ("NorthWest", ResizeDirection::NorthWest),
            ("SouthEast", ResizeDirection::SouthEast),
            ("SouthWest", ResizeDirection::SouthWest),
        ];
        for (name, dir) in all {
            let parsed: ResizeDirection = serde_json::from_value(serde_json::json!(name)).unwrap();
            assert_eq!(parsed, dir, "{name}");
            assert_eq!(serde_json::to_value(dir).unwrap(), serde_json::json!(name));
            // The runtime's own enum has the same variant names (it derives Deserialize):
            // the conversion used by `window_start_resize` succeeds for every direction.
            let runtime: Result<Mirror, _> = runtime_direction(dir);
            assert_eq!(runtime.unwrap(), Mirror(name.to_string()), "{name}");
        }
        for bad in ["north", "Up", "", "NORTH"] {
            assert!(serde_json::from_value::<ResizeDirection>(serde_json::json!(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn close_commands_act_on_the_calling_window_only() {
        // The window a close command acts on is the one Tauri says called it
        // (`tauri::Window`, resolved from the invoking webview), never a label sent by a
        // page. So each of these commands takes that window and nothing a page can choose,
        // and hands it to the gate, which keys on its label (`close_gate::CloseTarget`).
        let source = include_str!("commands.rs");
        for (name, call) in [
            ("window_close_confirmed", "crate::close_gate::confirm_close(&window)"),
            ("window_close_hold", "crate::close_gate::hold_close(&window)"),
            ("window_close_cancelled", "crate::close_gate::cancel_close(&window)"),
        ] {
            let from = source
                .find(&format!("pub fn {name}("))
                .unwrap_or_else(|| panic!("{name} not found"));
            let command = &source[from..from + source[from..].find("\n}\n").unwrap()];
            let params = &command[command.find('(').unwrap() + 1..command.find(')').unwrap()];
            assert_eq!(params.trim().trim_end_matches(','), "window: tauri::Window", "{name}");
            assert!(command.contains(call), "{name} must call {call}:\n{command}");
        }
    }

    /// The source of the command function `name`, signature and body.
    fn command_source(name: &str) -> &'static str {
        let source = include_str!("commands.rs");
        let from = source
            .find(&format!("pub async fn {name}("))
            .unwrap_or_else(|| panic!("{name} not found"));
        &source[from..from + source[from..].find("\n}\n").unwrap()]
    }

    #[test]
    fn a_workspace_is_opened_for_the_calling_window() {
        // The owner of a workspace is the window Tauri says called `workspace_open`
        // (`tauri::Window`, resolved from the invoking webview): the command has no
        // parameter a page could name a window with, and nothing else opens a workspace.
        let open = command_source("workspace_open");
        let params = &open[open.find('(').unwrap() + 1..open.find(") ->").unwrap()];
        let names: Vec<&str> = params
            .split(",\n")
            .filter_map(|p| p.split(':').next())
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        assert_eq!(
            names,
            ["window", "state", "connection_id", "password", "ssh_secret", "accept_fingerprint"]
        );
        assert!(params.contains("window: tauri::Window,"), "{params}");
        assert!(open.contains(".open_workspace_for(\n            window.label(),"), "{open}");
        let source = include_str!("commands.rs");
        let commands = &source[..source.find("#[cfg(test)]").unwrap()];
        assert_eq!(commands.matches("open_workspace").count(), 1, "one way to open a workspace");
    }

    #[test]
    fn window_commands_take_no_label_from_the_page() {
        let ready = command_source("window_ready");
        let params = &ready[ready.find('(').unwrap() + 1..ready.find(") ->").unwrap()];
        let params: String = params.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(params, "window: tauri::Window, state: State<'_, SessionManager>,");
        assert!(ready.contains("state.close_owned_by(window.label())"), "{ready}");
        assert!(ready.contains("label: window.label().to_string()"), "{ready}");
        // The window to show is the one the manager holds the connection for.
        let show = command_source("window_show_connection");
        let params = &show[show.find('(').unwrap() + 1..show.find(") ->").unwrap()];
        let params: String = params.split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(
            params,
            "app: AppHandle, state: State<'_, SessionManager>, connection_id: String,"
        );
        assert!(show.contains("state.owner_of_connection(&connection_id)"), "{show}");
        assert!(show.contains("EventTarget::webview_window(label)"), "{show}");
        assert!(!show.contains("app.emit("), "to the holder only, never to every window");
    }

    #[test]
    fn show_connection_finds_the_holder() {
        let open = |label: &str| label == "main" || label == "window-2";
        assert_eq!(holder(None, open), Holder::Nobody);
        assert_eq!(holder(Some("main".into()), open), Holder::Window("main".into()));
        assert_eq!(holder(Some("window-2".into()), open), Holder::Window("window-2".into()));
        // Held for a window that is gone: to release, never to show.
        assert_eq!(holder(Some("window-1".into()), open), Holder::Gone("window-1".into()));
        // A label is compared whole, whatever it looks like; none panics.
        let long = "w".repeat(10_000);
        for odd in ["", " main", "Main", "main\0", "window-*", "*", long.as_str()] {
            assert_eq!(holder(Some(odd.into()), open), Holder::Gone(odd.into()), "{odd:?}");
        }
    }

    #[test]
    fn window_wire_shapes() {
        assert_eq!(
            serde_json::to_value(WindowReady {
                label: "window-1".into(),
                open_connection: None,
            })
            .unwrap(),
            serde_json::json!({"label": "window-1", "openConnection": null})
        );
        assert_eq!(
            serde_json::to_value(WindowReady {
                label: "main".into(),
                open_connection: Some("c1".into()),
            })
            .unwrap(),
            serde_json::json!({"label": "main", "openConnection": "c1"})
        );
        assert_eq!(WORKSPACE_SHOW_EVENT, "workspace-show");
        assert_eq!(
            serde_json::to_value(WorkspaceShow {
                connection_id: "c1".into(),
            })
            .unwrap(),
            serde_json::json!({"connectionId": "c1"})
        );
    }

    /// Stands for `tauri_runtime::ResizeDirection` (not re-exported by tauri): any type
    /// deserialized from the variant name.
    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Mirror(String);

    fn windows_of(conf: &str) -> Vec<tauri::utils::config::WindowConfig> {
        let conf: serde_json::Value = serde_json::from_str(conf).unwrap();
        serde_json::from_value(conf["app"]["windows"].clone()).unwrap()
    }

    /// The windows of the shipped `tauri.conf.json`.
    fn shipped_windows() -> Vec<tauri::utils::config::WindowConfig> {
        windows_of(include_str!("../tauri.conf.json"))
    }

    /// The windows on macOS: `tauri.macos.conf.json` replaces the whole `app.windows` list
    /// of the base file (JSON Merge Patch).
    fn shipped_macos_windows() -> Vec<tauri::utils::config::WindowConfig> {
        windows_of(include_str!("../tauri.macos.conf.json"))
    }

    #[test]
    fn every_config_file_leaves_main_to_setup() {
        // Tauri must not build `main` itself: `setup` builds it with the saved title bar (#153),
        // and a second window labelled "main" would fail to build (a crash at launch). A
        // platform file (`tauri.macos.conf.json`…) replaces `app.windows` wholesale, so each
        // file that lists windows is checked, not only the base one.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with("tauri") && n.ends_with(".conf.json"))
            .collect();
        files.sort();
        assert!(files.iter().any(|f| f == "tauri.conf.json"), "{files:?}");
        for name in &files {
            let conf: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join(name)).unwrap()).unwrap();
            let Some(windows) = conf["app"].get("windows") else {
                assert_ne!(name, "tauri.conf.json", "the base config lists the windows");
                continue;
            };
            let windows: Vec<tauri::utils::config::WindowConfig> = serde_json::from_value(windows.clone()).unwrap();
            let main: Vec<_> = windows.iter().filter(|w| w.label == "main").collect();
            assert_eq!(main.len(), 1, "{name}: {windows:?}");
            assert!(!main[0].create, "{name}: the main window needs \"create\": false");
            // Frameless unless the settings ask for the system title bar; macOS keeps its
            // decorations for the traffic lights (`apply_title_bar`).
            assert_eq!(main[0].decorations, name == "tauri.macos.conf.json", "{name}");
        }
    }

    #[test]
    fn title_bar_script_tells_the_page() {
        assert_eq!(
            title_bar_script(true),
            r#"Object.defineProperty(window, "__TABLEMAX_SYSTEM_TITLE_BAR__", { value: true });"#
        );
        assert_eq!(
            title_bar_script(false),
            r#"Object.defineProperty(window, "__TABLEMAX_SYSTEM_TITLE_BAR__", { value: false });"#
        );
    }

    #[test]
    fn title_bar_global_matches_the_frontend() {
        let reader = include_str!("../../src/lib/windowFrame.ts");
        assert!(
            reader.contains(&format!("SYSTEM_TITLE_BAR_GLOBAL = {TITLE_BAR_GLOBAL:?};")),
            "src/lib/windowFrame.ts must read {TITLE_BAR_GLOBAL}"
        );
    }

    #[test]
    fn main_window_config_takes_the_saved_title_bar() {
        // Linux and Windows (`macos` false, whatever system runs the test).
        let windows = shipped_windows();
        let frameless = main_window_config_for(&windows, &Settings::default(), false).unwrap();
        assert!(!frameless.decorations);
        let system = Settings {
            use_system_title_bar: true,
            ..Settings::default()
        };
        let decorated = main_window_config_for(&windows, &system, false).unwrap();
        assert!(decorated.decorations);
        // The macOS title bar never reaches them: not its style, its hidden title or a
        // traffic light position.
        for config in [&frameless, &decorated] {
            assert_eq!(config.title_bar_style, tauri::TitleBarStyle::Visible);
            assert!(!config.hidden_title);
            assert_eq!(config.traffic_light_position, None);
        }
        // Nothing else of the shipped config changes (size limits, title…).
        assert_eq!(
            tauri::utils::config::WindowConfig {
                decorations: false,
                ..decorated
            },
            frameless
        );
        assert_eq!((frameless.min_width, frameless.min_height), (Some(960.0), Some(600.0)));
        assert!(main_window_config_for(&[], &system, false).is_none());
        // The app's own entry point is the branch of the system it was compiled for.
        assert_eq!(
            main_window_config(&windows, &system),
            main_window_config_for(&windows, &system, cfg!(target_os = "macos"))
        );
    }

    #[test]
    fn macos_window_config_repeats_base_fields() {
        // tauri.macos.conf.json replaces `app.windows` as a whole: what it does not repeat is
        // lost on macOS (title, sizes, minimum sizes, `"create": false`). It differs from the
        // base window by its title bar only.
        let base = shipped_windows();
        let mac = shipped_macos_windows();
        assert_eq!((base.len(), mac.len()), (1, 1));
        let (base, mac) = (&base[0], &mac[0]);
        assert_eq!(mac.label, base.label);
        assert_eq!(mac.title, base.title);
        assert_eq!((mac.width, mac.height), (base.width, base.height));
        assert_eq!((mac.min_width, mac.min_height), (base.min_width, base.min_height));
        assert_eq!(mac.create, base.create);
        assert_eq!(
            *mac,
            tauri::utils::config::WindowConfig {
                decorations: true,
                title_bar_style: tauri::TitleBarStyle::Overlay,
                hidden_title: true,
                traffic_light_position: Some(traffic_light_position(1.0)),
                ..base.clone()
            }
        );
    }

    #[test]
    fn macos_keeps_decorations_and_switches_the_title_bar_style() {
        let system = Settings {
            use_system_title_bar: true,
            ..Settings::default()
        };
        // From the macOS file as from the base one: what a window gets on macOS does not
        // depend on a file repeating it.
        for windows in [shipped_macos_windows(), shipped_windows()] {
            let overlay = main_window_config_for(&windows, &Settings::default(), true).unwrap();
            // Without decorations a macOS window has no traffic lights at all.
            assert!(overlay.decorations);
            assert_eq!(overlay.title_bar_style, tauri::TitleBarStyle::Overlay);
            assert!(overlay.hidden_title);
            assert_eq!(overlay.traffic_light_position, Some(traffic_light_position(1.0)));
            assert_eq!(window_frame(&overlay, true), WindowFrame::TrafficLights);

            let standard = main_window_config_for(&windows, &system, true).unwrap();
            assert!(standard.decorations);
            assert_eq!(standard.title_bar_style, tauri::TitleBarStyle::Visible);
            assert!(!standard.hidden_title, "the standard title bar shows the title");
            assert_eq!(standard.traffic_light_position, None);
            assert_eq!(window_frame(&standard, true), WindowFrame::SystemTitleBar);

            // Nothing else changes, and a config that went through once is left as it is (a
            // window opened later starts from the main window's config).
            assert_eq!(
                tauri::utils::config::WindowConfig {
                    title_bar_style: tauri::TitleBarStyle::Overlay,
                    hidden_title: true,
                    traffic_light_position: Some(traffic_light_position(1.0)),
                    ..standard.clone()
                },
                overlay
            );
            for (settings, built) in [(Settings::default(), &overlay), (system.clone(), &standard)] {
                let mut again = built.clone();
                apply_title_bar(&mut again, &settings, true);
                assert_eq!(&again, built);
            }
            assert_eq!((overlay.min_width, overlay.min_height), (Some(960.0), Some(600.0)));
            assert!(!overlay.create);
        }
    }

    #[test]
    fn traffic_lights_sit_in_the_middle_of_the_toolbar() {
        // tao: the title bar is `y` higher than a 16 pt button, which AppKit centres in it.
        let middle = |scale: f32| (traffic_light_position(scale).y + TRAFFIC_LIGHT_HEIGHT) / 2.0;
        assert_eq!(
            traffic_light_position(1.0),
            tauri::utils::config::LogicalPosition { x: 20.0, y: 36.0 }
        );
        assert_eq!(middle(1.0), TOOLBAR_HEIGHT / 2.0);
        // The interface size zooms the toolbar, not the lights: they follow its middle (to
        // a quarter point), from the same left edge.
        for scale in [0.9_f32, 1.0, 1.1, 1.25, 1.3] {
            let position = traffic_light_position(scale);
            assert_eq!(position.x, TRAFFIC_LIGHTS_X, "{scale}");
            let wanted = TOOLBAR_HEIGHT * f64::from(scale) / 2.0;
            assert!((middle(scale) - wanted).abs() <= 0.25, "{scale}: {position:?}");
        }
        // A size outside the range, or not a number, is read as the settings read it.
        assert_eq!(traffic_light_position(5.0), traffic_light_position(settings::INTERFACE_SCALE.1));
        assert_eq!(traffic_light_position(0.1), traffic_light_position(settings::INTERFACE_SCALE.0));
        assert_eq!(traffic_light_position(f32::NAN), traffic_light_position(1.0));
        // The window is built for the saved size.
        let large = Settings {
            interface_scale: 1.3,
            ..Settings::default()
        };
        let config = main_window_config_for(&shipped_macos_windows(), &large, true).unwrap();
        assert_eq!(config.traffic_light_position, Some(traffic_light_position(1.3)));
    }

    #[test]
    fn window_frame_follows_the_config() {
        use tauri::utils::config::WindowConfig;
        let frameless = WindowConfig {
            decorations: false,
            ..WindowConfig::default()
        };
        let decorated = WindowConfig::default();
        let overlay = WindowConfig {
            title_bar_style: tauri::TitleBarStyle::Overlay,
            ..WindowConfig::default()
        };
        for macos in [false, true] {
            assert_eq!(window_frame(&frameless, macos), WindowFrame::Frameless);
            assert_eq!(window_frame(&decorated, macos), WindowFrame::SystemTitleBar);
        }
        assert_eq!(window_frame(&overlay, true), WindowFrame::TrafficLights);
        // The style means nothing off macOS: such a window has the system title bar.
        assert_eq!(window_frame(&overlay, false), WindowFrame::SystemTitleBar);
        // No decorations, no traffic lights, whatever the style says.
        let bare = WindowConfig {
            decorations: false,
            ..overlay
        };
        assert_eq!(window_frame(&bare, true), WindowFrame::Frameless);
    }

    #[test]
    fn window_frame_scripts_tell_the_page() {
        // Linux and Windows pages get the one script they always got.
        assert_eq!(window_frame_scripts(WindowFrame::Frameless), [title_bar_script(false)]);
        assert_eq!(window_frame_scripts(WindowFrame::SystemTitleBar), [title_bar_script(true)]);
        // Under the traffic lights the toolbar is still the title bar (no system one).
        assert_eq!(
            window_frame_scripts(WindowFrame::TrafficLights),
            [title_bar_script(false), traffic_lights_script()]
        );
        assert_eq!(
            traffic_lights_script(),
            r#"Object.defineProperty(window, "__TABLEMAX_TRAFFIC_LIGHTS__", { value: true });"#
        );
    }

    #[test]
    fn traffic_lights_global_matches_the_frontend() {
        let reader = include_str!("../../src/lib/windowFrame.ts");
        assert!(
            reader.contains(&format!("TRAFFIC_LIGHTS_GLOBAL = {TRAFFIC_LIGHTS_GLOBAL:?};")),
            "src/lib/windowFrame.ts must read {TRAFFIC_LIGHTS_GLOBAL}"
        );
    }

    #[test]
    fn toolbar_height_matches_the_frontend() {
        // `h-13`: 13 spacing units of 4 px. The traffic lights are centred for that height.
        let toolbar = include_str!("../../src/features/chrome/AppToolbar.tsx");
        let units = TOOLBAR_HEIGHT / 4.0;
        assert!(
            toolbar.contains(&format!("className={{`flex h-{units} shrink-0")),
            "the toolbar of AppToolbar.tsx must be h-{units} ({TOOLBAR_HEIGHT} px)"
        );
    }

    #[test]
    fn picker_filters_per_purpose() {
        let filters = |p| {
            picker_spec(p)
                .0
                .iter()
                .map(|(name, e)| (*name, e.to_vec()))
                .collect::<Vec<_>>()
        };
        let one = |p| {
            let f = filters(p);
            assert!(f.len() <= 1, "{f:?}");
            f.into_iter().next().map(|(_, e)| e)
        };
        assert_eq!(one(FilePurpose::CaCert), Some(vec!["pem", "crt", "cer"]));
        assert_eq!(
            one(FilePurpose::ClientCert),
            Some(vec!["pem", "crt", "cer"])
        );
        assert_eq!(one(FilePurpose::ClientKey), Some(vec!["pem", "key"]));
        assert_eq!(one(FilePurpose::SshKey), None);
        assert_eq!(
            one(FilePurpose::TableplusExport),
            Some(vec!["tableplusconnection"])
        );
        // #117: SQLite databases first (the dialog's default), then any file.
        assert_eq!(
            filters(FilePurpose::Sqlite),
            vec![
                ("SQLite databases", vec!["sqlite", "sqlite3", "db", "db3"]),
                ("All files", vec!["*"]),
            ]
        );
        assert!(
            picker_spec(FilePurpose::SshKey).1,
            "SSH keys start in ~/.ssh"
        );
        assert!(!picker_spec(FilePurpose::CaCert).1);
        assert!(!picker_spec(FilePurpose::Sqlite).1);
    }
}

// ---- History, session and saved queries ----

#[tauri::command]
pub async fn history_list(
    state: State<'_, SessionManager>,
    connection_id: String,
    search: Option<String>,
    limit: u32,
) -> AppResult<Vec<HistoryEntry>> {
    state.history_list(&connection_id, search, limit).await
}

#[tauri::command]
pub async fn history_delete(
    state: State<'_, SessionManager>,
    connection_id: String,
    id: i64,
) -> AppResult<()> {
    state.history_delete(&connection_id, id).await
}

#[tauri::command]
pub async fn history_clear(
    state: State<'_, SessionManager>,
    connection_id: String,
) -> AppResult<()> {
    state.history_clear(&connection_id).await
}

#[tauri::command]
pub async fn session_save(state: State<'_, SessionManager>, json: String) -> AppResult<()> {
    state.session_save(json).await
}

#[tauri::command]
pub async fn session_load(state: State<'_, SessionManager>) -> AppResult<Option<String>> {
    state.session_load().await
}

#[tauri::command]
pub async fn saved_queries_list(
    state: State<'_, SessionManager>,
    connection_id: String,
) -> AppResult<Vec<SavedQuery>> {
    state.saved_queries_list(&connection_id).await
}

#[tauri::command]
pub async fn saved_query_read(
    state: State<'_, SessionManager>,
    connection_id: String,
    name: String,
) -> AppResult<String> {
    state.saved_query_read(&connection_id, &name).await
}

#[tauri::command]
pub async fn saved_query_write(
    state: State<'_, SessionManager>,
    connection_id: String,
    name: String,
    sql: String,
) -> AppResult<()> {
    state.saved_query_write(&connection_id, &name, &sql).await
}

#[tauri::command]
pub async fn saved_query_rename(
    state: State<'_, SessionManager>,
    connection_id: String,
    from: String,
    to: String,
) -> AppResult<()> {
    state.saved_query_rename(&connection_id, &from, &to).await
}

#[tauri::command]
pub async fn saved_query_delete(
    state: State<'_, SessionManager>,
    connection_id: String,
    name: String,
) -> AppResult<()> {
    state.saved_query_delete(&connection_id, &name).await
}

// ---- Metrics boards ----

#[tauri::command]
pub async fn boards_list(
    state: State<'_, SessionManager>,
    connection_id: String,
) -> AppResult<Vec<BoardSummary>> {
    state.boards_list(&connection_id).await
}

#[tauri::command]
pub async fn board_get(state: State<'_, SessionManager>, board_id: String) -> AppResult<Board> {
    state.board_get(&board_id).await
}

/// Validates and saves the whole board (an empty `id` creates it); `changed` when it was
/// saved elsewhere since it was read (nothing written).
#[tauri::command]
pub async fn board_save(
    state: State<'_, SessionManager>,
    board: Board,
) -> AppResult<BoardSaveOutcome> {
    state.board_save(board).await
}

#[tauri::command]
pub async fn board_delete(state: State<'_, SessionManager>, board_id: String) -> AppResult<()> {
    state.board_delete(&board_id).await
}

/// Opens the dedicated read-only session of a board tab, on the workspace's current
/// database. Closed by `sql_session_close`, stopped by `sql_cancel`; nothing else runs on it.
#[tauri::command]
pub async fn board_session_open(
    state: State<'_, SessionManager>,
    workspace_id: String,
) -> AppResult<String> {
    state.open_board_session(&workspace_id).await
}

/// Runs one widget query on a board session: the text is checked like a saved widget's
/// (one read, no side-effect function) and run in a read-only transaction with the
/// widget time limit. `invalid`: it will not run as it is; `confirmationRequired`: the
/// connection confirms every query and `confirmed` is false.
#[tauri::command]
pub async fn board_query(
    state: State<'_, SessionManager>,
    session_id: String,
    sql: String,
    confirmed: bool,
) -> AppResult<crate::driver::StatementOutcome> {
    state.board_query(&session_id, &sql, confirmed).await
}

// ---- Completion catalog, routines and database switching ----

#[tauri::command]
pub async fn catalog_get(
    state: State<'_, SessionManager>,
    workspace_id: String,
    schema: Option<String>,
    refresh: bool,
) -> AppResult<Arc<Catalog>> {
    state
        .catalog(&workspace_id, schema.as_deref(), refresh)
        .await
}

#[tauri::command]
pub async fn routines_list(
    state: State<'_, SessionManager>,
    workspace_id: String,
    schema: Option<String>,
) -> AppResult<Vec<DbRoutine>> {
    state.routines_list(&workspace_id, schema.as_deref()).await
}

#[tauri::command]
pub async fn databases_list(
    state: State<'_, SessionManager>,
    workspace_id: String,
) -> AppResult<Vec<String>> {
    state.databases_list(&workspace_id).await
}

// ---- Users and privileges (read only) ----

/// The server's accounts and roles, read on the workspace's browse connection. `Invalid`
/// on an engine without them (SQLite, documents, keys…), before the connection is used.
#[tauri::command]
pub async fn users_list(
    state: State<'_, SessionManager>,
    workspace_id: String,
) -> AppResult<AccountList> {
    state.users_list(&workspace_id).await
}

/// Attributes, role memberships and privileges of `account` (`NotFound` when the server
/// does not show it). The account is only ever a bound parameter.
#[tauri::command]
pub async fn user_detail(
    state: State<'_, SessionManager>,
    workspace_id: String,
    account: AccountRef,
) -> AppResult<AccountDetail> {
    state.user_detail(&workspace_id, &account).await
}

/// Stops the workspace's `users_list` / `user_detail` in flight (`Cancelled`); nothing else
/// on the browse connection is interrupted. `Ok` when none runs.
#[tauri::command]
pub async fn users_cancel(
    state: State<'_, SessionManager>,
    workspace_id: String,
) -> AppResult<()> {
    state.users_cancel(&workspace_id).await
}

/// PostgreSQL only: reconnects the workspace's browse connection to `database`; new SQL
/// sessions use it, open ones keep theirs. MySQL / MariaDB / SQLite switch schema, not
/// database: Invalid.
#[tauri::command]
pub async fn workspace_switch_database(
    state: State<'_, SessionManager>,
    workspace_id: String,
    database: String,
) -> AppResult<WorkspaceInfo> {
    state.switch_database(&workspace_id, &database).await
}
