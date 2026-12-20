import { expect, test } from "vitest";
import { isStructureChanged } from "./errors";
import type { AppError } from "./types";
import type {
  AccountDetail,
  AccountKind,
  AccountList,
  AccountRef,
  AppFlags,
  ApplyOutcome,
  Board,
  BoardSaveOutcome,
  BoardSummary,
  Catalog,
  Capabilities,
  CellValue,
  CollectionInfo,
  CommandCheck,
  CommandClass,
  ConnectionConfig,
  ConsoleEvent,
  DbKeyspace,
  DbStats,
  DocExportFormat,
  DocExportRequest,
  DocFormat,
  DocumentPage,
  DocumentQuery,
  DbRoutine,
  Dialect,
  DriverKind,
  ErrorKind,
  ExplainResult,
  ExecEvent,
  FilePurpose,
  HistoryEntry,
  ImportPreview,
  ImportResult,
  KeyInfo,
  KeyScan,
  KeyScanPage,
  EditValue,
  Limitation,
  PrivilegeScope,
  Via,
  Filter,
  FilterCombine,
  FilterOp,
  PageRequest,
  RedisSettings,
  RespReply,
  KillAction,
  KillOutcome,
  KillOutcomeKind,
  KillStatement,
  KillTarget,
  ProcessInfo,
  ProcessList,
  ResultSet,
  RowChange,
  SavedMongoQuery,
  SavedQuery,
  Settings,
  RowCount,
  SafeMode,
  SavedFile,
  SchemaGraph,
  SshAuth,
  SslMode,
  StatementOutcome,
  StringValue,
  IndexOwnerKind,
  TableInfo,
  Throughput,
  ValuePage,
  ValueRequest,
  WherePreview,
  Widget,
  WidgetKind,
  WidgetOptions,
  WorkspaceInfo,
  XAxis,
} from "./types";
import type { SessionSecurity, TlsState } from "./types";
import { RESIZE_DIRECTIONS, type ResizeDirection } from "./types";
import type { CsvPick, ExportRequest, ImportRequest, TransferEvent, TransferStart } from "./types";
import type { BackupPreview, BackupRequest, BackupToolsState, DumpTool } from "./types";
import type { DataFolderNotice, RepairNotice } from "./types";
import type {
  AlterOp,
  ColumnPatch,
  DdlNote,
  NewColumn,
  StructureOutcome,
  StructurePreview,
  TableAction,
} from "./types";
import type { WindowReady } from "./types";
import type { InstallMode, UpdateCheck, UpdateEvent, UpdateInfo, UpdateStatus } from "./types";

// Literal fixtures copied from the Rust serde tests (value.rs, manager.rs).
test("CellValue fixtures", () => {
  const cells: CellValue[] = [
    JSON.parse('{"t":"null"}'),
    JSON.parse('{"t":"bigInt","v":"18446744073709551615"}'),
    JSON.parse('{"t":"longText","v":{"preview":"é","len":10005}}'),
    JSON.parse('{"t":"bytes","v":{"len":3,"hexPreview":"dead00"}}'),
    JSON.parse('{"t":"absent"}'),
  ];
  const label = (c: CellValue) => (c.t === "bytes" ? c.v.hexPreview : c.t);
  expect(cells.map(label)).toEqual(["null", "bigInt", "longText", "dead00", "absent"]);
});

// Literal JSON from the Rust serde test doc_format_wire_names (driver/mongo/bson_value.rs).
test("DocFormat fixtures", () => {
  const formats: DocFormat[] = JSON.parse('["relaxedJson","canonicalJson","shell"]');
  expect(formats).toEqual(["relaxedJson", "canonicalJson", "shell"] satisfies DocFormat[]);
});

// Literal JSON from the Rust serde test document_query_wire_names (driver/mongo/query.rs).
test("DocumentQuery and DocumentPage fixtures", () => {
  const query: DocumentQuery = JSON.parse(
    `{"filter":"{a: 1}","project":"{a: 1}","sort":"{a: -1}","collation":"{locale: 'fr'}","hint":"a_1","skip":5,"limit":10,"maxTimeMs":2000}`,
  );
  expect(query).toEqual({
    filter: "{a: 1}",
    project: "{a: 1}",
    sort: "{a: -1}",
    collation: "{locale: 'fr'}",
    hint: "a_1",
    skip: 5,
    limit: 10,
    maxTimeMs: 2000,
  } satisfies DocumentQuery);

  const page: DocumentPage = JSON.parse(
    String.raw`{"columns":["_id","a"],"rows":[[{"t":"int","v":1},{"t":"text","v":"x"}]],"docs":[{"ejson":"{\n  \"_id\": 1,\n  \"a\": \"x\"\n}","size":23}],"ids":["{\"$numberInt\": \"1\"}"],"truncated":false,"columnsCapped":false}`,
  );
  expect(page).toEqual({
    columns: ["_id", "a"],
    rows: [
      [
        { t: "int", v: 1 },
        { t: "text", v: "x" },
      ],
    ],
    docs: [{ ejson: '{\n  "_id": 1,\n  "a": "x"\n}', size: 23 }],
    ids: ['{"$numberInt": "1"}'],
    truncated: false,
    columnsCapped: false,
  } satisfies DocumentPage);
  expect(page.rows[0]).toHaveLength(page.columns.length);
});

// Literal JSON from the Rust serde test collection_info_wire_names (driver/mongo/info.rs).
test("CollectionInfo and DbStats fixtures", () => {
  const info: CollectionInfo = JSON.parse(
    String.raw`{"kind":"table","stats":{"count":4,"size":400,"avgObjSize":100,"storageSize":4096,"nindexes":2,"totalIndexSize":8192,"capped":false},"indexes":[{"name":"a_1","keysEjson":"{\"a\": 1}","kind":"regular","unique":true,"sparse":false,"hidden":false,"ttlSeconds":60,"partialFilterEjson":null,"collationEjson":null,"sizeBytes":4096,"ops":null,"since":null,"idIndex":false,"cut":false}],"indexesCapped":false,"validatorEjson":null,"validatorCut":false,"validationLevel":"strict","validationAction":null,"optionsEjson":"{}","optionsCut":false,"viewOn":null,"pipelineEjson":null,"pipelineCut":false,"unavailable":[{"part":"indexUsage","refused":true,"message":"no"}]}`,
  );
  expect(info).toEqual({
    kind: "table",
    stats: {
      count: 4,
      size: 400,
      avgObjSize: 100,
      storageSize: 4096,
      nindexes: 2,
      totalIndexSize: 8192,
      capped: false,
    },
    indexes: [
      {
        name: "a_1",
        keysEjson: '{"a": 1}',
        kind: "regular",
        unique: true,
        sparse: false,
        hidden: false,
        ttlSeconds: 60,
        partialFilterEjson: null,
        collationEjson: null,
        sizeBytes: 4096,
        ops: null,
        since: null,
        idIndex: false,
        cut: false,
      },
    ],
    indexesCapped: false,
    validatorEjson: null,
    validatorCut: false,
    validationLevel: "strict",
    validationAction: null,
    optionsEjson: "{}",
    optionsCut: false,
    viewOn: null,
    pipelineEjson: null,
    pipelineCut: false,
    unavailable: [{ part: "indexUsage", refused: true, message: "no" }],
  } satisfies CollectionInfo);

  const stats: DbStats = JSON.parse(
    `{"collections":3,"dataSize":10,"storageSize":null,"indexes":4}`,
  );
  expect(stats).toEqual({
    collections: 3,
    dataSize: 10,
    storageSize: null,
    indexes: 4,
  } satisfies DbStats);
});

test("ExecEvent fixtures", () => {
  const events: ExecEvent[] = [
    { event: "statementStarted", data: { index: 2 } },
    { event: "batchFinished", data: { cancelled: true } },
    { event: "statementFailed", data: { index: 0, error: { kind: "cancelled", message: "query cancelled" } } },
    { event: "statementFinished", data: { index: 1, outcome: { result: null, rowsAffected: 3, elapsedMs: 4 } } },
  ];
  const f = events[3];
  if (f.event === "statementFinished") expect(f.data.outcome.rowsAffected).toBe(3);
  expect(events[2].event).toBe("statementFailed");
});

// driver/mod.rs extra_result_sets_are_additive_on_the_wire, manager.rs exec_event_serde_shape (#36).
test("StatementOutcome with several result sets, and the sets received before an error", () => {
  const several: StatementOutcome = JSON.parse(
    '{"result":{"columns":[{"name":"a","typeName":"int"}],"rows":[[{"t":"int","v":1}]],"truncated":false},' +
      '"rowsAffected":null,"elapsedMs":3,"more":[{"columns":[{"name":"a","typeName":"int"}],"rows":[[{"t":"int","v":1}]],"truncated":false}],"setsDropped":4}',
  );
  expect(several.more?.[0].rows[0][0]).toEqual({ t: "int", v: 1 });
  expect(several.setsDropped).toBe(4);
  const one: StatementOutcome = JSON.parse('{"result":null,"rowsAffected":3,"elapsedMs":4}');
  expect(one.more).toBeUndefined();
  const failed: ExecEvent = JSON.parse(
    '{"event":"statementFailed","data":{"index":1,"error":{"kind":"query","message":"boom"},' +
      '"received":{"result":{"columns":[],"rows":[],"truncated":false},"rowsAffected":null,"elapsedMs":2,' +
      '"more":[{"columns":[],"rows":[],"truncated":false}]}}}',
  );
  if (failed.event !== "statementFailed") throw new Error("statementFailed");
  expect(failed.data.received?.more).toHaveLength(1);
});

// transfer/mod.rs TransferEvent and TransferStart (transfer_event_serde_shape on the Rust side).
test("TransferEvent and TransferStart fixtures", () => {
  const events: TransferEvent[] = [
    JSON.parse('{"event":"progress","data":{"rows":256,"bytes":65536,"totalBytes":null}}'),
    JSON.parse('{"event":"finished","data":{"rows":2,"bytes":10,"notes":["1 selected row no longer exists"]}}'),
    JSON.parse('{"event":"failed","data":{"rows":3,"line":7,"error":{"kind":"query","message":"bad value"}}}'),
    JSON.parse('{"event":"cancelled","data":{"rows":0}}'),
  ];
  const [progress, finished, failed, cancelled] = events;
  if (progress.event === "progress") expect(progress.data.totalBytes).toBeNull();
  if (finished.event === "finished") expect(finished.data.notes).toEqual(["1 selected row no longer exists"]);
  if (failed.event === "failed") {
    expect(failed.data.line).toBe(7);
    expect(failed.data.error.kind).toBe("query");
  }
  if (cancelled.event === "cancelled") expect(cancelled.data.rows).toBe(0);
  expect(events.map((e) => e.event)).toEqual(["progress", "finished", "failed", "cancelled"]);
  // Every variant carries the rows done so far.
  expect(events.map((e) => e.data.rows)).toEqual([256, 2, 3, 0]);
  const start: TransferStart = JSON.parse('{"jobId":"j","fileName":"items.csv","path":"/home/u/items.csv"}');
  expect(Object.keys(start)).toEqual(["jobId", "fileName", "path"]);
});

// transfer/mod.rs transfer_event_serde_shape: a backup's step and tool log (absent for an
// export or an import, so optional here).
test("TransferEvent with a step and a log (backup)", () => {
  const events: TransferEvent[] = [
    JSON.parse('{"event":"progress","data":{"rows":0,"bytes":4096,"totalBytes":8192,"step":"Compressing"}}'),
    JSON.parse('{"event":"finished","data":{"rows":0,"bytes":10,"notes":[],"log":["pg_dump: dumping contents of table \\"public.t\\""]}}'),
    JSON.parse('{"event":"failed","data":{"rows":0,"line":null,"error":{"kind":"auth","message":"password refused"},"log":["a","b"]}}'),
  ];
  const [progress, finished, failed] = events;
  if (progress.event === "progress") expect(progress.data.step).toBe("Compressing");
  if (finished.event === "finished") expect(finished.data.log).toEqual(['pg_dump: dumping contents of table "public.t"']);
  if (failed.event === "failed") expect(failed.data.log).toEqual(["a", "b"]);
  expect(events.every((e) => e.data.rows === 0)).toBe(true);
});

// backup/mod.rs dump_tool_serde_shape and backup_preview_serde_shape (same JSON).
test("DumpTool, BackupToolsState and BackupPreview fixtures", () => {
  const tool: DumpTool = JSON.parse(
    '{"id":"0123456789abcdef","kind":"pgDump","flavor":"postgres","version":"16.2","path":"/usr/lib/postgresql/16/bin/pg_dump","source":"known"}',
  );
  expect(tool).toEqual({
    id: "0123456789abcdef",
    kind: "pgDump",
    flavor: "postgres",
    version: "16.2",
    path: "/usr/lib/postgresql/16/bin/pg_dump",
    source: "known",
  } satisfies DumpTool);
  const kinds: DumpTool["kind"][] = ["pgDump", "mysqlDump", "mariadbDump"];
  const flavors: DumpTool["flavor"][] = ["postgres", "mysql", "mariadb"];
  const sources: DumpTool["source"][] = ["folder", "path", "known"];
  expect([kinds, flavors, sources].map((l) => l.length)).toEqual([3, 3, 3]);
  const state: BackupToolsState = { pgDumpMinMajor: 12, folders: ["/opt/pg/bin"], tools: [tool] };
  expect(Object.keys(state).sort()).toEqual(["folders", "pgDumpMinMajor", "tools"]);
  const preview: BackupPreview = JSON.parse(
    `{"serverVersion":"16.4","flavor":"postgres","tool":${JSON.stringify(tool)},"alternatives":[],"warnings":["w"],"command":"pg_dump --file='<output file>'","fileName":"shop-20261220-101500.dump","missing":null}`,
  );
  expect(preview).toEqual({
    serverVersion: "16.4",
    flavor: "postgres",
    tool,
    alternatives: [],
    warnings: ["w"],
    command: "pg_dump --file='<output file>'",
    fileName: "shop-20261220-101500.dump",
    missing: null,
  } satisfies BackupPreview);
  const missing: BackupPreview = {
    ...preview,
    flavor: null,
    tool: null,
    command: null,
    missing: { kind: "pgDump", minVersion: "16", serverVersion: "16.4" },
  };
  expect(missing.missing?.minVersion).toBe("16");
});

// backup/mod.rs backup_request_defaults reads this JSON ("every field, as the window sends it").
test("BackupRequest fixture", () => {
  const request: BackupRequest = {
    database: null,
    tables: [{ schema: "public", name: "orders" }],
    content: "schemaOnly",
    format: "plain",
    gzip: true,
    toolId: "0123456789abcdef",
    pg: { noOwner: true, noPrivileges: true, create: true, clean: true },
    mysql: { routines: false, events: true, singleTransaction: false, gtid: true, createDatabase: true },
    stamp: "20261220-101500",
  };
  expect(JSON.parse(JSON.stringify(request))).toEqual({
    database: null,
    tables: [{ schema: "public", name: "orders" }],
    content: "schemaOnly",
    format: "plain",
    gzip: true,
    toolId: "0123456789abcdef",
    pg: { noOwner: true, noPrivileges: true, create: true, clean: true },
    mysql: { routines: false, events: true, singleTransaction: false, gtid: true, createDatabase: true },
    stamp: "20261220-101500",
  });
  const contents: BackupRequest["content"][] = ["full", "schemaOnly", "dataOnly"];
  const formats: BackupRequest["format"][] = ["custom", "plain", "sqliteFile"];
  expect([contents.length, formats.length]).toEqual([3, 3]);
});

// Literal JSON of the Rust serde test explain_wire_names (driver/mongo/explain.rs).
test("ExplainResult fixture", () => {
  const r: ExplainResult = JSON.parse(
    '{"summary":{"returned":1,"docsExamined":2,"keysExamined":null,"millis":3,"indexes":["a_1"],"collectionScan":false,"inMemorySort":true,"summarised":true},"plan":[{"depth":0,"stage":"IXSCAN","index":"a_1"}],"planCut":false,"textsCut":false,"rawEjson":"{}","rawCut":false,"replyBytes":5,"stopped":null}',
  );
  expect(r).toEqual({
    summary: {
      returned: 1,
      docsExamined: 2,
      keysExamined: null,
      millis: 3,
      indexes: ["a_1"],
      collectionScan: false,
      inMemorySort: true,
      summarised: true,
    },
    plan: [{ depth: 0, stage: "IXSCAN", index: "a_1" }],
    planCut: false,
    textsCut: false,
    rawEjson: "{}",
    rawCut: false,
    replyBytes: 5,
    stopped: null,
  } satisfies ExplainResult);
});

// The JSON the Rust tests export_wire_names (driver/mongo/export.rs) and
// requests_take_no_path_and_are_checked (transfer/documents.rs) read.
test("DocExportRequest fixtures", () => {
  const requests: DocExportRequest[] = [
    {
      object: { schema: "db", name: "orders" },
      query: { filter: "{a: 1}", project: "", sort: "", collation: "", hint: "", skip: null, limit: null, maxTimeMs: null },
      scope: { kind: "all" },
      format: { kind: "csv", fields: ["_id", "a"] },
    },
    {
      object: { schema: null, name: "orders" },
      query: { filter: "", project: "", sort: "", collation: "", hint: "", skip: null, limit: null, maxTimeMs: null },
      scope: { kind: "page", offset: 50, limit: 25 },
      format: { kind: "jsonCanonical" },
    },
  ];
  expect(JSON.parse(JSON.stringify(requests[0]))).toEqual({
    object: { schema: "db", name: "orders" },
    query: { filter: "{a: 1}", project: "", sort: "", collation: "", hint: "", skip: null, limit: null, maxTimeMs: null },
    scope: { kind: "all" },
    format: { kind: "csv", fields: ["_id", "a"] },
  });
  expect(requests[1].scope).toEqual({ kind: "page", offset: 50, limit: 25 });
  const formats: DocExportFormat[] = [{ kind: "jsonRelaxed" }, { kind: "jsonCanonical" }, { kind: "csv", fields: [] }];
  expect(formats.map((f) => f.kind)).toEqual(["jsonRelaxed", "jsonCanonical", "csv"]);
});

// transfer/import.rs ImportRequest and CsvPick: the same JSON as its Rust tests
// requests_reject_unknown_fields and pick_serde_shape.
test("ImportRequest and CsvPick fixtures", () => {
  const request: ImportRequest = JSON.parse(
    '{"options":{"delimiter":";","quote":"\\"","encoding":"windows1252","header":true},"nullText":"\\\\N","target":{"kind":"existing","object":{"schema":"public","name":"items"}},"mapping":[{"column":"id","field":0},{"column":"name","field":2}]}',
  );
  expect(request.options).toEqual({ delimiter: ";", quote: '"', encoding: "windows1252", header: true });
  expect(request.nullText).toBe("\\N");
  expect(request.target).toEqual({ kind: "existing", object: { schema: "public", name: "items" } });
  expect(request.mapping[1]).toEqual({ column: "name", field: 2 });
  const pick: CsvPick = JSON.parse(
    '{"importId":"i","fileName":"items.csv","encodingCertain":true,"preview":{"options":{"delimiter":",","quote":"\\"","encoding":"utf8","header":true},"headers":["id"],"rows":[["1"]],"lines":[2],"sizeBytes":5,"headerIssues":[],"problem":null,"truncated":false,"inferred":["integer"]}}',
  );
  expect(Object.keys(pick)).toEqual(["importId", "fileName", "encodingCertain", "preview"]);
  expect(Object.keys(pick.preview)).toEqual([
    "options",
    "headers",
    "rows",
    "lines",
    "sizeBytes",
    "headerIssues",
    "problem",
    "truncated",
    "inferred",
  ]);
  expect(pick.preview.lines).toEqual([2]);
  expect(pick.preview.inferred).toEqual(["integer"]);
  // transfer/import.rs new_table_requests: a new table.
  const created: ImportRequest = JSON.parse(
    '{"options":{"delimiter":",","quote":"\\"","encoding":"utf8","header":true},"nullText":"","target":{"kind":"new","object":{"schema":"public","name":"people"},"columns":[{"name":"name","typeSql":"text"},{"name":"age","typeSql":"integer"}],"idColumn":true},"mapping":[{"column":"name","field":0},{"column":"age","field":1}]}',
  );
  expect(created.target).toEqual({
    kind: "new",
    object: { schema: "public", name: "people" },
    columns: [
      { name: "name", typeSql: "text" },
      { name: "age", typeSql: "integer" },
    ],
    idColumn: true,
  });
});

// transfer/export.rs ExportRequest: the same JSON as its Rust test request_shapes.
test("ExportRequest fixtures", () => {
  const requests: ExportRequest[] = [
    JSON.parse(
      '{"source":{"kind":"table","object":{"schema":"public","name":"items"},"columns":["id","name"],"filters":[{"column":"id","op":"gt","values":["5"]}],"combine":"or","sort":["name","desc"]},"format":{"kind":"csv","delimiter":";","header":true,"nullText":"\\\\N","lineBreak":"lf","bom":true}}',
    ),
    JSON.parse(
      '{"source":{"kind":"page","request":{"object":{"schema":null,"name":"items"},"limit":300,"offset":600,"sort":null,"filters":[],"combine":"and"},"columns":[]},"format":{"kind":"json"}}',
    ),
    JSON.parse(
      '{"source":{"kind":"rows","object":{"schema":"app","name":"items"},"columns":["id"],"keys":[[["id",{"t":"int","v":1}]],[["id",{"t":"int","v":2}]]]},"format":{"kind":"sql","table":null,"rowsPerStatement":100,"dropTable":true,"createTable":true}}',
    ),
    JSON.parse(
      '{"source":{"kind":"sqlResult","sessionId":"s1","sql":"SELECT id, name FROM items","columns":[1,0]},"format":{"kind":"sql","table":{"schema":null,"name":"copy"},"rowsPerStatement":50,"dropTable":false,"createTable":false}}',
    ),
  ];
  const [table, page, rows, result] = requests;
  if (result.source.kind === "sqlResult")
    expect([result.source.sessionId, result.source.sql, result.source.columns]).toEqual([
      "s1",
      "SELECT id, name FROM items",
      [1, 0],
    ]);
  if (table.source.kind === "table") expect(table.source.sort).toEqual(["name", "desc"]);
  if (table.format.kind === "csv") expect([table.format.delimiter, table.format.nullText]).toEqual([";", "\\N"]);
  if (page.source.kind === "page") expect(page.source.request.offset).toBe(600);
  if (rows.source.kind === "rows") expect(rows.source.keys[1]).toEqual([["id", { t: "int", v: 2 }]]);
  if (rows.format.kind === "sql") expect(rows.format.rowsPerStatement).toBe(100);
  expect(requests.map((r) => [r.source.kind, r.format.kind])).toEqual([
    ["table", "csv"],
    ["page", "json"],
    ["rows", "sql"],
    ["sqlResult", "sql"],
  ]);
});

test("WorkspaceInfo, RowCount and ConnectionConfig fixtures", () => {
  const info: WorkspaceInfo = JSON.parse(
    '{"workspaceId":"w","connectionId":"c","dialect":"sqlite","serverVersion":"3","database":null,' +
      '"security":{"tls":"notApplicable","sshTunnel":false},"target":"0f3a",' +
      '"capabilities":{"keyValue":false,"sqlEditor":true,"gridEditing":true,"routines":true,"ddl":true,"foreignKeys":true,' +
      '"documents":false,"databaseSwitch":false,"throughput":false,"structureEditing":false,"boards":false,"diagrams":false,' +
      '"users":false,"processes":false,"backup":false}}',
  );
  expect(info.dialect).toBe("sqlite");
  // #768: the opaque target a table tab records and sends back with its commits.
  expect(info.target).toBe("0f3a");
  const caps: Capabilities = info.capabilities;
  expect(caps).toEqual({
    keyValue: false,
    sqlEditor: true,
    gridEditing: true,
    routines: true,
    ddl: true,
    foreignKeys: true,
    documents: false,
    databaseSwitch: false,
    throughput: false,
    structureEditing: false,
    boards: false,
    // What a workspace reports without TABLEMAX_EXPERIMENTAL=diagrams.
    diagrams: false,
    users: false,
    processes: false,
    // Off everywhere until the backup plan's Task 12.
    backup: false,
  });
  const docs: WorkspaceInfo = { ...info, dialect: null, capabilities: { ...caps, documents: true } };
  expect(docs.dialect).toBeNull();
  expect(info.database).toBeNull();
  const security: SessionSecurity = info.security;
  expect(security).toEqual({ tls: "notApplicable", sshTunnel: false });
  // Every TlsState of driver/tls.rs (its serde test negotiated_state_follows_the_handshake_not_the_mode).
  const states: TlsState[] = ["verified", "verifiedCa", "unverified", "off", "notApplicable", "unknown"];
  expect(states).toHaveLength(6);
  const n: RowCount = { t: "estimate", v: 5 };
  expect(n.t).toBe("estimate");
  const c: ConnectionConfig = {
    id: "",
    name: "n",
    color: "swatch-2",
    envTag: "prod",
    kind: "mariaDb",
    host: "h",
    port: 3306,
    user: "u",
    database: null,
    sqlitePath: null,
    passwordMode: "none",
    group: null,
    ssl: { mode: "verifyFull", caFile: "/ca.pem", certFile: null, keyFile: null },
    ssh: null,
  };
  expect(Object.keys(c)).toContain("envTag");
});

test("RepairNotice: connection names only (store::RepairNotice, #483)", () => {
  const n: RepairNotice = JSON.parse('{"repaired":["Prod"],"check":[],"rebuilt":[{"name":"Prod","host":"db.example.com"}]}');
  expect(Object.keys(n).sort()).toEqual(["check", "rebuilt", "repaired"]);
  expect(Object.keys(n.rebuilt[0]).sort()).toEqual(["host", "name"]);
});

test("DataFolderNotice: problem and folder (store::DataFolderNotice, #593)", () => {
  // Literal JSON as store::data_folder serialises it (`notice_serde_shape`).
  const n: DataFolderNotice = JSON.parse('{"problem":"diskFull","folder":"/home/demo/.local/share/app"}');
  expect(Object.keys(n).sort()).toEqual(["folder", "problem"]);
  const problems: DataFolderNotice["problem"][] = ["readOnly", "diskFull", "locked", "unreadable", "damaged"];
  expect(problems).toContain(n.problem);
});

// Literal JSON of ConnectionConfig with SSL and SSH, as store.rs serialises it
// (ssh_settings_serde_shape_is_camel_case).
test("ConnectionConfig with ssl and ssh settings", () => {
  const c: ConnectionConfig = JSON.parse(`{
    "id":"x","name":"n","color":"swatch-1","envTag":"dev","kind":"postgres",
    "host":"pg16","port":5432,"user":"postgres","database":"tablemax_demo","sqlitePath":null,
    "passwordMode":"keyring","group":null,
    "ssl":{"mode":"verifyCa","caFile":"/ca.pem","certFile":"/c.pem","keyFile":"/k.pem"},
    "ssh":{"host":"bastion","port":2222,"user":"tunnel","auth":"key","keyFile":"/id","secretMode":"ask"}
  }`);
  const modes: SslMode[] = ["disable", "prefer", "require", "verifyCa", "verifyFull"];
  const auths: SshAuth[] = ["password", "key", "agent"];
  expect(modes).toContain(c.ssl.mode);
  expect(auths).toContain(c.ssh?.auth);
  expect(c.ssh?.secretMode).toBe("ask");
  expect(c.ssl.keyFile).toBe("/k.pem");
  const purposes: FilePurpose[] = ["caCert", "clientCert", "clientKey", "sshKey", "tableplusExport", "sqlite"];
  expect(purposes).toHaveLength(6);
  const kinds: ErrorKind[] = ["hostKeyUnknown", "hostKeyChanged"];
  expect(kinds).toHaveLength(2);
});

test("ResultSet carries the truncated flag", () => {
  const r: ResultSet = JSON.parse(
    '{"columns":[{"name":"g","typeName":"int8"}],"rows":[[{"t":"int","v":1}]],"truncated":true}',
  );
  expect(r.truncated).toBe(true);
});

// import/mod.rs ImportPreview / ImportResult (camelCase; tests/tableplus_import.rs checks
// "importId" and "hasPassword" on the wire).
test("ImportPreview and ImportResult", () => {
  const p: ImportPreview = JSON.parse(`{
    "importId":"i","warnings":[{"entry":"k","message":"m"}],
    "items":[{"index":0,"hasPassword":true,"hasSshSecret":false,"duplicateOf":null,
      "config":{"id":"","name":"n","color":"swatch-1","envTag":"local","kind":"sqlite",
        "host":"","port":0,"user":"","database":null,"sqlitePath":"/x.db",
        "passwordMode":"none","group":null,
        "ssl":{"mode":"prefer","caFile":null,"certFile":null,"keyFile":null},"ssh":null}}]
  }`);
  expect(p.items[0].hasPassword).toBe(true);
  expect(p.warnings[0].entry).toBe("k");
  const r: ImportResult = JSON.parse('{"saved":[],"warnings":[]}');
  expect(r.saved).toEqual([]);
});

// driver/meta.rs TableInfo / ColumnInfo / IndexInfo / ForeignKeyInfo (camelCase).
test("TableInfo", () => {
  const t: TableInfo = JSON.parse(`{
    "object":{"schema":"public","name":"order"},"kind":"table",
    "columns":[{"name":"amount","typeName":"numeric(12,2)","baseType":"numeric","nullable":true,
      "default":"0","autoIncrement":false,"generated":false,"binary":false,"comment":null},
      {"name":"data","typeName":"bytea","baseType":"bytea","nullable":true,"default":null,
      "autoIncrement":false,"generated":false,"binary":true,"comment":null}],
    "primaryKey":["id"],
    "indexes":[{"name":"order_pkey","columns":["id"],"unique":true,"primary":true,"definition":null,
      "owner":{"kind":"primaryKey","name":"order_pkey","table":null}},
      {"name":"order_no_uidx","columns":["no"],"unique":true,"primary":false,"definition":null,
      "owner":{"kind":"foreignKey","name":"line_no_fkey","table":{"schema":"sales","name":"line"}}},
      {"name":"order_amount_idx","columns":["amount"],"unique":false,"primary":false,
      "definition":null,"owner":null}],
    "foreignKeys":[{"name":"f","columns":["parent_id"],"refSchema":null,"refTable":"parent",
      "refColumns":["id"],"onUpdate":"NO ACTION","onDelete":"CASCADE"}],
    "rowKey":["id"],"hasRowid":false,"identity":"16384"
  }`);
  expect(t.identity).toBe("16384");
  // driver/query.rs TablePage: the rows, flattened, and the table's identity read just before them (#791).
  const page: ResultSet = JSON.parse('{"columns":[],"rows":[],"truncated":false,"tableIdentity":"16384"}');
  expect(page.tableIdentity).toBe("16384");
  expect(t.columns[0].baseType).toBe("numeric");
  expect(t.columns.map((c) => c.binary)).toEqual([false, true]);
  expect(t.foreignKeys[0].onDelete).toBe("CASCADE");
  expect(t.rowKey).toEqual(["id"]);
  const kinds: IndexOwnerKind[] = ["primaryKey", "unique", "exclusion", "foreignKey", "parentIndex"];
  expect(t.indexes.map((i) => i.owner?.kind ?? null)).toEqual([kinds[0], kinds[3], null]);
  expect(t.indexes[1].owner?.table).toEqual({ schema: "sales", name: "line" });
});

// driver/query.rs Filter / FilterOp and driver/mod.rs PageRequest (query.rs serde_shapes).
test("Filter and PageRequest", () => {
  const ops: FilterOp[] = [
    "eq", "neq", "lt", "gt", "lte", "gte", "in", "notIn", "between", "notBetween",
    "like", "notLike", "ilike", "contains", "notContains", "isNull", "isNotNull", "raw",
  ];
  expect(ops).toHaveLength(18);
  const f: Filter = JSON.parse('{"column":null,"op":"notContains","values":["x"]}');
  expect(f.column).toBeNull();
  const req: PageRequest = {
    object: { schema: null, name: "t" },
    limit: 300,
    offset: 0,
    sort: ["a", "desc"],
    filters: [f],
    combine: "or",
  };
  expect(Object.keys(req)).toEqual(["object", "limit", "offset", "sort", "filters", "combine"]);
  // query.rs FilterCombine: camelCase unit variants, And by default (absent on the wire).
  const combines: FilterCombine[] = ["and", "or"];
  expect(combines).toEqual(["and", "or"]);
});

// driver/dml.rs serde_shapes: EditValue, RowKey pairs, RowChange, ApplyOutcome.
test("EditValue, RowChange and ApplyOutcome", () => {
  const values: EditValue[] = [JSON.parse('{"t":"text","v":"x"}'), JSON.parse('{"t":"default"}'), { t: "null" }];
  expect(values.map((v) => v.t)).toEqual(["text", "default", "null"]);
  const changes: RowChange[] = JSON.parse(`[
    {"kind":"update","key":[["id",{"t":"int","v":7}],["code",{"t":"text","v":"a'b"}]],
     "set":[["amount",{"t":"text","v":"12.30"}],["note",{"t":"null"}]]},
    {"kind":"insert","values":[["id",{"t":"default"}]]},
    {"kind":"delete","key":[["data",{"t":"bytes","v":{"len":1,"hexPreview":"00"}}]]}
  ]`);
  const u = changes[0];
  if (u.kind === "update") expect(u.key[1]).toEqual(["code", { t: "text", v: "a'b" }]);
  expect(changes.map((c) => c.kind)).toEqual(["update", "insert", "delete"]);
  const o: ApplyOutcome = JSON.parse(`{
    "applied":false,"affected":[1,0],"failedIndex":1,
    "error":{"kind":"query","message":"the row was deleted or its key changed since it was loaded"}
  }`);
  expect(o.failedIndex).toBe(1);
  expect(o.error?.kind).toBe("query");
});

// settings.rs Settings (camelCase; theme is "system" | "light" | "dark").
test("Settings", () => {
  const s: Settings = JSON.parse(`{
    "version":1,"theme":"dark","editorFontFamily":"","editorFontSize":13,"pageSize":300,
    "exactCountThreshold":500000,"autoLimitDefault":false,"autoLimitValue":1000,
    "keymap":{"run":"Mod-Enter"},"interfaceScale":1.15,"dataFontSize":14,"useSystemTitleBar":true,
    "updateCheck":"auto"
  }`);
  expect(s.theme).toBe("dark");
  expect(s.keymap.run).toBe("Mod-Enter");
  expect(s.interfaceScale).toBe(1.15);
  expect(s.dataFontSize).toBe(14);
  expect(s.useSystemTitleBar).toBe(true);
  expect(Object.keys(s).sort()).toEqual([
    "autoLimitDefault",
    "autoLimitValue",
    "dataFontSize",
    "editorFontFamily",
    "editorFontSize",
    "exactCountThreshold",
    "interfaceScale",
    "keymap",
    "pageSize",
    "theme",
    "updateCheck",
    "useSystemTitleBar",
    "version",
  ]);
  expect(s.updateCheck).toBe("auto");
});

// updates.rs UpdateStatus, UpdateInfo, InstallMode, UpdateEvent (updates::tests::wire_shapes).
test("Updates", () => {
  const policies: UpdateCheck[] = JSON.parse('["ask","auto","off"]');
  expect(policies).toHaveLength(3);
  const status: UpdateStatus = JSON.parse('{"policy":"ask","lastCheck":5,"askNow":true,"currentVersion":"0.2.0"}');
  expect(Object.keys(status).sort()).toEqual(["askNow", "currentVersion", "lastCheck", "policy"]);
  expect(status.askNow).toBe(true);
  const info: UpdateInfo = JSON.parse(`{"version":"0.3.0","currentVersion":"0.2.0","date":null,"notes":"n",
    "install":{"kind":"downloadPage","url":"https://github.com/Cemoche/tablemax/releases/tag/v0.3.0"}}`);
  expect(Object.keys(info).sort()).toEqual(["currentVersion", "date", "install", "notes", "version"]);
  const modes: InstallMode[] = [
    JSON.parse('{"kind":"inPlace"}'),
    info.install,
    JSON.parse('{"kind":"unsupported","reason":"r"}'),
  ];
  const describe = (m: InstallMode) => (m.kind === "downloadPage" ? m.url : m.kind === "unsupported" ? m.reason : m.kind);
  expect(modes.map(describe)).toEqual(["inPlace", "https://github.com/Cemoche/tablemax/releases/tag/v0.3.0", "r"]);
  const events: UpdateEvent[] = [
    JSON.parse('{"event":"progress","data":{"downloaded":300000,"total":600100}}'),
    JSON.parse('{"event":"progress","data":{"downloaded":5,"total":null}}'),
    JSON.parse('{"event":"ready"}'),
    JSON.parse('{"event":"failed","data":{"error":{"kind":"connection","message":"x"}}}'),
    JSON.parse('{"event":"cancelled"}'),
  ];
  const label = (e: UpdateEvent) =>
    e.event === "progress" ? `${e.data.downloaded}/${e.data.total}` : e.event === "failed" ? e.data.error.kind : e.event;
  expect(events.map(label)).toEqual(["300000/600100", "5/null", "ready", "connection", "cancelled"]);
});

// store.rs SafeMode and ConnectionConfig.safeMode (safety.rs serde_names), error.rs
// ConfirmationRequired.
test("Safe mode", () => {
  const modes: SafeMode[] = JSON.parse('["off","confirmAll","confirmWrites"]');
  expect(modes).toHaveLength(3);
  const c: ConnectionConfig = JSON.parse(`{
    "id":"x","name":"n","color":"swatch-1","envTag":"prod","kind":"postgres",
    "host":"h","port":5432,"user":"u","database":null,"sqlitePath":null,
    "passwordMode":"ask","group":null,
    "ssl":{"mode":"prefer","caFile":null,"certFile":null,"keyFile":null},"ssh":null,
    "safeMode":"confirmAll"
  }`);
  expect(c.safeMode).toBe("confirmAll");
  // Default (by tag), and configs saved before safe mode existed.
  const legacy: ConnectionConfig = { ...c, safeMode: null };
  expect(legacy.safeMode).toBeNull();
  const kind: ErrorKind = "confirmationRequired";
  const e = JSON.parse('{"kind":"confirmationRequired","message":"0,2"}');
  expect(e.kind).toBe(kind);
});

// Literal JSON from the Rust serde test saved_mongo_query_wire_shape (mongo_queries.rs).
test("SavedMongoQuery (mongo_queries_list)", () => {
  const entry: SavedMongoQuery = JSON.parse(
    '{"id":3,"query":{"filter":"{a: 1}","project":"","sort":"","collation":"","hint":"","skip":null,"limit":null,"maxTimeMs":null},"favoriteName":"Été","usedAt":1760000000000}',
  );
  expect(entry).toEqual({
    id: 3,
    query: { filter: "{a: 1}", project: "", sort: "", collation: "", hint: "", skip: null, limit: null, maxTimeMs: null },
    favoriteName: "Été",
    usedAt: 1760000000000,
  } satisfies SavedMongoQuery);
  const recent: SavedMongoQuery = { ...entry, favoriteName: null };
  expect(recent.favoriteName).toBeNull();
});

// error.rs open_in_other_window_kind_serde, commands.rs window_wire_shapes.
// driver/tls.rs certificate_tests (#588): fixed messages, no other field.
test("certificateUntrusted and tlsUnavailable", () => {
  const kinds: ErrorKind[] = ["certificateUntrusted", "tlsUnavailable"];
  for (const kind of kinds) {
    const e = JSON.parse(`{"kind":"${kind}","message":"x"}`);
    expect(e.kind).toBe(kind);
    expect(Object.keys(e)).toEqual(["kind", "message"]);
  }
});

test("openInOtherWindow and WindowReady", () => {
  const kind: ErrorKind = "openInOtherWindow";
  const e = JSON.parse('{"kind":"openInOtherWindow","message":"This connection is open in another window."}');
  expect(e.kind).toBe(kind);
  expect(Object.keys(e)).toEqual(["kind", "message"]);
  const ready: WindowReady = JSON.parse('{"label":"window-1","openConnection":null}');
  const keys: (keyof WindowReady)[] = ["label", "openConnection"];
  expect(Object.keys(ready)).toEqual(keys);
  expect(ready.openConnection).toBeNull();
  const asked: WindowReady = { label: "main", openConnection: "c1" };
  expect(asked.openConnection).toBe("c1");
});

// history.rs HistoryEntry / saved_queries.rs SavedQuery (tests/persistence.rs checks the
// camelCase keys on the Rust side).
test("HistoryEntry and SavedQuery", () => {
  const h: HistoryEntry = JSON.parse(
    '{"id":1,"connectionId":"c","sql":"select 1","executedAt":1760000000000,"elapsedMs":3,"rows":1,"error":null}',
  );
  expect(h.executedAt).toBe(1760000000000);
  expect(h.error).toBeNull();
  const q: SavedQuery = JSON.parse('{"name":"Été","modifiedAt":1760000000000,"size":5}');
  expect(q.modifiedAt).toBe(1760000000000);
});

// driver/catalog.rs serde_shape_is_camel_case (literal JSON as serialised).
test("Catalog and DbRoutine", () => {
  const c: Catalog = JSON.parse(
    '{"schema":null,"tables":[{"name":"t","kind":"view","columns":[{"name":"c","typeName":"int"}]}]}',
  );
  expect(c.tables[0].columns[0].typeName).toBe("int");
  expect(c.tables[0].kind).toBe("view");
  const r: DbRoutine = JSON.parse('{"schema":"s","name":"f","kind":"procedure"}');
  expect(r.kind).toBe("procedure");
});

// driver/graph.rs graph_serde_shape (literal JSON as serialised).
test("SchemaGraph (schema_graph)", () => {
  const g: SchemaGraph = JSON.parse(`{
    "schema":"public",
    "tables":[
      {"name":"t","columns":[{"name":"id","typeName":"int","nullable":false}],"primaryKey":["id"],"uniqueKeys":[]},
      {"name":"vt","columns":[],"primaryKey":[],"uniqueKeys":[]}
    ],
    "links":[
      {"name":"t_out","table":"t","columns":["id"],"refSchema":"other","refTable":"p","refColumns":["id"],
       "onUpdate":"NO ACTION","onDelete":"CASCADE"},
      {"name":"t_self","table":"t","columns":["id"],"refSchema":null,"refTable":"t","refColumns":["id"],
       "onUpdate":"NO ACTION","onDelete":"CASCADE"}
    ],
    "notes":[{"kind":"columnsUnreadable","table":"vt","message":"no such module: m"}]
  }`);
  expect(Object.keys(g)).toEqual(["schema", "tables", "links", "notes"]);
  expect(Object.keys(g.tables[0])).toEqual(["name", "columns", "primaryKey", "uniqueKeys"]);
  expect(g.tables[0].columns[0]).toEqual({ name: "id", typeName: "int", nullable: false });
  expect(Object.keys(g.links[0])).toEqual([
    "name",
    "table",
    "columns",
    "refSchema",
    "refTable",
    "refColumns",
    "onUpdate",
    "onDelete",
  ]);
  expect(g.links[1].refSchema).toBeNull();
  const note = g.notes[0];
  expect(note.kind).toBe("columnsUnreadable");
  expect(note).toEqual({ kind: "columnsUnreadable", table: "vt", message: "no such module: m" });
});

// transfer/image.rs saved_file_serde_shape (diagram_export_save).
test("SavedFile (diagram_export_save)", () => {
  const saved: SavedFile = JSON.parse('{"fileName":"shop-diagram.png","bytes":1234}');
  expect(Object.keys(saved)).toEqual(["fileName", "bytes"]);
  expect(saved).toEqual({ fileName: "shop-diagram.png", bytes: 1234 });
});

// driver/mod.rs DriverKind::SqlServer and Dialect::SqlServer (both "sqlServer" on the wire),
// flags.rs AppFlags.sqlserver.
test("sql_server_shapes", () => {
  const c: ConnectionConfig = JSON.parse(`{
    "id":"s","name":"n","color":"swatch-1","envTag":"dev","kind":"sqlServer",
    "host":"h","port":1433,"user":"sa","database":null,"sqlitePath":null,
    "passwordMode":"keyring","group":null,
    "ssl":{"mode":"verifyFull","caFile":"/ca.pem","certFile":null,"keyFile":null},"ssh":null,
    "safeMode":null
  }`);
  const kind: DriverKind = c.kind;
  expect(kind).toBe("sqlServer");
  const info: Pick<WorkspaceInfo, "dialect"> = JSON.parse('{"dialect":"sqlServer"}');
  const dialect: Dialect | null = info.dialect;
  expect(dialect).toBe("sqlServer");
  // Every member of the two unions (a missing or extra key fails tsc).
  const kinds: Record<DriverKind, true> = {
    postgres: true,
    mySql: true,
    mariaDb: true,
    sqlite: true,
    sqlServer: true,
    clickHouse: true,
    mongoDb: true,
    redis: true,
  };
  const dialects: Record<Dialect, true> = { postgres: true, mySql: true, sqlite: true, sqlServer: true, clickHouse: true };
  expect(Object.keys(kinds)).toContain("sqlServer");
  expect(Object.keys(dialects)).toContain("sqlServer");
  const flags: AppFlags = JSON.parse('{"sqlserver":true}');
  expect(flags).toEqual({ sqlserver: true });
});

// Literal JSON as store.rs (MongoSettings) and flags.rs (AppFlags) serialise it.
test("MongoDB connection settings and app flags", () => {
  const c: ConnectionConfig = JSON.parse(`{
    "id":"m","name":"n","color":"swatch-1","envTag":"dev","kind":"mongoDb",
    "host":"h","port":27017,"user":"u","database":"shop","sqlitePath":null,
    "passwordMode":"keyring","group":null,
    "ssl":{"mode":"verifyFull","caFile":null,"certFile":null,"keyFile":null},"ssh":null,
    "safeMode":null,
    "mongo":{"srv":true,"extraHosts":["h2:27018"],"authSource":"admin","authMechanism":"scramSha256",
      "replicaSet":null,"options":[["appName","tm"]]}
  }`);
  expect(c.kind).toBe("mongoDb");
  expect(c.mongo?.authMechanism).toBe("scramSha256");
  expect(c.mongo?.options[0]).toEqual(["appName", "tm"]);
  const flags: AppFlags = JSON.parse('{"sqlserver":false,"redis":false,"clickhouse":true}');
  expect(flags.clickhouse).toBe(true);
  // MongoDB is not a flag since #76 (flags.rs `mongodb_is_not_a_flag`).
  expect(Object.keys(flags)).not.toContain("mongodb");
  // Every flag is required: a missing one is a type error, not `undefined` at run time.
  // @ts-expect-error the other flags are missing
  const partial: AppFlags = { clickhouse: false };
  expect(partial.clickhouse).toBe(false);
});

// commands.rs ResizeDirection (window_start_resize; resize_direction_serde on the Rust side).
test("ResizeDirection", () => {
  const all: ResizeDirection[] = JSON.parse(
    '["North","South","East","West","NorthEast","NorthWest","SouthEast","SouthWest"]',
  );
  expect(all).toEqual(RESIZE_DIRECTIONS);
});

// query.rs WherePreview (filters_preview_sql): the placeholder SQL and its display text.
test("WherePreview", () => {
  const w: WherePreview = JSON.parse(`{"sql":"WHERE \\"note\\" = ?","display":"WHERE \\"note\\" = 'a'"}`);
  expect(Object.keys(w)).toEqual(["sql", "display"]);
  expect(w.display).toBe(`WHERE "note" = 'a'`);
});

test("Throughput (workspace_throughput, #112)", () => {
  // Mirrors the Rust serde test in manager.rs (`exec_event_serde_shape`).
  const rate: Throughput | null = JSON.parse('{"readPerSec":1200,"writtenPerSec":34}');
  expect(rate).toEqual({ readPerSec: 1200, writtenPerSec: 34 });
  const none: Throughput | null = JSON.parse("null");
  expect(none).toBeNull();
});

// Literal JSON as driver/mod.rs (capabilities_per_kind), store.rs
// (old_config_has_no_redis_settings) and flags.rs (redis_flag_parsing_and_refusal) write it.
test("Redis driver kind, capabilities, settings and app flags", () => {
  const kind: DriverKind = JSON.parse('"redis"');
  const caps: Capabilities = JSON.parse(
    '{"keyValue":true,"sqlEditor":false,"gridEditing":false,"routines":false,"ddl":false,"foreignKeys":false,' +
      '"documents":false,"databaseSwitch":false,"throughput":true,"structureEditing":false,"boards":false,' +
      '"processes":false}',
  );
  expect(caps.keyValue).toBe(true);
  expect(caps.throughput).toBe(true);
  const c: ConnectionConfig = JSON.parse(`{
    "id":"r","name":"cache","color":"swatch-1","envTag":"dev","kind":"redis",
    "host":"h","port":6379,"user":"","database":"3","sqlitePath":null,
    "passwordMode":"none","group":null,
    "ssl":{"mode":"verifyFull","caFile":null,"certFile":null,"keyFile":null},"ssh":null,
    "redis":{"separator":"/"}
  }`);
  expect(c.kind).toBe(kind);
  const settings: RedisSettings | null | undefined = c.redis;
  expect(settings).toEqual({ separator: "/" });
  const flags: AppFlags = JSON.parse('{"redis":true}');
  expect(flags.redis).toBe(true);
});

// Literal JSON of driver/keyvalue.rs `key_value_wire_shapes`.
test("Key-value wire types (keyspace, scan, key info, values)", () => {
  const ks: DbKeyspace = JSON.parse('{"schema":"db3","keys":12,"expires":2}');
  expect(ks).toEqual({ schema: "db3", keys: 12, expires: 2 });
  const scan: KeyScan = { cursor: "0", search: "user", kind: "hash" };
  expect(Object.keys(scan)).toEqual(["cursor", "search", "kind"]);
  const page: KeyScanPage = JSON.parse(
    '{"keys":[{"key":"a:\\\\x00","kind":"hash","ttlMs":null}],"cursor":"18446744073709551615"}',
  );
  expect(page.keys[0]).toEqual({ key: "a:\\x00", kind: "hash", ttlMs: null });
  expect(page.cursor).toBe("18446744073709551615");
  const info: KeyInfo = JSON.parse(
    '{"key":"k","kind":"string","ttlMs":1500,"length":3,"encoding":"embstr","memoryBytes":null}',
  );
  expect(info.ttlMs).toBe(1500);
  expect(info.memoryBytes).toBeNull();
  const req: ValueRequest = { from: "", count: 300, search: "a*" };
  expect(Object.keys(req)).toEqual(["from", "count", "search"]);
  const vp: ValuePage = JSON.parse(
    '{"result":{"columns":[{"name":"field","typeName":"text"}],"rows":[[{"t":"text","v":"f"}]],"truncated":false},' +
      '"next":"17","total":null}',
  );
  expect(vp.result.columns[0].name).toBe("field");
  expect(vp.next).toBe("17");
  const sv: StringValue = JSON.parse('{"len":5,"base64":"aGVsbG8=","truncated":false}');
  expect(atob(sv.base64)).toBe("hello");
});

// Literal JSON of driver/keyvalue.rs `key_value_wire_shapes`.
test("Console wire types (RespReply, CommandCheck, ConsoleEvent)", () => {
  const reply: RespReply = JSON.parse(`{"t":"array","v":{"items":[
    {"t":"nil"},
    {"t":"int","v":-1},
    {"t":"bigInt","v":"9007199254740993"},
    {"t":"simple","v":"OK"},
    {"t":"bulk","v":{"text":"\\\\xff","len":1,"binary":true,"truncated":false}},
    {"t":"error","v":"WRONGTYPE x"},
    {"t":"array","v":{"items":[],"len":0,"truncated":false}}
  ],"len":9,"truncated":true}}`);
  if (reply.t !== "array") throw new Error("array expected");
  expect(reply.v.len).toBe(9);
  expect(reply.v.items.map((r) => r.t)).toEqual(["nil", "int", "bigInt", "simple", "bulk", "error", "array"]);
  const bulk = reply.v.items[4];
  if (bulk.t === "bulk") expect(bulk.v).toEqual({ text: "\\xff", len: 1, binary: true, truncated: false });
  const classes: CommandClass[] = JSON.parse('["read","write","admin","refused"]');
  expect(classes).toHaveLength(4);
  const check: CommandCheck = JSON.parse('{"class":"refused","reason":"r"}');
  expect(check.class).toBe("refused");
  const events: ConsoleEvent[] = JSON.parse(`[
    {"event":"commandStarted","data":{"index":0}},
    {"event":"commandFinished","data":{"index":1,"reply":{"t":"int","v":5},"elapsedMs":3,"db":2}},
    {"event":"commandFailed","data":{"index":2,"error":{"kind":"query","message":"ERR x"}}},
    {"event":"batchFinished","data":{"cancelled":true}}
  ]`);
  const fin = events[1];
  if (fin.event === "commandFinished") expect(fin.data).toEqual({ index: 1, reply: { t: "int", v: 5 }, elapsedMs: 3, db: 2 });
  const failed = events[2];
  if (failed.event === "commandFailed") expect(failed.data.error.kind).toBe("query");
  expect(events.map((e) => e.event)).toEqual(["commandStarted", "commandFinished", "commandFailed", "batchFinished"]);
});

// driver/ddl/mod.rs alter_ops_wire_shape: the same JSON, both directions.
test("AlterOp, TableAction, StructurePreview and StructureOutcome", () => {
  const ops: AlterOp[] = JSON.parse(`[
    {"kind":"addColumn","column":{"name":"a","typeName":"numeric(12, 2)",
      "nullable":false,"default":{"t":"expression","v":"0"},"comment":"it's"}},
    {"kind":"addColumn","column":{"name":"b","typeName":"text",
      "nullable":true,"default":{"t":"none"},"comment":null}},
    {"kind":"alterColumn","name":"c","patch":{"typeName":"bigint","default":{"t":"null"}}},
    {"kind":"alterColumn","name":"d","patch":{"name":"e","nullable":true,"comment":""}},
    {"kind":"dropColumn","name":"f"},
    {"kind":"addIndex","index":{"name":"i","columns":["a","b"],"unique":true}},
    {"kind":"dropIndex","name":"j"},
    {"kind":"renameTable","name":"t2"}
  ]`);
  expect(ops.map((o) => o.kind)).toEqual([
    "addColumn",
    "addColumn",
    "alterColumn",
    "alterColumn",
    "dropColumn",
    "addIndex",
    "dropIndex",
    "renameTable",
  ]);
  const add = ops[0];
  if (add.kind === "addColumn") expect(add.column.default).toEqual({ t: "expression", v: "0" });
  // What the frontend sends: a new column may leave its comment out, a patch carries only
  // what changes ("" clears the comment).
  const col: NewColumn = { name: "x", typeName: "int", nullable: true, default: { t: "none" } };
  const patch: ColumnPatch = { nullable: false };
  const clear: ColumnPatch = { comment: "" };
  const sent: AlterOp[] = [
    { kind: "addColumn", column: col },
    { kind: "alterColumn", name: "x", patch },
    { kind: "alterColumn", name: "y", patch: clear },
  ];
  expect(JSON.parse(JSON.stringify(sent))[1]).toEqual({ kind: "alterColumn", name: "x", patch: { nullable: false } });
  const actions: TableAction[] = JSON.parse(`[
    {"kind":"truncate"},
    {"kind":"truncate","cascade":true,"restartIdentity":true},
    {"kind":"drop"},
    {"kind":"drop","cascade":true}
  ]`);
  expect(actions[1]).toEqual({ kind: "truncate", cascade: true, restartIdentity: true });
  const back: TableAction = JSON.parse('{"kind":"truncate","cascade":false,"restartIdentity":false}');
  expect(back.kind).toBe("truncate");
  const preview: StructurePreview = JSON.parse(`{
    "statements":["ALTER TABLE \\"t\\" DROP COLUMN \\"f\\""],
    "transactional":true,
    "notes":[
      {"kind":"tableRebuild"},
      {"kind":"nonTransactional"},
      {"kind":"notStrictSqlMode"},
      {"kind":"indexesAffected","names":["i"]},
      {"kind":"valuesConverted","columns":["c"]},
      {"kind":"constraintsAffected","names":["t_f_fkey","t_f_check"]},
      {"kind":"sequenceTypeKept","column":"id","sequence":"t_id_seq","typeName":"integer"},
      {"kind":"constraintDropped","index":"t_a_key","constraint":"t_a_key","exclusion":false,"partitions":3},
      {"kind":"cascade"},
      {"kind":"autoIncrementReset"},
      {"kind":"deleteTriggersSkipped"},
      {"kind":"referencedBy","tables":["child"]},
      {"kind":"viewsBroken","names":["v"]},
      {"kind":"deleteTriggersFire"},
      {"kind":"tableLocked","waits":"readsAndWrites"},
      {"kind":"tableLocked","waits":"writes"},
      {"kind":"tableRewrite","reason":"typeChange","names":["c"]},
      {"kind":"tableRewrite","reason":"nullability","names":["c"]},
      {"kind":"tableRewrite","reason":"addedDefault","names":["c"]},
      {"kind":"tableRewrite","reason":"indexBuild","names":["i"]},
      {"kind":"tableRewrite","reason":"dropColumn","names":["f"]},
      {"kind":"childrenAffected","tables":["public.t_2026"],"count":2}
    ]
  }`);
  expect(preview.statements).toEqual([`ALTER TABLE "t" DROP COLUMN "f"`]);
  const notes: DdlNote[] = preview.notes;
  const affected = notes[3];
  if (affected.kind === "indexesAffected") expect(affected.names).toEqual(["i"]);
  const converted = notes[4];
  if (converted.kind === "valuesConverted") expect(converted.columns).toEqual(["c"]);
  const constraints = notes[5];
  if (constraints.kind === "constraintsAffected") expect(constraints.names).toEqual(["t_f_fkey", "t_f_check"]);
  const sequence = notes[6];
  if (sequence.kind === "sequenceTypeKept") {
    expect([sequence.column, sequence.sequence, sequence.typeName]).toEqual(["id", "t_id_seq", "integer"]);
  }
  expect(notes.map((n) => n.kind)).toEqual([
    "tableRebuild",
    "nonTransactional",
    "notStrictSqlMode",
    "indexesAffected",
    "valuesConverted",
    "constraintsAffected",
    "sequenceTypeKept",
    "constraintDropped",
    "cascade",
    "autoIncrementReset",
    "deleteTriggersSkipped",
    "referencedBy",
    "viewsBroken",
    "deleteTriggersFire",
    "tableLocked",
    "tableLocked",
    "tableRewrite",
    "tableRewrite",
    "tableRewrite",
    "tableRewrite",
    "tableRewrite",
    "childrenAffected",
  ]);
  const locked = notes[14];
  if (locked.kind === "tableLocked") expect(locked.waits).toBe("readsAndWrites");
  expect(notes.slice(16, 21).map((n) => (n.kind === "tableRewrite" ? n.reason : null))).toEqual([
    "typeChange",
    "nullability",
    "addedDefault",
    "indexBuild",
    "dropColumn",
  ]);
  const rewrite = notes[19];
  if (rewrite.kind === "tableRewrite") expect(rewrite.names).toEqual(["i"]);
  const referenced = notes[11];
  if (referenced.kind === "referencedBy") expect(referenced.tables).toEqual(["child"]);
  const broken = notes[12];
  if (broken.kind === "viewsBroken") expect(broken.names).toEqual(["v"]);
  const dropped = notes[6];
  if (dropped.kind === "constraintDropped") {
    expect([dropped.index, dropped.constraint, dropped.exclusion, dropped.partitions]).toEqual(["t_a_key", "t_a_key", false, 3]);
  }
  const failed: StructureOutcome = JSON.parse(
    '{"applied":false,"failedIndex":1,"error":{"kind":"query","message":"boom"},"committed":0}',
  );
  expect(failed.failedIndex).toBe(1);
  expect(failed.error?.kind).toBe("query");
  const done: StructureOutcome = JSON.parse('{"applied":true,"failedIndex":null,"error":null,"committed":0}');
  expect(done).toEqual({ applied: true, failedIndex: null, error: null, committed: 0 });
});

// error.rs the_ssh_marker_is_serialized_only_when_set (the same literal JSON).
test("the SSH marker and authUnsupported (#608)", () => {
  const ssh: AppError = JSON.parse('{"kind":"auth","message":"ssh authentication failed","ssh":true}');
  expect(ssh.ssh).toBe(true);
  const db: AppError = JSON.parse('{"kind":"auth","message":"ssh authentication failed"}');
  expect(Object.keys(db)).toEqual(["kind", "message"]);
  const kind: ErrorKind = "authUnsupported";
  expect(JSON.parse('{"kind":"authUnsupported","message":"x"}')).toEqual({ kind, message: "x" });
});

// error.rs host_is_serialized_only_when_set (the same literal JSON).
test("a changed host key carries the offending known_hosts line", () => {
  const e: AppError = JSON.parse(
    '{"kind":"hostKeyChanged","message":"SHA256:x","host":"db.example:22","offending":"/home/demo/.ssh/known_hosts:3"}',
  );
  expect(Object.keys(e).sort()).toEqual(["host", "kind", "message", "offending"]);
  expect(e.offending).toBe("/home/demo/.ssh/known_hosts:3");
});

// manager.rs structure_refusals_name_nothing_and_keep_their_wire_shape (the same literal JSON).
test("structure commit refusals", () => {
  const changed: AppError = JSON.parse(
    '{"kind":"invalid","message":"the table changed since this commit was reviewed: review the changes again"}',
  );
  expect(isStructureChanged(changed)).toBe(true);
  // Outcome unknown: the kind the store reloads on, never the "table changed" refusal.
  const unknown: AppError = JSON.parse(
    '{"kind":"connectionLost","message":"the connection was lost during the structure commit: the structure may or may not have changed, reload the table to check"}',
  );
  expect(unknown.kind).toBe("connectionLost");
  expect(isStructureChanged(unknown)).toBe(false);
  expect(isStructureChanged({ kind: "invalid", message: "change 0: type: empty" })).toBe(false);
});

// boards.rs board_wire_shape (the same literal JSON).
test("Metrics boards", () => {
  const board: Board = JSON.parse(`{
    "id":"7f0c","connectionId":"c41a","name":"Magento","version":1,"locked":false,"updatedAt":1765190000000,
    "widgets":[
      {"id":"a1","title":"Pending orders","kind":"value",
       "sql":"SELECT count(*) FROM sales_order WHERE state = 'pending'",
       "refreshSecs":60,"layout":{"x":0,"y":0,"w":3,"h":2},
       "options":{"labelColumn":null,"valueColumns":[],"xAxis":"column"}},
      {"id":"b2","title":"Connections","kind":"line",
       "sql":"SHOW GLOBAL STATUS LIKE 'Threads_connected'",
       "refreshSecs":null,"layout":{"x":3,"y":0,"w":6,"h":4},
       "options":{"labelColumn":null,"valueColumns":["Value"],"xAxis":"refreshTime"}}
    ]
  }`);
  expect(Object.keys(board).sort()).toEqual(
    ["connectionId", "id", "locked", "name", "updatedAt", "version", "widgets"],
  );
  const [value, line]: Widget[] = board.widgets;
  expect(Object.keys(value).sort()).toEqual(["id", "kind", "layout", "options", "refreshSecs", "sql", "title"]);
  expect(value.refreshSecs).toBe(60);
  // Off: no automatic refresh.
  expect(line.refreshSecs).toBeNull();
  expect(line.layout).toEqual({ x: 3, y: 0, w: 6, h: 4 });
  const options: WidgetOptions = line.options;
  expect(options).toEqual({ labelColumn: null, valueColumns: ["Value"], xAxis: "refreshTime" });
  const kinds: WidgetKind[] = ["value", "table", "bar", "line"];
  expect(kinds).toContain(line.kind);
  const axes: XAxis[] = ["column", "refreshTime"];
  expect(axes).toContain(value.options.xAxis);
  const outcome: BoardSaveOutcome = JSON.parse(`{"t":"changed","v":${JSON.stringify(board)}}`);
  expect(outcome.t).toBe("changed");
  expect(outcome.v).toEqual(board);
  const saved: BoardSaveOutcome = { t: "saved", v: board };
  expect(saved.v.widgets).toHaveLength(2);
  const summary: BoardSummary = JSON.parse('{"id":"7f0c","name":"Magento","widgetCount":2,"updatedAt":1765190000000}');
  expect(summary.widgetCount).toBe(2);
  // error.rs widget_id_is_serialized_only_when_set (the same literal JSON).
  const refused: AppError = JSON.parse('{"kind":"invalid","message":"widget \\"Sales\\": not a read","widgetId":"a1"}');
  expect(refused.widgetId).toBe("a1");
  expect(refused.message).toBe('widget "Sales": not a read');
});

// driver/accounts/mod.rs account_types_wire_shape (literal JSON as serialised).
test("Users and privileges: AccountList, AccountDetail and AccountRef", () => {
  const list: AccountList = JSON.parse(`{
    "accounts":[{"account":{"name":"app","host":"%"},"kind":"user","system":false,"locked":true}],
    "limitations":["ownAccountOnly"]
  }`);
  expect(list.accounts[0].account.host).toBe("%");
  expect(Object.keys(list.accounts[0])).toEqual(["account", "kind", "system", "locked"]);
  const d: AccountDetail = JSON.parse(`{
    "account":{"name":"readers","host":null},"kind":"role",
    "attributes":[{"key":"connectionLimit","value":null},{"key":"createDb","value":"true"}],
    "memberOf":[{"role":{"name":"staff","host":null},"admin":true}],
    "members":[{"role":{"name":"app","host":null},"admin":false}],
    "privileges":[
      {"scope":"column","object":"public.orders","column":"total","privilege":"UPDATE","grantable":true,"via":null},
      {"scope":"database","object":"shop","column":null,"privilege":"CONNECT","grantable":false,"via":"public"}],
    "truncated":true,"database":"shop","limitations":["rolesHidden","routinesHidden"]
  }`);
  expect(Object.keys(d)).toEqual([
    "account",
    "kind",
    "attributes",
    "memberOf",
    "members",
    "privileges",
    "truncated",
    "database",
    "limitations",
  ]);
  expect(Object.keys(d.privileges[0])).toEqual(["scope", "object", "column", "privilege", "grantable", "via"]);
  expect(d.memberOf[0].admin).toBe(true);
  expect(d.attributes[0].value).toBeNull();
  expect(d.privileges[1].via).toBe("public");
  // Every variant: `satisfies` keeps each list exactly the TS union, the JSON is Rust's.
  const scopes = {
    global: 1,
    database: 1,
    schema: 1,
    table: 1,
    column: 1,
    routine: 1,
    sequence: 1,
  } satisfies Record<PrivilegeScope, 1>;
  expect(Object.keys(scopes)).toEqual(
    JSON.parse('["global","database","schema","table","column","routine","sequence"]'),
  );
  const kinds = { user: 1, role: 1 } satisfies Record<AccountKind, 1>;
  expect(Object.keys(kinds)).toEqual(JSON.parse('["user","role"]'));
  const via = { owner: 1, public: 1 } satisfies Record<Via, 1>;
  expect(Object.keys(via)).toEqual(JSON.parse('["owner","public"]'));
  const limitations = {
    ownAccountOnly: 1,
    rolesHidden: 1,
    routinesHidden: 1,
    globalPrivilegesHidden: 1,
  } satisfies Record<Limitation, 1>;
  expect(Object.keys(limitations)).toEqual(
    JSON.parse('["ownAccountOnly","rolesHidden","routinesHidden","globalPrivilegesHidden"]'),
  );
  // Sent back by `userDetail`.
  const a: AccountRef = { name: "a", host: null };
  expect(a).toEqual(JSON.parse('{"name":"a","host":null}'));
});

// driver/processes.rs process_types_wire_shape (literal JSON as serialised).
test("ProcessList, ProcessInfo, KillAction, KillTarget, KillStatement and KillOutcome (Process List)", () => {
  const list: ProcessList = JSON.parse(
    '{"processes":[{"id":1234,"started":1765200000123456,"user":"app","host":"10.0.0.5:51234",' +
      '"database":"shop","application":"TableMax","state":"active","wait":"Lock: relation",' +
      '"seconds":12,"transactionSeconds":30,"query":"select pg_sleep(30)","idle":false,' +
      '"running":true,"background":false}],"truncated":true}',
  );
  expect(list.truncated).toBe(true);
  expect(list.processes[0].transactionSeconds).toBe(30);
  // Microseconds since the epoch stay exact in a number until the year 2255.
  expect(list.processes[0].started).toBe(1765200000123456);
  expect(list.processes[0].running).toBe(true);
  const bare: ProcessInfo = JSON.parse(
    '{"id":7,"started":null,"user":null,"host":null,"database":null,"application":null,' +
      '"state":null,"wait":null,"seconds":null,"transactionSeconds":null,"query":null,' +
      '"idle":true,"running":false,"background":true}',
  );
  const keys: (keyof ProcessInfo)[] = [
    "id",
    "started",
    "user",
    "host",
    "database",
    "application",
    "state",
    "wait",
    "seconds",
    "transactionSeconds",
    "query",
    "idle",
    "running",
    "background",
  ];
  expect(Object.keys(bare)).toEqual(keys);
  expect(bare.query).toBeNull();
  const actions: KillAction[] = JSON.parse('["query","connection"]');
  expect(actions).toEqual(["query", "connection"]);
  // What `processesKillSql` / `processesKill` send: the two numbers, nothing else.
  const target: KillTarget = { id: 1234, started: 1765200000123456 };
  expect(JSON.stringify(target)).toBe('{"id":1234,"started":1765200000123456}');
  const mysqlTarget: KillTarget = { id: 9, started: null };
  expect(JSON.stringify(mysqlTarget)).toBe('{"id":9,"started":null}');
  const statement: KillStatement = JSON.parse('{"id":9,"sql":"KILL QUERY 9","background":true}');
  expect(Object.keys(statement)).toEqual(["id", "sql", "background"]);
  const outcome: KillOutcome = JSON.parse(
    '{"id":1234,"sql":"KILL QUERY 1234","kind":"notFound","error":"no such process (it may have ended)"}',
  );
  expect(Object.keys(outcome)).toEqual(["id", "sql", "kind", "error"]);
  const kinds: KillOutcomeKind[] = JSON.parse(
    '["killed","notFound","notPermitted","notAClient","lost","notSent","failed"]',
  );
  expect(kinds).toHaveLength(7);
  const sent: KillOutcome = { id: 5, sql: "SELECT pg_cancel_backend(5)", kind: "killed", error: null };
  expect(sent.error).toBeNull();
});
