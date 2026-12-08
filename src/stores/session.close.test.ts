import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import { registerPendingFlush } from "../lib/pendingFlush";
import type { ConnectionConfig } from "../lib/types";
import { onFlushRequested } from "../lib/windowClose";
import { useConnections } from "./connections";
import { usePendingChanges } from "./pendingChanges";
import { answerQuit, restoreSession, startSessionAutosave, useQuitRequest } from "./session";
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

let requestFlush: (request: { quitting: boolean }) => void;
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
  useQuitRequest.setState({ request: null });
  vi.mocked(onFlushRequested).mockImplementation(async (h) => {
    requestFlush = h;
    return () => {};
  });
});
afterEach(() => {
  vi.useRealTimers();
});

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
  expect(useQuitRequest.getState().request).toEqual({ count: 3, tabs: 2, unsure: false });
  // The backend's fallback is held: nothing closes while the question shows.
  await vi.advanceTimersByTimeAsync(500);
  expect(ipc.windowCloseConfirmed).not.toHaveBeenCalled();
  answerQuit(false);
  await vi.advanceTimersByTimeAsync(0);
  expect(calls).toEqual(["hold", "cancel"]);
  expect(useQuitRequest.getState().request).toBeNull();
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
  answerQuit(true);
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
  const first = useQuitRequest.getState().request;
  await flushRequested();
  expect(calls).toEqual(["hold", "hold"]);
  expect(useQuitRequest.getState().request).toBe(first);
  answerQuit(true);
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
  expect(useQuitRequest.getState().request).toBeNull();
  stop();
});

test("a close the backend no longer holds (its fallback fired) is not asked about nor confirmed", async () => {
  vi.mocked(ipc.windowCloseHold).mockResolvedValue(false);
  const stop = startSessionAutosave();
  await restoreSession();
  useWorkspaces.setState({ workspaces: [withTables()], activeWorkspaceId: "w1" });
  pendingEdits();
  await flushRequested();
  expect(useQuitRequest.getState().request).toBeNull();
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
  expect(useQuitRequest.getState().request).toEqual({ count: 3, tabs: 2, unsure: true });
  answerQuit(false);
  await vi.advanceTimersByTimeAsync(0);
  usePendingChanges.setState((s) => ({
    committing: {},
    tabs: { ...s.tabs, t3: { ...s.tabs.t3, outcomeUnknown: true } },
  }));
  await flushRequested();
  expect(useQuitRequest.getState().request).toEqual({ count: 3, tabs: 2, unsure: true });
  answerQuit(false);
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
  answerQuit(true);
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
  answerQuit(true);
  await vi.advanceTimersByTimeAsync(0);
  // The user closes again while the write runs: no second question.
  await flushRequested();
  expect(useQuitRequest.getState().request).toBeNull();
  expect(ipc.windowCloseHold).toHaveBeenCalledTimes(1);
  finishSave();
  await vi.advanceTimersByTimeAsync(0);
  expect(ipc.windowCloseConfirmed).toHaveBeenCalledTimes(2);
  stop();
});
