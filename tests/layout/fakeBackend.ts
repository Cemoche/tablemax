/**
 * An in-memory stand-in for the Tauri backend, for the layout suite only (#590).
 *
 * `installFakeBackend` is passed to Playwright's `addInitScript`: Playwright sends its source
 * to the page, where it runs before the app's own scripts. It must therefore be
 * self-contained (no import, no closure over this module) and plain enough to be serialised.
 * Nothing here is imported by `src/`: it never reaches the production bundle (the suite's
 * `bundle_holds_no_layout_fake` check greps the build for the marker below).
 *
 * Based on the IPC stub of PR #591 (Tauri internals, callbacks, event plugin) and the fake of
 * PR #604 (connection_test / save / connect against an in-memory store, secrets that are
 * asked for). The data is made to stress layouts: a 30-column table of 200 rows, very long
 * names and messages.
 */

/** What a test asks of the fake. Every field is optional; the defaults give an empty app. */
export interface FakeScenario {
  /** Saved connections (wire shape of `ConnectionConfig`). */
  connections?: Record<string, unknown>[];
  /** `settings_get` answer (merged over the defaults); the interface size goes here. */
  settings?: Record<string, unknown>;
  /** Error `workspace_open` / `connection_test` reject with, by connection id or name. */
  openErrors?: Record<string, { kind: string; message: string; host?: string }>;
  /** Error message of `table_page` (a long one, to see where it wraps). */
  pageError?: string | null;
  /** `data_folder_notice` answer (#593): `null` (the default) is a writable data folder. */
  dataFolder?: { problem: string; folder: string } | null;
  /**
   * Updates (distribution plan, Task 13): `askNow` asks the question of the second launch;
   * `available` is what a manual check finds (`null`, the default: up to date).
   */
  updates?: { askNow?: boolean; available?: Record<string, unknown> | null };
  /**
   * `backup_tools` answer (backup plan, Task 10); the default lists tools with long paths
   * and added folders. `{ folders: [], tools: [] }` shows the install help.
   */
  backupTools?: { folders: string[]; tools: Record<string, unknown>[] };
  /** The connection edits structure (off on every engine in a default build): Truncate… / Drop…. */
  structureEditing?: boolean;
}

export const FAKE_MARKER = "tablemax-layout-fake-backend";

export function installFakeBackend(scenario: FakeScenario): void {
  const w = window as unknown as Record<string, unknown>;
  if (w.__TAURI_INTERNALS__) return;
  w.__layoutFake = "tablemax-layout-fake-backend";

  type Json = Record<string, unknown>;
  const s: FakeScenario = scenario ?? {};
  const LONG =
    "an_extremely_long_identifier_that_keeps_going_well_past_any_reasonable_column_width_to_see_what_wraps";
  const callbacks = new Map<number, (d: unknown) => void>();
  let next = 1;
  const id = () => next++;
  const calls: { cmd: string; args: unknown }[] = [];
  w.__layoutCalls = calls;

  const settings: Json = {
    version: 1,
    theme: "light",
    editorFontFamily: "",
    editorFontSize: 13,
    pageSize: 300,
    exactCountThreshold: 500000,
    autoLimitDefault: false,
    autoLimitValue: 1000,
    keymap: {},
    interfaceScale: 1,
    dataFontSize: 13,
    useSystemTitleBar: false,
    updateCheck: "ask",
    ...(s.settings ?? {}),
  };
  const connections: Json[] = (s.connections ?? []).map((c) => ({ ...c }));

  // A 30-column table of 200 rows: the first column is the key, one column has a very long name.
  const columnNames = Array.from({ length: 30 }, (_, i) =>
    i === 0 ? "id" : i === 5 ? LONG : `column_${String(i).padStart(2, "0")}`,
  );
  const columnInfo = columnNames.map((name, i) => ({
    name,
    typeName: i === 0 ? "integer" : i % 3 === 0 ? "timestamp with time zone" : "character varying(255)",
    baseType: i === 0 ? "integer" : i % 3 === 0 ? "timestamptz" : "varchar",
    nullable: i !== 0,
    default: i === 0 ? "nextval('wide_table_id_seq'::regclass)" : null,
    autoIncrement: i === 0,
    generated: false,
    binary: false,
    comment: i === 5 ? `A comment as long as the name: ${LONG}` : null,
  }));
  /** The preview of the layout suite's CSV file: a few wide fields, the last ones long. */
  const csvPreview = () => {
    const headers = ["id", "name", "total", `note_${LONG}`, "created_at", "status"];
    return {
      options: { delimiter: ";", quote: '"', encoding: "windows1252", header: true },
      headers,
      rows: Array.from({ length: 30 }, (_, r) => [
        String(r + 1),
        `Customer ${r + 1}`,
        `${r}.50`,
        `${LONG} ${LONG}`,
        "2026-12-18 10:00:00",
        "paid",
      ]),
      lines: Array.from({ length: 30 }, (_, r) => r + 2),
      sizeBytes: 123456,
      headerIssues: [],
      problem: null,
      truncated: false,
    };
  };
  const cell = (r: number, c: number) =>
    c === 0
      ? { t: "int", v: r + 1 }
      : r % 17 === 0 && c % 4 === 0
        ? { t: "null" }
        : c % 3 === 0
          ? { t: "temporal", v: "2026-01-15 10:00:00+00" }
          : { t: "text", v: c === 5 ? `${LONG} ${r}` : `value ${r}-${c}` };
  const rows = Array.from({ length: 200 }, (_, r) => columnNames.map((_, c) => cell(r, c)));
  const resultSet = (n: number) => ({
    columns: columnNames.map((name, i) => ({ name, typeName: columnInfo[i].baseType })),
    rows: rows.slice(0, n),
    truncated: false,
  });

  const capabilities = {
    keyValue: false,
    sqlEditor: true,
    gridEditing: true,
    routines: true,
    ddl: true,
    foreignKeys: true,
    documents: false,
    databaseSwitch: true,
    throughput: false,
    structureEditing: s.structureEditing === true,
    boards: false,
    diagrams: false,
    users: false,
    processes: false,
    backup: false,
  };
  const dialectOf = (kind: unknown) =>
    kind === "mySql" || kind === "mariaDb" ? "mySql" : kind === "sqlite" ? "sqlite" : "postgres";

  const reject = (kind: string, message: string, extra: Json = {}) => {
    throw { kind, message, ...extra };
  };
  const findConnection = (cid: unknown) => connections.find((c) => c.id === cid);
  /** The scenario's error for this connection, unless the secret / answer it asks for came. */
  const connectError = (cfg: Json | undefined, a: Json) => {
    if (!cfg) return null;
    const e = s.openErrors?.[String(cfg.id)] ?? s.openErrors?.[String(cfg.name)];
    if (!e) return null;
    if (e.message === "password required" && a.password) return null;
    if (e.kind === "hostKeyUnknown" && a.acceptFingerprint) return null;
    return e;
  };
  let workspaces = 0;
  let sessions = 0;

  /** Sends `messages` on a Tauri Channel, then its end, the way the backend does. */
  const toChannel = (channel: unknown, messages: unknown[]) => {
    const cid = (channel as { id?: number } | null)?.id;
    const cb = cid === undefined ? undefined : callbacks.get(cid);
    if (!cb) return;
    messages.forEach((message, index) => cb({ message, index }));
    cb({ end: true, index: messages.length });
  };

  const answers: Record<string, (a: Json) => unknown> = {
    // Window and app
    app_flags: () => ({ sqlserver: false, redis: false, clickhouse: false }),
    app_version: () => "0.0.0-layout",
    window_ready: () => ({ label: "main", openConnection: null }),
    window_is_maximized: () => false,
    window_is_fullscreen: () => false,
    window_close_hold: () => false,
    window_set_title: () => null,
    window_set_zoom: () => null,
    settings_get: () => settings,
    settings_set: (a) => {
      Object.assign(settings, a.settings as Json);
      return settings;
    },
    session_load: () => null,
    session_save: () => null,
    "plugin:event|listen": () => id(),
    "plugin:event|unlisten": () => null,
    // Connections
    connections_list: () => connections,
    data_folder_notice: () => s.dataFolder ?? null,
    // Updates: no request is ever made by the fake.
    update_status: () => ({
      policy: settings.updateCheck,
      lastCheck: null,
      askNow: s.updates?.askNow === true,
      currentVersion: "0.0.0-layout",
    }),
    update_check: () => s.updates?.available ?? null,
    update_skip: () => null,
    update_cancel: () => null,
    // Backup tools (no scan: a fixed list, long paths to see where they are cut)
    backup_tools: () =>
      s.backupTools ?? {
        folders: ["/usr/lib/postgresql/16/bin", `/opt/${LONG}/${LONG}/bin`],
        tools: [
          { id: "a1", kind: "pgDump", flavor: "postgres", version: "16.4", path: "/usr/lib/postgresql/16/bin/pg_dump", source: "folder" },
          { id: "a2", kind: "pgDump", flavor: "postgres", version: "17.2", path: `/opt/${LONG}/${LONG}/bin/pg_dump`, source: "folder" },
          { id: "a3", kind: "mysqlDump", flavor: "mysql", version: "8.0.40", path: "/usr/bin/mysqldump", source: "path" },
          { id: "a4", kind: "mariadbDump", flavor: "mariadb", version: "11.4.2", path: "/usr/local/bin/mariadb-dump", source: "known" },
        ],
      },
    connections_repair_notice: () => ({ repaired: [], check: [], rebuilt: [] }),
    ssh_hosts_list: () => ["bastion", "build-server-with-a-rather-long-alias.internal.example.test"],
    connection_save: (a) => {
      const cfg = { ...(a.config as Json) };
      if (!cfg.id) cfg.id = `c${id()}`;
      const i = connections.findIndex((c) => c.id === cfg.id);
      if (i >= 0) connections[i] = cfg;
      else connections.push(cfg);
      return cfg;
    },
    connection_delete: (a) => {
      const i = connections.findIndex((c) => c.id === a.id);
      if (i >= 0) connections.splice(i, 1);
      return null;
    },
    connection_test: (a) => {
      const e = connectError(a.config as Json, a);
      if (e) reject(e.kind, e.message, e.host ? { host: e.host } : {});
      return "PostgreSQL 17.2 (layout fake)";
    },
    workspace_open: (a) => {
      const cfg = findConnection(a.connectionId);
      if (!cfg) reject("notFound", "connection not found");
      const e = connectError(cfg, a);
      if (e) reject(e.kind, e.message, e.host ? { host: e.host } : {});
      return {
        workspaceId: `w${++workspaces}`,
        connectionId: a.connectionId,
        dialect: dialectOf(cfg!.kind),
        capabilities,
        serverVersion: "PostgreSQL 17.2",
        database: cfg!.database ?? "app",
        security: { tls: "unknown", sshTunnel: false },
        target: `target-${a.connectionId}`,
      };
    },
    workspace_close: () => null,
    workspace_throughput: () => null,
    file_pick: () => null,
    import_tableplus_discard: () => null,
    // CSV import (Task 12): a picked file with a long name, long headers and long cells.
    import_csv_pick: () => ({
      importId: "imp1",
      fileName: `orders_${LONG}.csv`,
      encodingCertain: false,
      preview: csvPreview(),
    }),
    import_csv_preview: (a) => ({ ...csvPreview(), options: a.options }),
    import_csv_discard: () => null,
    // Browsing
    schemas_list: () => ["public", `schema_${LONG}`],
    databases_list: () => ["app", "postgres", `database_${LONG}`],
    objects_list: () => [
      { schema: "public", name: "wide_table", kind: "table" },
      { schema: "public", name: `table_${LONG}`, kind: "table" },
      ...Array.from({ length: 40 }, (_, i) => ({ schema: "public", name: `table_${i + 1}`, kind: "table" })),
      { schema: "public", name: "recent_orders", kind: "view" },
    ],
    routines_list: () => [{ schema: "public", name: `refresh_${LONG}`, kind: "function" }],
    table_info: (a) => ({
      object: a.object,
      kind: "table",
      columns: columnInfo,
      primaryKey: ["id"],
      indexes: [
        { name: "wide_table_pkey", columns: ["id"], unique: true, primary: true, definition: null, owner: null },
      ],
      foreignKeys: [],
      rowKey: ["id"],
      hasRowid: false,
      identity: "layout-identity",
    }),
    // Truncate / drop (structure editing, Task 16): the statement and a long note.
    table_action_preview: (a) => {
      const o = a.object as { schema: string | null; name: string };
      const action = a.action as { kind: string; cascade?: boolean };
      const name = `"${o.schema ?? "public"}"."${o.name}"`;
      return {
        statements: [
          `${action.kind === "drop" ? "DROP TABLE" : "TRUNCATE TABLE"} ${name}${action.cascade ? " CASCADE" : ""}`,
        ],
        transactional: true,
        notes: action.cascade ? [{ kind: "cascade" }] : [{ kind: "deleteTriggersSkipped" }],
      };
    },
    // The SQL the pending changes of a table tab would run (shown under the grid once a cell is edited).
    changes_preview: () => ["UPDATE wide_table SET col_1 = 'edited' WHERE id = 1;"],
    table_page: (a) => {
      if (s.pageError) reject("query", s.pageError);
      const req = a.request as { limit: number; offset: number };
      const set = resultSet(200);
      return { ...set, rows: set.rows.slice(req.offset, req.offset + req.limit) };
    },
    table_page_cancel: () => null,
    table_count: () => ({ t: "exact", v: 200 }),
    table_count_cancel: () => null,
    filters_preview_sql: () => ({ sql: "", display: "" }),
    table_ddl: () => `CREATE TABLE public.wide_table (\n  id integer NOT NULL\n);`,
    catalog_get: (a) => ({
      schema: a.schema ?? "public",
      tables: [{ name: "wide_table", kind: "table", columns: columnNames }],
    }),
    // SQL
    sql_session_open: () => `s${++sessions}`,
    sql_session_close: () => null,
    sql_cancel: () => null,
    // Each statement in turn: a SELECT returns the wide table, anything else affects one row,
    // and a statement that holds `layout_fail` fails with a long error, ending the batch.
    sql_execute: (a) => {
      const statements = (a.statements as string[] | undefined) ?? [""];
      const events: unknown[] = [];
      for (let index = 0; index < statements.length; index++) {
        events.push({ event: "statementStarted", data: { index } });
        if (statements[index].includes("layout_fail")) {
          const message = `ERROR: relation "${LONG}" does not exist at character 13; the batch stops here`;
          events.push({ event: "statementFailed", data: { index, error: { kind: "query", message } } });
          break;
        }
        const select = /^\s*select/i.test(statements[index]);
        const outcome = select
          ? { result: resultSet(200), rowsAffected: null, elapsedMs: 12 }
          : { result: null, rowsAffected: 1, elapsedMs: 1 };
        events.push({ event: "statementFinished", data: { index, outcome } });
      }
      events.push({ event: "batchFinished", data: { cancelled: false } });
      toChannel(a.onEvent, events);
      return null;
    },
    // History and saved queries
    history_list: () => [],
    saved_queries_list: () => [],
    boards_list: () => [],
  };

  w.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" }, currentWebview: { windowLabel: "main", label: "main" } },
    async invoke(cmd: string, args: Json) {
      calls.push({ cmd, args });
      const f = answers[cmd];
      if (!f) {
        console.warn(`[layout fake] unhandled command ${cmd}`);
        return null;
      }
      return f(args ?? {});
    },
    transformCallback(cb: (d: unknown) => void, once: boolean) {
      const cid = id();
      callbacks.set(cid, (d) => {
        if (once) callbacks.delete(cid);
        return cb?.(d);
      });
      return cid;
    },
    unregisterCallback(cid: number) {
      callbacks.delete(cid);
    },
    convertFileSrc: (p: string) => p,
  };
  w.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };

  // Deterministic layout: no transition or animation is caught half-way.
  const style = document.createElement("style");
  style.textContent =
    "*,*::before,*::after{transition:none!important;animation:none!important;caret-color:transparent!important}";
  const addStyle = () => document.head.appendChild(style);
  if (document.head) addStyle();
  else document.addEventListener("DOMContentLoaded", addStyle, { once: true });
}
