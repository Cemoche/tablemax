import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import { strings } from "../lib/strings";
import type { Capabilities, ConnectionConfig, StructureOutcome, WorkspaceInfo } from "../lib/types";
import { renameTable, toggleDropColumn } from "../features/structure/draft";
import { tableInfo } from "../test/tableInfo";
import { useConnections } from "./connections";
import { EMPTY_CONSOLE_RUN, useConsoleRuns } from "./consoleRuns";
import { type DiagramGraph, useDiagramGraphs } from "./diagramGraphs";
import { useDiagramViews } from "./diagramViews";
import { useFlags } from "./flags";
import { useGridViews } from "./gridViews";
import { usePendingChanges } from "./pendingChanges";
import { useQueryRuns } from "./queryRuns";
import { useChrome } from "./chrome";
import {
  STRUCTURE_EDITING,
  type Workspace,
  canNavigate,
  canOpenQueryTab,
  queryTabKind,
  capabilitiesOf,
  defaultKeyValueSchema,
  defaultSchema,
  documentCapabilities,
  engineOffers,
  keyValueCapabilities,
  sqlCapabilities,
  useWorkspaces,
} from "./workspaces";

vi.mock("../lib/ipc");

const cfg = (over: Partial<ConnectionConfig> = {}): ConnectionConfig => ({
  id: "c1",
  name: "Local PG",
  color: "swatch-1",
  envTag: "dev",
  kind: "postgres",
  host: "localhost",
  port: 5432,
  user: "u",
  database: null,
  sqlitePath: null,
  passwordMode: "keyring",
  group: null,
  ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null },
  ssh: null,
  ...over,
});

const PG_CAPS: Capabilities = { ...sqlCapabilities("postgres") };

/** The backend's WorkspaceInfo; capabilities follow the dialect unless given. */
const info = (over: Partial<WorkspaceInfo> = {}): WorkspaceInfo => ({
  workspaceId: "w1",
  security: { tls: "unknown" as const, sshTunnel: false },
  connectionId: "c1",
  dialect: "postgres",
  serverVersion: "16",
  database: null,
  target: "server-1",
  capabilities: { ...PG_CAPS, databaseSwitch: (over.dialect ?? "postgres") === "postgres" },
  ...over,
});

beforeEach(() => {
  vi.resetAllMocks();
  useWorkspaces.setState({
    workspaces: [],
    activeWorkspaceId: null,
    closeRequest: null,
    connectRequest: null,
    reconnectAsk: null,
    queryTabAsk: null,
    queryTabPending: null,
  });
  useQueryRuns.setState({ runs: {} });
  usePendingChanges.setState({
    tabs: {},
    blocked: {},
    committing: {},
    committingIn: {},
    confirming: {},
    applied: {},
    editorOpen: {},
    awaitingReload: {},
    epoch: {},
  });
  useGridViews.setState({ views: {} });
  useConnections.setState({ items: [cfg()] });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info());
  vi.mocked(ipc.schemasList).mockResolvedValue(["audit", "public"]);
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  vi.mocked(ipc.workspaceClose).mockResolvedValue(undefined);
});

const open = async () => {
  await useWorkspaces.getState().openWorkspace("c1");
  return useWorkspaces.getState().workspaces[0].id;
};
const obj = { schema: "public", name: "t" };
const ws = () => useWorkspaces.getState().workspaces[0];

test("openWorkspace forwards the secrets and the accepted fingerprint", async () => {
  await useWorkspaces.getState().openWorkspace("c1", "pw", "ssh-pw", "SHA256:fp");
  expect(ipc.workspaceOpen).toHaveBeenCalledWith("c1", "pw", "ssh-pw", "SHA256:fp");
});

test("openWorkspace picks public for postgres and activates; reopening just activates", async () => {
  await open();
  expect(ws().currentSchema).toBe("public");
  expect(ws().name).toBe("Local PG");
  expect(ws().envTag).toBe("dev");
  await useWorkspaces.getState().openWorkspace("c1");
  expect(ipc.workspaceOpen).toHaveBeenCalledTimes(1);
  expect(useWorkspaces.getState().workspaces).toHaveLength(1);
});

test("the workspace keeps the tag and safe mode it was opened with", async () => {
  useConnections.setState({ items: [cfg({ envTag: "prod", safeMode: "confirmAll" })] });
  await open();
  expect(ws()).toMatchObject({ envTag: "prod", safeMode: "confirmAll" });
  // A later edit of the saved connection does not rewrite what the workspace was opened with.
  useConnections.setState({ items: [cfg({ envTag: "dev", safeMode: "off" })] });
  expect(ws()).toMatchObject({ envTag: "prod", safeMode: "confirmAll" });
});

test("mysql default schema is the connection database when present", async () => {
  useConnections.setState({ items: [cfg({ kind: "mySql", database: "shop" })] });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ dialect: "mySql" }));
  vi.mocked(ipc.schemasList).mockResolvedValue(["mysql", "shop"]);
  await open();
  expect(ws().currentSchema).toBe("shop");
});

test("sqlite default schema is main", async () => {
  useConnections.setState({ items: [cfg({ kind: "sqlite" })] });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ dialect: "sqlite" }));
  vi.mocked(ipc.schemasList).mockResolvedValue(["main"]);
  await open();
  expect(ws().currentSchema).toBe("main");
});

test("opening the same table twice activates the existing tab", async () => {
  const id = await open();
  const { openTableTab } = useWorkspaces.getState();
  openTableTab(id, { schema: "public", name: "users" });
  openTableTab(id, { schema: "public", name: "orders" });
  openTableTab(id, { schema: "public", name: "users" });
  expect(ws().tabs).toHaveLength(2);
  expect(ws().activeTabId).toBe(ws().tabs[0].id);
});

test("closeTableTabs closes every tab of the dropped table and only those", async () => {
  const id = await open();
  const { openTableTab, openQueryTab, closeTableTabs } = useWorkspaces.getState();
  openTableTab(id, { schema: "public", name: "users" });
  openTableTab(id, { schema: "public", name: "orders" });
  openTableTab(id, { schema: "audit", name: "users" });
  openQueryTab(id);
  closeTableTabs(id, { schema: "public", name: "users" });
  expect(ws().tabs.map((t) => (t.kind === "table" ? `${t.object.schema}.${t.object.name}` : t.kind))).toEqual([
    "public.orders",
    "audit.users",
    "query",
  ]);
  // Nothing of the table left: no-op.
  closeTableTabs(id, { schema: "public", name: "users" });
  expect(ws().tabs).toHaveLength(3);
});

test("can open 200 tabs without limit", async () => {
  const id = await open();
  for (let i = 0; i < 200; i++) useWorkspaces.getState().openQueryTab(id);
  expect(ws().tabs.length).toBe(200);
});

test("query tab titles count up and are never reused", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openQueryTab(id);
  s.openQueryTab(id);
  s.closeTab(id, ws().tabs[1].id);
  s.openQueryTab(id);
  expect(ws().tabs.map((t) => t.title)).toEqual(["Query 1", "Query 3"]);
});

test("closing a query tab closes its SQL session", async () => {
  const id = await open();
  useWorkspaces.getState().openQueryTab(id);
  const tab = ws().tabs[0];
  useWorkspaces.setState((st) => ({
    workspaces: st.workspaces.map((w) => ({
      ...w,
      tabs: w.tabs.map((t) => (t.kind === "query" ? { ...t, sqlSessionId: "s9" } : t)),
    })),
  }));
  useWorkspaces.getState().closeTab(id, tab.id);
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s9");
  expect(ws().activeTabId).toBeNull();
});

test("closing active tab activates its right neighbour, else left", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  for (let i = 0; i < 3; i++) s.openQueryTab(id);
  const [a, b, c] = ws().tabs.map((t) => t.id);
  s.activateTab(id, b);
  s.closeTab(id, b);
  expect(ws().activeTabId).toBe(c);
  s.closeTab(id, c);
  expect(ws().activeTabId).toBe(a);
  s.activateTab(id, a);
  s.closeTab(id, a);
  expect(ws().activeTabId).toBeNull();
});

test("with no mru (a restored workspace), closing the active tab falls back to its right neighbour, else its left", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  for (let i = 0; i < 3; i++) s.openQueryTab(id);
  const [a, b, c] = ws().tabs.map((t) => t.id);
  const noMru = (activeTabId: string) =>
    useWorkspaces.setState((st) => ({ workspaces: st.workspaces.map((w) => ({ ...w, activeTabId, mru: [] })) }));
  noMru(b);
  s.closeTab(id, b);
  expect(ws().activeTabId).toBe(c);
  noMru(c);
  s.closeTab(id, c);
  expect(ws().activeTabId).toBe(a);
  expect(ws().mru).toEqual([]);
});

test("closing an inactive tab keeps the active one", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openQueryTab(id);
  s.openQueryTab(id);
  const [a, b] = ws().tabs.map((t) => t.id);
  s.closeTab(id, a);
  expect(ws().activeTabId).toBe(b);
});

test("closeWorkspace calls backend, drops state and moves active", async () => {
  await open();
  await useWorkspaces.getState().closeWorkspace("w1");
  expect(ipc.workspaceClose).toHaveBeenCalledWith("w1");
  expect(useWorkspaces.getState().workspaces).toHaveLength(0);
  expect(useWorkspaces.getState().activeWorkspaceId).toBeNull();
});

test("updateTab patches query tabs only", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openQueryTab(id);
  s.openTableTab(id, { schema: "public", name: "t" });
  const [q, t] = ws().tabs;
  s.updateTab(id, q.id, { sql: "select 1", sqlSessionId: "s1", title: "Mine" });
  expect(ws().tabs[0]).toMatchObject({ sql: "select 1", sqlSessionId: "s1", title: "Mine" });
  s.updateTab(id, q.id, { sqlSessionId: null });
  expect(ws().tabs[0]).toMatchObject({ sql: "select 1", sqlSessionId: null });
  s.updateTab(id, t.id, { sql: "x", title: "Nope" });
  expect(ws().tabs[1]).toEqual(t);
});

test("closing a query tab drops its run state", async () => {
  const id = await open();
  useWorkspaces.getState().openQueryTab(id);
  const tab = ws().tabs[0];
  useQueryRuns.getState().start(tab.id, ["select 1"]);
  useWorkspaces.getState().closeTab(id, tab.id);
  expect(useQueryRuns.getState().runs[tab.id]).toBeUndefined();
});

test("closing a table tab with pending changes asks first", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, { schema: "public", name: "t" });
  const tab = ws().tabs[0];
  usePendingChanges.getState().addInsert(tab.id, obj);
  usePendingChanges.getState().addInsert(tab.id, obj);
  s.closeTab(id, tab.id);
  expect(ws().tabs).toHaveLength(1);
  expect(useWorkspaces.getState().closeRequest).toEqual({ wsId: id, tabId: tab.id, count: 2, tabs: 1 });
  useWorkspaces.getState().cancelClose();
  expect(useWorkspaces.getState().closeRequest).toBeNull();
  expect(usePendingChanges.getState().count(tab.id)).toBe(2);
  s.closeTab(id, tab.id);
  useWorkspaces.getState().confirmClose();
  expect(ws().tabs).toHaveLength(0);
  expect(useWorkspaces.getState().closeRequest).toBeNull();
  expect(usePendingChanges.getState().tabs[tab.id]).toBeUndefined();
});

test("closing a table tab without pending changes closes it at once", async () => {
  const id = await open();
  useWorkspaces.getState().openTableTab(id, { schema: "public", name: "t" });
  useWorkspaces.getState().closeTab(id, ws().tabs[0].id);
  expect(ws().tabs).toHaveLength(0);
  expect(useWorkspaces.getState().closeRequest).toBeNull();
});

test("closing a workspace with pending changes asks first, then drops them", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, { schema: "public", name: "t" });
  s.openTableTab(id, { schema: "public", name: "u" });
  s.openQueryTab(id);
  const [t, u] = ws().tabs;
  usePendingChanges.getState().addInsert(t.id, obj);
  usePendingChanges.getState().addInsert(u.id, obj);
  usePendingChanges.getState().addInsert(u.id, obj);
  await s.closeWorkspace(id);
  expect(ipc.workspaceClose).not.toHaveBeenCalled();
  expect(useWorkspaces.getState().closeRequest).toEqual({ wsId: id, tabId: null, count: 3, tabs: 2 });
  useWorkspaces.getState().cancelClose();
  expect(useWorkspaces.getState().workspaces).toHaveLength(1);
  await s.closeWorkspace(id);
  await useWorkspaces.getState().confirmClose();
  expect(ipc.workspaceClose).toHaveBeenCalledWith(id);
  expect(useWorkspaces.getState().workspaces).toHaveLength(0);
  expect(usePendingChanges.getState().tabs[t.id]).toBeUndefined();
  expect(usePendingChanges.getState().tabs[u.id]).toBeUndefined();
});

test("a tab or workspace whose commit is running is not closed (no discard offered)", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, { schema: "public", name: "t" });
  const tab = ws().tabs[0];
  usePendingChanges.getState().addInsert(tab.id, obj);
  usePendingChanges.setState((p) => ({ committing: { ...p.committing, [tab.id]: true } }));
  s.closeTab(id, tab.id);
  expect(ws().tabs).toHaveLength(1);
  expect(useWorkspaces.getState().closeRequest).toBeNull();
  await s.closeWorkspace(id);
  expect(useWorkspaces.getState().closeRequest).toBeNull();
  expect(ipc.workspaceClose).not.toHaveBeenCalled();
  expect(useWorkspaces.getState().isCommitting(id)).toBe(true);
  expect(useWorkspaces.getState().isCommitting(id, tab.id)).toBe(true);
  usePendingChanges.setState((p) => ({ committing: { ...p.committing, [tab.id]: false } }));
  expect(useWorkspaces.getState().isCommitting(id)).toBe(false);
  s.closeTab(id, tab.id);
  expect(useWorkspaces.getState().closeRequest).toMatchObject({ tabId: tab.id });
});

test("navigateTableTab changes the object and title of a table tab, in place", async () => {
  const id = await open();
  useWorkspaces.getState().openTableTab(id, { schema: "public", name: "orders" });
  useWorkspaces.getState().openQueryTab(id);
  const [table, query] = ws().tabs;
  const view = { page: 0, sort: null, filters: [] };
  const trail = [{ object: { schema: "public", name: "orders" }, view: { ...view, page: 3 } }];
  useWorkspaces.getState().navigateTableTab(id, table.id, { schema: "sales", name: "customers" }, view, trail);
  expect(ws().tabs[0]).toEqual({
    id: table.id,
    kind: "table",
    object: { schema: "sales", name: "customers" },
    title: "customers",
    preview: false,
    // The database and the target it was opened on stay its own (#725, #768).
    database: null,
    target: "server-1",
  });
  expect(useGridViews.getState().getTrail(table.id)).toEqual(trail);
  // Query tabs have no object: unchanged.
  useWorkspaces.getState().navigateTableTab(id, query.id, { schema: "x", name: "y" }, view, trail);
  expect(ws().tabs[1]).toEqual(query);
  expect(useGridViews.getState().getTrail(query.id)).toEqual([]);
});

test("navigateTableTab keeps the title of a renamed tab (#154)", async () => {
  const id = await open();
  useWorkspaces.getState().openTableTab(id, { schema: "public", name: "orders" });
  const [table] = ws().tabs;
  useWorkspaces.getState().renameTab(id, table.id, "Open orders");
  const view = { page: 0, sort: null, filters: [] };
  useWorkspaces.getState().navigateTableTab(id, table.id, { schema: "sales", name: "customers" }, view, []);
  expect(ws().tabs[0]).toMatchObject({ object: { schema: "sales", name: "customers" }, title: "Open orders" });
  // Renamed to exactly its table's name: still a name the user gave, kept too.
  useWorkspaces.getState().renameTab(id, table.id, "customers");
  useWorkspaces.getState().navigateTableTab(id, table.id, { schema: "public", name: "orders" }, view, []);
  expect(ws().tabs[0]).toMatchObject({ object: { schema: "public", name: "orders" }, title: "customers" });
});

const users = { schema: "public", name: "users" };
const orders = { schema: "public", name: "orders" };
const previews = () => ws().tabs.filter((t) => t.kind === "table" && t.preview);

test("two single clicks leave one preview tab showing the second object", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users, { preview: true });
  s.openTableTab(id, orders, { preview: true });
  expect(ws().tabs).toHaveLength(1);
  expect(ws().tabs[0]).toMatchObject({ kind: "table", object: orders, preview: true });
  expect(ws().activeTabId).toBe(ws().tabs[0].id);
  expect(ws().mru).toEqual([ws().tabs[0].id]);
});

test("a preview tab does not replace a pinned tab and opens next to it", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users);
  s.openTableTab(id, orders, { preview: true });
  expect(ws().tabs.map((t) => t.title)).toEqual(["users", "orders"]);
  expect(ws().tabs[0]).toMatchObject({ preview: false });
});

test("a single click on an object already pinned activates it, no preview duplicate", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users);
  s.openTableTab(id, orders);
  s.openTableTab(id, users, { preview: true });
  expect(ws().tabs).toHaveLength(2);
  expect(previews()).toHaveLength(0);
  expect(ws().activeTabId).toBe(ws().tabs[0].id);
});

test("a double click pins the preview tab of that object", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users, { preview: true });
  s.openTableTab(id, users, { preview: false });
  expect(ws().tabs).toHaveLength(1);
  expect(ws().tabs[0]).toMatchObject({ preview: false });
  s.openTableTab(id, orders, { preview: true });
  expect(ws().tabs.map((t) => t.title)).toEqual(["users", "orders"]);
});

test("pinTab pins a preview tab", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users, { preview: true });
  s.pinTab(id, ws().tabs[0].id);
  expect(ws().tabs[0]).toMatchObject({ preview: false });
  s.openTableTab(id, orders, { preview: true });
  expect(ws().tabs).toHaveLength(2);
});

test("the first sort or page change in a preview tab pins it", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users, { preview: true });
  s.openTableTab(id, orders);
  const [pv, pinned] = ws().tabs.map((t) => t.id);
  useGridViews.getState().setView(pinned, { page: 1 });
  expect(ws().tabs[0]).toMatchObject({ preview: true });
  useGridViews.getState().setView(pv, { sort: ["id", "asc"] });
  expect(ws().tabs[0]).toMatchObject({ preview: false });
});

test("a pending change pins a preview tab; opening or viewing it does not", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users, { preview: true });
  s.openTableTab(id, orders);
  const [pv, pinned] = ws().tabs.map((t) => t.id);
  usePendingChanges.getState().addInsert(pinned, orders);
  expect(ws().tabs[0]).toMatchObject({ preview: true });
  usePendingChanges.getState().addInsert(pv, users);
  expect(ws().tabs[0]).toMatchObject({ preview: false });
  // The next single click opens a new preview tab instead of replacing the edited one.
  s.openTableTab(id, { schema: "public", name: "items" }, { preview: true });
  expect(ws().tabs).toHaveLength(3);
  expect(usePendingChanges.getState().count(pv)).toBe(1);
});

test("the grid latching its page size does not pin a preview tab", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users, { preview: true });
  const pv = ws().tabs[0].id;
  // What usePagedTable does when the tab mounts, and when the setting changes later.
  useGridViews.getState().setView(pv, { pageSize: 300 });
  useGridViews.getState().setView(pv, { pageSize: 50, page: 0 });
  expect(ws().tabs[0]).toMatchObject({ preview: true });
  // So the next single click still replaces it.
  s.openTableTab(id, orders, { preview: true });
  expect(ws().tabs).toHaveLength(1);
  expect(ws().tabs[0]).toMatchObject({ object: orders, preview: true });
});

test("filtering a preview tab pins it", async () => {
  const id = await open();
  useWorkspaces.getState().openTableTab(id, users, { preview: true });
  const pv = ws().tabs[0].id;
  useGridViews.getState().setView(pv, { filters: [{ column: "id", op: "eq", values: ["1"] }], page: 0 });
  expect(ws().tabs[0]).toMatchObject({ preview: false });
});

test("following a foreign key in a preview tab pins it", async () => {
  const id = await open();
  useWorkspaces.getState().openTableTab(id, orders, { preview: true });
  const pv = ws().tabs[0].id;
  const view = { page: 0, sort: null, filters: [{ column: "id", op: "eq" as const, values: ["42"] }] };
  useWorkspaces.getState().navigateTableTab(id, pv, users, view, [{ object: orders, view: { page: 0, sort: null, filters: [] } }]);
  expect(ws().tabs[0]).toMatchObject({ object: users, preview: false });
  useWorkspaces.getState().openTableTab(id, { schema: "public", name: "items" }, { preview: true });
  expect(ws().tabs.map((t) => t.title)).toEqual(["users", "items"]);
});

test("replacing a preview tab drops its grid view and mru entry", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users, { preview: true });
  const first = ws().tabs[0].id;
  s.openTableTab(id, orders, { preview: true });
  expect(useGridViews.getState().views[first]).toBeUndefined();
  expect(ws().mru).not.toContain(first);
});

test("mru lists tabs most recently used first, query tabs included", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users);
  s.openQueryTab(id);
  s.openTableTab(id, orders);
  const [a, b, c] = ws().tabs.map((t) => t.id);
  expect(ws().mru).toEqual([c, b, a]);
  s.activateTab(id, a);
  expect(ws().mru).toEqual([a, c, b]);
  s.openTableTab(id, orders); // already open: activates and bumps
  expect(ws().mru).toEqual([c, a, b]);
});

test("closing the active tab activates the previous one in mru", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  for (let i = 0; i < 3; i++) s.openQueryTab(id);
  const [a, b, c] = ws().tabs.map((t) => t.id);
  s.activateTab(id, a);
  s.activateTab(id, c);
  s.closeTab(id, c);
  expect(ws().activeTabId).toBe(a);
  expect(ws().mru).toEqual([a, b]);
  s.closeTab(id, b); // inactive: the active tab is kept
  expect(ws().activeTabId).toBe(a);
  expect(ws().mru).toEqual([a]);
});

// ---- Restored (disconnected) workspaces ----

const restored = (over: Partial<Workspace> = {}): Workspace => ({
  id: "restored:1",
  connectionId: "c1",
  name: "Local PG",
  color: "swatch-1",
  envTag: "dev",
  dialect: "postgres",
  status: "disconnected",
  database: null,
  schemas: ["audit"],
  currentSchema: "audit",
  tabs: [
    { id: "t1", kind: "table", object: { schema: "audit", name: "log" }, title: "log", preview: true },
    { id: "t2", kind: "query", title: "Query 2", sql: "select 1", sqlSessionId: null },
  ],
  activeTabId: "t1",
  mru: ["t1", "t2"],
  ...over,
});
const restore = (over: Partial<Workspace> = {}) => {
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null });
  useWorkspaces.getState().restoreWorkspaces([restored(over)], "restored:1");
};

test("a newly opened workspace is connected and remembers its database", async () => {
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ database: "app" }));
  await open();
  expect(ws()).toMatchObject({ status: "connected", database: "app" });
});

test("a workspace keeps the capabilities and dialect its connection reported", async () => {
  const docs: Capabilities = { ...PG_CAPS, sqlEditor: false, routines: false, documents: true, databaseSwitch: false };
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ dialect: null, capabilities: docs }));
  vi.mocked(ipc.schemasList).mockResolvedValue(["app", "logs"]);
  await open();
  expect(ws()).toMatchObject({ capabilities: docs, dialect: null, currentSchema: "app" });
  expect(capabilitiesOf(ws())).toEqual(docs);
});

test("a restored workspace switches database only when its connection can", async () => {
  restore({ database: "other" });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(
    info({ database: "app", capabilities: { ...PG_CAPS, databaseSwitch: false } }),
  );
  await useWorkspaces.getState().openWorkspace("c1");
  expect(ipc.workspaceSwitchDatabase).not.toHaveBeenCalled();
  expect(ws()).toMatchObject({ status: "connected", capabilities: { databaseSwitch: false } });
});

test("before its first connect a workspace has the SQL capabilities of its dialect", () => {
  restore();
  expect(ws().capabilities).toBeUndefined();
  expect(capabilitiesOf(ws())).toEqual(PG_CAPS);
  expect(capabilitiesOf({ ...ws(), dialect: "sqlite" })).toEqual({
    ...PG_CAPS,
    databaseSwitch: false,
    throughput: false,
    structureEditing: STRUCTURE_EDITING.sqlite,
  });
});

test("openWorkspace connects a disconnected workspace in place, keeping its tabs", async () => {
  restore();
  await useWorkspaces.getState().openWorkspace("c1", "pw");
  expect(ipc.workspaceOpen).toHaveBeenCalledWith("c1", "pw", null, null);
  expect(useWorkspaces.getState().workspaces).toHaveLength(1);
  expect(ws()).toMatchObject({
    id: "w1",
    status: "connected",
    schemas: ["audit", "public"],
    currentSchema: "audit",
    activeTabId: "t1",
    mru: ["t1", "t2"],
  });
  // Restored tabs record no database nor target: they take the ones the workspace connected
  // to (#725, #768); a tab that recorded them keeps them (workspaces.switchTabs.test.ts,
  // workspaces.otherServer.test.ts).
  expect(ws().tabs).toEqual(
    restored().tabs.map((t) => (t.kind === "table" ? { ...t, database: ws().database, target: "server-1" } : t)),
  );
  expect(ws().tabs.find((t) => t.kind === "table")).toHaveProperty("database");
  expect(useWorkspaces.getState().activeWorkspaceId).toBe("w1");
  // Numbering carries over to the new id.
  useWorkspaces.getState().openQueryTab("w1");
  expect(ws().tabs[2].title).toBe("Query 3");
});

test("a restored schema that no longer exists falls back to the default one", async () => {
  restore({ currentSchema: "gone", schemas: ["gone"] });
  await useWorkspaces.getState().openWorkspace("c1");
  expect(ws().currentSchema).toBe("public");
});

test("status is connecting during the connect and back to disconnected on error", async () => {
  restore();
  let fail!: (e: unknown) => void;
  vi.mocked(ipc.workspaceOpen).mockReturnValue(new Promise((_, rej) => (fail = rej)));
  const p = useWorkspaces.getState().openWorkspace("c1");
  expect(ws().status).toBe("connecting");
  // A second open while connecting does not open twice.
  const p2 = useWorkspaces.getState().openWorkspace("c1");
  fail({ kind: "auth", message: "password required" });
  await expect(p).rejects.toMatchObject({ message: "password required" });
  await expect(p2).rejects.toMatchObject({ message: "password required" });
  expect(ipc.workspaceOpen).toHaveBeenCalledTimes(1);
  expect(ws()).toMatchObject({ id: "restored:1", status: "disconnected" });
  expect(ws().tabs).toHaveLength(2);
});

test("a failed schema list closes the backend workspace and stays disconnected", async () => {
  restore();
  vi.mocked(ipc.schemasList).mockRejectedValue({ kind: "connection", message: "boom" });
  await expect(useWorkspaces.getState().openWorkspace("c1")).rejects.toMatchObject({ message: "boom" });
  expect(ipc.workspaceClose).toHaveBeenCalledWith("w1");
  expect(ws()).toMatchObject({ id: "restored:1", status: "disconnected" });
});

test("postgres switches back to the restored database", async () => {
  restore({ database: "other" });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ database: "app" }));
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info({ database: "other" }));
  await useWorkspaces.getState().openWorkspace("c1");
  expect(ipc.workspaceSwitchDatabase).toHaveBeenCalledWith("w1", "other");
  expect(ipc.schemasList).toHaveBeenCalledWith("w1");
  expect(vi.mocked(ipc.workspaceSwitchDatabase).mock.invocationCallOrder[0]).toBeLessThan(
    vi.mocked(ipc.schemasList).mock.invocationCallOrder[0],
  );
  expect(ws()).toMatchObject({ status: "connected", database: "other" });
});

test("a failed database switch connects on the default database, closes the table tabs and says so", async () => {
  restore({ database: "dropped" });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ database: "app" }));
  vi.mocked(ipc.workspaceSwitchDatabase).mockRejectedValue({ kind: "notFound", message: "no db" });
  await useWorkspaces.getState().openWorkspace("c1");
  expect(ws()).toMatchObject({ status: "connected", database: "app", currentSchema: "audit" });
  // The table tabs would show the default database's tables under the old titles.
  expect(ws().tabs.map((t) => t.id)).toEqual(["t2"]);
  expect(ws()).toMatchObject({ activeTabId: "t2", mru: ["t2"] });
  expect(ws().notice).toBe(strings.session.databaseFallback("dropped", "app"));
  useWorkspaces.getState().dismissNotice("w1");
  expect(ws().notice).toBeNull();
});

test("query tabs record the database their session was opened on, and keep it across a switch", async () => {
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ database: "app" }));
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info({ database: "other" }));
  const id = await open();
  useWorkspaces.getState().openQueryTab(id);
  const tabId = ws().tabs[0].id;
  useWorkspaces.getState().updateTab(id, tabId, { sqlSessionId: "s1", database: "app" });
  await useWorkspaces.getState().switchDatabase(id, "other");
  expect(ws().database).toBe("other");
  expect(ws().tabs[0]).toMatchObject({ kind: "query", sqlSessionId: "s1", database: "app" });
});

test("the same database or a mysql workspace does not switch", async () => {
  restore({ database: "app" });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ database: "app" }));
  await useWorkspaces.getState().openWorkspace("c1");
  restore({ database: "shop", dialect: "mySql" });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ dialect: "mySql", database: null }));
  await useWorkspaces.getState().openWorkspace("c1");
  expect(ipc.workspaceSwitchDatabase).not.toHaveBeenCalled();
});

test("closing a disconnected workspace does not call the backend", async () => {
  restore();
  await useWorkspaces.getState().closeWorkspace("restored:1");
  expect(ipc.workspaceClose).not.toHaveBeenCalled();
  expect(useWorkspaces.getState().workspaces).toHaveLength(0);
});

test("a workspace closed while connecting closes the backend one when it arrives", async () => {
  restore();
  let done!: (v: ReturnType<typeof info>) => void;
  vi.mocked(ipc.workspaceOpen).mockReturnValue(new Promise((r) => (done = r)));
  const p = useWorkspaces.getState().openWorkspace("c1");
  await useWorkspaces.getState().closeWorkspace("restored:1");
  expect(ipc.workspaceClose).not.toHaveBeenCalled();
  done(info());
  await p;
  expect(ipc.workspaceClose).toHaveBeenCalledWith("w1");
  expect(useWorkspaces.getState().workspaces).toHaveLength(0);
});

test("activating a tab or selecting a disconnected workspace requests a connect", async () => {
  restore();
  useWorkspaces.getState().activateTab("restored:1", "t2");
  expect(useWorkspaces.getState().connectRequest).toEqual({ workspaceId: "restored:1" });
  expect(ws().activeTabId).toBe("t2");
  useWorkspaces.getState().clearConnectRequest();
  useWorkspaces.getState().setActiveWorkspace("restored:1");
  expect(useWorkspaces.getState().connectRequest).toEqual({ workspaceId: "restored:1" });
  useWorkspaces.getState().clearConnectRequest();
  useWorkspaces.setState({ workspaces: [restored({ status: "connecting" })] });
  useWorkspaces.getState().activateTab("restored:1", "t1");
  expect(useWorkspaces.getState().connectRequest).toBeNull();
});

test("a connected workspace never requests a connect", async () => {
  const id = await open();
  useWorkspaces.getState().openQueryTab(id);
  useWorkspaces.getState().activateTab(id, ws().tabs[0].id);
  useWorkspaces.getState().setActiveWorkspace(id);
  expect(useWorkspaces.getState().connectRequest).toBeNull();
});

// ---- #371: a SQL tab asked for on a disconnected workspace ----

test("requestQueryTab on a connected workspace opens the tab at once, no offer, no connect", async () => {
  const id = await open();
  useWorkspaces.getState().requestQueryTab(id, { sql: "select 2" });
  expect(ws().tabs[ws().tabs.length - 1]).toMatchObject({ kind: "query", sql: "select 2" });
  expect(useWorkspaces.getState().queryTabAsk).toBeNull();
  expect(useWorkspaces.getState().connectRequest).toBeNull();
});

test("requestQueryTab on a disconnected workspace opens no tab and offers to connect; nothing connects yet", () => {
  restore();
  useWorkspaces.getState().requestQueryTab("restored:1", { sql: "select 2" });
  expect(ws().tabs).toHaveLength(2);
  expect(useWorkspaces.getState().queryTabAsk).toEqual({ wsId: "restored:1", request: { sql: "select 2" } });
  expect(useWorkspaces.getState().connectRequest).toBeNull();
});

test("accepting the offer requests the normal connect; the tab asked for waits for it", () => {
  restore();
  useWorkspaces.getState().requestQueryTab("restored:1", { sql: "select 2", savedName: "q", run: true });
  useWorkspaces.getState().confirmQueryTab();
  expect(useWorkspaces.getState().queryTabAsk).toBeNull();
  expect(useWorkspaces.getState().connectRequest).toEqual({ workspaceId: "restored:1" });
  expect(useWorkspaces.getState().queryTabPending).toEqual({
    connectionId: "c1",
    request: { sql: "select 2", savedName: "q", run: true },
  });
  expect(ws().tabs).toHaveLength(2);
});

test("cancelling the offer drops the request: no tab, no connect", () => {
  restore();
  useWorkspaces.getState().requestQueryTab("restored:1");
  useWorkspaces.getState().cancelQueryTab();
  expect(useWorkspaces.getState().queryTabAsk).toBeNull();
  expect(useWorkspaces.getState().connectRequest).toBeNull();
  expect(ws().tabs).toHaveLength(2);
});

/** Restored, the offer accepted with `request`, then connected (w1). */
const acceptedThenConnected = async (request: Parameters<ReturnType<typeof useWorkspaces.getState>["requestQueryTab"]>[1]) => {
  restore();
  useWorkspaces.setState({ queryTabPending: null });
  useChrome.setState({ runRequests: {} });
  useWorkspaces.getState().requestQueryTab("restored:1", request);
  useWorkspaces.getState().confirmQueryTab();
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info());
  vi.mocked(ipc.schemasList).mockResolvedValue(["audit"]);
  await useWorkspaces.getState().openWorkspace("c1");
  expect(ws()).toMatchObject({ id: "w1", status: "connected" });
};
const lastTab = () => ws().tabs[ws().tabs.length - 1];

test("a successful connect opens the tab asked for, on screen, and runs it; then the request is gone", async () => {
  await acceptedThenConnected({ sql: "select 3", run: true });
  useWorkspaces.getState().settleQueryTab("c1", true);
  expect(lastTab()).toMatchObject({ kind: "query", sql: "select 3" });
  expect(ws().activeTabId).toBe(lastTab().id);
  expect(useChrome.getState().runRequests[lastTab().id]).toBe(1);
  expect(useWorkspaces.getState().queryTabPending).toBeNull();
  // Settling again (another connect later) opens nothing more.
  useWorkspaces.getState().settleQueryTab("c1", true);
  expect(ws().tabs).toHaveLength(3);
});

test("a saved query asked for opens linked to its name", async () => {
  await acceptedThenConnected({ sql: "select 4", savedName: "Saved" });
  useWorkspaces.getState().settleQueryTab("c1", true);
  expect(lastTab()).toMatchObject({ kind: "query", title: "Saved", savedName: "Saved", sql: "select 4" });
  expect(useChrome.getState().runRequests).toEqual({});
});

test("a failed, cancelled or superseded connect drops the request: nothing opens, even on a later connect", async () => {
  await acceptedThenConnected({ sql: "select 3", run: true });
  useWorkspaces.getState().settleQueryTab("c1", false);
  expect(useWorkspaces.getState().queryTabPending).toBeNull();
  useWorkspaces.getState().settleQueryTab("c1", true);
  expect(ws().tabs).toHaveLength(2);
  expect(useChrome.getState().runRequests).toEqual({});
});

test("another connection's connect leaves the request alone", async () => {
  await acceptedThenConnected({ sql: "select 3" });
  useWorkspaces.getState().settleQueryTab("c2", true);
  expect(useWorkspaces.getState().queryTabPending).not.toBeNull();
  expect(ws().tabs).toHaveLength(2);
});

test("connected while the user went to another workspace: the tab opens with its text but does not run", async () => {
  await acceptedThenConnected({ sql: "select 3", run: true });
  useWorkspaces.setState((s) => ({ workspaces: [...s.workspaces, { ...ws(), id: "w2", connectionId: "c2" }], activeWorkspaceId: "w2" }));
  useWorkspaces.getState().settleQueryTab("c1", true);
  expect(lastTab()).toMatchObject({ kind: "query", sql: "select 3" });
  expect(useChrome.getState().runRequests).toEqual({});
});

test("closing the workspace while it connects drops the request and the offer", async () => {
  restore();
  useWorkspaces.getState().requestQueryTab("restored:1", { sql: "select 3", run: true });
  useWorkspaces.getState().confirmQueryTab();
  await useWorkspaces.getState().closeWorkspace("restored:1");
  expect(useWorkspaces.getState().queryTabPending).toBeNull();
  restore();
  useWorkspaces.getState().requestQueryTab("restored:1");
  await useWorkspaces.getState().closeWorkspace("restored:1");
  expect(useWorkspaces.getState().queryTabAsk).toBeNull();
});

test("an offer still open when the workspace connects another way follows it: accepting opens the tab", async () => {
  restore();
  useWorkspaces.getState().requestQueryTab("restored:1", { sql: "select 5" });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info());
  vi.mocked(ipc.schemasList).mockResolvedValue(["audit"]);
  await useWorkspaces.getState().openWorkspace("c1");
  expect(useWorkspaces.getState().queryTabAsk?.wsId).toBe("w1");
  useWorkspaces.getState().confirmQueryTab();
  expect(lastTab()).toMatchObject({ kind: "query", sql: "select 5" });
  expect(useWorkspaces.getState().connectRequest).toBeNull();
});

test("a run asked for where no tab can open runs nothing, never the active SQL tab", async () => {
  const id = await open();
  useWorkspaces.getState().openQueryTab(id, "select 1");
  const active = ws().activeTabId!;
  useChrome.setState({ runRequests: {} });
  // A ClickHouse workspace without its SQL editor opens no query tab (fail closed).
  useWorkspaces.setState((s) => ({
    workspaces: s.workspaces.map((w) => ({ ...w, kind: "clickHouse" as const, capabilities: { ...PG_CAPS, sqlEditor: false } })),
  }));
  useWorkspaces.getState().requestQueryTab(id, { sql: "select 2", run: true });
  expect(ws().activeTabId).toBe(active);
  expect(useChrome.getState().runRequests).toEqual({});
});

test("splitting a disconnected workspace opens an empty pane, not a dead SQL tab", () => {
  restore();
  useWorkspaces.getState().splitPane("restored:1", "right");
  expect(ws().split).not.toBeNull();
  expect(ws().tabs).toHaveLength(2);
  expect(useWorkspaces.getState().queryTabAsk).toBeNull();
});

test("restoreWorkspaces skips a connection already open and keeps the active workspace", async () => {
  const id = await open();
  useWorkspaces.getState().restoreWorkspaces(
    [restored(), restored({ id: "restored:2", connectionId: "c2" })],
    "restored:1",
  );
  expect(useWorkspaces.getState().workspaces.map((w) => w.id)).toEqual([id, "restored:2"]);
  expect(useWorkspaces.getState().activeWorkspaceId).toBe(id);
});

test("switchDatabase closes table tabs, keeps query tabs and updates database and schemas", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, { schema: "public", name: "t1" });
  s.openTableTab(id, { schema: "public", name: "t2" }, { preview: true });
  s.openQueryTab(id);
  const q = ws().tabs.find((t) => t.kind === "query")?.id;
  const dropView = vi.spyOn(useGridViews.getState(), "dropView");
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info({ database: "other" }));
  vi.mocked(ipc.schemasList).mockResolvedValue(["public", "x"]);
  await useWorkspaces.getState().switchDatabase(id, "other");
  expect(ws().tabs.map((t) => t.id)).toEqual([q]);
  expect(ws().mru).toEqual([q]);
  expect(ws().activeTabId).toBe(q);
  expect(dropView).toHaveBeenCalledTimes(2);
  expect(ws()).toMatchObject({ database: "other", schemas: ["public", "x"], currentSchema: "public" });
});

test("switchDatabase refuses while a table tab has pending changes, before any backend call", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, obj);
  s.openTableTab(id, { schema: "public", name: "u" });
  const [t, u] = ws().tabs;
  usePendingChanges.getState().addInsert(t.id, obj);
  usePendingChanges.getState().addInsert(u.id, obj);
  usePendingChanges.getState().addInsert(u.id, obj);
  await expect(useWorkspaces.getState().switchDatabase(id, "other")).rejects.toEqual({
    kind: "invalid",
    message: strings.workspace.switchDatabasePending(3),
  });
  // Nothing switched, nothing closed, nothing dropped.
  expect(ipc.workspaceSwitchDatabase).not.toHaveBeenCalled();
  expect(ws().tabs).toHaveLength(2);
  expect(useWorkspaces.getState().closeRequest).toBeNull();
  expect(usePendingChanges.getState().count(u.id)).toBe(2);
  // Once committed or discarded, the switch goes through.
  usePendingChanges.getState().drop(t.id);
  usePendingChanges.getState().drop(u.id);
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info({ database: "other" }));
  await useWorkspaces.getState().switchDatabase(id, "other");
  expect(ws().tabs).toHaveLength(0);
  expect(ws().database).toBe("other");
});

test("switchDatabase stays on the new database when schemasList fails, and says so in a notice (#40)", async () => {
  const id = await open();
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info({ database: "other" }));
  vi.mocked(ipc.schemasList).mockRejectedValue({ kind: "io", message: "boom" });
  // The switch itself went through: no "Could not switch database".
  await useWorkspaces.getState().switchDatabase(id, "other");
  expect(ws()).toMatchObject({
    database: "other",
    schemas: [],
    currentSchema: null,
    notice: strings.workspace.schemasFailedAfterSwitch("other", "boom"),
  });
});

test("switchDatabase changes database, schemas and schema in one update (#40)", async () => {
  const id = await open();
  useWorkspaces.getState().setSchema(id, "audit");
  const seen: [string | null, string | null][] = [];
  const unsubscribe = useWorkspaces.subscribe((s) => seen.push([s.workspaces[0].database, s.workspaces[0].currentSchema]));
  onTestFinished(unsubscribe);
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info({ database: "other" }));
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  await useWorkspaces.getState().switchDatabase(id, "other");
  // Never the new database with the old schema (a wasted objectsList on a schema it may not have).
  expect(seen).not.toContainEqual(["other", "audit"]);
  expect(ws()).toMatchObject({ database: "other", schemas: ["public"], currentSchema: "public" });
});

test("switchDatabase failure leaves the workspace untouched; a second switch while one runs is refused (#40)", async () => {
  const id = await open();
  useWorkspaces.getState().openTableTab(id, { schema: "public", name: "t1" });
  vi.mocked(ipc.workspaceSwitchDatabase).mockRejectedValueOnce({ kind: "invalid", message: "nope" });
  await expect(useWorkspaces.getState().switchDatabase(id, "other")).rejects.toBeTruthy();
  expect(ws().tabs).toHaveLength(1);
  let release: (v: ReturnType<typeof info>) => void = () => {};
  vi.mocked(ipc.workspaceSwitchDatabase).mockReturnValueOnce(new Promise((r) => (release = r)));
  const first = useWorkspaces.getState().switchDatabase(id, "a");
  await expect(useWorkspaces.getState().switchDatabase(id, "b")).rejects.toEqual({
    kind: "invalid",
    message: strings.workspace.switchDatabaseRunning,
  });
  release(info({ database: "a" }));
  await first;
  expect(ipc.workspaceSwitchDatabase).toHaveBeenCalledTimes(2);
  expect(ws().database).toBe("a");
});

test("toggleSidebar flips the app-level sidebar flag", () => {
  useWorkspaces.setState({ sidebarVisible: true });
  useWorkspaces.getState().toggleSidebar();
  expect(useWorkspaces.getState().sidebarVisible).toBe(false);
  useWorkspaces.getState().toggleSidebar();
  expect(useWorkspaces.getState().sidebarVisible).toBe(true);
});

test("before its first connect a document workspace has the document capabilities", () => {
  restore();
  expect(capabilitiesOf({ ...ws(), dialect: null })).toEqual(documentCapabilities);
});

test("capabilities_of_uses_kind_before_connect: Redis is key-value, MongoDB stays documents", () => {
  restore({ dialect: null, kind: "redis" });
  expect(ws().capabilities).toBeUndefined();
  expect(capabilitiesOf(ws())).toBe(keyValueCapabilities);
  // Mirror of `driver::capabilities(Redis)` (`capabilities_per_kind` in Rust): keys and a
  // console (its own stream is counted), nothing of the SQL or document families.
  const kv = keyValueCapabilities;
  expect([kv.keyValue, kv.throughput]).toEqual([true, true]);
  expect([kv.sqlEditor, kv.gridEditing, kv.routines, kv.ddl, kv.foreignKeys]).toEqual([false, false, false, false, false]);
  expect([kv.documents, kv.databaseSwitch, kv.structureEditing, kv.boards]).toEqual([false, false, false, false]);
  expect(kv.processes).toBe(false);
  expect(sqlCapabilities("postgres").keyValue).toBe(false);
  expect(documentCapabilities.keyValue).toBe(false);
  // MongoDB, and a workspace without a dialect saved before `kind` existed: documents.
  expect(capabilitiesOf({ ...ws(), kind: "mongoDb" })).toBe(documentCapabilities);
  expect(capabilitiesOf({ ...ws(), kind: undefined })).toBe(documentCapabilities);
  // A SQL workspace follows its dialect, whatever its kind says.
  expect(capabilitiesOf({ ...ws(), dialect: "postgres", kind: "postgres" })).toEqual(PG_CAPS);
  // What the connection reported wins.
  expect(capabilitiesOf({ ...ws(), capabilities: PG_CAPS })).toBe(PG_CAPS);
});

test("query_tab_kind: the one gate of query tabs, the console only with the redis flag", () => {
  const redis = { ...ws(), dialect: null, kind: "redis" as const };
  const on = { redis: true };
  const off = { redis: false };
  // A SQL workspace: its editor, whatever the flag.
  for (const flags of [on, off]) expect(queryTabKind({ ...ws(), dialect: "postgres", capabilities: PG_CAPS }, flags)).toBe("sql");
  // Redis, connected or restored (key-value by its driver alone): a console, with the flag only.
  for (const capabilities of [keyValueCapabilities, undefined]) {
    expect(queryTabKind({ ...redis, capabilities }, on)).toBe("console");
    expect(queryTabKind({ ...redis, capabilities }, off)).toBeNull();
  }
  // Documents: nothing, flag or not.
  expect(queryTabKind({ ...ws(), dialect: null, capabilities: documentCapabilities }, on)).toBeNull();
  // Without flags given it reads the app's (all off until the backend told them).
  onTestFinished(() => useFlags.setState({ redis: false }));
  expect(queryTabKind({ ...redis, capabilities: keyValueCapabilities })).toBeNull();
  useFlags.setState({ redis: true });
  expect(queryTabKind({ ...redis, capabilities: keyValueCapabilities })).toBe("console");
});

test("can_open_query_tab: a SQL editor or a key-value console", () => {
  expect(canOpenQueryTab(PG_CAPS)).toBe(true);
  expect(canOpenQueryTab(sqlCapabilities("sqlite"))).toBe(true);
  expect(canOpenQueryTab(keyValueCapabilities)).toBe(true);
  expect(canOpenQueryTab(documentCapabilities)).toBe(false);
});

test("a workspace records the driver of its connection when it opens or reconnects", async () => {
  useConnections.setState({ items: [cfg({ kind: "redis", port: 6379, database: "3" })] });
  const caps = keyValueCapabilities;
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ dialect: null, capabilities: caps, database: "db3" }));
  vi.mocked(ipc.schemasList).mockResolvedValue(["db0", "db3"]);
  await open();
  expect(ws()).toMatchObject({ kind: "redis", dialect: null, capabilities: caps });
  // Restored without a kind (an older state), it gets it on connect.
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null });
  restore({ dialect: null, kind: undefined, tabs: [], activeTabId: null, mru: [] });
  await useWorkspaces.getState().openWorkspace("c1");
  expect(ws()).toMatchObject({ status: "connected", kind: "redis" });
});

test("default_schema_is_the_connection_db: a key-value workspace opens on its database, else on db0", async () => {
  const dbs = ["db0", "db1", "db2", "db3"];
  useConnections.setState({ items: [cfg({ kind: "redis", port: 6379, database: "3" })] });
  vi.mocked(ipc.schemasList).mockResolvedValue(dbs);
  // The backend names the database it opened ("db<n>", `WorkspaceInfo.database`).
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(
    info({ dialect: null, capabilities: keyValueCapabilities, database: "db3" }),
  );
  await open();
  expect(ws()).toMatchObject({ currentSchema: "db3", schemas: dbs, database: "db3" });
  expect(defaultKeyValueSchema(dbs, "db3")).toBe("db3");
  // Unknown or absent: db0, then whatever comes first.
  expect(defaultKeyValueSchema(dbs, "db9")).toBe("db0");
  expect(defaultKeyValueSchema(dbs, null)).toBe("db0");
  expect(defaultKeyValueSchema(["db5", "db7"], "3")).toBe("db5");
  expect(defaultKeyValueSchema([], "db3")).toBeNull();

  // A restored workspace that connects: its saved database if it still exists, else the connection's.
  for (const [saved, expected] of [["db1", "db1"], ["db42", "db3"], [null, "db3"]] as const) {
    useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null });
    restore({ dialect: null, kind: "redis", currentSchema: saved, tabs: [], activeTabId: null, mru: [] });
    await useWorkspaces.getState().openWorkspace("c1");
    expect(ws(), String(saved)).toMatchObject({ status: "connected", currentSchema: expected });
  }
  // The other families keep their rule (the first schema for documents, public for PostgreSQL).
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null });
  useConnections.setState({ items: [cfg({ kind: "mongoDb", database: "db3" })] });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ dialect: null, capabilities: documentCapabilities, database: "db3" }));
  await open();
  expect(ws().currentSchema).toBe("db0");
});

// ---- Task 4: capsule tab bar (navigation history, rename, close others, positional moves) ----

const ids = () => ws().tabs.map((t) => t.id);
const active = () => ws().activeTabId;

test("back_forward_navigation: back and forward walk the tabs visited, like a browser", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openQueryTab(id);
  s.openQueryTab(id);
  s.openQueryTab(id);
  const [a, b, c] = ids();
  s.activateTab(id, a);
  expect(canNavigate(ws(), -1)).toBe(true);
  expect(canNavigate(ws(), 1)).toBe(false);
  expect(s.navigate(id, -1)).toBe(true);
  expect(active()).toBe(c);
  s.navigate(id, -1);
  expect(active()).toBe(b);
  expect(canNavigate(ws(), 1)).toBe(true);
  s.navigate(id, 1);
  expect(active()).toBe(c);
  s.navigate(id, 1);
  expect(active()).toBe(a);
  expect(s.navigate(id, 1)).toBe(false);
  expect(active()).toBe(a);
  // A visit after going back drops the forward entries.
  s.navigate(id, -1);
  s.activateTab(id, b);
  expect(canNavigate(ws(), 1)).toBe(false);
  s.navigate(id, -1);
  expect(active()).toBe(c);
  // Navigation keeps the most-recent order (Ctrl+Tab) up to date.
  expect(ws().mru[0]).toBe(c);
});

test("back skips closed tabs and the tab already shown", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openQueryTab(id);
  s.openQueryTab(id);
  s.openQueryTab(id);
  const [a, b, c] = ids();
  s.activateTab(id, b);
  s.closeTab(id, b);
  // Closing b showed c (most recent); back from there goes to a, not b nor c again.
  expect(active()).toBe(c);
  s.navigate(id, -1);
  expect(active()).toBe(a);
  expect(ws().nav?.entries.some((e) => e.tabId === b)).toBe(false);
});

test("back reopens the table a replaced preview tab showed", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users, { preview: true });
  s.openTableTab(id, orders, { preview: true });
  expect(ws().tabs).toHaveLength(1);
  s.navigate(id, -1);
  expect(ws().tabs).toHaveLength(1);
  expect(ws().tabs[0]).toMatchObject({ kind: "table", object: users, preview: true });
  expect(active()).toBe(ws().tabs[0].id);
  s.navigate(id, 1);
  expect(ws().tabs[0]).toMatchObject({ object: orders, preview: true });
  expect(s.navigate(id, 1)).toBe(false);
});

test("rename_in_place: a tab takes a trimmed new name; an empty one is refused", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openQueryTab(id);
  s.openTableTab(id, users);
  const [q, t] = ids();
  expect(s.renameTab(id, q, "  Monthly report ")).toBe(true);
  expect(ws().tabs[0].title).toBe("Monthly report");
  expect(s.renameTab(id, t, "People")).toBe(true);
  expect(ws().tabs[1]).toMatchObject({ title: "People", object: users });
  expect(s.renameTab(id, q, "   ")).toBe(false);
  expect(ws().tabs[0].title).toBe("Monthly report");
});

test("close_others: closes every other tab at once", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openQueryTab(id);
  s.openQueryTab(id);
  s.openTableTab(id, users);
  const [, b] = ids();
  s.closeOtherTabs(id, b);
  expect(ids()).toEqual([b]);
  expect(active()).toBe(b);
});

test("close_others asks once before discarding pending changes, and closes nothing on cancel", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users);
  s.openTableTab(id, orders);
  s.openQueryTab(id);
  const [u, o, q] = ids();
  usePendingChanges.getState().addInsert(u, users);
  usePendingChanges.getState().addInsert(o, orders);
  usePendingChanges.getState().addInsert(o, orders);
  s.closeOtherTabs(id, q);
  expect(useWorkspaces.getState().closeRequest).toEqual({ wsId: id, tabId: null, count: 3, tabs: 2, tabIds: [u, o] });
  useWorkspaces.getState().cancelClose();
  expect(ids()).toEqual([u, o, q]);
  s.closeOtherTabs(id, q);
  await useWorkspaces.getState().confirmClose();
  expect(ids()).toEqual([q]);
  expect(usePendingChanges.getState().count(u)).toBe(0);
  // The workspace itself stays open.
  expect(ipc.workspaceClose).not.toHaveBeenCalled();
});

test("cycleTab moves in tab bar order and wraps; activateTabAt picks the n-th tab", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openQueryTab(id);
  s.openQueryTab(id);
  s.openQueryTab(id);
  const [a, b, c] = ids();
  s.activateTab(id, a);
  s.cycleTab(id, 1);
  expect(active()).toBe(b);
  s.cycleTab(id, -1);
  s.cycleTab(id, -1);
  expect(active()).toBe(c);
  s.cycleTab(id, 1);
  expect(active()).toBe(a);
  s.activateTabAt(id, 2);
  expect(active()).toBe(c);
  s.activateTabAt(id, 8);
  expect(active()).toBe(c);
});

test("closing a table tab forgets its Data / Structure view", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users);
  const [t] = ids();
  useChrome.getState().setTableView(t, "structure");
  s.closeTab(id, t);
  expect(useChrome.getState().tableViews[t]).toBeUndefined();
});

test("chrome_maps_pruned (#153): closing a tab or a workspace drops its toolbar requests", async () => {
  useChrome.setState({ reloads: {}, previews: {}, runRequests: {}, editorInserts: {}, tableViews: {} });
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users);
  s.openTableTab(id, { schema: "public", name: "orders" });
  s.openQueryTab(id);
  const [table, other, query] = ids();
  const chrome = useChrome.getState();
  chrome.requestReload(id);
  chrome.requestReload(table);
  chrome.requestPreview(table);
  chrome.setTableView(table, "index");
  chrome.requestReload(other);
  chrome.requestRun(query);
  chrome.requestInsert(query, "select 1");

  s.closeTab(id, table);
  s.closeTab(id, query);
  const left = useChrome.getState();
  expect(left.reloads).toEqual({ [id]: 1, [other]: 1 });
  expect(left.previews).toEqual({});
  expect(left.tableViews).toEqual({});
  expect(left.runRequests).toEqual({});
  expect(left.editorInserts).toEqual({});

  await s.closeWorkspace(id);
  expect(useChrome.getState().reloads).toEqual({});
});

test("capability mirrors: throughput for PostgreSQL and MySQL, not SQLite or documents (#112)", () => {
  // Mirror of `driver::capabilities` (`capabilities_per_kind` in Rust).
  expect(sqlCapabilities("postgres").throughput).toBe(true);
  expect(sqlCapabilities("mySql").throughput).toBe(true);
  expect(sqlCapabilities("sqlite").throughput).toBe(false);
  expect(documentCapabilities.throughput).toBe(false);
  expect(keyValueCapabilities.throughput).toBe(true);
  // A restored workspace (no capabilities yet) follows its dialect.
  expect(capabilitiesOf({ dialect: "sqlite", capabilities: undefined }).throughput).toBe(false);
});

// ---- Reconnect a live workspace (#123) ----

/** A connected workspace with a table tab (t) and a query tab (q), holding SQL session s1 unless `session` is false. */
const connectedWithTabs = async (session = true) => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, obj);
  s.openQueryTab(id, "select 1");
  const [t, q] = ws().tabs.map((x) => x.id);
  if (session) s.updateTab(id, q, { sqlSessionId: "s1", database: "app" });
  return { id, t, q };
};

test("reconnect: a disconnected workspace requests its connect, a connected one its live reconnect", async () => {
  restore();
  useWorkspaces.getState().reconnect("restored:1");
  expect(useWorkspaces.getState().connectRequest).toEqual({ workspaceId: "restored:1" });
  useWorkspaces.getState().clearConnectRequest();
  const { id } = await connectedWithTabs(false);
  useWorkspaces.getState().reconnect(id);
  expect(useWorkspaces.getState().connectRequest).toEqual({ workspaceId: id, live: true });
  // Nothing while it is connecting.
  useWorkspaces.getState().clearConnectRequest();
  useWorkspaces.setState({ workspaces: [{ ...ws(), status: "connecting" }] });
  useWorkspaces.getState().reconnect(id);
  expect(useWorkspaces.getState().connectRequest).toBeNull();
  expect(ipc.workspaceReconnect).not.toHaveBeenCalled();
});

test("reconnectWorkspace reconnects in place: connecting meanwhile, same id and tabs, sessions forgotten", async () => {
  const { id, t, q } = await connectedWithTabs();
  useWorkspaces.getState().setSchema(id, "audit");
  const before = ws();
  let done!: (v: WorkspaceInfo) => void;
  vi.mocked(ipc.workspaceReconnect).mockReturnValue(new Promise((r) => (done = r)));
  vi.mocked(ipc.schemasList).mockResolvedValue(["audit", "public", "sales"]);
  const p = useWorkspaces.getState().reconnectWorkspace(id);
  expect(ws().status).toBe("connecting");
  expect(ipc.workspaceReconnect).toHaveBeenCalledWith(id);
  // A second reconnect, or an open of the same connection, joins the one in flight.
  const again = useWorkspaces.getState().reconnectWorkspace(id);
  const joined = useWorkspaces.getState().openWorkspace("c1");
  expect(ipc.workspaceReconnect).toHaveBeenCalledTimes(1);
  expect(ipc.workspaceOpen).toHaveBeenCalledTimes(1);
  done(info({ serverVersion: "17", database: "app" }));
  await Promise.all([p, again, joined]);
  expect(ipc.workspaceClose).not.toHaveBeenCalled();
  expect(ws()).toMatchObject({
    id,
    status: "connected",
    serverVersion: "17",
    database: "app",
    schemas: ["audit", "public", "sales"],
    currentSchema: "audit",
    activeTabId: before.activeTabId,
    envTag: before.envTag,
  });
  expect(ws().tabs.map((x) => x.id)).toEqual([t, q]);
  // The backend closed the tab's session: the next Run opens one, on the same database.
  expect(ws().tabs[1]).toMatchObject({ sqlSessionId: null, database: "app", sql: "select 1" });
});

test("a failed reconnect closes the backend workspace and leaves it disconnected, tabs kept", async () => {
  const { id, t, q } = await connectedWithTabs();
  usePendingChanges.getState().addInsert(t, obj);
  vi.mocked(ipc.workspaceReconnect).mockRejectedValue({ kind: "connection", message: "refused" });
  await expect(useWorkspaces.getState().reconnectWorkspace(id)).rejects.toMatchObject({ message: "refused" });
  expect(ipc.workspaceClose).toHaveBeenCalledWith(id);
  expect(ws()).toMatchObject({ id, status: "disconnected" });
  expect(ws().tabs.map((x) => x.id)).toEqual([t, q]);
  expect(ws().tabs[1]).toMatchObject({ sqlSessionId: null });
  expect(usePendingChanges.getState().count(t)).toBe(1);
  // Reconnect then runs the connect flow (prompts included).
  useWorkspaces.getState().reconnect(id);
  expect(useWorkspaces.getState().connectRequest).toEqual({ workspaceId: id });
});

test("a failed schema list after a reconnect also leaves the workspace disconnected", async () => {
  const { id } = await connectedWithTabs();
  vi.mocked(ipc.workspaceReconnect).mockResolvedValue(info());
  vi.mocked(ipc.schemasList).mockRejectedValue({ kind: "connection", message: "boom" });
  await expect(useWorkspaces.getState().reconnectWorkspace(id)).rejects.toMatchObject({ message: "boom" });
  expect(ipc.workspaceClose).toHaveBeenCalledWith(id);
  expect(ws().status).toBe("disconnected");
});

test("pending grid changes are kept across a reconnect", async () => {
  const { id, t } = await connectedWithTabs(false);
  usePendingChanges.getState().addInsert(t, obj);
  vi.mocked(ipc.workspaceReconnect).mockResolvedValue(info());
  useWorkspaces.getState().reconnect(id);
  // Nothing to ask: the changes stay in their tab.
  expect(useWorkspaces.getState().reconnectAsk).toBeNull();
  expect(useWorkspaces.getState().connectRequest).toEqual({ workspaceId: id, live: true });
  await useWorkspaces.getState().reconnectWorkspace(id);
  expect(usePendingChanges.getState().count(t)).toBe(1);
});

test("reconnect asks first while a query runs; Cancel keeps it, Reconnect goes on", async () => {
  const { id, q } = await connectedWithTabs();
  useQueryRuns.getState().start(q, ["select 1"]);
  useWorkspaces.getState().reconnect(id);
  expect(useWorkspaces.getState().reconnectAsk).toEqual({ wsId: id, running: 1, sessions: 1 });
  expect(useWorkspaces.getState().connectRequest).toBeNull();
  useWorkspaces.getState().cancelReconnect();
  expect(useWorkspaces.getState().reconnectAsk).toBeNull();
  expect(useWorkspaces.getState().connectRequest).toBeNull();
  useWorkspaces.getState().reconnect(id);
  useWorkspaces.getState().confirmReconnect();
  expect(useWorkspaces.getState().reconnectAsk).toBeNull();
  expect(useWorkspaces.getState().connectRequest).toEqual({ workspaceId: id, live: true });
});

test("reconnect asks first while a console batch runs: it is running work like a query", async () => {
  const { id, q } = await connectedWithTabs(false);
  onTestFinished(() => useConsoleRuns.setState({ tabs: {} }));
  // The tab's console is running (its session still opening: none on the tab yet).
  useConsoleRuns.setState({ tabs: { [q]: { ...EMPTY_CONSOLE_RUN, running: true } } });
  useWorkspaces.getState().reconnect(id);
  expect(useWorkspaces.getState().reconnectAsk).toEqual({ wsId: id, running: 1, sessions: 1 });
  expect(useWorkspaces.getState().connectRequest).toBeNull();
  useWorkspaces.getState().cancelReconnect();
  // Once the batch ended (and no session is held) nothing is asked.
  useConsoleRuns.setState({ tabs: { [q]: { ...EMPTY_CONSOLE_RUN, running: false } } });
  useWorkspaces.getState().reconnect(id);
  expect(useWorkspaces.getState().reconnectAsk).toBeNull();
  expect(useWorkspaces.getState().connectRequest).toEqual({ workspaceId: id, live: true });
});

test("an idle SQL tab holding a session asks first too: its transaction and settings go with it", async () => {
  const { id, q } = await connectedWithTabs();
  useWorkspaces.getState().openQueryTab(id);
  useWorkspaces.getState().reconnect(id);
  // The new tab has no session yet: one tab to warn about.
  expect(useWorkspaces.getState().reconnectAsk).toEqual({ wsId: id, running: 0, sessions: 1 });
  expect(useWorkspaces.getState().connectRequest).toBeNull();
  useWorkspaces.getState().cancelReconnect();
  // A run whose session is still opening counts too.
  useWorkspaces.getState().updateTab(id, q, { sqlSessionId: null });
  useQueryRuns.getState().start(q, ["select 1"]);
  useWorkspaces.getState().reconnect(id);
  expect(useWorkspaces.getState().reconnectAsk).toEqual({ wsId: id, running: 1, sessions: 1 });
});

test("the question names what the sessions lose", () => {
  const one = strings.workspace.reconnectMessage("Shop", 0, 1);
  expect(one).toBe(
    "Reconnecting Shop closes the session of 1 SQL tab: an uncommitted transaction is rolled back, and temporary tables and session settings (search path, variables, USE) are lost.",
  );
  expect(strings.workspace.reconnectMessage("Shop", 2, 3)).toBe(
    "2 queries are running: reconnecting cancels them. Reconnecting Shop closes the sessions of 3 SQL tabs: an uncommitted transaction is rolled back, and temporary tables and session settings (search path, variables, USE) are lost.",
  );
  expect(strings.workspace.reconnectMessage("Shop", 1, 1)).toMatch(/^A query is running: reconnecting cancels it\. /);
});

test("reconnect waits for a running commit or an open cell editor, and says why", async () => {
  const { id, t } = await connectedWithTabs();
  usePendingChanges.setState((p) => ({ committing: { ...p.committing, [t]: true } }));
  useWorkspaces.getState().reconnect(id);
  expect(useWorkspaces.getState().connectRequest).toBeNull();
  expect(useWorkspaces.getState().reconnectAsk).toBeNull();
  expect(ws().notice).toBe(strings.workspace.reconnectBusy);
  useWorkspaces.getState().dismissNotice(id);
  usePendingChanges.setState((p) => ({ committing: { ...p.committing, [t]: false }, editorOpen: { [t]: true } }));
  useWorkspaces.getState().reconnect(id);
  expect(useWorkspaces.getState().connectRequest).toBeNull();
  expect(ws().notice).toBe(strings.workspace.reconnectBusy);
  // reconnectWorkspace itself refuses too.
  await useWorkspaces.getState().reconnectWorkspace(id);
  expect(ipc.workspaceReconnect).not.toHaveBeenCalled();
  expect(ws().status).toBe("connected");
});

test("closing a reconnecting workspace and opening its connection again opens a new one", async () => {
  const { id } = await connectedWithTabs();
  let done!: (v: WorkspaceInfo) => void;
  vi.mocked(ipc.workspaceReconnect).mockReturnValue(new Promise((r) => (done = r)));
  const p = useWorkspaces.getState().reconnectWorkspace(id);
  await useWorkspaces.getState().closeWorkspace(id);
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ workspaceId: "w2" }));
  // Not joined to the dying reconnect: a new workspace opens at once.
  await useWorkspaces.getState().openWorkspace("c1");
  expect(ipc.workspaceOpen).toHaveBeenCalledTimes(2);
  expect(useWorkspaces.getState().workspaces.map((w) => w.id)).toEqual(["w2"]);
  done(info());
  await p;
  expect(ipc.workspaceClose).toHaveBeenCalledWith(id);
  expect(ipc.workspaceClose).not.toHaveBeenCalledWith("w2");
  expect(useWorkspaces.getState().workspaces.map((w) => w.id)).toEqual(["w2"]);
  // The new workspace's own opens are not dropped by the old reconnect's end.
  expect(ws().status).toBe("connected");
});

test("a workspace closed while reconnecting closes the backend one when it arrives", async () => {
  const { id } = await connectedWithTabs();
  let done!: (v: WorkspaceInfo) => void;
  vi.mocked(ipc.workspaceReconnect).mockReturnValue(new Promise((r) => (done = r)));
  const p = useWorkspaces.getState().reconnectWorkspace(id);
  await useWorkspaces.getState().closeWorkspace(id);
  expect(ipc.workspaceClose).not.toHaveBeenCalled();
  done(info());
  await p;
  expect(ipc.workspaceClose).toHaveBeenCalledWith(id);
  expect(useWorkspaces.getState().workspaces).toHaveLength(0);
});

test("sql_capabilities_offer_diagrams: the SQL engines that draw them offer them at once, without any flag (#349)", () => {
  // `driver::capabilities` (the schema graph readers): PostgreSQL, MySQL, MariaDB, SQLite.
  expect(sqlCapabilities("postgres").diagrams).toBe(true);
  expect(sqlCapabilities("mySql").diagrams).toBe(true);
  expect(sqlCapabilities("sqlite").diagrams).toBe(true);
  expect(sqlCapabilities("sqlServer").diagrams).toBe(false);
  expect(sqlCapabilities("clickHouse").diagrams).toBe(false);
  expect(documentCapabilities.diagrams).toBe(false);
  expect(keyValueCapabilities.diagrams).toBe(false);
  // A restored workspace, before its connection reports: by its dialect.
  expect(capabilitiesOf({ dialect: "mySql", capabilities: undefined }).diagrams).toBe(true);
  expect(capabilitiesOf({ dialect: "mySql", capabilities: { ...PG_CAPS, diagrams: false } }).diagrams).toBe(false);
});

test("sql_server_capabilities_and_dbo_default", async () => {
  // Mirror of `driver::capabilities(SqlServer)` (`capabilities_per_kind` in Rust): PostgreSQL's,
  // with every capability another plan added switched off; rows editable (Task 13).
  expect(sqlCapabilities("sqlServer")).toEqual({
    ...sqlCapabilities("postgres"),
    diagrams: false,
    structureEditing: false,
    boards: false,
    users: false,
    processes: false,
  });
  expect(sqlCapabilities("sqlServer")).toMatchObject({ sqlEditor: true, gridEditing: true, documents: false });
  for (const d of ["postgres", "mySql", "sqlite", "sqlServer"] as const) expect(sqlCapabilities(d).gridEditing).toBe(true);
  expect(sqlCapabilities("sqlServer").databaseSwitch).toBe(true);
  expect(sqlCapabilities("sqlServer").throughput).toBe(true);
  expect(STRUCTURE_EDITING.sqlServer).toBe(false);
  // A restored workspace (no capabilities yet) follows its dialect.
  expect(capabilitiesOf({ dialect: "sqlServer", capabilities: undefined }).databaseSwitch).toBe(true);
  // The other dialects did not move.
  expect(sqlCapabilities("postgres").databaseSwitch).toBe(true);
  expect(sqlCapabilities("mySql").databaseSwitch).toBe(false);
  expect(sqlCapabilities("sqlite").databaseSwitch).toBe(false);

  // dbo when the database has it, else the first schema.
  expect(defaultSchema("sqlServer", ["audit", "dbo", "sales"], "shop")).toBe("dbo");
  expect(defaultSchema("sqlServer", ["audit", "sales"], "shop")).toBe("audit");
  expect(defaultSchema("sqlServer", [], null)).toBeNull();
  // The names of the other engines mean nothing here.
  expect(defaultSchema("sqlServer", ["main", "public", "shop"], "shop")).toBe("main");

  // Through the store: a workspace opened on SQL Server lands on dbo.
  useConnections.setState({ items: [cfg({ kind: "sqlServer", port: 1433, database: "shop" })] });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(
    info({ dialect: "sqlServer", database: "shop", capabilities: sqlCapabilities("sqlServer") }),
  );
  vi.mocked(ipc.schemasList).mockResolvedValue(["audit", "dbo", "guest"]);
  await open();
  expect(ws()).toMatchObject({ dialect: "sqlServer", currentSchema: "dbo", database: "shop" });
});

test("capability mirrors: structure editing follows STRUCTURE_EDITING, never on documents", () => {
  // Mirror of `driver::structure_editing_ready` (`capabilities_per_kind` in Rust).
  for (const d of ["postgres", "mySql", "sqlite"] as const) {
    expect(sqlCapabilities(d).structureEditing).toBe(STRUCTURE_EDITING[d]);
    expect(capabilitiesOf({ dialect: d, capabilities: undefined }).structureEditing).toBe(STRUCTURE_EDITING[d]);
  }
  expect(Object.keys(STRUCTURE_EDITING).sort()).toEqual(["clickHouse", "mySql", "postgres", "sqlServer", "sqlite"]);
  expect(documentCapabilities.structureEditing).toBe(false);
});

test("capability mirrors: metrics boards stay off on every engine until they ship", () => {
  // Mirror of `driver::capabilities` (`capabilities_per_kind` in Rust).
  for (const dialect of ["postgres", "mySql", "sqlite"] as const) {
    expect(sqlCapabilities(dialect).boards, dialect).toBe(false);
  }
  expect(documentCapabilities.boards).toBe(false);
});

test("capability mirrors: processes off for every kind until the Process List ships", () => {
  // Mirror of `driver::capabilities` (`capabilities_per_kind` in Rust).
  for (const dialect of ["postgres", "mySql", "sqlite"] as const) {
    expect(sqlCapabilities(dialect).processes).toBe(false);
  }
  expect(documentCapabilities.processes).toBe(false);
});

test("capability mirrors: backup off for every kind until the backup plan's Task 12", () => {
  // Mirror of `driver::capabilities` (`capabilities_per_kind` in Rust).
  for (const dialect of ["postgres", "mySql", "sqlite", "sqlServer", "clickHouse"] as const) {
    expect(sqlCapabilities(dialect).backup, dialect).toBe(false);
  }
  expect(documentCapabilities.backup).toBe(false);
  expect(keyValueCapabilities.backup).toBe(false);
});

test("openQueryTab asks for the focus of the new tab (#39)", async () => {
  const id = await open();
  useWorkspaces.getState().openQueryTab(id);
  expect(useWorkspaces.getState().focusTabId).toBe(ws().activeTabId);
});

test("closing the new tab before its editor mounts clears the focus request (#39)", async () => {
  const id = await open();
  useWorkspaces.getState().openQueryTab(id);
  useWorkspaces.getState().closeTab(id, ws().activeTabId as string);
  expect(useWorkspaces.getState().focusTabId).toBeNull();
});

// ---- What follows a structure commit (plan 2026-12-08, Task 13).

/** Commits `ops`-making `edit` as tab `tabId`'s structure draft of `object`, its SQL shown. */
async function commitStructure(
  wsId: string,
  tabId: string,
  object: { schema: string | null; name: string },
  edit: Parameters<ReturnType<typeof usePendingChanges.getState>["editStructure"]>[3],
  outcome: Partial<StructureOutcome> = {},
) {
  const p = usePendingChanges.getState();
  expect(p.editStructure(tabId, object, [], edit)).toBe(true);
  p.reviewStructure(tabId, wsId, object, p.structureList(tabId), { statements: ["x"], transactional: true, notes: [] });
  vi.mocked(ipc.structureApply).mockResolvedValueOnce({ applied: true, failedIndex: null, error: null, committed: 0, ...outcome });
  return p.commit(tabId, wsId, object);
}

test("rename_retargets_tabs_and_reloads_the_sidebar", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  const people = { schema: "public", name: "people" };
  s.openTableTab(id, users);
  s.openTableTab(id, orders);
  s.openQueryTab(id);
  const [t, o, q] = ids();
  // A second tab reached `users` through a foreign key, and a third left it that way.
  s.openTableTab(id, { schema: "public", name: "invoices" });
  const fk = ids()[3];
  const view = { page: 0, sort: null, filters: [] };
  s.navigateTableTab(id, fk, users, view, [{ object: orders, view }]);
  s.navigateTableTab(id, o, { schema: "public", name: "items" }, view, [{ object: users, view }]);
  expect(s.renameTab(id, fk, "Mine")).toBe(true);
  s.activateTab(id, t);
  const reloads = () => useChrome.getState().reloads[id] ?? 0;
  const before = reloads();
  await expect(commitStructure(id, t, users, (d) => renameTable(d, tableInfo({ object: users }), "people"))).resolves.toBe(true);
  const tabs = ws().tabs;
  // Every tab showing the table shows it under its new name; a tab titled after it follows.
  expect(tabs.find((x) => x.id === t)).toMatchObject({ object: people, title: "people" });
  // A tab the user named keeps its name.
  expect(tabs.find((x) => x.id === fk)).toMatchObject({ object: people, title: "Mine" });
  // Other tabs are left alone, but a trail that goes back to the table names it right.
  expect(tabs.find((x) => x.id === o)).toMatchObject({ object: { schema: "public", name: "items" } });
  expect(useGridViews.getState().getTrail(o).map((e) => e.object.name)).toEqual(["people"]);
  expect(tabs.find((x) => x.id === q)).toMatchObject({ kind: "query" });
  // Back / forward steps of the table follow too.
  expect(ws().nav?.entries.filter((e) => e.object?.name === "users")).toEqual([]);
  expect(ws().nav?.entries.some((e) => e.object?.name === "people")).toBe(true);
  // The sidebar reloads once.
  expect(reloads()).toBe(before + 1);
  // The same table name in another schema is another table.
  const other = { schema: "audit", name: "people" };
  s.navigateTableTab(id, fk, other, view, []);
  const p = usePendingChanges.getState();
  p.pageSettled(t, p.epochOf(t), true);
  await expect(commitStructure(id, t, people, (d) => renameTable(d, tableInfo({ object: people }), "persons"))).resolves.toBe(
    true,
  );
  expect(ws().tabs.find((x) => x.id === t)).toMatchObject({ object: { schema: "public", name: "persons" } });
  expect(ws().tabs.find((x) => x.id === fk)).toMatchObject({ object: other });
  expect(reloads()).toBe(before + 2);
});

test("a structure commit that did not apply retargets and reloads nothing", async () => {
  const id = await open();
  useWorkspaces.getState().openTableTab(id, users);
  const [t] = ids();
  const before = useChrome.getState().reloads[id] ?? 0;
  await commitStructure(id, t, users, (d) => renameTable(d, tableInfo({ object: users }), "people"), {
    applied: false,
    failedIndex: 0,
    error: { kind: "query", message: "relation exists" },
  });
  expect(ws().tabs[0]).toMatchObject({ object: users, title: "users" });
  expect(useChrome.getState().reloads[id] ?? 0).toBe(before);
  // The draft is still pending, for the table as it is.
  expect(usePendingChanges.getState().tabs[t].object).toEqual(users);
});

test("the pending changes store learns which workspace a tab belongs to", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openTableTab(id, users);
  const [t] = ids();
  const p = usePendingChanges.getState();
  const key = [["id", { t: "int" as const, v: 1 }]] as [string, { t: "int"; v: number }][];
  // Leftovers of a tab that is in no workspace hold nothing back.
  p.toggleDelete("closed tab", users, key);
  await expect(commitStructure(id, t, users, (d) => toggleDropColumn(d, "note"))).resolves.toBe(true);
  p.drop("closed tab");
});

test("capability mirrors: users stays off everywhere until its dialog is complete", () => {
  // Mirror of `driver::capabilities` (`capabilities_per_kind` in Rust); the last task of
  // the user management étape 1 plan turns it on for PostgreSQL, MySQL and MariaDB.
  expect(sqlCapabilities("postgres").users).toBe(false);
  expect(sqlCapabilities("mySql").users).toBe(false);
  expect(sqlCapabilities("sqlite").users).toBe(false);
  expect(documentCapabilities.users).toBe(false);
});

// ---- ER diagram tabs (plan 2026-12-08 ER diagrams, Task 8) ----

const diagrams = () => ws().tabs.filter((t) => t.kind === "diagram");

test("open_diagram_tab_reuses_the_schema_tab", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  const first = s.openDiagramTab(id, "public");
  expect(ws().tabs).toEqual([{ id: first, kind: "diagram", title: "Diagram: public", schema: "public" }]);
  expect(ws()).toMatchObject({ activeTabId: first, mru: [first] });
  s.openQueryTab(id);
  const q = ws().activeTabId;
  // The same schema again: its tab is shown, none is added.
  expect(s.openDiagramTab(id, "public")).toBe(first);
  expect(diagrams()).toHaveLength(1);
  expect(ws()).toMatchObject({ activeTabId: first, mru: [first, q] });
  // Another schema is another tab; a renamed tab is still its schema's.
  const audit = s.openDiagramTab(id, "audit");
  expect(audit).not.toBe(first);
  expect(s.renameTab(id, first, "Sales")).toBe(true);
  expect(s.openDiagramTab(id, "public")).toBe(first);
  expect(diagrams().map((t) => t.title)).toEqual(["Sales", "Diagram: audit"]);
  // Back and forward visit it like any tab.
  expect(s.navigate(id, -1)).toBe(true);
  expect(ws().activeTabId).toBe(audit);
  expect(canNavigate(ws(), 1)).toBe(true);
  // An unknown workspace opens nothing.
  expect(s.openDiagramTab("nope", "public")).toBe("");
});

test("a diagram tab opens in the focused pane, moves to the other one and closes without a question", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openQueryTab(id);
  s.splitPane(id, "right");
  expect(ws().split?.focused).toBe(1);
  const d = s.openDiagramTab(id, "public");
  expect(ws().tabs.find((t) => t.id === d)).toMatchObject({ kind: "diagram", pane: 1 });
  // Shown where it is when asked from the other pane, which loses the focus.
  s.focusPane(id, 0);
  expect(s.openDiagramTab(id, "public")).toBe(d);
  expect(ws().split?.focused).toBe(1);
  expect(ws().activeTabId).toBe(d);
  // Moved: the same tab (its id, so its content stays mounted), in the first pane.
  s.moveTabToOtherPane(id, d);
  const moved = ws().tabs.find((t) => t.id === d);
  expect(moved).toEqual({ id: d, kind: "diagram", title: "Diagram: public", schema: "public" });
  expect(ws().split?.focused).toBe(0);
  // It has no pending changes: closing it (alone, with the others, with its workspace) never asks.
  s.closeTab(id, d);
  expect(useWorkspaces.getState().closeRequest).toBeNull();
  expect(diagrams()).toEqual([]);
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
  const again = s.openDiagramTab(id, "public");
  expect(again).not.toBe(d);
  await s.closeWorkspace(id);
  expect(useWorkspaces.getState().closeRequest).toBeNull();
  expect(useWorkspaces.getState().workspaces).toEqual([]);
});

test("database_switch_closes_diagram_tabs", async () => {
  const id = await open();
  const s = useWorkspaces.getState();
  s.openQueryTab(id);
  const q = ws().activeTabId;
  s.openDiagramTab(id, "public");
  s.openDiagramTab(id, "audit");
  const forget = vi.spyOn(useChrome.getState(), "forget");
  onTestFinished(() => forget.mockRestore());
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info({ database: "other" }));
  await useWorkspaces.getState().switchDatabase(id, "other");
  // The schema of the same name in the other database is another schema; query tabs stay.
  expect(ws().tabs.map((t) => t.id)).toEqual([q]);
  expect(ws()).toMatchObject({ database: "other", activeTabId: q, mru: [q] });
  // Their reload requests go with them.
  expect(forget).toHaveBeenCalledTimes(2);
});

test("reconnect_on_another_database_closes_diagram_tabs", async () => {
  restore({
    database: "dropped",
    tabs: [
      { id: "d1", kind: "diagram", title: "Diagram: audit", schema: "audit" },
      { id: "t2", kind: "query", title: "Query 2", sql: "select 1", sqlSessionId: null },
    ],
    activeTabId: "d1",
    mru: ["d1", "t2"],
  });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ database: "app" }));
  vi.mocked(ipc.workspaceSwitchDatabase).mockRejectedValue({ kind: "notFound", message: "no db" });
  await useWorkspaces.getState().openWorkspace("c1");
  expect(ws()).toMatchObject({ status: "connected", database: "app" });
  expect(ws().tabs.map((t) => t.id)).toEqual(["t2"]);
  expect(ws()).toMatchObject({ activeTabId: "t2", mru: ["t2"] });
  // On its own database the tab stays, whatever the connection now offers (the tab says so itself).
  restore({ tabs: [{ id: "d1", kind: "diagram", title: "Diagram: audit", schema: "audit" }], activeTabId: "d1", mru: ["d1"] });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ capabilities: { ...PG_CAPS, diagrams: false } }));
  await useWorkspaces.getState().openWorkspace("c1");
  expect(ws().tabs.map((t) => t.id)).toEqual(["d1"]);
  expect(capabilitiesOf(ws()).diagrams).toBe(false);
});

test("a diagram tab of the second pane keeps the split invariants (normalizeSplit)", () => {
  // From the session: a pane that is not 1 is the first pane, an active tab outside its pane is repaired.
  const tabs = [
    { id: "q", kind: "query", title: "Query 1", sql: "", sqlSessionId: null },
    { id: "d", kind: "diagram", title: "Diagram: audit", schema: "audit", pane: 1 },
  ] as Workspace["tabs"];
  restore({ tabs, activeTabId: "d", mru: ["d", "q"], split: { direction: "down", ratio: 0.9, focused: 0, otherActiveTabId: "q" } });
  expect(ws().split).toEqual({ direction: "down", ratio: 0.8, focused: 0, otherActiveTabId: "d" });
  expect(ws().activeTabId).toBe("q");
  // Alone in a split with an empty pane: one pane again, the tab kept without its pane.
  restore({ tabs: [tabs[1]], activeTabId: "d", mru: ["d"], split: { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: null } });
  expect(ws().split ?? null).toBeNull();
  expect(ws().tabs).toEqual([{ id: "d", kind: "diagram", title: "Diagram: audit", schema: "audit" }]);
  expect(ws().activeTabId).toBe("d");
});

test("the graph a diagram tab read is dropped with the tab, on every way it closes", async () => {
  const read = (key: string): DiagramGraph => ({
    key,
    graph: { schema: "public", tables: [], links: [], notes: [] },
    error: null,
    cancelled: false,
  });
  // The tab's layout and view (Task 9) go the same ways.
  const keptIds = () => {
    const graphs = Object.keys(useDiagramGraphs.getState().tabs).sort();
    expect([...useDiagramViews.getState().views.keys()].sort()).toEqual(graphs);
    return graphs;
  };
  const put = (tabId: string, entry: DiagramGraph) => {
    useDiagramGraphs.getState().put(tabId, entry);
    useDiagramViews.getState().setView(tabId, { selected: "t" });
  };
  useDiagramGraphs.setState({ tabs: {} });
  useDiagramViews.setState({ views: new Map() });
  onTestFinished(() => {
    useDiagramGraphs.setState({ tabs: {} });
    useDiagramViews.setState({ views: new Map() });
  });
  const id = await open();
  const s = useWorkspaces.getState();
  s.openQueryTab(id);
  const a = s.openDiagramTab(id, "public");
  const b = s.openDiagramTab(id, "audit");
  for (const t of [a, b]) put(t, read(`${id}\0x`));
  // Shown, moved to the other pane, renamed: kept.
  s.activateTab(id, a);
  s.moveTabToOtherPane(id, a);
  s.renameTab(id, a, "Sales");
  expect(keptIds()).toEqual([a, b].sort());
  // Closed by the user.
  s.closeTab(id, a);
  expect(keptIds()).toEqual([b]);
  // Closed by a database switch.
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info({ database: "other" }));
  await useWorkspaces.getState().switchDatabase(id, "other");
  expect(keptIds()).toEqual([]);
  // Closed with its workspace.
  const c = useWorkspaces.getState().openDiagramTab(id, "public");
  put(c, read(`${id}\0public`));
  await useWorkspaces.getState().closeWorkspace(id);
  expect(keptIds()).toEqual([]);
  // Closed by a reconnect that fell back on another database.
  restore({
    database: "dropped",
    tabs: [{ id: "d1", kind: "diagram", title: "Diagram: audit", schema: "audit" }],
    activeTabId: "d1",
    mru: ["d1"],
  });
  put("d1", read("restored:1\0audit"));
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ database: "app" }));
  vi.mocked(ipc.workspaceSwitchDatabase).mockRejectedValue({ kind: "notFound", message: "no db" });
  await useWorkspaces.getState().openWorkspace("c1");
  expect(ws().tabs).toEqual([]);
  expect(keptIds()).toEqual([]);
});

// ---- ClickHouse (plan 2026-12-08 ClickHouse, Task 10) ----

test("clickhouse_capabilities_mirror_rust", () => {
  // `driver::capabilities(ClickHouse)`: an allowlist of `sqlEditor`, `ddl` and `throughput`; the
  // whole row is in `src/lib/capabilities.json` (see capabilities.fixture.test.ts).
  expect(Object.entries(sqlCapabilities("clickHouse")).filter(([, on]) => on).map(([k]) => k).sort()).toEqual([
    "ddl",
    "sqlEditor",
    "throughput",
  ]);
  expect(STRUCTURE_EDITING.clickHouse).toBe(false);
  expect(Object.keys(sqlCapabilities("clickHouse")).sort()).toEqual(Object.keys(sqlCapabilities("postgres")).sort());
});

test("default_schema_clickhouse", () => {
  expect(defaultSchema("clickHouse", ["default", "shop", "system"], "shop")).toBe("shop");
  expect(defaultSchema("clickHouse", ["default", "system"], "shop")).toBe("default");
  expect(defaultSchema("clickHouse", ["system", "zz"], null)).toBe("system");
  expect(defaultSchema("clickHouse", [], null)).toBeNull();
});

test("a ClickHouse workspace offers nothing without the clickhouse flag (restored or not)", async () => {
  useConnections.setState({ items: [cfg({ kind: "clickHouse", port: 8123 })] });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(
    info({ dialect: "clickHouse", capabilities: sqlCapabilities("clickHouse") }),
  );
  await useWorkspaces.getState().openWorkspace("c1");
  const w = useWorkspaces.getState().workspaces[0];
  const none = Object.values(capabilitiesOf(w)).every((v) => v === false);
  // Flag off (the store default): every capability off, no query tab opened.
  useFlags.setState({ clickhouse: false });
  expect(none).toBe(true);
  expect(capabilitiesOf(w).sqlEditor).toBe(false);
  expect(capabilitiesOf({ dialect: "clickHouse", kind: "clickHouse", capabilities: undefined }).sqlEditor).toBe(false);
  // Identified by its dialect alone (no kind): covered too.
  expect(capabilitiesOf({ dialect: "clickHouse", capabilities: sqlCapabilities("clickHouse") }).sqlEditor).toBe(false);
  useWorkspaces.getState().openQueryTab(w.id);
  expect(useWorkspaces.getState().workspaces[0].tabs).toHaveLength(0);
  // Flag on: the reported capabilities, and a restored workspace falls back to the allowlist.
  useFlags.setState({ clickhouse: true });
  onTestFinished(() => useFlags.setState({ clickhouse: false }));
  expect(capabilitiesOf(w)).toEqual(sqlCapabilities("clickHouse"));
  expect(capabilitiesOf({ dialect: "clickHouse", kind: "clickHouse", capabilities: undefined })).toEqual(
    sqlCapabilities("clickHouse"),
  );
  useWorkspaces.getState().openQueryTab(w.id);
  expect(useWorkspaces.getState().workspaces[0].tabs).toHaveLength(1);
});

test("engine_offers: what the engines this build connects to offer, experimental ones by their flag, and open workspaces", () => {
  const off = { sqlserver: false, redis: false, clickhouse: false };
  expect(engineOffers("sqlEditor", off, [])).toBe(true);
  expect(engineOffers("databaseSwitch", off, [])).toBe(true);
  // Off for every engine of this build: nothing offers it, flags or not.
  for (const cap of ["processes", "users", "boards"] as const) {
    expect(engineOffers(cap, off, []), cap).toBe(false);
    expect(engineOffers(cap, { sqlserver: true, redis: true, clickhouse: true }, []), cap).toBe(false);
  }
  // MongoDB is in every build (#76); the experimental engines count only with their flag.
  expect(engineOffers("documents", off, [])).toBe(true);
  expect(engineOffers("keyValue", off, [])).toBe(false);
  expect(engineOffers("keyValue", { ...off, redis: true }, [])).toBe(true);
  // An open workspace counts with what its connection reported.
  const reported = { dialect: "postgres" as const, kind: "postgres" as const, capabilities: { ...PG_CAPS, processes: true } };
  expect(engineOffers("processes", off, [reported])).toBe(true);
  expect(engineOffers("processes", off, [{ ...reported, capabilities: PG_CAPS }])).toBe(false);
});

test("the session's negotiated TLS state is kept on open, refreshed by a reconnect and a database switch, dropped on a failed one (#612)", async () => {
  const off = { tls: "off" as const, sshTunnel: false };
  const tls = { tls: "unverified" as const, sshTunnel: false };
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ security: off }));
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  const id = await open();
  expect(ws().security).toEqual(off);
  vi.mocked(ipc.workspaceReconnect).mockResolvedValue(info({ security: tls }));
  await useWorkspaces.getState().reconnectWorkspace(id);
  expect(ws().security).toEqual(tls);
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info({ database: "other", security: off }));
  await useWorkspaces.getState().switchDatabase(id, "other");
  expect(ws().security).toEqual(off);
  vi.mocked(ipc.workspaceReconnect).mockRejectedValue({ kind: "connection", message: "refused" });
  await expect(useWorkspaces.getState().reconnectWorkspace(id)).rejects.toMatchObject({ message: "refused" });
  expect(ws()).toMatchObject({ status: "disconnected", security: null });
});
