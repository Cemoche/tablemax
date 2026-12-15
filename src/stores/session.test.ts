import { afterEach, beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import { strings } from "../lib/strings";
import type { ConnectionConfig } from "../lib/types";
import { requestSessionSkip } from "../lib/skipSession";
import { useAutoLimit } from "./autoLimit";
import { useConnections } from "./connections";
import { useDiagramGraphs } from "./diagramGraphs";
import { type GridView, useGridViews } from "./gridViews";
import {
  type SessionSnapshot,
  parseSnapshot,
  restoreSession,
  snapshot,
  startSessionAutosave,
} from "./session";
import {
  type PaneIndex,
  type Tab,
  type Workspace,
  capabilitiesOf,
  keyValueCapabilities,
  paneActiveTabId,
  paneMru,
  paneTabs,
  useWorkspaces,
} from "./workspaces";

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
  sessionStorage.clear();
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

test("restored_redis_workspace_has_key_value_capabilities (and MongoDB keeps documents)", async () => {
  useConnections.setState({
    items: [cfg("c1", { kind: "redis", port: 6379, database: "3" }), cfg("c2", { kind: "mongoDb", port: 27017 })],
  });
  const keyTab = { kind: "table" as const, object: { schema: "db3", name: "user:\\x00" }, preview: false };
  vi.mocked(ipc.sessionLoad).mockResolvedValue(
    JSON.stringify({
      ...snap,
      workspaces: [
        { ...snap.workspaces[0], currentSchema: "db3", database: "db3", activeTabIndex: 0, tabs: [keyTab] },
        snap.workspaces[1],
      ],
      activeWorkspaceIndex: 0,
    }),
  );
  await restoreSession();
  const [redis, mongo] = state().workspaces;
  expect(redis).toMatchObject({ kind: "redis", dialect: null, status: "disconnected", currentSchema: "db3" });
  expect(redis.capabilities).toBeUndefined();
  expect(capabilitiesOf(redis)).toEqual(keyValueCapabilities);
  expect(redis.tabs[0]).toMatchObject({ kind: "table", object: { schema: "db3", name: "user:\\x00" } });
  expect(mongo).toMatchObject({ kind: "mongoDb", dialect: null });
  expect(capabilitiesOf(mongo).documents).toBe(true);
  expect(capabilitiesOf(mongo).keyValue).toBe(false);
  // The kind is read from the connection, never written to the session file.
  expect(JSON.stringify(snapshot(state()))).not.toContain('"redis"');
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

test("stop_saves_the_pending_change: a change made in the last second is written when the autosave stops (root crash)", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  await vi.advanceTimersByTimeAsync(400);
  expect(ipc.sessionSave).not.toHaveBeenCalled();
  stop();
  expect(ipc.sessionSave).toHaveBeenCalledTimes(1);
  expect(savedJson(0)).toEqual(snapshot(state()));
  // Nothing is left to fire later.
  await vi.advanceTimersByTimeAsync(5000);
  expect(ipc.sessionSave).toHaveBeenCalledTimes(1);
});

test("stop_without_change_writes_nothing", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  stop();
  expect(ipc.sessionSave).not.toHaveBeenCalled();
});

test("skip_session_restores_nothing_once: the one-shot flag starts empty, keeps the saved session on disk, and is consumed", async () => {
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(snap));
  requestSessionSkip();
  const stop = startSessionAutosave();
  await restoreSession();
  expect(state().workspaces).toEqual([]);
  expect(ipc.sessionLoad).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(5000);
  expect(ipc.sessionSave).not.toHaveBeenCalled();
  stop();
  // The next start restores as usual.
  await restoreSession();
  expect(state().workspaces.length).toBeGreaterThan(0);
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

// ---- Split view étape 1, Task 3: the pane layout (optional fields, version 1) ----

/** Pane 0: log (preview), orders (active there); pane 1 (focused): Query 3, items (active). */
const splitWorkspace = (over: Partial<Workspace> = {}): Workspace =>
  workspace({
    tabs: [
      { id: "t1", kind: "table", object: { schema: "audit", name: "log" }, title: "log", preview: true },
      { id: "t2", kind: "query", title: "Query 3", sql: "select 1", sqlSessionId: "s1", pane: 1 },
      { id: "t3", kind: "table", object: { schema: "public", name: "orders" }, title: "orders", preview: false },
      { id: "t4", kind: "table", object: { schema: "public", name: "items" }, title: "items", preview: true, pane: 1 },
    ],
    activeTabId: "t4",
    mru: ["t4", "t2", "t3", "t1"],
    split: { direction: "down", ratio: 0.35, focused: 1, otherActiveTabId: "t3" },
    ...over,
  });

const splitSnap = () =>
  snapshot({ workspaces: [splitWorkspace(), workspace({ id: "w2", connectionId: "c2", tabs: [], activeTabId: null, mru: [] })], activeWorkspaceId: "w1" });

/** The titles of the restored workspace's tabs of `pane`. */
const paneTitles = (w: Workspace, pane: PaneIndex) => paneTabs(w, pane).map((t) => t.title);
const titleOf = (w: Workspace, id: string | null) => w.tabs.find((t) => t.id === id)?.title ?? null;

test("snapshot_without_split_is_unchanged", () => {
  const w = workspace({
    tabs: [
      { id: "t1", kind: "table", object: { schema: "audit", name: "log" }, title: "log", preview: true },
      { id: "t3", kind: "table", object: { schema: "public", name: "orders" }, title: "Orders!", preview: false },
      { id: "t2", kind: "query", title: "Query 3", sql: "select 1", sqlSessionId: "s1", savedName: "daily", database: "app" },
    ],
    activeTabId: "t2",
    mru: ["t2", "t3", "t1"],
    split: null,
  });
  // Written by `main` before the split view, character for character.
  expect(JSON.stringify(snapshot({ workspaces: [w, workspace({ id: "w2", connectionId: "c2", tabs: [], activeTabId: null, mru: [] })], activeWorkspaceId: "w1" }))).toBe(
    '{"version":1,"activeWorkspaceIndex":0,"workspaces":[{"connectionId":"c1","currentSchema":"audit","database":"app",' +
      '"activeTabIndex":2,"tabs":[{"kind":"table","object":{"schema":"audit","name":"log"},"preview":true},' +
      '{"kind":"table","object":{"schema":"public","name":"orders"},"preview":false,"title":"Orders!"},' +
      '{"kind":"query","title":"Query 3","sql":"select 1","savedName":"daily","database":"app"}]},' +
      '{"connectionId":"c2","currentSchema":"audit","database":"app","activeTabIndex":null,"tabs":[]}]}',
  );
});

test("a split workspace writes its panes and layout as optional fields", () => {
  const s = splitSnap();
  expect(s.workspaces[0]).toEqual({
    connectionId: "c1",
    currentSchema: "audit",
    database: "app",
    // The focused pane's active tab: what an earlier version restores in its one pane.
    activeTabIndex: 3,
    tabs: [
      { kind: "table", object: { schema: "audit", name: "log" }, preview: true },
      { kind: "query", title: "Query 3", sql: "select 1", pane: 1 },
      { kind: "table", object: { schema: "public", name: "orders" }, preview: false },
      { kind: "table", object: { schema: "public", name: "items" }, preview: true, pane: 1 },
    ],
    split: { direction: "down", ratio: 0.35, focusedPane: 1, otherActiveTabIndex: 2 },
  });
  // The other workspace is not split: the shape of earlier versions.
  expect(s.workspaces[1]).not.toHaveProperty("split");
  expect(parseSnapshot(JSON.stringify(s))).toEqual(s);
  // A workspace of a deleted connection left out before it (#37): the panes still line up.
  const deleted = workspace({ id: "w0", connectionId: "gone", tabs: [splitWorkspace().tabs[0]], activeTabId: "t1", mru: ["t1"] });
  const filtered = snapshot(
    { workspaces: [deleted, splitWorkspace()], activeWorkspaceId: "w1" },
    { connectionIds: new Set(["c1", "c2"]) },
  );
  expect(filtered.activeWorkspaceIndex).toBe(0);
  expect(filtered.workspaces).toEqual([s.workspaces[0]]);
});

test("split_round_trip", async () => {
  const s = splitSnap();
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(s));
  await restoreSession();
  const w = state().workspaces[0];
  expect(w.tabs.map((t) => t.title)).toEqual(["log", "Query 3", "orders", "items"]);
  expect(paneTitles(w, 0)).toEqual(["log", "orders"]);
  expect(paneTitles(w, 1)).toEqual(["Query 3", "items"]);
  expect(w.split).toMatchObject({ direction: "down", ratio: 0.35, focused: 1 });
  expect(titleOf(w, paneActiveTabId(w, 1))).toBe("items");
  expect(titleOf(w, paneActiveTabId(w, 0))).toBe("orders");
  expect(titleOf(w, w.activeTabId)).toBe("items");
  // The active tab of each pane leads that pane's mru.
  expect(titleOf(w, paneMru(w, 0)[0])).toBe("orders");
  expect(titleOf(w, paneMru(w, 1)[0])).toBe("items");
  expect(state().workspaces[1].split ?? null).toBeNull();
  // And the next snapshot is the same document.
  expect(snapshot(state())).toEqual(s);
});

test("a split whose pane is empty is saved as one pane, its active tab kept", () => {
  // Split without a SQL editor: the new pane is empty and focused.
  const w = splitWorkspace({
    tabs: splitWorkspace().tabs.map((t): Tab => {
      const copy = { ...t };
      delete copy.pane;
      return copy;
    }),
    activeTabId: null,
    split: { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: "t3" },
  });
  const s = snapshot({ workspaces: [w], activeWorkspaceId: "w1" });
  expect(s.workspaces[0]).not.toHaveProperty("split");
  expect(s.workspaces[0].tabs.some((t) => "pane" in t)).toBe(false);
  expect(s.workspaces[0].activeTabIndex).toBe(2);
});

test("invalid_split_is_dropped_not_fatal", async () => {
  const s = splitSnap();
  const variants: [string, (split: Record<string, unknown>, ws: Record<string, unknown>) => void][] = [
    ["an unknown direction", (sp) => (sp.direction = "left")],
    ["no direction", (sp) => delete sp.direction],
    ["a ratio above 1", (sp) => (sp.ratio = 1.5)],
    ["a negative ratio", (sp) => (sp.ratio = -0.1)],
    ["a ratio as text", (sp) => (sp.ratio = "0.5")],
    ["a null ratio (NaN in JSON)", (sp) => (sp.ratio = null)],
    ["focused pane 2", (sp) => (sp.focusedPane = 2)],
    ["focused pane as text", (sp) => (sp.focusedPane = "1")],
    ["a fractional index", (sp) => (sp.otherActiveTabIndex = 0.5)],
    ["an index as text", (sp) => (sp.otherActiveTabIndex = "2")],
    ["no index", (sp) => delete sp.otherActiveTabIndex],
    ["a split that is not an object", (_, ws) => (ws.split = "down")],
    ["a split that is an array", (_, ws) => (ws.split = [])],
  ];
  for (const [what, spoil] of variants) {
    const copy = JSON.parse(JSON.stringify(s));
    spoil(copy.workspaces[0].split, copy.workspaces[0]);
    const parsed = parseSnapshot(JSON.stringify(copy));
    expect(parsed, what).not.toBeNull();
    expect(parsed?.workspaces, what).toHaveLength(2);
    const [w] = parsed?.workspaces ?? [];
    expect(w, what).not.toHaveProperty("split");
    expect(w.tabs, what).toHaveLength(4);
    expect(w.tabs.some((t) => "pane" in t), what).toBe(false);
    expect(w.activeTabIndex, what).toBe(3);
  }
  // Restored: one pane, every tab, the same active tab.
  const copy = JSON.parse(JSON.stringify(s));
  copy.workspaces[0].split.direction = "left";
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(copy));
  await restoreSession();
  const w = state().workspaces[0];
  expect(w.split ?? null).toBeNull();
  expect(w.tabs.map((t) => [t.title, t.pane])).toEqual([
    ["log", undefined],
    ["Query 3", undefined],
    ["orders", undefined],
    ["items", undefined],
  ]);
  expect(titleOf(w, w.activeTabId)).toBe("items");
  expect(state().workspaces).toHaveLength(2);
});

test("an out-of-range index of the other pane's active tab is clamped, the split kept", async () => {
  const edit = (index: number) => {
    const copy = JSON.parse(JSON.stringify(splitSnap()));
    copy.workspaces[0].split.otherActiveTabIndex = index;
    return copy;
  };
  // Like `activeTabIndex` (#37): past the end → the last tab, negative → the first.
  expect(parseSnapshot(JSON.stringify(edit(9)))?.workspaces[0].split).toEqual({
    direction: "down",
    ratio: 0.35,
    focusedPane: 1,
    otherActiveTabIndex: 3,
  });
  expect(parseSnapshot(JSON.stringify(edit(-2)))?.workspaces[0].split?.otherActiveTabIndex).toBe(0);
  // Restored: still split; the clamped tab is in the focused pane here (items), so the other
  // pane takes its most recently used tab.
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(edit(9)));
  await restoreSession();
  let w = state().workspaces[0];
  expect(w.split).toMatchObject({ direction: "down", ratio: 0.35, focused: 1 });
  expect(paneTitles(w, 1)).toEqual(["Query 3", "items"]);
  expect(titleOf(w, w.activeTabId)).toBe("items");
  expect(paneTitles(w, 0)).toContain(titleOf(w, w.split?.otherActiveTabId ?? null));
  // Negative: the first tab (log), in the other pane: kept as its active tab.
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null });
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(edit(-2)));
  await restoreSession();
  w = state().workspaces[0];
  expect(titleOf(w, w.split?.otherActiveTabId ?? null)).toBe("log");
});

test("pane_field_ignored_without_split", async () => {
  const s = splitSnap();
  const copy = JSON.parse(JSON.stringify(s));
  delete copy.workspaces[0].split;
  const parsed = parseSnapshot(JSON.stringify(copy));
  expect(parsed?.workspaces[0].tabs.some((t) => "pane" in t)).toBe(false);
  // A pane other than 1, with a valid split: that tab is in the first pane.
  const odd = JSON.parse(JSON.stringify(s));
  odd.workspaces[0].tabs[1].pane = 2;
  odd.workspaces[0].tabs[3].pane = "1";
  odd.workspaces[0].tabs[0].pane = true;
  expect(parseSnapshot(JSON.stringify(odd))?.workspaces[0].tabs.some((t) => "pane" in t)).toBe(false);
  odd.workspaces[0].tabs[3].pane = 1;
  expect(parseSnapshot(JSON.stringify(odd))?.workspaces[0].tabs.map((t) => t.pane)).toEqual([undefined, undefined, undefined, 1]);
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(copy));
  await restoreSession();
  const w = state().workspaces[0];
  expect(w.split ?? null).toBeNull();
  expect(w.tabs.every((t) => t.pane === undefined)).toBe(true);
  expect(titleOf(w, w.activeTabId)).toBe("items");
});

test("restored_split_with_empty_pane_is_dropped", async () => {
  // Every tab in the first pane: one pane, the active tab kept.
  const allLeft = JSON.parse(JSON.stringify(splitSnap()));
  for (const t of allLeft.workspaces[0].tabs) delete t.pane;
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(allLeft));
  await restoreSession();
  let w = state().workspaces[0];
  expect(w.split).toBeNull();
  expect(w.tabs.map((t) => t.title)).toEqual(["log", "Query 3", "orders", "items"]);
  expect(titleOf(w, w.activeTabId)).toBe("items");

  // The focused pane empty (no active tab there): the other pane's active tab is active.
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null });
  const emptyFocused = JSON.parse(JSON.stringify(allLeft));
  emptyFocused.workspaces[0].activeTabIndex = null;
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(emptyFocused));
  await restoreSession();
  w = state().workspaces[0];
  expect(w.split).toBeNull();
  expect(w.tabs).toHaveLength(4);
  expect(titleOf(w, w.activeTabId)).toBe("orders");
});

test("skipped_tab_kinds_keep_split_indices_right", async () => {
  const s = JSON.parse(JSON.stringify(splitSnap()));
  const ws0 = s.workspaces[0];
  // A tab kind from a later version, before both active tabs.
  ws0.tabs.splice(1, 0, { kind: "chart", spec: {}, pane: 1 });
  ws0.activeTabIndex = 4;
  ws0.split.otherActiveTabIndex = 3;
  const parsed = parseSnapshot(JSON.stringify(s));
  expect(parsed).toEqual(splitSnap());
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(s));
  await restoreSession();
  const w = state().workspaces[0];
  expect(titleOf(w, w.activeTabId)).toBe("items");
  expect(titleOf(w, w.split?.otherActiveTabId ?? null)).toBe("orders");

  // The other pane's active tab is the unknown one: its pane takes its most recent tab.
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null });
  ws0.split.otherActiveTabIndex = 1;
  expect(parseSnapshot(JSON.stringify(s))?.workspaces[0].split?.otherActiveTabIndex).toBeNull();
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(s));
  await restoreSession();
  const v = state().workspaces[0];
  expect(v.split).toMatchObject({ focused: 1 });
  // The restored mru: the focused pane's active tab, then the tabs in order.
  expect(titleOf(v, v.split?.otherActiveTabId ?? null)).toBe("log");
  expect(titleOf(v, v.activeTabId)).toBe("items");
});

test("both panes naming the same active tab leave a clean mru", async () => {
  const s = JSON.parse(JSON.stringify(splitSnap()));
  // A hand-edited or corrupt document: the other pane's active tab is the focused one's.
  s.workspaces[0].split.otherActiveTabIndex = s.workspaces[0].activeTabIndex;
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(s));
  await restoreSession();
  const w = state().workspaces[0];
  expect(new Set(w.mru).size).toBe(w.mru.length);
  expect([...w.mru].sort()).toEqual(w.tabs.map((t) => t.id).sort());
  expect(titleOf(w, w.activeTabId)).toBe("items");
  // The other pane takes its most recently used tab instead.
  expect(paneTitles(w, 0)).toContain(titleOf(w, w.split?.otherActiveTabId ?? null));
});

test("console_text_is_not_saved: a key-value workspace's query tab is stored empty (Redis plan Task 11)", () => {
  // A console line may hold a password and only the backend can tell which one does.
  const consoleTab = { id: "t9", kind: "query" as const, title: "Query 1", sql: "ACL SETUSER app on >s3cr3t-pw\nGET a", sqlSessionId: "s1" };
  const redis = workspace({
    dialect: null,
    kind: "redis",
    capabilities: keyValueCapabilities,
    currentSchema: "db3",
    tabs: [consoleTab],
    activeTabId: "t9",
    mru: ["t9"],
  });
  const saved = snapshot({ workspaces: [redis, workspace({ id: "w2", connectionId: "c2" })], activeWorkspaceId: "w1" });
  expect(saved.workspaces[0].tabs).toEqual([{ kind: "query", title: "Query 1", sql: "" }]);
  expect(JSON.stringify(saved)).not.toContain("s3cr3t-pw");
  expect(JSON.stringify(saved)).not.toContain("SETUSER");
  // Before its first connect too (restored: known by its driver only).
  const restored = snapshot({ workspaces: [{ ...redis, capabilities: undefined, status: "disconnected" }], activeWorkspaceId: "w1" });
  expect(JSON.stringify(restored)).not.toContain("s3cr3t-pw");
  // A SQL tab's text is still saved as typed (#373 tracks that).
  expect(saved.workspaces[1].tabs[1]).toMatchObject({ kind: "query", sql: "select 1" });
});

// ---- Metrics boards étape 1, Task 8: the workspace's Metrics Board tab ----

const BOARD_TAB: Tab = { id: "b1-tab", kind: "board", title: "Sales", boardId: "b1" };

test("board_tab_round_trips", async () => {
  const before = workspace({ tabs: [...workspace().tabs, BOARD_TAB], activeTabId: "b1-tab", mru: ["b1-tab", "t2", "t1"] });
  const s = snapshot({ workspaces: [before], activeWorkspaceId: "w1" });
  // Only the board's id: its name and widgets live in app.db, its runs nowhere.
  expect(s.workspaces[0].tabs[2]).toEqual({ kind: "board", boardId: "b1" });
  expect(parseSnapshot(JSON.stringify(s))).toEqual(s);

  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(s));
  await restoreSession();
  const w = state().workspaces[0];
  const board = w.tabs[2];
  // Titled "Metrics Board" until its list is read, under a new id (never the old tab's).
  expect(board).toEqual({ id: board.id, kind: "board", title: strings.boards.tabTitle, boardId: "b1" });
  expect(board.id).not.toBe("b1-tab");
  expect(w.activeTabId).toBe(board.id);
  expect(w.status).toBe("disconnected");
  // Restoring opens no session and reads no board.
  expect(ipc.boardSessionOpen).not.toHaveBeenCalled();
  expect(ipc.boardGet).not.toHaveBeenCalled();
  expect(ipc.boardsList).not.toHaveBeenCalled();
  expect(snapshot(state())).toEqual(s);
});

test("a board tab without a board, and one in the second pane, round trip", async () => {
  const split = splitWorkspace({
    tabs: [...splitWorkspace().tabs, { id: "b-tab", kind: "board", title: strings.boards.tabTitle, boardId: null, pane: 1 }],
    activeTabId: "b-tab",
    mru: ["b-tab", "t4", "t2", "t3", "t1"],
  });
  const s = snapshot({ workspaces: [split], activeWorkspaceId: "w1" });
  expect(s.workspaces[0].tabs[4]).toEqual({ kind: "board", boardId: null, pane: 1 });
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(s));
  await restoreSession();
  const w = state().workspaces[0];
  expect(paneTitles(w, 1)).toEqual(["Query 3", "items", strings.boards.tabTitle]);
  expect(titleOf(w, w.activeTabId)).toBe(strings.boards.tabTitle);
  expect(w.split).toMatchObject({ focused: 1 });
  expect(snapshot(state())).toEqual(s);
});

test("malformed_board_tab_is_rejected", () => {
  const doc = (tab: unknown) => {
    const s = JSON.parse(JSON.stringify(snap));
    s.workspaces[0].tabs.push(tab);
    return JSON.stringify(s);
  };
  // `boardId` is required: a string or null.
  for (const bad of [{ kind: "board" }, { kind: "board", boardId: 7 }, { kind: "board", boardId: {} }, { kind: "board", boardId: ["b1"] }]) {
    expect(parseSnapshot(doc(bad)), JSON.stringify(bad)).toBeNull();
  }
  const tabs = (tab: unknown) => parseSnapshot(doc(tab))?.workspaces[0].tabs;
  expect(tabs({ kind: "board", boardId: "b1", extra: 1 })?.[2]).toEqual({ kind: "board", boardId: "b1" });
  // A string that cannot be a board id names no board: the tab comes back without one.
  expect(tabs({ kind: "board", boardId: "" })?.[2]).toEqual({ kind: "board", boardId: null });
  expect(tabs({ kind: "board", boardId: "x".repeat(5000) })?.[2]).toEqual({ kind: "board", boardId: null });
});

test("a session with two board tabs restores one, the active tabs still the right ones", async () => {
  const s = JSON.parse(JSON.stringify(snap));
  // Hand-edited: board, table, a second board, query (active).
  s.workspaces[0].tabs = [
    { kind: "board", boardId: "b1" },
    s.workspaces[0].tabs[0],
    { kind: "board", boardId: "b2" },
    s.workspaces[0].tabs[1],
  ];
  s.workspaces[0].activeTabIndex = 3;
  const parsed = parseSnapshot(JSON.stringify(s));
  expect(parsed?.workspaces[0].tabs.map((t) => t.kind)).toEqual(["board", "table", "query"]);
  expect(parsed?.workspaces[0].activeTabIndex).toBe(2);
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(s));
  await restoreSession();
  const w = state().workspaces[0];
  expect(w.tabs.filter((t) => t.kind === "board")).toHaveLength(1);
  expect(w.tabs.find((t) => t.id === w.activeTabId)?.title).toBe("Query 3");
});

test("a board tab restores on any connection kind; what its tab may show is decided when it connects", async () => {
  useConnections.setState({ items: [cfg("c1", { kind: "redis" })] });
  const s: SessionSnapshot = {
    version: 1,
    activeWorkspaceIndex: 0,
    workspaces: [{ connectionId: "c1", currentSchema: null, database: null, activeTabIndex: 0, tabs: [{ kind: "board", boardId: "b1" }] }],
  };
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(s));
  await restoreSession();
  const w = state().workspaces[0];
  expect(w.tabs).toHaveLength(1);
  expect(capabilitiesOf(w)).toEqual(keyValueCapabilities);
  expect(capabilitiesOf(w).boards).toBe(false);
});

// ---- ER diagram tabs (plan 2026-12-08 ER diagrams, Task 8) ----

const diagramWorkspace = () =>
  workspace({
    tabs: [
      { id: "t1", kind: "table", object: { schema: "audit", name: "log" }, title: "log", preview: false },
      { id: "d1", kind: "diagram", title: "Diagram: audit", schema: "audit", pane: 1 },
      { id: "d2", kind: "diagram", title: "Sales model", schema: "public", pane: 1 },
    ],
    activeTabId: "d2",
    mru: ["d2", "t1", "d1"],
    split: { direction: "right", ratio: 0.4, focused: 1, otherActiveTabId: "t1" },
  });

test("diagram_tab_round_trips", async () => {
  // What the tab read stays in memory: no part of it is written.
  useDiagramGraphs.setState({
    tabs: {
      d1: {
        key: "w1\0audit",
        graph: { schema: "audit", tables: [{ name: "secret_table", columns: [], primaryKey: [], uniqueKeys: [] }], links: [], notes: [] },
        error: { kind: "query", message: "secret_error" },
        cancelled: false,
      },
    },
  });
  onTestFinished(() => useDiagramGraphs.setState({ tabs: {} }));
  const s = snapshot({ workspaces: [diagramWorkspace()], activeWorkspaceId: "w1" });
  expect(JSON.stringify(s)).not.toMatch(/secret_table|secret_error|graph/);
  // The schema, and the title only when the user renamed the tab; nothing of the graph.
  expect(s.workspaces[0].tabs).toEqual([
    { kind: "table", object: { schema: "audit", name: "log" }, preview: false },
    { kind: "diagram", schema: "audit", pane: 1 },
    { kind: "diagram", schema: "public", title: "Sales model", pane: 1 },
  ]);
  expect(s.workspaces[0]).toMatchObject({
    activeTabIndex: 2,
    split: { direction: "right", ratio: 0.4, focusedPane: 1, otherActiveTabIndex: 0 },
  });
  expect(parseSnapshot(JSON.stringify(s))).toEqual(s);
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(s));
  await restoreSession();
  const w = state().workspaces[0];
  // Disconnected, nothing asked: the tab reads its schema once the workspace is connected.
  expect(w.status).toBe("disconnected");
  expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
  expect(ipc.schemaGraph).not.toHaveBeenCalled();
  expect(w.tabs.map(({ id: _id, ...t }) => t)).toEqual([
    { kind: "table", object: { schema: "audit", name: "log" }, title: "log", preview: false },
    { kind: "diagram", title: "Diagram: audit", schema: "audit", pane: 1 },
    { kind: "diagram", title: "Sales model", schema: "public", pane: 1 },
  ]);
  expect(w.split).toMatchObject({ direction: "right", ratio: 0.4, focused: 1 });
  expect(w.activeTabId).toBe(w.tabs[2].id);
  expect(w.split?.otherActiveTabId).toBe(w.tabs[0].id);
  expect(paneTabs(w, 1).map((t) => t.kind)).toEqual(["diagram", "diagram"]);
  // Restored as written: the next snapshot is the same document.
  expect(snapshot(state())).toEqual(s);
});

test("a stored diagram tab with a bad shape is refused; a blank title is no title; indices are clamped", async () => {
  const doc = () => JSON.parse(JSON.stringify(snapshot({ workspaces: [diagramWorkspace()], activeWorkspaceId: "w1" })));
  for (const bad of [{ kind: "diagram" }, { kind: "diagram", schema: 3 }, { kind: "diagram", schema: "" }, { kind: "diagram", schema: "s", title: 1 }]) {
    const d = doc();
    d.workspaces[0].tabs[1] = bad;
    expect(parseSnapshot(JSON.stringify(d)), JSON.stringify(bad)).toBeNull();
  }
  const d = doc();
  d.workspaces[0].tabs[2] = { kind: "diagram", schema: "public", title: "   ", pane: 1, graph: { tables: [] } };
  // Out of range (a hand-edited document): brought back to the last tab, the diagram.
  d.workspaces[0].activeTabIndex = 99;
  const parsed = parseSnapshot(JSON.stringify(d));
  expect(parsed?.workspaces[0].tabs[2]).toEqual({ kind: "diagram", schema: "public", pane: 1 });
  expect(parsed?.workspaces[0].activeTabIndex).toBe(2);
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(d));
  await restoreSession();
  const w = state().workspaces[0];
  expect(w.tabs[2]).toMatchObject({ kind: "diagram", title: "Diagram: public", schema: "public" });
  expect(w.activeTabId).toBe(w.tabs[2].id);
});

test("unknown_kinds_still_skipped", () => {
  const s = snapshot({ workspaces: [diagramWorkspace()], activeWorkspaceId: "w1" });
  const future = JSON.parse(JSON.stringify(s));
  // Kinds of a later version around the diagram tabs: skipped, the indices follow.
  future.workspaces[0].tabs.splice(1, 0, { kind: "chart", spec: {} });
  future.workspaces[0].tabs.push({ kind: "notebook", cells: [] });
  future.workspaces[0].activeTabIndex = 3;
  expect(parseSnapshot(JSON.stringify(future))).toEqual(s);
});

test("two stored diagram tabs of one schema restore as one, which stands for the other where it was active", async () => {
  const doc = JSON.parse(JSON.stringify(snapshot({ workspaces: [diagramWorkspace()], activeWorkspaceId: "w1" })));
  // A hand-edited document: `public` twice (the second renamed otherwise), the copy active.
  doc.workspaces[0].tabs.push({ kind: "diagram", schema: "public", title: "Copy", pane: 1 });
  doc.workspaces[0].tabs.push({ kind: "query", title: "Query 1", sql: "", pane: 1 });
  doc.workspaces[0].activeTabIndex = 3;
  const parsed = parseSnapshot(JSON.stringify(doc));
  expect(parsed?.workspaces[0].tabs).toEqual([
    { kind: "table", object: { schema: "audit", name: "log" }, preview: false },
    { kind: "diagram", schema: "audit", pane: 1 },
    { kind: "diagram", schema: "public", title: "Sales model", pane: 1 },
    { kind: "query", title: "Query 1", sql: "", pane: 1 },
  ]);
  // The copy was the active tab: the tab kept for its schema is.
  expect(parsed?.workspaces[0].activeTabIndex).toBe(2);
  expect(parsed?.workspaces[0].split?.otherActiveTabIndex).toBe(0);
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(doc));
  await restoreSession();
  const w = state().workspaces[0];
  expect(w.tabs.filter((t) => t.kind === "diagram").map((t) => t.title)).toEqual(["Diagram: audit", "Sales model"]);
  expect(w.tabs.find((t) => t.id === w.activeTabId)).toMatchObject({ kind: "diagram", schema: "public" });
  // Reopening the schema's diagram shows that one tab.
  expect(state().openDiagramTab(w.id, "public")).toBe(w.activeTabId);
  expect(state().workspaces[0].tabs).toHaveLength(4);
});
