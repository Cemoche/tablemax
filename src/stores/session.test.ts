import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import type { ConnectionConfig } from "../lib/types";
import { useAutoLimit } from "./autoLimit";
import { useConnections } from "./connections";
import { type GridView, useGridViews } from "./gridViews";
import {
  type SessionSnapshot,
  parseSnapshot,
  restoreSession,
  snapshot,
  startSessionAutosave,
} from "./session";
import { type Workspace, useWorkspaces } from "./workspaces";

vi.mock("../lib/ipc");

const cfg = (id: string, over: Partial<ConnectionConfig> = {}): ConnectionConfig => ({
  id,
  name: `Conn ${id}`,
  color: "swatch-2",
  envTag: "staging",
  kind: "postgres",
  host: "localhost",
  port: 5432,
  user: "u",
  database: null,
  sqlitePath: null,
  passwordMode: "ask",
  group: null,
  ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null },
  ssh: null,
  ...over,
});

const workspace = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "Conn c1",
  color: "swatch-2",
  envTag: "staging",
  dialect: "postgres",
  status: "connected",
  database: "app",
  schemas: ["public", "audit"],
  currentSchema: "audit",
  tabs: [
    { id: "t1", kind: "table", object: { schema: "audit", name: "log" }, title: "log", preview: true },
    { id: "t2", kind: "query", title: "Query 3", sql: "select 1", sqlSessionId: "s1" },
  ],
  activeTabId: "t2",
  mru: ["t2", "t1"],
  ...over,
});

const snap: SessionSnapshot = {
  version: 1,
  activeWorkspaceIndex: 1,
  workspaces: [
    {
      connectionId: "c1",
      currentSchema: "audit",
      database: "app",
      activeTabIndex: 1,
      tabs: [
        { kind: "table", object: { schema: "audit", name: "log" }, preview: true },
        { kind: "query", title: "Query 3", sql: "select 1" },
      ],
    },
    { connectionId: "c2", currentSchema: null, database: null, activeTabIndex: null, tabs: [] },
  ],
};

beforeEach(() => {
  vi.resetAllMocks();
  vi.useFakeTimers();
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, connectRequest: null });
  useConnections.setState({ items: [cfg("c1"), cfg("c2", { kind: "mariaDb", name: "Maria" })] });
  useGridViews.setState({ views: {}, trails: {}, ahead: {}, layouts: {} });
  useAutoLimit.setState({ override: {} });
  vi.mocked(ipc.sessionSave).mockResolvedValue(undefined);
  vi.mocked(ipc.sessionLoad).mockResolvedValue(null);
});
afterEach(() => {
  vi.useRealTimers();
});

const state = () => useWorkspaces.getState();
const savedJson = (call = 0) => JSON.parse(vi.mocked(ipc.sessionSave).mock.calls[call][0]);

// ---- snapshot / parseSnapshot ----

test("snapshot keeps workspaces, tabs and active indices; parseSnapshot reads it back", () => {
  const s = snapshot({
    workspaces: [workspace(), workspace({ id: "w2", connectionId: "c2", tabs: [], activeTabId: null, mru: [], currentSchema: null, database: null })],
    activeWorkspaceId: "w2",
  });
  expect(s).toEqual(snap);
  expect(parseSnapshot(JSON.stringify(s))).toEqual(snap);
});

test("parseSnapshot rejects invalid JSON, unknown versions and missing fields", () => {
  const without = (path: (s: Record<string, unknown>) => void) => {
    const copy = JSON.parse(JSON.stringify(snap));
    path(copy);
    return JSON.stringify(copy);
  };
  expect(parseSnapshot("{not json")).toBeNull();
  expect(parseSnapshot("null")).toBeNull();
  expect(parseSnapshot("[]")).toBeNull();
  expect(parseSnapshot(JSON.stringify({ ...snap, version: 2 }))).toBeNull();
  expect(parseSnapshot(without((s) => delete s.version))).toBeNull();
  expect(parseSnapshot(without((s) => delete s.workspaces))).toBeNull();
  expect(parseSnapshot(without((s) => delete s.activeWorkspaceIndex))).toBeNull();
  expect(parseSnapshot(without((s) => ((s.workspaces as never[])[0] as Record<string, unknown>).connectionId = 3))).toBeNull();
  expect(
    parseSnapshot(without((s) => delete ((s.workspaces as { tabs: Record<string, unknown>[] }[])[0].tabs[1].sql))),
  ).toBeNull();
  expect(
    parseSnapshot(without((s) => delete ((s.workspaces as { tabs: { object: Record<string, unknown> }[] }[])[0].tabs[0].object.name))),
  ).toBeNull();
  expect(parseSnapshot(without((s) => (s.activeWorkspaceIndex = 1.5)))).toBeNull();
  expect(parseSnapshot(without((s) => (((s.workspaces as Record<string, unknown>[])[0].activeTabIndex = "1"))))).toBeNull();
});

test("out-of-range active indices are clamped instead of dropping the session", () => {
  const edit = (fn: (s: SessionSnapshot) => void) => {
    const copy = JSON.parse(JSON.stringify(snap)) as SessionSnapshot;
    fn(copy);
    return parseSnapshot(JSON.stringify(copy));
  };
  expect(edit((s) => (s.activeWorkspaceIndex = 5))).toEqual(snap);
  expect(edit((s) => (s.activeWorkspaceIndex = -3))).toEqual({ ...snap, activeWorkspaceIndex: 0 });
  expect(edit((s) => (s.workspaces[0].activeTabIndex = 2))).toEqual(snap);
  expect(edit((s) => (s.workspaces[0].activeTabIndex = -1))?.workspaces[0].activeTabIndex).toBe(0);
  // No tab, or no workspace, to clamp to: none active.
  expect(edit((s) => (s.workspaces[1].activeTabIndex = 0))).toEqual(snap);
  expect(edit((s) => ((s.workspaces = []), (s.activeWorkspaceIndex = 0)))).toEqual({
    version: 1,
    activeWorkspaceIndex: null,
    workspaces: [],
  });
});

test("parseSnapshot ignores unknown extra fields", () => {
  const extra = JSON.parse(JSON.stringify(snap));
  extra.future = true;
  extra.workspaces[0].pinned = [1];
  extra.workspaces[0].tabs[1].pinnedAt = 3; // savedName is a known field since Plan 4 Task 8
  expect(parseSnapshot(JSON.stringify(extra))).toEqual(snap);
});

test("the snapshot holds no secret, even if a workspace object carried one", () => {
  const leaky = {
    ...workspace(),
    password: "pw",
    sshSecret: "ssh",
    acceptFingerprint: "SHA256:x",
  } as Workspace;
  const keys: string[] = [];
  const walk = (v: unknown) => {
    if (Array.isArray(v)) v.forEach(walk);
    else if (v && typeof v === "object") {
      for (const [k, x] of Object.entries(v)) {
        keys.push(k);
        walk(x);
      }
    }
  };
  const s = snapshot({ workspaces: [leaky], activeWorkspaceId: "w1" });
  walk(s);
  expect(keys.length).toBeGreaterThan(0);
  expect(keys.filter((k) => /password|secret|fingerprint|session/i.test(k))).toEqual([]);
  expect(JSON.stringify(s)).not.toMatch(/pw|ssh|SHA256|s1/);
});

// ---- restoreSession ----

test("restoreSession recreates disconnected workspaces with their tabs, without connecting", async () => {
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(snap));
  await restoreSession();
  expect(ipc.workspaceOpen).not.toHaveBeenCalled();
  const [a, b] = state().workspaces;
  expect(a.id).toMatch(/^restored:/);
  expect(a).toMatchObject({
    connectionId: "c1",
    name: "Conn c1",
    color: "swatch-2",
    envTag: "staging",
    dialect: "postgres",
    status: "disconnected",
    database: "app",
    schemas: ["audit"],
    currentSchema: "audit",
  });
  expect(a.tabs).toMatchObject([
    { kind: "table", object: { schema: "audit", name: "log" }, title: "log", preview: true },
    { kind: "query", title: "Query 3", sql: "select 1", sqlSessionId: null },
  ]);
  expect(a.activeTabId).toBe(a.tabs[1].id);
  expect(a.mru[0]).toBe(a.tabs[1].id);
  expect(b).toMatchObject({ connectionId: "c2", name: "Maria", dialect: "mySql", schemas: [], tabs: [] });
  expect(state().activeWorkspaceId).toBe(b.id);
  // A new query tab continues the numbering.
  state().openQueryTab(a.id);
  expect(state().workspaces[0].tabs[2].title).toBe("Query 4");
});

test("restoreSession drops workspaces whose connection was deleted", async () => {
  useConnections.setState({ items: [cfg("c1")] });
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(snap));
  await restoreSession();
  expect(state().workspaces.map((w) => w.connectionId)).toEqual(["c1"]);
  // The active one (c2) is gone: fall back to the remaining workspace.
  expect(state().activeWorkspaceId).toBe(state().workspaces[0].id);
});

test("a restored workspace that never connects round-trips into the next snapshot unchanged", async () => {
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(snap));
  await restoreSession();
  expect(snapshot(state())).toEqual(snap);
});

test("corrupt_session_is_ignored", async () => {
  for (const bad of ["{not json", JSON.stringify({ ...snap, version: 2 }), JSON.stringify({ version: 1 })]) {
    vi.mocked(ipc.sessionLoad).mockResolvedValue(bad);
    const stop = startSessionAutosave();
    await restoreSession();
    expect(state().workspaces).toEqual([]);
    expect(state().activeWorkspaceId).toBeNull();
    await vi.advanceTimersByTimeAsync(10_000);
    window.dispatchEvent(new Event("beforeunload"));
    expect(ipc.sessionSave).not.toHaveBeenCalled();
    stop();
  }
  // Once the user changes something, the session is written again.
  const stop = startSessionAutosave();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  await vi.advanceTimersByTimeAsync(1000);
  expect(ipc.sessionSave).toHaveBeenCalledTimes(1);
  stop();
});

test("a failed session_load starts empty and saves nothing", async () => {
  vi.mocked(ipc.sessionLoad).mockRejectedValue({ kind: "io", message: "disk" });
  const stop = startSessionAutosave();
  await restoreSession();
  await vi.advanceTimersByTimeAsync(5000);
  expect(state().workspaces).toEqual([]);
  expect(ipc.sessionSave).not.toHaveBeenCalled();
  stop();
});

// ---- autosave ----

test("autosave writes one session 1 s after the last change", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  await vi.advanceTimersByTimeAsync(500);
  state().updateTab("w1", "t2", { sql: "select 2" });
  await vi.advanceTimersByTimeAsync(999);
  expect(ipc.sessionSave).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(1);
  expect(ipc.sessionSave).toHaveBeenCalledTimes(1);
  expect(savedJson().workspaces[0].tabs[1].sql).toBe("select 2");
  await vi.advanceTimersByTimeAsync(5000);
  expect(ipc.sessionSave).toHaveBeenCalledTimes(1);
  stop();
});

test("autosave never saves before the initial restore finished, then saves a change made meanwhile", async () => {
  let finish!: (v: string | null) => void;
  vi.mocked(ipc.sessionLoad).mockReturnValue(new Promise((r) => (finish = r)));
  const stop = startSessionAutosave();
  const restoring = restoreSession();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  await vi.advanceTimersByTimeAsync(3000);
  window.dispatchEvent(new Event("beforeunload"));
  expect(ipc.sessionSave).not.toHaveBeenCalled();
  finish(JSON.stringify(snap));
  await restoring;
  // The change is the user's, not part of the restored baseline: written without waiting
  // for another change. The restored c2 workspace is in it too (c1 was already open).
  await vi.advanceTimersByTimeAsync(1000);
  expect(ipc.sessionSave).toHaveBeenCalledTimes(1);
  expect(savedJson().workspaces.map((w: { connectionId: string }) => w.connectionId)).toEqual(["c1", "c2"]);
  expect(savedJson().workspaces[0].tabs[1].sql).toBe("select 1");
  await vi.advanceTimersByTimeAsync(3000);
  expect(ipc.sessionSave).toHaveBeenCalledTimes(1);
  stop();
});

test("status and id changes alone do not rewrite the session", async () => {
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(snap));
  const stop = startSessionAutosave();
  await restoreSession();
  const id = state().workspaces[0].id;
  useWorkspaces.setState((s) => ({
    workspaces: s.workspaces.map((w) => (w.id === id ? { ...w, status: "connecting" } : w)),
  }));
  await vi.advanceTimersByTimeAsync(2000);
  expect(ipc.sessionSave).not.toHaveBeenCalled();
  stop();
});

test("beforeunload saves a pending change at once", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  window.dispatchEvent(new Event("beforeunload"));
  expect(ipc.sessionSave).toHaveBeenCalledTimes(1);
  expect(savedJson()).toEqual(snapshot(state()));
  await vi.advanceTimersByTimeAsync(2000);
  expect(ipc.sessionSave).toHaveBeenCalledTimes(1);
  stop();
});

test("a failed save is retried on beforeunload", async () => {
  vi.mocked(ipc.sessionSave).mockRejectedValueOnce({ kind: "io", message: "disk" });
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  await vi.advanceTimersByTimeAsync(1000);
  expect(ipc.sessionSave).toHaveBeenCalledTimes(1);
  window.dispatchEvent(new Event("beforeunload"));
  expect(ipc.sessionSave).toHaveBeenCalledTimes(2);
  expect(savedJson(1)).toEqual(snapshot(state()));
  stop();
});

test("stop unsubscribes", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  stop();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  await vi.advanceTimersByTimeAsync(2000);
  window.dispatchEvent(new Event("beforeunload"));
  expect(ipc.sessionSave).not.toHaveBeenCalled();
});

// ---- Plan 4 Task 8: saved query links ----

test("a query tab linked to a saved query keeps the link in the snapshot (optional field)", () => {
  const w = workspace({
    tabs: [{ id: "t2", kind: "query", title: "report", sql: "select 2", sqlSessionId: null, savedName: "report", savedSql: "select 1" }],
    activeTabId: "t2",
  });
  const s = snapshot({ workspaces: [w], activeWorkspaceId: "w1" });
  // Only the name is persisted, never the saved text.
  expect(s.workspaces[0].tabs).toEqual([{ kind: "query", title: "report", sql: "select 2", savedName: "report" }]);
  expect(parseSnapshot(JSON.stringify(s))).toEqual(s);
  // Absent: unchanged shape. Wrong type: rejected.
  expect(parseSnapshot(JSON.stringify(snap))).toEqual(snap);
  const bad = JSON.parse(JSON.stringify(s));
  bad.workspaces[0].tabs[0].savedName = 3;
  expect(parseSnapshot(JSON.stringify(bad))).toBeNull();
});

test("a restored linked tab compares with the file content, read lazily", async () => {
  const linked: SessionSnapshot = {
    version: 1,
    activeWorkspaceIndex: 0,
    workspaces: [
      {
        connectionId: "c1",
        currentSchema: null,
        database: null,
        activeTabIndex: 0,
        tabs: [
          { kind: "query", title: "report", sql: "select 2", savedName: "report" },
          { kind: "query", title: "gone", sql: "select 9", savedName: "gone" },
        ],
      },
    ],
  };
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(linked));
  vi.mocked(ipc.savedQueryRead).mockImplementation(async (_c, name) => {
    if (name === "report") return "select 1";
    throw { kind: "notFound", message: "saved query gone not found" };
  });
  await restoreSession();
  await vi.waitFor(() => {
    const [a, b] = state().workspaces[0].tabs;
    expect(a).toMatchObject({ savedName: "report", savedSql: "select 1" });
    // Deleted meanwhile: the tab is unlinked, its text stays.
    expect(b).toMatchObject({ savedName: null, sql: "select 9" });
  });
  expect(ipc.savedQueryRead).toHaveBeenCalledWith("c1", "report");
  expect(ipc.workspaceOpen).not.toHaveBeenCalled();
});

test("parseSnapshot skips tabs of an unknown kind instead of dropping the session", () => {
  const future = JSON.parse(JSON.stringify(snap));
  // Kinds from a later version, before the active tab and after it.
  future.workspaces[0].tabs.splice(0, 0, { kind: "chart", spec: {} });
  future.workspaces[0].tabs.push({ kind: "structure", object: { schema: null, name: "x" } });
  future.workspaces[0].activeTabIndex = 2; // the query tab
  expect(parseSnapshot(JSON.stringify(future))).toEqual(snap);
  // The active tab itself unknown: no active tab.
  future.workspaces[0].activeTabIndex = 0;
  const parsed = parseSnapshot(JSON.stringify(future));
  expect(parsed?.workspaces[0].tabs).toEqual(snap.workspaces[0].tabs);
  expect(parsed?.workspaces[0].activeTabIndex).toBeNull();
  // A tab without a kind, a known kind with a bad shape and an out-of-range index are
  // still invalid.
  const kindless = JSON.parse(JSON.stringify(future));
  kindless.workspaces[0].tabs.push({ title: "?" });
  expect(parseSnapshot(JSON.stringify(kindless))).toBeNull();
  future.workspaces[0].tabs[1].preview = "yes";
  expect(parseSnapshot(JSON.stringify(future))).toBeNull();
  // Out of range: clamped to the last tab (here of an unknown kind: none active).
  future.workspaces[0].tabs[1].preview = true;
  future.workspaces[0].activeTabIndex = 5;
  expect(parseSnapshot(JSON.stringify(future))?.workspaces[0].activeTabIndex).toBeNull();
});

test("a query tab keeps the database its session was opened on through the snapshot", async () => {
  const w = workspace({
    tabs: [{ id: "t2", kind: "query", title: "Query 3", sql: "select 1", sqlSessionId: "s1", database: "old" }],
    mru: ["t2"],
  });
  const s = snapshot({ workspaces: [w], activeWorkspaceId: "w1" });
  expect(s.workspaces[0].tabs[0]).toEqual({ kind: "query", title: "Query 3", sql: "select 1", database: "old" });
  expect(parseSnapshot(JSON.stringify(s))).toEqual(s);
  // Absent (never ran) stays absent; a non-string is invalid.
  expect(snapshot({ workspaces: [workspace()], activeWorkspaceId: "w1" }).workspaces[0].tabs[1]).not.toHaveProperty(
    "database",
  );
  const bad = JSON.parse(JSON.stringify(s));
  bad.workspaces[0].tabs[0].database = 3;
  expect(parseSnapshot(JSON.stringify(bad))).toBeNull();
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(s));
  await restoreSession();
  expect(state().workspaces[0].tabs[0]).toMatchObject({ kind: "query", database: "old", sqlSessionId: null });
});

// ---- Task 4: a renamed table tab ----

test("a renamed table tab keeps its name through the snapshot (optional field)", async () => {
  const users = { schema: "public", name: "users" };
  const w = workspace({
    tabs: [
      { id: "t1", kind: "table", object: users, title: "People", preview: false },
      { id: "t2", kind: "table", object: { schema: "public", name: "orders" }, title: "orders", preview: true },
    ],
    activeTabId: "t1",
    mru: ["t1", "t2"],
  });
  const s = snapshot({ workspaces: [w], activeWorkspaceId: "w1" });
  expect(s.workspaces[0].tabs).toEqual([
    { kind: "table", object: users, preview: false, title: "People" },
    // Not renamed: the shape of earlier versions.
    { kind: "table", object: { schema: "public", name: "orders" }, preview: true },
  ]);
  expect(parseSnapshot(JSON.stringify(s))).toEqual(s);
  const bad = JSON.parse(JSON.stringify(s));
  bad.workspaces[0].tabs[0].title = 3;
  expect(parseSnapshot(JSON.stringify(bad))).toBeNull();
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(s));
  await restoreSession();
  expect(state().workspaces[0].tabs.map((t) => t.title)).toEqual(["People", "orders"]);
});

// ---- #37: grid views, foreign key trails, Auto LIMIT overrides, deleted connections ----

const usersView: GridView = {
  page: 2,
  sort: ["name", "desc"],
  filters: [
    { column: "name", op: "contains", values: ["ann"] },
    { column: null, op: "raw", values: ["age > 30"] },
  ],
  combine: "or",
  pageSize: 300,
  limit: 50,
  startOffset: 10,
};
const ordersView: GridView = { page: 0, sort: null, filters: [{ column: "user_id", op: "eq", values: ["7"] }], pageSize: 300 };

const orders = () => ({ schema: "public", name: "orders" });
const tableWorkspace = () =>
  workspace({
    tabs: [
      { id: "t1", kind: "table", object: { schema: "public", name: "orders" }, title: "orders", preview: false },
      { id: "t2", kind: "query", title: "Query 3", sql: "select 1", sqlSessionId: null },
      { id: "t3", kind: "table", object: { schema: "public", name: "items" }, title: "items", preview: true },
    ],
    activeTabId: "t1",
    mru: ["t1", "t2", "t3"],
  });

const itemsView: GridView = { page: 1, sort: ["sku", "asc"], filters: [], pageSize: 300 };
const extras = () => ({
  views: { t1: ordersView, t3: { page: 0, sort: null, filters: [], pageSize: 300 } },
  trails: { t1: [{ object: { schema: "public", name: "users" }, view: usersView }] },
  ahead: { t1: [{ object: { schema: "public", name: "order_items" }, view: itemsView }] },
  // t2: "No limit" picked in its limit menu.
  autoLimit: { t2: null },
});

test("a table tab keeps its grid view and foreign key trail, a query tab its Auto LIMIT (optional fields)", () => {
  const s = snapshot({ workspaces: [tableWorkspace()], activeWorkspaceId: "w1" }, extras());
  expect(s.workspaces[0].tabs).toEqual([
    {
      kind: "table",
      object: { schema: "public", name: "orders" },
      preview: false,
      view: { page: 0, sort: null, filters: [{ column: "user_id", op: "eq", values: ["7"] }], pageSize: 300 },
      trail: [{ object: { schema: "public", name: "users" }, view: usersView }],
      ahead: [{ object: { schema: "public", name: "order_items" }, view: itemsView }],
    },
    { kind: "query", title: "Query 3", sql: "select 1", autoLimit: null },
    // Only the page size the grid latched: the default view, nothing stored.
    { kind: "table", object: { schema: "public", name: "items" }, preview: true },
  ]);
  expect(parseSnapshot(JSON.stringify(s))).toEqual(s);
});

test("an old snapshot, without grid views or Auto LIMIT, still loads", async () => {
  // Written by the version before #37: no `view`, `trail` or `autoLimit` anywhere.
  const old =
    '{"version":1,"activeWorkspaceIndex":0,"workspaces":[{"connectionId":"c1","currentSchema":"public",' +
    '"database":"app","activeTabIndex":1,"tabs":[{"kind":"table","object":{"schema":"public","name":"orders"},' +
    '"preview":false},{"kind":"query","title":"Query 1","sql":"select 1","database":"app"}]}]}';
  expect(parseSnapshot(old)?.workspaces[0].tabs).toEqual([
    { kind: "table", object: { schema: "public", name: "orders" }, preview: false },
    { kind: "query", title: "Query 1", sql: "select 1", database: "app" },
  ]);
  vi.mocked(ipc.sessionLoad).mockResolvedValue(old);
  await restoreSession();
  const [t1, t2] = state().workspaces[0].tabs;
  expect(useGridViews.getState().getView(t1.id)).toEqual({ page: 0, sort: null, filters: [] });
  expect(useGridViews.getState().getTrail(t1.id)).toEqual([]);
  expect(useAutoLimit.getState().override).not.toHaveProperty(t2.id);
});

test("restore puts the grid view, trail and Auto LIMIT back on the new tab ids", async () => {
  const s = snapshot({ workspaces: [tableWorkspace()], activeWorkspaceId: "w1" }, extras());
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(s));
  const stop = startSessionAutosave();
  await restoreSession();
  const [t1, t2, t3] = state().workspaces[0].tabs;
  expect(useGridViews.getState().getView(t1.id)).toEqual(ordersView);
  expect(useGridViews.getState().getTrail(t1.id)).toEqual([{ object: { schema: "public", name: "users" }, view: usersView }]);
  expect(useGridViews.getState().getAhead(t1.id)).toEqual([{ object: { schema: "public", name: "order_items" }, view: itemsView }]);
  expect(useGridViews.getState().views).not.toHaveProperty(t3.id);
  expect(useAutoLimit.getState().override).toEqual({ [t2.id]: null });
  // Restoring a view is no user change: the preview tab stays a preview, nothing is written.
  expect(t3).toMatchObject({ kind: "table", preview: true });
  await vi.advanceTimersByTimeAsync(3000);
  expect(ipc.sessionSave).not.toHaveBeenCalled();
  // The next snapshot is the same document.
  expect(snapshot(state(), {
    views: useGridViews.getState().views,
    trails: useGridViews.getState().trails,
    ahead: useGridViews.getState().ahead,
    autoLimit: useAutoLimit.getState().override,
  })).toEqual(s);
  stop();
});

test("a grid view, trail or Auto LIMIT this version cannot read drops only that field", () => {
  const s = snapshot({ workspaces: [tableWorkspace()], activeWorkspaceId: "w1" }, extras());
  const variants: [string, (tab: Record<string, unknown>) => void][] = [
    ["an operator from a later version", (t) => ((t.view as GridView).filters[0].op = "near" as never)],
    ["a negative page", (t) => ((t.view as GridView).page = -1)],
    ["a fractional page", (t) => ((t.view as GridView).page = 1.5)],
    ["a huge limit", (t) => ((t.view as GridView).limit = 10_000_000)],
    ["a zero page size", (t) => ((t.view as GridView).pageSize = 0)],
    ["a bad sort", (t) => ((t.view as GridView).sort = ["name", "up"] as never)],
    ["a missing sort", (t) => delete (t.view as Partial<GridView>).sort],
    ["a non-string value", (t) => ((t.view as GridView).filters[0].values = [7] as never)],
    ["a bad combine", (t) => ((t.view as GridView).combine = "xor" as never)],
    ["a negative offset", (t) => ((t.view as GridView).startOffset = -5)],
    ["a non-object", (t) => (t.view = "page 2")],
  ];
  for (const [what, spoil] of variants) {
    const copy = JSON.parse(JSON.stringify(s));
    spoil(copy.workspaces[0].tabs[0]);
    const parsed = parseSnapshot(JSON.stringify(copy));
    expect(parsed, what).not.toBeNull();
    expect(parsed?.workspaces[0].tabs[0], what).not.toHaveProperty("view");
    expect(parsed?.workspaces[0].tabs[0], what).toHaveProperty("trail");
    expect(parsed?.workspaces[0].tabs[0], what).toHaveProperty("ahead");
  }
  const badTrail = JSON.parse(JSON.stringify(s));
  badTrail.workspaces[0].tabs[0].trail[0].object = { name: 3 };
  const parsed = parseSnapshot(JSON.stringify(badTrail));
  expect(parsed?.workspaces[0].tabs[0]).not.toHaveProperty("trail");
  expect(parsed?.workspaces[0].tabs[0]).toHaveProperty("view");
  expect(parsed?.workspaces[0].tabs[0]).toHaveProperty("ahead");
  const badAhead = JSON.parse(JSON.stringify(s));
  badAhead.workspaces[0].tabs[0].ahead = [{ object: orders(), view: null }];
  expect(parseSnapshot(JSON.stringify(badAhead))?.workspaces[0].tabs[0]).not.toHaveProperty("ahead");
  const badLimit = JSON.parse(JSON.stringify(s));
  const noLimit = { kind: "query", title: "Query 3", sql: "select 1" };
  for (const bad of [true, "yes", 0, 1.5, 2_000_000]) {
    badLimit.workspaces[0].tabs[1].autoLimit = bad;
    expect(parseSnapshot(JSON.stringify(badLimit))?.workspaces[0].tabs[1], String(bad)).toEqual(noLimit);
  }
  badLimit.workspaces[0].tabs[1].autoLimit = 500;
  expect(parseSnapshot(JSON.stringify(badLimit))?.workspaces[0].tabs[1]).toEqual({ ...noLimit, autoLimit: 500 });
  // "and" is the default: read, not stored.
  const and = JSON.parse(JSON.stringify(s));
  and.workspaces[0].tabs[0].trail[0].view.combine = "and";
  const tab = parseSnapshot(JSON.stringify(and))?.workspaces[0].tabs[0];
  expect(tab?.kind === "table" && tab.trail?.[0].view).not.toHaveProperty("combine");
  expect(tab?.kind === "table" && tab.trail?.[0].view.filters).toHaveLength(2);
});

test("the snapshot keeps no loaded rows: only the view (its filter values may come from cells)", () => {
  const leaky = { ...ordersView, rows: [["secret row"]], rowCount: 9 } as GridView;
  const s = snapshot({ workspaces: [tableWorkspace()], activeWorkspaceId: "w1" }, { views: { t1: leaky } });
  expect(JSON.stringify(s)).not.toMatch(/secret row|rowCount/);
});

test("autosave follows grid view and Auto LIMIT changes, not column layouts", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [tableWorkspace()], activeWorkspaceId: "w1" });
  await vi.advanceTimersByTimeAsync(1000);
  expect(ipc.sessionSave).toHaveBeenCalledTimes(1);
  useGridViews.getState().setView("t1", { filters: [{ column: "id", op: "gt", values: ["5"] }] });
  await vi.advanceTimersByTimeAsync(1000);
  expect(ipc.sessionSave).toHaveBeenCalledTimes(2);
  expect(savedJson(1).workspaces[0].tabs[0].view.filters).toEqual([{ column: "id", op: "gt", values: ["5"] }]);
  useAutoLimit.getState().setAutoLimit("t2", 500);
  await vi.advanceTimersByTimeAsync(1000);
  expect(ipc.sessionSave).toHaveBeenCalledTimes(3);
  expect(savedJson(2).workspaces[0].tabs[1].autoLimit).toBe(500);
  useGridViews.getState().setLayout("c1/app/public/orders", { widths: { id: 80 } });
  await vi.advanceTimersByTimeAsync(3000);
  expect(ipc.sessionSave).toHaveBeenCalledTimes(3);
  stop();
});

test("a workspace whose connection was deleted is left out of the session", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({
    workspaces: [workspace(), workspace({ id: "w2", connectionId: "c2", tabs: [], activeTabId: null, mru: [] })],
    activeWorkspaceId: "w1",
  });
  await vi.advanceTimersByTimeAsync(1000);
  expect(savedJson(0).workspaces).toHaveLength(2);
  // Deleted while open: its tab text must not come back with the next save.
  useConnections.setState({ items: [cfg("c2")] });
  await vi.advanceTimersByTimeAsync(1000);
  expect(ipc.sessionSave).toHaveBeenCalledTimes(2);
  expect(savedJson(1)).toEqual({
    version: 1,
    activeWorkspaceIndex: null,
    workspaces: [{ connectionId: "c2", currentSchema: "audit", database: "app", activeTabIndex: null, tabs: [] }],
  });
  stop();
});
