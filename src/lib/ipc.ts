// One function per Tauri command (names mirror src-tauri/src/commands.rs).
// Rejected promises carry an AppError (use toAppError from ./errors to normalise).
import { Channel, invoke } from "@tauri-apps/api/core";
import type {
  AccountDetail,
  AccountList,
  AccountRef,
  AppFlags,
  ApplyOutcome,
  Board,
  BoardSaveOutcome,
  BoardSummary,
  Catalog,
  CellValue,
  CollectionInfo,
  CommandCheck,
  ConnectionConfig,
  ConsoleEvent,
  DbKeyspace,
  DbObject,
  DbRoutine,
  DbStats,
  DocFormat,
  DocumentPage,
  DocumentQuery,
  ExecEvent,
  FilePurpose,
  Filter,
  FilterCombine,
  ImageFormat,
  ImportPreview,
  ImportResult,
  KeyInfo,
  KeyScan,
  KeyScanPage,
  ObjectRef,
  PageRequest,
  ResultSet,
  RowChange,
  RowCount,
  RowKey,
  SavedFile,
  SchemaGraph,
  Settings,
  StringValue,
  StatementOutcome,
  TableInfo,
  Throughput,
  ValuePage,
  ValueRequest,
  WherePreview,
  WorkspaceInfo,
  HistoryEntry,
  SavedMongoQuery,
  SavedQuery,
  KillAction,
  KillOutcome,
  KillStatement,
  KillTarget,
  ProcessList,
} from "./types";
import type { ResizeDirection } from "./types";
import type { WindowReady } from "./types";
import type { AlterOp, StructureOutcome, StructurePreview, TableAction } from "./types";
import type { DocExportRequest, ExplainResult, ExportRequest, TransferEvent, TransferStart } from "./types";
import type { BackupPreview, BackupRequest, BackupToolsState } from "./types";
import type { CsvPick, CsvPreview, CsvReadOptions, ImportRequest } from "./types";
import type { DataFolderNotice, RepairNotice } from "./types";
import type { UpdateEvent, UpdateInfo, UpdateStatus } from "./types";

export const connectionsList = () => invoke<ConnectionConfig[]>("connections_list");

/** The notice of the start-up repair of saved connections (#483): due once, to the first window that asks. */
export const connectionsRepairNotice = () => invoke<RepairNotice>("connections_repair_notice");

/**
 * The notice of a data folder that could not be written at start (#593): the same answer
 * every time it is asked; `null` when the folder is writable.
 */
export const dataFolderNotice = () => invoke<DataFolderNotice | null>("data_folder_notice");

export const connectionSave = (
  config: ConnectionConfig,
  password: string | null,
  sshSecret: string | null,
) => invoke<ConnectionConfig>("connection_save", { config, password, sshSecret });

export const connectionDelete = (id: string) => invoke<void>("connection_delete", { id });

/**
 * Resolves with the server version string. `acceptFingerprint` trusts an unknown SSH
 * host key the user confirmed (the "SHA256:…" message of a hostKeyUnknown error).
 */
export const connectionTest = (
  config: ConnectionConfig,
  password: string | null,
  sshSecret: string | null,
  acceptFingerprint: string | null,
) => invoke<string>("connection_test", { config, password, sshSecret, acceptFingerprint });

export const workspaceOpen = (
  connectionId: string,
  password: string | null,
  sshSecret: string | null,
  acceptFingerprint: string | null,
) =>
  invoke<WorkspaceInfo>("workspace_open", { connectionId, password, sshSecret, acceptFingerprint });

/**
 * Cancels this window's `workspaceOpen` of the connection in flight (Cancel of a Connect,
 * #608): it rejects with `cancelled`, leaving nothing open (tunnel, connection). Does not wait
 * for it; nothing in flight is a no-op, and so is an open already over.
 */
export const workspaceOpenCancel = (connectionId: string) =>
  invoke<void>("workspace_open_cancel", { connectionId });

/** Concrete host aliases of ~/.ssh/config. */
export const sshHostsList = () => invoke<string[]>("ssh_hosts_list");

/** Opens the native file picker (from Rust); null when cancelled. */
export const filePick = (purpose: FilePurpose) => invoke<string | null>("file_pick", { purpose });

/**
 * Reads a TablePlus export with `password`; null when the picker is cancelled. The file
 * is picked in Rust; `reusePick` re-reads the last picked file instead (a retry after a
 * wrong password). Rejects with invalid "wrong password or corrupted file" or
 * "not a TablePlus export".
 */
export const importTablePlusPreview = (password: string, reusePick: boolean) =>
  invoke<ImportPreview | null>("import_tableplus_preview", { password, reusePick });

/** Saves the previewed items at `indexes`; rejects with notFound "import expired". */
export const importTablePlusCommit = (importId: string, indexes: number[]) =>
  invoke<ImportResult>("import_tableplus_commit", { importId, indexes });

/** Drops a previewed import that will not be committed (and its secrets). */
/** Drops a previewed import (null: none) and forgets the remembered export file. */
export const importTablePlusDiscard = (importId: string | null) =>
  invoke<void>("import_tableplus_discard", { importId });

export const workspaceClose = (workspaceId: string) =>
  invoke<void>("workspace_close", { workspaceId });

/** Closes the workspace's connections and opens them again, same parameters and id (#123). */
export const workspaceReconnect = (workspaceId: string) =>
  invoke<WorkspaceInfo>("workspace_reconnect", { workspaceId });

/** Bytes/s over the last 2 s; null when not counted (SQLite, MongoDB) or not known yet. */
export const workspaceThroughput = (workspaceId: string) =>
  invoke<Throughput | null>("workspace_throughput", { workspaceId });

export const schemasList = (workspaceId: string) =>
  invoke<string[]>("schemas_list", { workspaceId });

export const objectsList = (workspaceId: string, schema: string | null) =>
  invoke<DbObject[]>("objects_list", { workspaceId, schema });

/**
 * One page of a table. With a `pageId` (unique in the app), `tablePageCancel` can stop it:
 * it then rejects with `cancelled`.
 */
export const tablePage = (workspaceId: string, request: PageRequest, pageId?: string) =>
  invoke<ResultSet>("table_page", { workspaceId, request, pageId });

/**
 * Stops the page started with `pageId` (no-op once it ended): its statement is interrupted
 * on the browse connection, which is kept when the server confirms and rebuilt when not.
 */
export const tablePageCancel = (workspaceId: string, pageId: string) =>
  invoke<void>("table_page_cancel", { workspaceId, pageId });

/**
 * Above the exact count threshold (a setting) the count is an estimate; with filters it
 * is capped (estimate = the threshold beyond). With a `countId` (unique in the app),
 * `tableCountCancel` can stop it: it then rejects with `cancelled`.
 */
export const tableCount = (
  workspaceId: string,
  object: ObjectRef,
  filters: Filter[] = [],
  combine: FilterCombine = "and",
  countId?: string,
) => invoke<RowCount>("table_count", { workspaceId, object, filters, combine, countId });

/**
 * Stops the count started with `countId` (no-op once it ended): its statement is
 * interrupted on the browse connection, which stays usable.
 */
export const tableCountCancel = (workspaceId: string, countId: string) =>
  invoke<void>("table_count_cancel", { workspaceId, countId });

/**
 * The WHERE clause the grid's page uses for these filters (`WHERE …`, or "" without
 * filters): `sql` with its placeholders, `display` with the values written in for reading
 * only (the filter bar's SQL preview). Neither is ever run.
 */
export const filtersPreviewSql = (
  workspaceId: string,
  object: ObjectRef,
  filters: Filter[],
  combine: FilterCombine = "and",
) => invoke<WherePreview>("filters_preview_sql", { workspaceId, object, filters, combine });

/**
 * The filter with "the field at `path` equals `value`" added (`value` in Extended JSON):
 * "Filter by this value" of a document collection. Rejects with an `invalid` "filter: …"
 * error when the filter does not parse.
 */
export const documentsFilterWith = (filter: string, path: string[], value: string) =>
  invoke<string>("documents_filter_with", { filter, path, value });

/**
 * One page of a collection or view of documents: `limit` documents from `offset` of what
 * `query` selects (its own skip and limit apply first). `knownColumns`: the columns the
 * table view already shows, kept first. A page may hold fewer documents than asked
 * (`truncated`: continue at `offset + rows.length`). Rejects with invalid
 * "<field>: <detail>" (filter, project, sort, collation, hint, skip, limit, maxTimeMS)
 * before anything is sent, query when the server refuses or the time limit ran out,
 * cancelled (`documentsCancel`), notFound when the collection is gone.
 */
export const documentsPage = (
  workspaceId: string,
  object: ObjectRef,
  query: DocumentQuery,
  offset: number,
  limit: number,
  knownColumns: string[] = [],
) =>
  invoke<DocumentPage>("documents_page", {
    workspaceId,
    object,
    query,
    offset,
    limit,
    knownColumns,
  });

/**
 * How many documents `query` selects: the collection's estimate without a filter; with
 * one, exact up to the exact count threshold (a setting), an estimate of it beyond.
 */
export const documentsCount = (workspaceId: string, object: ObjectRef, query: DocumentQuery) =>
  invoke<RowCount>("documents_count", { workspaceId, object, query });

/** Top-level field names of a sample of the collection, `_id` first (at most 1000). */
export const documentsFields = (workspaceId: string, object: ObjectRef) =>
  invoke<string[]>("documents_fields", { workspaceId, object });

/**
 * The whole document whose `_id` is `id` (one of a page's `ids`), written in `format`.
 * Rejects with notFound when it is gone, invalid "id: …" for an empty or unreadable id.
 */
export const documentGet = (
  workspaceId: string,
  object: ObjectRef,
  id: string,
  format: DocFormat,
) => invoke<string>("document_get", { workspaceId, object, id, format });

/**
 * Cancels the document reads in flight on `object` (page, count, fields, document): they
 * reject with cancelled. Resolves once they returned (at once when there is none);
 * rejects when one still runs after 5 s.
 */
export const documentsCancel = (workspaceId: string, object: ObjectRef) =>
  invoke<void>("documents_cancel", { workspaceId, object });

/**
 * How the server runs the page `documentsPage(workspaceId, object, query, offset, limit)`
 * reads: the explain (executionStats) of that same find. One of the collection's reads:
 * `documentsCancel(workspaceId, object)` stops it.
 */
export const documentsExplain = (workspaceId: string, object: ObjectRef, query: DocumentQuery, offset: number, limit: number) =>
  invoke<ExplainResult>("documents_explain", { workspaceId, object, query, offset, limit });

/**
 * Exports the documents of a query (all, or the page shown) as JSON or CSV: the backend
 * checks the request (rejects before any dialog), opens the native save dialog itself, then
 * starts the job. Resolves null when the dialog is cancelled, else the started transfer; its
 * events arrive on `onEvent` (possibly before the promise resolves), `transferCancel` stops it.
 */
export const documentsExport = (workspaceId: string, request: DocExportRequest, onEvent: (e: TransferEvent) => void) => {
  const channel = new Channel<TransferEvent>();
  channel.onmessage = onEvent;
  return invoke<TransferStart | null>("documents_export", { workspaceId, request, onEvent: channel });
};

/**
 * The structure of a collection or view: indexes with their size and usage, validation,
 * options or view definition, statistics. A part the account may not read is listed in
 * `unavailable` (the rest is still there). One of the collection's reads:
 * `documentsCancel(workspaceId, object)` stops it. Rejects with notFound when the
 * collection does not exist, invalid for a name with a NUL.
 */
export const collectionInfo = (workspaceId: string, object: ObjectRef) =>
  invoke<CollectionInfo>("collection_info", { workspaceId, object });

/**
 * The statistics of a database; null when the account may not read them. Stopped by
 * `documentsCancel(workspaceId, { schema: database, name: "" })`.
 */
export const databaseStats = (workspaceId: string, database: string) =>
  invoke<DbStats | null>("database_stats", { workspaceId, database });

/**
 * The recent and favorite queries of `collection` in `database`, most recently used first.
 * `workspaceId` must be open on `connectionId` (else invalid): a workspace reaches its own
 * connection's queries only.
 */
export const mongoQueriesList = (
  workspaceId: string,
  connectionId: string,
  database: string,
  collection: string,
) => invoke<SavedMongoQuery[]>("mongo_queries_list", { workspaceId, connectionId, database, collection });

/**
 * Names saved query `id` as a favorite (saved or renamed; trimmed, 1 to 120 characters,
 * unique in its collection: else invalid "favorite name: …"), or makes it a recent query
 * again with `null`.
 */
export const mongoQueryFavorite = (
  workspaceId: string,
  connectionId: string,
  id: number,
  name: string | null,
) => invoke<void>("mongo_query_favorite", { workspaceId, connectionId, id, name });

/** Deletes the recent queries of `collection` in `database`; favorites stay. */
export const mongoQueriesClear = (
  workspaceId: string,
  connectionId: string,
  database: string,
  collection: string,
) => invoke<void>("mongo_queries_clear", { workspaceId, connectionId, database, collection });

/** Cached per workspace; `refresh` re-reads it from the database. */
export const tableInfo = (workspaceId: string, object: ObjectRef, refresh: boolean) =>
  invoke<TableInfo>("table_info", { workspaceId, object, refresh });

export const tableDdl = (workspaceId: string, object: ObjectRef) =>
  invoke<string>("table_ddl", { workspaceId, object });

/**
 * The SQL of each change, with literals inlined (display only, never run). Rejects with
 * invalid "change <i>: <reason>" (0-based) for a change that cannot be built.
 *
 * `database`, here and in the three calls below: the database the table tab was opened on
 * (`Workspace.database` then; null when none was known), always sent. Where the connection
 * switches database, the backend rejects with invalid (TAB_ON_OTHER_DATABASE) when the
 * workspace is on another one, before anything is built or run (#725).
 * `target`: the `WorkspaceInfo.target` the tab was opened on (null: none known); on every
 * engine the backend rejects with invalid (TAB_ON_OTHER_TARGET) when the workspace reaches
 * another server now, or when it is null (#768). Both go as `tab` (commands.rs `TabPlace`).
 */
export const changesPreview = (
  workspaceId: string,
  database: string | null,
  target: string | null,
  object: ObjectRef,
  changes: RowChange[],
) => invoke<string[]>("changes_preview", { workspaceId, tab: { database, target }, object, changes });

/**
 * Applies every change in one transaction on the browse connection (all or nothing).
 * Rejects with invalid "change <i>: <reason>" before running anything, cancelled (rolled
 * back), or connectionLost / connection (outcome unknown: COMMIT may have been sent or
 * was interrupted).
 *
 * Safe mode: without `confirmed`, a commit the connection's safe mode wants confirmed is
 * rejected with confirmationRequired (message: the change indices, "0,1") before anything
 * is built or run; re-send it with `confirmed = true` once the user confirmed. Only one
 * commit per workspace: another one while it runs rejects with invalid.
 *
 * `identity`: the `TableInfo.identity` of the table the changes were made on (null: none
 * known). The backend checks it inside the commit's transaction and rejects with invalid
 * (`isTableReplaced`, nothing written) when the table was dropped and created again under the
 * same name since, or (MySQL / MariaDB, SQLite) changed; null is rejected on an engine that
 * has identities (`isTableNotIdentified`) (#791). It also names the server it was read on: a
 * connection that reaches another server (or another SQLite file) now rejects with invalid
 * (`isServerChanged`, nothing written) (#790).
 */
export const changesApply = (
  workspaceId: string,
  database: string | null,
  target: string | null,
  object: ObjectRef,
  changes: RowChange[],
  identity: string | null,
  confirmed = false,
) => invoke<ApplyOutcome>("changes_apply", { workspaceId, tab: { database, target }, object, changes, confirmed, identity });

/** Cancels the workspace's commit in flight (no-op when none): it rejects with cancelled. */
export const changesCancel = (workspaceId: string) =>
  invoke<void>("changes_cancel", { workspaceId });

// ---- Structure editing (commands of plan 2026-12-08: structure_* in Task 7, table_action_*
// in Task 11). Only called when the workspace's capabilities have `structureEditing`.

/**
 * The exact SQL a structure commit of `ops` would run, planned on the structure read from
 * the database now; never executed. Rejects with invalid "change <i>: <reason>" (index in
 * `ops`), or invalid for the whole list ("nothing to change", a view).
 */
export const structurePreview = (
  workspaceId: string,
  database: string | null,
  target: string | null,
  object: ObjectRef,
  ops: AlterOp[],
) => invoke<StructurePreview>("structure_preview", { workspaceId, tab: { database, target }, object, ops });

/**
 * Plans `ops` again on the structure read now and runs them on the browse connection (all
 * or nothing on PostgreSQL and SQLite; one statement on MySQL / MariaDB). Rejects like
 * `structurePreview`, with confirmationRequired on a protected connection when not
 * `confirmed` (before anything is read), cancelled (`changesCancel`), or connectionLost /
 * connection / io (outcome unknown: the structure may or may not have changed).
 *
 * `approved`: the preview the user was shown (the whole `structurePreview()` result, as
 * received: statements, notes, transactional). The backend compares it with the preview of
 * the plan it makes now and, when they differ in any field (another statement, a warning
 * that appeared, no longer all or nothing), runs nothing and rejects with invalid
 * (`isStructureChanged`): the table changed since the preview, show the new one. Required:
 * the backend refuses a call without it, confirmed or not (#560); the store sends the plan
 * shown with every commit.
 */
export const structureApply = (
  workspaceId: string,
  database: string | null,
  target: string | null,
  object: ObjectRef,
  ops: AlterOp[],
  confirmed: boolean,
  approved: StructurePreview,
) => invoke<StructureOutcome>("structure_apply", { workspaceId, tab: { database, target }, object, ops, confirmed, approved });

/**
 * The exact SQL that truncating or dropping the table would run, planned on the table read
 * from the database now (a view is refused); never executed. Rejects with invalid for a
 * view, a system table or an option the engine does not have, or (#725, #768) when the workspace
 * is no longer on `database` / reaches another `target` than the table tab was opened on (or,
 * from the sidebar, the workspace's `database` and `target` read when the dialog opened, not at
 * confirm time). `tableActionApply` sends the same values and is refused the same way, right
 * before the statement.
 */
export const tableActionPreview = (
  workspaceId: string,
  database: string | null,
  target: string | null,
  object: ObjectRef,
  action: TableAction,
) => invoke<StructurePreview>("table_action_preview", { workspaceId, tab: { database, target }, object, action });

/**
 * Truncates or drops the table; rejects like `structureApply`. `approved` (the whole
 * `tableActionPreview()` result the dialog showed) is required, confirmed or not: when the
 * plan made now differs in any field, nothing runs (invalid, `isStructureChanged`).
 * connectionLost / connection: outcome unknown, the table may or may not have changed.
 *
 * `identity`: the `TableInfo.identity` the tab read, as for `changesApply` (required: null is
 * rejected, `isTableNotIdentified`). Rejects with invalid, nothing run, when the table was
 * dropped and created again since (`isTableReplaced`) or the connection reaches another server
 * (`isServerChanged`) (#791, #790), before the safe mode question.
 */
export const tableActionApply = (
  workspaceId: string,
  database: string | null,
  target: string | null,
  object: ObjectRef,
  action: TableAction,
  confirmed: boolean,
  identity: string | null,
  approved: StructurePreview,
) => invoke<StructureOutcome>("table_action_apply", {
    workspaceId,
    tab: { database, target },
    object,
    action,
    confirmed,
    identity,
    approved,
  });

// ---- end of structure editing

/** The whole value of a cell (text/JSON never cut); notFound when the row is gone. */
export const cellValue = (workspaceId: string, object: ObjectRef, key: RowKey, column: string) =>
  invoke<CellValue>("cell_value", { workspaceId, object, key, column });

/** `database` (PostgreSQL): open on that database instead of the workspace's current one. */
export const sqlSessionOpen = (workspaceId: string, database: string | null = null) =>
  invoke<string>("sql_session_open", { workspaceId, database });

export const sqlSessionClose = (sessionId: string) =>
  invoke<void>("sql_session_close", { sessionId });

/**
 * Runs statements, streaming ExecEvents to `onEvent`.
 * IMPORTANT: the end of the batch is the `batchFinished` event, NOT this promise
 * resolving. The promise settles after the backend sent `batchFinished` (or rejects
 * on a pre-flight error such as an unknown session or a query already running);
 * UI state must be driven by the events.
 * Safe mode: without `confirmed`, a batch the connection's safe mode wants confirmed
 * rejects with `confirmationRequired` before anything runs (no event is sent, not even
 * `batchFinished`); re-run it with `confirmed = true` once the user confirmed.
 */
export const sqlExecute = (
  sessionId: string,
  statements: string[],
  onEvent: (e: ExecEvent) => void,
  confirmed = false,
) => {
  const channel = new Channel<ExecEvent>();
  channel.onmessage = onEvent;
  return invoke<void>("sql_execute", { sessionId, statements, confirmed, onEvent: channel });
};

export const sqlCancel = (sessionId: string) => invoke<void>("sql_cancel", { sessionId });

/**
 * Cancels a file transfer (export, import or backup); resolves once it ended or after 5 s. The
 * transfer's own channel then reports `cancelled`. An unknown or finished job is a no-op.
 */
export const transferCancel = (jobId: string) => invoke<void>("transfer_cancel", { jobId });

/**
 * Exports rows to a file: the backend checks the request (rejects before any dialog when it
 * would refuse it), opens the native save dialog itself (no path goes through the webview),
 * then starts the job. Resolves `null` when the dialog is cancelled, else the started
 * transfer; its events then arrive on `onEvent` (possibly before the promise resolves:
 * keep them until the job id is known). `confirmed`: for a SQL result's export only.
 */
export const exportStart = (
  workspaceId: string,
  request: ExportRequest,
  onEvent: (e: TransferEvent) => void,
  confirmed = false,
) => {
  const channel = new Channel<TransferEvent>();
  channel.onmessage = onEvent;
  return invoke<TransferStart | null>("export_start", { workspaceId, request, confirmed, onEvent: channel });
};

/**
 * Opens the native open dialog (from the backend: no path goes through the webview) for a
 * CSV file to import into a table of the workspace, and previews it with the detected
 * options. Resolves `null` when the dialog is cancelled. The file stays usable by its
 * `importId`, for this workspace only, for 10 minutes.
 */
export const importCsvPick = (workspaceId: string) =>
  invoke<CsvPick | null>("import_csv_pick", { workspaceId });

/** The preview of the picked file read with other options. */
export const importCsvPreview = (workspaceId: string, importId: string, options: CsvReadOptions) =>
  invoke<CsvPreview>("import_csv_preview", { workspaceId, importId, options });

/** The SQL the import's confirmation shows: its first INSERT, then a comment for the rest. */
export const importCsvSqlPreview = (workspaceId: string, importId: string, request: ImportRequest) =>
  invoke<string[]>("import_csv_sql_preview", { workspaceId, importId, request });

/**
 * Imports the picked file in one transaction. Rejects before anything runs when the request
 * is refused, and with `confirmationRequired` on a connection whose safe mode confirms
 * writes: call again with `confirmed = true` once the user confirmed. The job's events then
 * arrive on `onEvent` (possibly before the promise resolves).
 */
export const importCsvStart = (
  workspaceId: string,
  importId: string,
  request: ImportRequest,
  onEvent: (e: TransferEvent) => void,
  confirmed = false,
) => {
  const channel = new Channel<TransferEvent>();
  channel.onmessage = onEvent;
  return invoke<TransferStart>("import_csv_start", { workspaceId, importId, request, confirmed, onEvent: channel });
};

// ---- Database backup (backup/; commands registered by Tasks 6 and 7 of the backup plan) ----

/** The Backup Tools settings: added folders and the tools found (scans again). */
export const backupTools = () => invoke<BackupToolsState>("backup_tools");

/**
 * Opens the native folder dialog (from the backend: no path goes through the webview) and
 * adds the folder. Resolves `null` when the dialog is cancelled; rejects (`invalid`) when the
 * folder holds no dump tool.
 */
export const backupToolsAddFolder = () => invoke<BackupToolsState | null>("backup_tools_add_folder");

/** Removes an added folder by its index in `BackupToolsState.folders`. */
export const backupToolsRemoveFolder = (index: number) =>
  invoke<BackupToolsState>("backup_tools_remove_folder", { index });

/** What a backup would do: the tool picked, warnings, the command (placeholders, no secret), the file name. */
export const backupPreview = (workspaceId: string, request: BackupRequest) =>
  invoke<BackupPreview>("backup_preview", { workspaceId, request });

/**
 * Backs up a database to a file: rejects with `confirmationRequired` on a protected
 * connection before anything else (call again with `confirmed = true` once the user
 * confirmed), then the backend opens the save dialog itself and starts the job. Resolves
 * `null` when the dialog is cancelled, else the started transfer; its events (with `step`,
 * then `log` at the end) arrive on `onEvent`, possibly before the promise resolves.
 */
export const backupStart = (
  workspaceId: string,
  request: BackupRequest,
  onEvent: (e: TransferEvent) => void,
  confirmed = false,
) => {
  const channel = new Channel<TransferEvent>();
  channel.onmessage = onEvent;
  return invoke<TransferStart | null>("backup_start", { workspaceId, request, confirmed, onEvent: channel });
};

/** Forgets the picked file (the import window closed without importing). */
export const importCsvDiscard = (workspaceId: string, importId: string) =>
  invoke<void>("import_csv_discard", { workspaceId, importId });

/**
 * The ER graph of `schema` (null = the engine's default), read on the dedicated SQL session
 * `sessionId` as its batch: `sqlCancel(sessionId)` stops it (rejects with `cancelled`), a
 * batch already running there makes it reject with `invalid`. Catalog reads only.
 */
export const schemaGraph = (sessionId: string, schema: string | null) =>
  invoke<SchemaGraph>("schema_graph", { sessionId, schema });

/** Longest suggested name `diagramExportSave` sends, in characters (the backend then keeps at most 200 bytes of it). */
export const DIAGRAM_EXPORT_NAME_MAX_CHARS = 120;

/**
 * Saves a rendered diagram image: `bytes` (a PNG or an SVG, 256 MiB at most) go as the raw
 * body, the format and the suggested file name (no extension, no path: the backend makes it
 * a plain file name ending in `.png` / `.svg`) as headers. The backend checks the image
 * before anything else (rejects with `invalid`), then opens the native save dialog over this
 * window. Resolves `null` when the dialog is cancelled, else the saved file's name and size.
 * Rejects with `invalid` while a save dialog of this command is open in the window, or while
 * the `diagrams` experimental flag is off.
 */
export const diagramExportSave = async (format: ImageFormat, name: string, bytes: Uint8Array) => {
  let encoded: string;
  try {
    encoded = encodeURIComponent(Array.from(name).slice(0, DIAGRAM_EXPORT_NAME_MAX_CHARS).join(""));
  } catch {
    // A lone surrogate cannot be encoded: reject like every other call, never throw.
    throw { kind: "invalid", message: "the file name is not valid text" };
  }
  return invoke<SavedFile | null>("diagram_export_save", bytes, {
    headers: { "x-tablemax-format": format, "x-tablemax-name": encoded },
  });
};

/** Sets the calling window's title (no JS permission needed: done in Rust). */
export const windowSetTitle = (title: string) => invoke<void>("window_set_title", { title });

/** Sets the interface size: the native zoom of the calling window's webview (1 = 100 %, clamped to 0.9–1.3 in Rust). */
export const windowSetZoom = (scale: number) => invoke<void>("window_set_zoom", { scale });

export const settingsGet = () => invoke<Settings>("settings_get");

/** Saves the settings; resolves with the stored value (out-of-range numbers clamped). */
export const settingsSet = (settings: Settings) => invoke<Settings>("settings_set", { settings });

/** Feature flags of the running app (MongoDB and Redis are experimental, see flags.rs). */
export const appFlags = () => invoke<AppFlags>("app_flags");

/** The app version (from the package info). */
export const appVersion = () => invoke<string>("app_version");

// ---- Updates (updates.rs): the plugin is called from Rust, never from the webview ----

/** The update policy, the last check, whether to ask about automatic checks now. No request. */
export const updateStatus = () => invoke<UpdateStatus>("update_status");

/**
 * `manual` ("Check Now"): reads the public manifest whatever the policy; rejects with
 * `connection` when it cannot. Otherwise only when an automatic check is due (policy "auto",
 * last check a day old): no request under "ask" or "off". `null`: up to date (or, automatic,
 * a skipped version).
 */
export const updateCheck = (manual: boolean) => invoke<UpdateInfo | null>("update_check", { manual });

/**
 * Downloads the update the last check found (installs that update in place only), checked
 * against the public key before it is kept. Resolves after the last event (`ready`,
 * `failed` or `cancelled`); rejects with `invalid` when there is nothing to download.
 */
export const updateDownload = (onEvent: (e: UpdateEvent) => void) => {
  const channel = new Channel<UpdateEvent>();
  channel.onmessage = onEvent;
  return invoke<void>("update_download", { onEvent: channel });
};

/** Stops the running update download (it reports `cancelled`). */
export const updateCancel = () => invoke<void>("update_cancel");

/**
 * Installs the downloaded update, then restarts the app (on Windows the installer does).
 * Warn about pending work and flush the session before calling it.
 */
export const updateInstall = () => invoke<void>("update_install");

/** Automatic checks no longer announce `version`. */
export const updateSkip = (version: string) => invoke<void>("update_skip", { version });

// ---- History, session and saved queries ----

export const historyList = (connectionId: string, search: string | null, limit: number) =>
  invoke<HistoryEntry[]>("history_list", { connectionId, search, limit });

/** Deletes one history entry of the connection (sidebar History, Delete). */
export const historyDelete = (connectionId: string, id: number) =>
  invoke<void>("history_delete", { connectionId, id });

export const historyClear = (connectionId: string) =>
  invoke<void>("history_clear", { connectionId });

/** Stores the session JSON as is (rejected above 5 MB). It must hold no secret. */
export const sessionSave = (json: string) => invoke<void>("session_save", { json });

/** The stored session text, or null; the caller validates the JSON and its version. */
export const sessionLoad = () => invoke<string | null>("session_load");

export const savedQueriesList = (connectionId: string) =>
  invoke<SavedQuery[]>("saved_queries_list", { connectionId });

export const savedQueryRead = (connectionId: string, name: string) =>
  invoke<string>("saved_query_read", { connectionId, name });

export const savedQueryWrite = (connectionId: string, name: string, sql: string) =>
  invoke<void>("saved_query_write", { connectionId, name, sql });

export const savedQueryRename = (connectionId: string, from: string, to: string) =>
  invoke<void>("saved_query_rename", { connectionId, from, to });

export const savedQueryDelete = (connectionId: string, name: string) =>
  invoke<void>("saved_query_delete", { connectionId, name });

// ---- Metrics boards (commands in boards.rs / manager.rs) ----

/** The boards saved for a connection, sorted by name. */
export const boardsList = (connectionId: string) =>
  invoke<BoardSummary[]>("boards_list", { connectionId });

export const boardGet = (boardId: string) => invoke<Board>("board_get", { boardId });

/**
 * Validates and saves the whole board (an empty `id` creates it). `changed`: it was saved
 * elsewhere since it was read; nothing was written and `v` is the saved version. A
 * refusal (`invalid`) about one widget carries its id in `widgetId`.
 */
export const boardSave = (board: Board) => invoke<BoardSaveOutcome>("board_save", { board });

export const boardDelete = (boardId: string) => invoke<void>("board_delete", { boardId });

/**
 * Opens a dedicated read-only session for a board tab (on the workspace's current
 * database); close it with `sqlSessionClose`, cancel a query with `sqlCancel`. Nothing but
 * `boardQuery` runs on it. The backend closes it with the workspace, on a reconnect and on
 * a database switch.
 */
export const boardSessionOpen = (workspaceId: string) =>
  invoke<string>("board_session_open", { workspaceId });

/**
 * Runs one widget query on a board session (one read statement, read-only transaction,
 * capped rows and cells, server time limit). Rejects with: `invalid` when it will not run
 * as it is (checked like a saved widget, or refused by the database as a write);
 * `confirmationRequired` under safe mode `confirmAll` unless `confirmed` (which covers
 * this text only); `query` for a time limit (`WIDGET_TIMED_OUT`), a query already running
 * on the session, or any other database error; `connectionLost` / `notFound` when the
 * session is gone; `cancelled` after `sqlCancel`.
 */
export const boardQuery = (sessionId: string, sql: string, confirmed = false) =>
  invoke<StatementOutcome>("board_query", { sessionId, sql, confirmed });

// ---- Completion catalog, routines and database switching ----

/** Tables, views and columns of a schema; cached 5 minutes per workspace and schema. */
export const catalogGet = (workspaceId: string, schema: string | null, refresh: boolean) =>
  invoke<Catalog>("catalog_get", { workspaceId, schema, refresh });

export const routinesList = (workspaceId: string, schema: string | null) =>
  invoke<DbRoutine[]>("routines_list", { workspaceId, schema });

/** PostgreSQL: the databases to switch to. MySQL: the schemas. SQLite: attached databases. */
export const databasesList = (workspaceId: string) =>
  invoke<string[]>("databases_list", { workspaceId });

/**
 * PostgreSQL only: the workspace's browsing moves to `database` (new SQL tabs use it too,
 * open ones keep theirs). Other engines reject with `invalid`; they switch schema.
 */
export const workspaceSwitchDatabase = (workspaceId: string, database: string) =>
  invoke<WorkspaceInfo>("workspace_switch_database", { workspaceId, database });

// ---- Users and privileges (read only, on the workspace's browse connection) ----

/** The server's accounts and roles; SQLite rejects with `invalid`. */
export const usersList = (workspaceId: string) => invoke<AccountList>("users_list", { workspaceId });

/** Attributes, role memberships and privileges of one account; `notFound` when it is gone. */
export const userDetail = (workspaceId: string, account: AccountRef) =>
  invoke<AccountDetail>("user_detail", { workspaceId, account });

/**
 * Stops the workspace's `usersList` / `userDetail` in flight: they reject with `cancelled`.
 * Only their own statement is interrupted, never a page, count or commit of the connection.
 * Resolves when none runs; rejects with `notFound` once the workspace is closed.
 */
export const usersCancel = (workspaceId: string) => invoke<void>("users_cancel", { workspaceId });

// ---- Key-value connections (Redis): keys, values, console ----
// A key is an ObjectRef { schema: "db<n>", name: <escaped key> } (see types.ts). The
// commands come with the Redis driver (plan redis-01, Tasks 4, 5 and 7).

/** Every logical database of the workspace with its key count, empty ones included. */
export const keyspaceList = (workspaceId: string) =>
  invoke<DbKeyspace[]>("keyspace_list", { workspaceId });

/** One bounded SCAN step of `schema` ("db<n>"); go on with the page's cursor until "0". */
export const keysScan = (workspaceId: string, schema: string, scan: KeyScan) =>
  invoke<KeyScanPage>("keys_scan", { workspaceId, schema, scan });

/** Type, TTL, size, encoding and memory of a key; notFound when it does not exist. */
export const keyInfo = (workspaceId: string, object: ObjectRef) =>
  invoke<KeyInfo>("key_info", { workspaceId, object });

/** One page of a hash, list, set, sorted set or stream; invalid for a string. */
export const keyValuePage = (workspaceId: string, object: ObjectRef, request: ValueRequest) =>
  invoke<ValuePage>("key_value_page", { workspaceId, object, request });

/** A string value: its first MiB, or with `full` up to the edit limit (16 MiB). */
export const keyStringValue = (workspaceId: string, object: ObjectRef, full: boolean) =>
  invoke<StringValue>("key_string_value", { workspaceId, object, full });

/**
 * Deletes a key (UNLINK); resolves false when it did not exist. Without `confirmed`, a
 * connection whose safe mode wants writes confirmed rejects with confirmationRequired
 * ("0") before anything is sent; the interface always confirms first and sends true.
 */
export const keyDelete = (workspaceId: string, object: ObjectRef, confirmed = false) =>
  invoke<boolean>("key_delete", { workspaceId, object, confirmed });

/**
 * The class of each console line (no server call). Rejects with invalid "<index>: <detail>"
 * for a line that does not parse.
 */
export const consoleCheck = (workspaceId: string, lines: string[]) =>
  invoke<CommandCheck[]>("console_check", { workspaceId, lines });

/**
 * Runs console lines on a dedicated session (`sqlSessionOpen`), streaming ConsoleEvents
 * to `onEvent`; stops at the first error. Like `sqlExecute`: the end is the
 * `batchFinished` event, not the promise. Before anything is sent it rejects with invalid
 * "<index>: <reason>" (a line that does not parse, a refused command) or
 * confirmationRequired (the indices to confirm); re-run with `confirmed = true` once the
 * user confirmed. Cancel with `sqlCancel`.
 */
export const consoleRun = (
  sessionId: string,
  lines: string[],
  confirmed: boolean,
  onEvent: (e: ConsoleEvent) => void,
) => {
  const channel = new Channel<ConsoleEvent>();
  channel.onmessage = onEvent;
  return invoke<void>("console_run", { sessionId, lines, confirmed, onEvent: channel });
};

/**
 * Really closes this window once its session was flushed (Rust held the close back). Like
 * the two calls below it acts on the calling window, which Rust takes from Tauri: no label
 * is sent, so a window cannot act on the close of another one.
 */
export const windowCloseConfirmed = () => invoke<void>("window_close_confirmed");

/**
 * Holds this window's pending close while the user is asked about pending grid changes (the
 * backend's fallback no longer closes the window). False when no close is pending.
 */
export const windowCloseHold = () => invoke<boolean>("window_close_hold");

/** The user kept this window: its pending close is dropped, the next one asks again. */
export const windowCloseCancelled = () => invoke<void>("window_close_cancelled");

/**
 * This page loaded: the backend closes whatever it still holds for this window (the
 * workspaces of a page that was reloaded) and answers with the window's label. Call it
 * once per page load, before anything opens a workspace: through `pageReady` (`pageLoad.ts`),
 * except Reload window, which closes before it reloads. No label is sent: Rust takes the
 * window from Tauri.
 */
export const windowReady = () => invoke<WindowReady>("window_ready");

/**
 * Brings forward the window that holds the connection and tells its page to show that
 * workspace; resolves false when no window holds it (open it then). The answer to a
 * `workspaceOpen` rejected with `openInOtherWindow`.
 */
export const windowShowConnection = (connectionId: string) =>
  invoke<boolean>("window_show_connection", { connectionId });

// ---- Frameless window (commands.rs): done in Rust so the capabilities stay at core:default ----

export const windowMinimize = () => invoke<void>("window_minimize");

/** Maximizes the window, or restores it when it is maximized; resolves to the new state. */
export const windowToggleMaximize = () => invoke<boolean>("window_toggle_maximize");

export const windowIsMaximized = () => invoke<boolean>("window_is_maximized");

/** Whether the window is in full screen (macOS hides the traffic lights there). */
export const windowIsFullscreen = () => invoke<boolean>("window_is_fullscreen");

/** Starts moving the window with the pressed mouse button (toolbar drag area). */
export const windowStartDrag = () => invoke<void>("window_start_drag");

/** Starts resizing the window from `direction` with the pressed mouse button. */
export const windowStartResize = (direction: ResizeDirection) =>
  invoke<void>("window_start_resize", { direction });

/** Asks the window to close: the same path as the system close (session flush, close_gate). */
export const windowClose = () => invoke<void>("window_close");

// ---- Process List (on a dedicated session from sqlSessionOpen, never the browse one) ----

/** The server's processes, without the list's own session; invalid on SQLite. */
export const processesList = (sessionId: string) =>
  invoke<ProcessList>("processes_list", { sessionId });

/**
 * The exact statements `processesKill` would send, one per target with its id (display only,
 * nothing sent). Rejects (invalid) for a target the last list of this session did not show.
 */
export const processesKillSql = (sessionId: string, targets: KillTarget[], action: KillAction) =>
  invoke<KillStatement[]>("processes_kill_sql", { sessionId, targets, action });

/**
 * Kills each target, independently (one outcome per target). `approved`: the `sql` of the
 * statements the confirmation showed for exactly these targets, in order (required with
 * `confirmed`; other statements reject with invalid, nothing sent). Unconfirmed on a
 * connection whose safe mode asks for it: rejects with confirmationRequired, nothing sent.
 */
export const processesKill = (
  sessionId: string,
  targets: KillTarget[],
  action: KillAction,
  confirmed: boolean,
  approved: string[] | null,
) => invoke<KillOutcome[]>("processes_kill", { sessionId, targets, action, confirmed, approved });
