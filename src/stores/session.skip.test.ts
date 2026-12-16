/**
 * #735: "Reload without session" must not let this window's writes replace the skipped
 * session. The backend's one stored session is modelled by `disk`, shared by every "window"
 * (a fresh copy of the modules, as each window has its own page).
 */
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { ConnectionConfig } from "../lib/types";

vi.mock("../lib/ipc");
vi.mock("../lib/windowClose");

const cfg = (id: string): ConnectionConfig => ({
  id,
  name: id,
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
});

/** The saved session: two query tabs holding the user's text. */
const SAVED = JSON.stringify({
  version: 1,
  activeWorkspaceIndex: 0,
  workspaces: [
    {
      connectionId: "c1",
      currentSchema: null,
      database: null,
      activeTabIndex: 0,
      tabs: [
        { kind: "query", title: "Query 1", sql: "select 'first draft'" },
        { kind: "query", title: "Query 2", sql: "select 'second draft'" },
      ],
    },
  ],
});

let disk: string | null;

/** One window: its own modules (stores, session), the shared backend `disk`. */
async function openWindow({ skip }: { skip: boolean }) {
  vi.resetModules();
  const ipc = await import("../lib/ipc");
  const windowClose = await import("../lib/windowClose");
  const { requestSessionSkip } = await import("../lib/skipSession");
  const session = await import("./session");
  const { useWorkspaces } = await import("./workspaces");
  const { useConnections } = await import("./connections");
  vi.mocked(ipc.sessionLoad).mockImplementation(async () => disk);
  vi.mocked(ipc.sessionSave).mockImplementation(async (json: string) => {
    disk = json;
  });
  vi.mocked(ipc.windowCloseHold).mockResolvedValue(true);
  vi.mocked(ipc.windowCloseConfirmed).mockResolvedValue(undefined);
  let flush: (r: { quitting: boolean; systemRequest: boolean }) => void = () => {};
  vi.mocked(windowClose.onFlushRequested).mockImplementation(async (h) => {
    flush = h;
    return () => {};
  });
  useConnections.setState({ items: [cfg("c1"), cfg("c2")] });
  if (skip) requestSessionSkip();
  const stop = session.startSessionAutosave();
  await session.restoreSession();
  /** Any change: a workspace of another connection, with a query tab. */
  const change = () =>
    useWorkspaces.getState().restoreWorkspaces(
      [
        {
          id: "w-new",
          connectionId: "c2",
          name: "c2",
          color: "swatch-2",
          envTag: "staging",
          dialect: "postgres",
          status: "disconnected",
          database: null,
          schemas: [],
          currentSchema: null,
          tabs: [{ id: "t-new", kind: "query", title: "Query 1", sql: "select 'new'", sqlSessionId: null }],
          activeTabId: "t-new",
          mru: ["t-new"],
        },
      ],
      "w-new",
    );
  const close = async () => {
    flush({ quitting: false, systemRequest: false });
    await vi.advanceTimersByTimeAsync(0);
  };
  const texts = () => useWorkspaces.getState().workspaces.flatMap((w) => w.tabs.map((t) => (t.kind === "query" ? t.sql : "")));
  return { session, ipc, stop, change, close, texts };
}

const keptOnDisk = () => {
  expect(disk).toContain("first draft");
  expect(disk).toContain("second draft");
};

beforeEach(() => {
  vi.useFakeTimers();
  sessionStorage.clear();
  disk = SAVED;
});
afterEach(() => {
  vi.useRealTimers();
});

test("skipped_session_survives_the_autosave_tick", async () => {
  const w = await openWindow({ skip: true });
  expect(w.texts()).toEqual([]);
  w.change();
  await vi.advanceTimersByTimeAsync(5000);
  keptOnDisk();
  w.stop();
});

test("skipped_session_survives_the_close_flush", async () => {
  const w = await openWindow({ skip: true });
  w.change();
  await w.close();
  expect(w.ipc.windowCloseConfirmed).toHaveBeenCalled();
  keptOnDisk();
  w.stop();
});

test("skipped_session_survives_the_unmount_and_beforeunload_writes", async () => {
  const w = await openWindow({ skip: true });
  w.change();
  window.dispatchEvent(new Event("beforeunload"));
  await vi.advanceTimersByTimeAsync(0);
  // A crash unmounts the tree (RootErrorBoundary): the stop writes what was planned.
  w.stop();
  await vi.advanceTimersByTimeAsync(5000);
  keptOnDisk();
});

test("skipped_session_survives_a_second_window_and_comes_back_at_the_next_start", async () => {
  const skipped = await openWindow({ skip: true });
  skipped.change();
  // A second window of the app starts normally: it gets the saved session.
  const second = await openWindow({ skip: false });
  expect(second.texts()).toEqual(["select 'first draft'", "select 'second draft'"]);
  second.stop();
  skipped.change();
  await skipped.close();
  skipped.stop();
  keptOnDisk();
  // The next normal start offers the two texts again.
  const next = await openWindow({ skip: false });
  expect(next.texts()).toEqual(["select 'first draft'", "select 'second draft'"]);
  expect(next.session.useSessionSkipped.getState().skipped).toBe(false);
  next.stop();
});

test("save_this_window_instead_lets_the_skipped_session_go_knowingly", async () => {
  const w = await openWindow({ skip: true });
  expect(w.session.useSessionSkipped.getState().skipped).toBe(true);
  w.change();
  w.session.saveThisWindowSession();
  expect(w.session.useSessionSkipped.getState().skipped).toBe(false);
  await vi.advanceTimersByTimeAsync(5000);
  expect(disk).toContain("select 'new'");
  expect(disk).not.toContain("first draft");
  w.stop();
});
