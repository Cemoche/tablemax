import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import { registerPendingFlush } from "../lib/pendingFlush";
import type { ConnectionConfig } from "../lib/types";
import { onFlushRequested } from "../lib/windowClose";
import { useConnections } from "./connections";
import { DIAGRAM_LAYOUTS_KEY, diagramLayoutKey, useDiagramLayouts } from "./diagramLayouts";
import { COLUMN_LAYOUTS_KEY, useGridViews } from "./gridViews";
import { EMPTY_CONSOLE_RUN, useConsoleRuns } from "./consoleRuns";
import { toggleDropColumn } from "../features/structure/draft";
import { usePendingChanges } from "./pendingChanges";
import { useQueryRuns } from "./queryRuns";
import { useTransfers } from "./transfers";
import { restoreSession, startSessionAutosave } from "./session";
import { useWindowClose } from "./windowClose";
import { type Workspace, useWorkspaces } from "./workspaces";

vi.mock("../lib/ipc");
vi.mock("../lib/windowClose");

const cfg: ConnectionConfig = {
  id: "c1",
  name: "Conn",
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
};

const workspace = (): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "Conn",
  color: "swatch-2",
  envTag: "staging",
  dialect: "postgres",
  status: "connected",
  database: "app",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [{ id: "t1", kind: "query", title: "Query 1", sql: "select 1", sqlSessionId: null }],
  activeTabId: "t1",
  mru: ["t1"],
});

let requestFlush: (request: { quitting: boolean; systemRequest?: boolean }) => void;
let calls: string[];

beforeEach(() => {
  vi.resetAllMocks();
  vi.useFakeTimers();
  calls = [];
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, connectRequest: null });
  useConnections.setState({ items: [cfg] });
  vi.mocked(ipc.sessionLoad).mockResolvedValue(null);
  vi.mocked(ipc.sessionSave).mockImplementation(async () => {
    calls.push("save");
  });
  vi.mocked(ipc.windowCloseConfirmed).mockImplementation(async () => {
    calls.push("close");
  });
  vi.mocked(ipc.windowCloseHold).mockImplementation(async () => {
    calls.push("hold");
    return true;
  });
  vi.mocked(ipc.windowCloseCancelled).mockImplementation(async () => {
    calls.push("cancel");
  });
  usePendingChanges.setState({ tabs: {}, committing: {} });
  useWindowClose.setState({ request: null });
  useQueryRuns.setState({ runs: {} });
  useTransfers.setState({ transfers: [] });
  vi.mocked(onFlushRequested).mockImplementation(async (h) => {
    // As `flushRequestFrom` reads a payload: no `systemRequest` is false.
    requestFlush = (request) => h({ systemRequest: false, ...request });
    return () => {};
  });
});
afterEach(() => {
  vi.useRealTimers();
});

/** The question of `pendingEdits()` (3 changes in 2 tabs), as the window question carries it. */
const ASKED = {
  quitting: false,
  count: 3,
  tabs: 2,
  unsure: false,
  tables: ["public.orders", "public.items"],
  queries: 0,
  transfers: 0,
  saveFailed: false,
};

const flushRequested = async () => {
  requestFlush({ quitting: false });
  await vi.advanceTimersByTimeAsync(0);
};
const savedJson = () => JSON.parse(vi.mocked(ipc.sessionSave).mock.calls[0][0]);

test("a change made 100 ms before the close is saved, then the window is closed", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  await vi.advanceTimersByTimeAsync(100);
  await flushRequested();
  expect(calls).toEqual(["save", "close"]);
  expect(savedJson().workspaces[0].tabs[0].sql).toBe("select 1");
  // The pending 1 s timer must not save a second time.
  await vi.advanceTimersByTimeAsync(5000);
  expect(ipc.sessionSave).toHaveBeenCalledTimes(1);
  stop();
});

test("a pending editor debounce is flushed into the store before the save", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  await vi.advanceTimersByTimeAsync(2000);
  vi.mocked(ipc.sessionSave).mockClear();
  calls.length = 0;
  const unregister = registerPendingFlush(() =>
    useWorkspaces.getState().updateTab("w1", "t1", { sql: "select typed" }),
  );
  await flushRequested();
  expect(calls).toEqual(["save", "close"]);
  expect(savedJson().workspaces[0].tabs[0].sql).toBe("select typed");
  unregister();
  stop();
});

test("a column resized or a table moved just before the close is saved before the window goes (#575)", async () => {
  localStorage.clear();
  const stop = startSessionAutosave();
  await restoreSession();
  const columns = JSON.stringify(["c1", "app", "public", "users"]);
  const diagram = diagramLayoutKey("c1", "app", "public");
  useGridViews.getState().setLayout(columns, { widths: { id: 80 } });
  useDiagramLayouts.getState().setPositions(diagram, { users: { x: 40, y: 60 } });
  // Well within the 400 ms debounce of both stores.
  await vi.advanceTimersByTimeAsync(50);
  await flushRequested();
  expect(calls).toContain("close");
  expect(JSON.parse(localStorage.getItem(COLUMN_LAYOUTS_KEY) ?? "null").layouts).toEqual([
    [columns, { widths: { id: 80 }, order: [], hidden: [] }],
  ]);
  expect(JSON.parse(localStorage.getItem(DIAGRAM_LAYOUTS_KEY) ?? "null").layouts[0][1].positions).toEqual({ users: [40, 60] });
  stop();
  localStorage.clear();
});

test("the window is still closed when the save fails", async () => {
  vi.mocked(ipc.sessionSave).mockRejectedValue({ kind: "io", message: "disk" });
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  await flushRequested();
  expect(ipc.sessionSave).toHaveBeenCalledTimes(1);
  expect(ipc.windowCloseConfirmed).toHaveBeenCalledTimes(1);
  stop();
});

test("the close listener is registered as autosave starts, before anything asynchronous", () => {
  // A page that registered it later (after a render, a hydration, a timer) would leave a
  // window whose close request nobody hears: closed by close_gate's 2 s fallback (#607).
  const stop = startSessionAutosave();
  expect(onFlushRequested).toHaveBeenCalledTimes(1);
  stop();
});

test("the close is answered without any timer, animation frame or idle callback", async () => {
  // A hidden, minimised or throttled page runs no animation frame or idle callback and
  // delays its timers: the answer must come through promises alone (#607).
  const raf = vi.fn();
  vi.stubGlobal("requestAnimationFrame", raf);
  vi.stubGlobal("requestIdleCallback", raf);
  try {
    const stop = startSessionAutosave();
    await restoreSession();
    useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
    requestFlush({ quitting: false });
    // Microtasks only: no fake timer is advanced.
    for (let i = 0; i < 50; i += 1) await Promise.resolve();
    expect(calls).toEqual(["save", "close"]);
    expect(raf).not.toHaveBeenCalled();
    stop();
  } finally {
    vi.unstubAllGlobals();
  }
});

test("nothing to save: the window is closed without a write", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  await flushRequested();
  expect(ipc.sessionSave).not.toHaveBeenCalled();
  expect(ipc.windowCloseConfirmed).toHaveBeenCalledTimes(1);
  stop();
});

test("a corrupt session with no user change is not overwritten on close", async () => {
  vi.mocked(ipc.sessionLoad).mockResolvedValue("{not json");
  const stop = startSessionAutosave();
  await restoreSession();
  await flushRequested();
  expect(ipc.sessionSave).not.toHaveBeenCalled();
  expect(ipc.windowCloseConfirmed).toHaveBeenCalledTimes(1);
  stop();
});

test("a close requested before the restore finished saves nothing but still closes", async () => {
  let finish!: (v: string | null) => void;
  vi.mocked(ipc.sessionLoad).mockReturnValue(new Promise((r) => (finish = r)));
  const stop = startSessionAutosave();
  const restoring = restoreSession();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  await flushRequested();
  expect(ipc.sessionSave).not.toHaveBeenCalled();
  expect(ipc.windowCloseConfirmed).toHaveBeenCalledTimes(1);
  finish(null);
  await restoring;
  stop();
});

test("beforeunload after the close flush does not save again", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  await flushRequested();
  window.dispatchEvent(new Event("beforeunload"));
  expect(ipc.sessionSave).toHaveBeenCalledTimes(1);
  stop();
});

// ---- #37: quitting with pending grid changes asks first ----

const orders = { schema: "public", name: "orders" };
const withTables = (): Workspace => ({
  ...workspace(),
  tabs: [
    ...workspace().tabs,
    { id: "t2", kind: "table", object: orders, title: "orders", preview: false },
    { id: "t3", kind: "table", object: { schema: "public", name: "items" }, title: "items", preview: false },
  ],
});
/** Two inserts in t2, one in t3: pending grid changes, never part of the session. */
const pendingEdits = () => {
  const p = usePendingChanges.getState();
  p.addInsert("t2", orders);
  p.addInsert("t2", orders);
  p.addInsert("t3", { schema: "public", name: "items" });
};

test("with pending grid changes the close is held and the user asked; Cancel keeps the window", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [withTables()], activeWorkspaceId: "w1" });
  pendingEdits();
  await flushRequested();
  expect(calls).toEqual(["hold"]);
  expect(useWindowClose.getState().request).toMatchObject(ASKED);
  // The backend's fallback is held: nothing closes while the question shows.
  await vi.advanceTimersByTimeAsync(500);
  expect(ipc.windowCloseConfirmed).not.toHaveBeenCalled();
  useWindowClose.getState().cancel();
  await vi.advanceTimersByTimeAsync(0);
  expect(calls).toEqual(["hold", "cancel"]);
  expect(useWindowClose.getState().request).toBeNull();
  expect(usePendingChanges.getState().count("t2")).toBe(2);
  expect(ipc.windowCloseConfirmed).not.toHaveBeenCalled();
  stop();
});

test("Discard and quit saves the session (without the pending changes) and closes", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [withTables()], activeWorkspaceId: "w1" });
  pendingEdits();
  await flushRequested();
  useWindowClose.getState().discard();
  await vi.advanceTimersByTimeAsync(0);
  expect(calls).toEqual(["hold", "save", "close"]);
  expect(JSON.stringify(savedJson())).not.toMatch(/insert|new-|pending/i);
  stop();
});

test("a second close request while asking holds again without a second question", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [withTables()], activeWorkspaceId: "w1" });
  pendingEdits();
  await flushRequested();
  const first = useWindowClose.getState().request;
  await flushRequested();
  expect(calls).toEqual(["hold", "hold"]);
  expect(useWindowClose.getState().request).toBe(first);
  useWindowClose.getState().discard();
  await vi.advanceTimersByTimeAsync(0);
  expect(ipc.windowCloseConfirmed).toHaveBeenCalledTimes(1);
  stop();
});

test("without pending grid changes nothing is asked", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [withTables()], activeWorkspaceId: "w1" });
  await flushRequested();
  expect(calls).toEqual(["save", "close"]);
  expect(ipc.windowCloseHold).not.toHaveBeenCalled();
  expect(useWindowClose.getState().request).toBeNull();
  stop();
});

test("a close the backend no longer holds (its fallback fired) is not asked about nor confirmed", async () => {
  vi.mocked(ipc.windowCloseHold).mockResolvedValue(false);
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [withTables()], activeWorkspaceId: "w1" });
  pendingEdits();
  await flushRequested();
  expect(useWindowClose.getState().request).toBeNull();
  // The session is still written; the close is the backend's own (or there is none).
  expect(calls).toEqual(["save"]);
  expect(ipc.windowCloseConfirmed).not.toHaveBeenCalled();
  stop();
});

test("a running commit or a lost one is reported, so the question does not claim a discard", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [withTables()], activeWorkspaceId: "w1" });
  pendingEdits();
  usePendingChanges.setState((s) => ({ committing: { ...s.committing, t2: true } }));
  await flushRequested();
  expect(useWindowClose.getState().request).toMatchObject({ ...ASKED, unsure: true });
  useWindowClose.getState().cancel();
  await vi.advanceTimersByTimeAsync(0);
  usePendingChanges.setState((s) => ({
    committing: {},
    tabs: { ...s.tabs, t3: { ...s.tabs.t3, outcomeUnknown: true } },
  }));
  await flushRequested();
  expect(useWindowClose.getState().request).toMatchObject({ ...ASKED, unsure: true });
  useWindowClose.getState().cancel();
  await vi.advanceTimersByTimeAsync(0);
  stop();
});

test("after Discard and quit a hanging write does not keep the window open", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [withTables()], activeWorkspaceId: "w1" });
  pendingEdits();
  vi.mocked(ipc.sessionSave).mockReturnValue(new Promise(() => {}));
  await flushRequested();
  useWindowClose.getState().discard();
  await vi.advanceTimersByTimeAsync(1999);
  expect(ipc.windowCloseConfirmed).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(1);
  expect(ipc.windowCloseConfirmed).toHaveBeenCalledTimes(1);
  stop();
});

test("a close request after Discard and quit does not ask again", async () => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [withTables()], activeWorkspaceId: "w1" });
  pendingEdits();
  let finishSave!: () => void;
  vi.mocked(ipc.sessionSave).mockReturnValue(new Promise((r) => (finishSave = () => r(undefined))));
  await flushRequested();
  useWindowClose.getState().discard();
  await vi.advanceTimersByTimeAsync(0);
  // The user closes again while the write runs: no second question.
  await flushRequested();
  expect(useWindowClose.getState().request).toBeNull();
  expect(ipc.windowCloseHold).toHaveBeenCalledTimes(1);
  finishSave();
  await vi.advanceTimersByTimeAsync(0);
  expect(ipc.windowCloseConfirmed).toHaveBeenCalledTimes(2);
  stop();
});

// ---- Task 6 of the windowing plan: the window's own question ----

const idle = () => vi.advanceTimersByTimeAsync(0);
const asked = () => useWindowClose.getState().request;
const hasLifecycle = (calls: string[]) => calls.filter((c) => c === "cancel" || c === "close");

/** One open workspace (the window's own); the rest of the setup is the test's. */
const open = async (w: Workspace = withTables()) => {
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [w], activeWorkspaceId: "w1" });
  return stop;
};

test("hold_comes_first: the close is held before any save or other asynchronous work", async () => {
  const stop = await open();
  pendingEdits();
  requestFlush({ quitting: false });
  // Same tick as the event: the hold is already on its way, nothing was written yet.
  expect(ipc.windowCloseHold).toHaveBeenCalledTimes(1);
  expect(ipc.sessionSave).not.toHaveBeenCalled();
  await idle();
  expect(calls).toEqual(["hold"]);
  stop();
});

test("answers_exactly_once: Cancel sends one cancel and never a confirm; Discard one confirm and never a cancel", async () => {
  const stop = await open();
  pendingEdits();
  await flushRequested();
  useWindowClose.getState().cancel();
  await idle();
  // A late second answer finds no question and does nothing.
  useWindowClose.getState().cancel();
  useWindowClose.getState().discard();
  await idle();
  expect(hasLifecycle(calls)).toEqual(["cancel"]);
  await flushRequested();
  useWindowClose.getState().discard();
  await idle();
  expect(hasLifecycle(calls)).toEqual(["cancel", "close"]);
  stop();
});

test("a second close request while the question is open neither opens a second one nor confirms", async () => {
  const stop = await open();
  pendingEdits();
  await flushRequested();
  const first = asked();
  await flushRequested();
  await flushRequested();
  expect(asked()).toBe(first);
  expect(ipc.windowCloseConfirmed).not.toHaveBeenCalled();
  expect(ipc.windowCloseCancelled).not.toHaveBeenCalled();
  useWindowClose.getState().cancel();
  await idle();
  expect(hasLifecycle(calls)).toEqual(["cancel"]);
  stop();
});

test("quitting: the question carries it, and the answers go the same way", async () => {
  const stop = await open();
  pendingEdits();
  requestFlush({ quitting: true });
  await idle();
  expect(asked()).toMatchObject({ ...ASKED, quitting: true });
  useWindowClose.getState().discard();
  await idle();
  expect(hasLifecycle(calls)).toEqual(["close"]);
  stop();
});

test("a log out of the system: the question carries it (#585), a plain quit does not", async () => {
  const stop = await open();
  pendingEdits();
  requestFlush({ quitting: true, systemRequest: true });
  await idle();
  expect(asked()).toMatchObject({ ...ASKED, quitting: true, systemRequest: true });
  useWindowClose.getState().cancel();
  await idle();
  requestFlush({ quitting: true, systemRequest: false });
  await idle();
  expect(asked()).toMatchObject({ quitting: true, systemRequest: false });
  useWindowClose.getState().discard();
  await idle();
  expect(hasLifecycle(calls)).toEqual(["cancel", "close"]);
  stop();
});

test("names the tables with pending changes, in both panes of a split", async () => {
  const w: Workspace = {
    ...withTables(),
    tabs: [
      ...withTables().tabs.slice(0, 2),
      { id: "t3", kind: "table", object: { schema: "public", name: "items" }, title: "items", preview: false, pane: 1 },
    ],
    split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "t3" },
  };
  const stop = await open(w);
  pendingEdits();
  await flushRequested();
  expect(asked()).toMatchObject({ count: 3, tabs: 2, tables: ["public.orders", "public.items"] });
  useWindowClose.getState().cancel();
  await idle();
  stop();
});

test("a structure draft alone asks (it counts like row changes)", async () => {
  const stop = await open();
  expect(usePendingChanges.getState().editStructure("t2", orders, [], (d) => toggleDropColumn(d, "id"))).toBe(true);
  await flushRequested();
  expect(asked()).toMatchObject({ count: 1, tabs: 1, tables: ["public.orders"] });
  useWindowClose.getState().cancel();
  await idle();
  stop();
});

test("a commit running with nothing left to count still asks, as unsure (never cancelled silently)", async () => {
  const stop = await open();
  usePendingChanges.setState((s) => ({ committing: { ...s.committing, t2: true } }));
  await flushRequested();
  expect(asked()).toMatchObject({ count: 0, tabs: 0, unsure: true });
  expect(calls).toEqual(["hold"]);
  useWindowClose.getState().cancel();
  await idle();
  stop();
});

test("a running console batch asks and is counted like a running query; an ended one does not", async () => {
  const w = workspace();
  const stop = await open({ ...w, tabs: [...w.tabs, { id: "q2", kind: "query", title: "Query 2", sql: "", sqlSessionId: null }] });
  useConsoleRuns.setState({ tabs: { q2: { ...EMPTY_CONSOLE_RUN, running: true } } });
  await flushRequested();
  expect(asked()).toMatchObject({ queries: 1, count: 0 });
  useWindowClose.getState().cancel();
  await idle();
  useConsoleRuns.setState({ tabs: { q2: { ...EMPTY_CONSOLE_RUN, running: false } } });
  calls.length = 0;
  await flushRequested();
  expect(calls).toEqual(["save", "close"]);
  useConsoleRuns.setState({ tabs: {} });
  stop();
});

test("a running query asks and is counted; a finished one does not", async () => {
  const w = workspace();
  const stop = await open({ ...w, tabs: [...w.tabs, { id: "q2", kind: "query", title: "Query 2", sql: "", sqlSessionId: null }] });
  useQueryRuns.getState().start("t1", ["select pg_sleep(60)"]);
  useQueryRuns.getState().start("q2", ["select 2"]);
  useQueryRuns.setState((s) => ({ runs: { ...s.runs, q2: { ...s.runs.q2, running: false } } }));
  await flushRequested();
  expect(asked()).toMatchObject({ queries: 1, count: 0 });
  useWindowClose.getState().cancel();
  await idle();
  useQueryRuns.setState({ runs: {} });
  calls.length = 0;
  await flushRequested();
  expect(calls).toEqual(["save", "close"]);
  stop();
});

test("an import or export in flight asks; a finished one does not", async () => {
  const stop = await open();
  const base = {
    kind: "export" as const,
    title: "Export",
    fileName: "a.csv",
    path: "/tmp/a.csv",
    rows: 0,
    bytes: 0,
    totalBytes: null,
    line: null,
    error: null,
    notes: [],
    step: null,
    log: [],
    startedAt: 0,
    endedAt: null,
    cancelling: false,
    cancelError: null,
  };
  useTransfers.setState({
    transfers: [
      { ...base, jobId: "j1", workspaceId: "w1", status: "running" },
      { ...base, jobId: "j2", workspaceId: "w1", status: "finished" },
    ],
  });
  await flushRequested();
  expect(asked()).toMatchObject({ transfers: 1, count: 0 });
  useWindowClose.getState().cancel();
  await idle();
  stop();
});

test("a failed session write is told, and the user can still choose: Cancel keeps the window", async () => {
  const stop = await open();
  pendingEdits();
  vi.mocked(ipc.sessionSave).mockRejectedValue(new Error("disk full"));
  await flushRequested();
  useWindowClose.getState().discard();
  await idle();
  // The write failed: a second question says so, and nothing was confirmed yet.
  expect(asked()).toMatchObject({ saveFailed: true, count: 3 });
  expect(ipc.windowCloseConfirmed).not.toHaveBeenCalled();
  useWindowClose.getState().cancel();
  await idle();
  expect(hasLifecycle(calls)).toEqual(["cancel"]);
  // The window stayed: the next close asks again.
  await flushRequested();
  expect(asked()).toMatchObject({ saveFailed: false });
  useWindowClose.getState().cancel();
  await idle();
  stop();
});

test("a failed session write is told, and closing anyway confirms once", async () => {
  const stop = await open();
  pendingEdits();
  vi.mocked(ipc.sessionSave).mockRejectedValue(new Error("disk full"));
  await flushRequested();
  useWindowClose.getState().discard();
  await idle();
  useWindowClose.getState().discard();
  await idle();
  expect(hasLifecycle(calls)).toEqual(["close"]);
  stop();
});

test("what is pending cannot be read: the close is still held and asked, saying so", async () => {
  const stop = await open();
  const real = usePendingChanges.getState().count;
  usePendingChanges.setState({
    count: () => {
      throw new Error("boom");
    },
  });
  await flushRequested();
  expect(calls).toEqual(["hold"]);
  expect(asked()).toMatchObject({ unchecked: true, unsure: true });
  usePendingChanges.setState({ count: real });
  useWindowClose.getState().cancel();
  await idle();
  expect(hasLifecycle(calls)).toEqual(["cancel"]);
  stop();
});

test("a tab of an unknown kind (board, diagram, keys) is ignored, not read as a table", async () => {
  const w = workspace();
  const stop = await open({
    ...w,
    tabs: [...w.tabs, { id: "b1", kind: "board", title: "Board" } as unknown as Workspace["tabs"][number]],
  });
  await flushRequested();
  expect(calls).toEqual(["save", "close"]);
  stop();
});

test("a close request while the 'session could not be saved' question is open does not confirm", async () => {
  const stop = await open();
  pendingEdits();
  vi.mocked(ipc.sessionSave).mockRejectedValue(new Error("disk full"));
  await flushRequested();
  useWindowClose.getState().discard();
  await idle();
  const second = asked();
  expect(second).toMatchObject({ saveFailed: true });
  await flushRequested();
  expect(asked()).toBe(second);
  expect(hasLifecycle(calls)).toEqual([]);
  useWindowClose.getState().cancel();
  await idle();
  expect(hasLifecycle(calls)).toEqual(["cancel"]);
  stop();
});

test("Discard, then the confirm is lost and the window survives: the next close asks again", async () => {
  const stop = await open();
  pendingEdits();
  vi.mocked(ipc.windowCloseConfirmed).mockRejectedValue(new Error("gone"));
  await flushRequested();
  useWindowClose.getState().discard();
  await idle();
  expect(asked()).toBeNull();
  usePendingChanges.getState().addInsert("t3", { schema: "public", name: "items" });
  await flushRequested();
  expect(asked()).not.toBeNull();
  useWindowClose.getState().cancel();
  await idle();
  stop();
});

test("a quit request while the close question is open turns it into the quit question", async () => {
  const stop = await open();
  pendingEdits();
  await flushRequested();
  expect(asked()?.quitting).toBe(false);
  requestFlush({ quitting: true });
  await idle();
  expect(asked()?.quitting).toBe(true);
  expect(asked()?.systemRequest).toBe(false);
  // Then a log out of the system: the question says it stopped it.
  requestFlush({ quitting: true, systemRequest: true });
  await idle();
  expect(asked()).toMatchObject({ quitting: true, systemRequest: true });
  expect(ipc.windowCloseConfirmed).not.toHaveBeenCalled();
  useWindowClose.getState().cancel();
  await idle();
  stop();
});
