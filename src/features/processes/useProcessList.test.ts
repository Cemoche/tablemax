import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { AppError, KillOutcome, ProcessInfo, ProcessList } from "../../lib/types";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import { forgetProcessListChoices, useProcessList } from "./useProcessList";

vi.mock("../../lib/ipc");

const workspace = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  status: "connected",
  database: null,
  schemas: [],
  currentSchema: null,
  tabs: [],
  activeTabId: null,
  mru: [],
  ...over,
});

const proc = (id: number): ProcessInfo => ({
  id,
  user: "app",
  host: null,
  database: "shop",
  application: null,
  state: "active",
  wait: null,
  seconds: id,
  transactionSeconds: null,
  query: "SELECT 1",
  idle: false,
  background: false,
});

const listOf = (...ids: number[]): ProcessList => ({ processes: ids.map(proc), truncated: false });

/** A promise settled by hand: a read (or an open) that is still in flight. */
function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** Lets settled promises reach the hook. */
const flush = () => act(async () => {});
const advance = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));
const lost: AppError = { kind: "connectionLost", message: "server closed the connection" };

beforeEach(() => {
  vi.resetAllMocks();
  vi.useFakeTimers();
  forgetProcessListChoices();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  let n = 0;
  vi.mocked(ipc.sqlSessionOpen).mockImplementation(async () => `s${++n}`);
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  vi.mocked(ipc.sqlCancel).mockResolvedValue(undefined);
  vi.mocked(ipc.processesList).mockResolvedValue(listOf(1, 2));
});

afterEach(() => {
  vi.useRealTimers();
});

test("opens_a_session_and_lists", async () => {
  const { result } = renderHook(() => useProcessList("w1"));
  expect(result.current.loading).toBe(true);
  expect(result.current.list).toBeNull();
  await flush();
  // A session of its own on the workspace's default database: never the browse connection.
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  expect(ipc.sqlSessionOpen).toHaveBeenCalledWith("w1");
  expect(ipc.processesList).toHaveBeenCalledWith("s1");
  expect(result.current).toMatchObject({ loading: false, error: null, sessionId: "s1", autoRefresh: 0 });
  expect(result.current.list).toEqual(listOf(1, 2));
  expect(result.current.updatedAt).toBe(Date.now());

  // Off by default: nothing more is read, however long the dialog stays open.
  await advance(60_000);
  expect(ipc.processesList).toHaveBeenCalledTimes(1);

  // Refresh reads again on the same session.
  vi.mocked(ipc.processesList).mockResolvedValue(listOf(3));
  await act(() => result.current.refresh());
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  expect(ipc.processesList).toHaveBeenCalledTimes(2);
  expect(result.current.list).toEqual(listOf(3));
});

test("auto_refresh_never_overlaps", async () => {
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  expect(ipc.processesList).toHaveBeenCalledTimes(1);

  act(() => result.current.setAutoRefresh(2));
  await advance(1999);
  expect(ipc.processesList).toHaveBeenCalledTimes(1);

  // A slow read: 30 s pass, no second read starts while it is in flight.
  const slow = deferred<ProcessList>();
  vi.mocked(ipc.processesList).mockReturnValue(slow.promise);
  await advance(1);
  expect(ipc.processesList).toHaveBeenCalledTimes(2);
  expect(result.current.loading).toBe(true);
  await advance(30_000);
  expect(ipc.processesList).toHaveBeenCalledTimes(2);

  // Nor does Refresh start one: it joins the read in flight.
  let joined!: Promise<void>;
  act(() => {
    joined = result.current.refresh();
  });
  expect(ipc.processesList).toHaveBeenCalledTimes(2);

  // The next round is counted from the end of the slow read, not queued behind it.
  vi.mocked(ipc.processesList).mockResolvedValue(listOf(7));
  await act(async () => {
    slow.resolve(listOf(5));
    await joined;
  });
  expect(result.current.list).toEqual(listOf(5));
  expect(ipc.processesList).toHaveBeenCalledTimes(2);
  await advance(1999);
  expect(ipc.processesList).toHaveBeenCalledTimes(2);
  await advance(1);
  expect(ipc.processesList).toHaveBeenCalledTimes(3);
  expect(result.current.list).toEqual(listOf(7));

  // Quick reads (answered before the hook even drew "loading") keep the rhythm too.
  await advance(2000);
  await advance(2000);
  expect(ipc.processesList).toHaveBeenCalledTimes(5);

  // Off stops it.
  act(() => result.current.setAutoRefresh(0));
  await advance(60_000);
  expect(ipc.processesList).toHaveBeenCalledTimes(5);
});

test("auto refresh waits after an error until a refresh succeeds", async () => {
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  act(() => result.current.setAutoRefresh(2));
  vi.mocked(ipc.processesList).mockRejectedValue({ kind: "query", message: "permission denied" });
  await advance(2000);
  expect(ipc.processesList).toHaveBeenCalledTimes(2);
  expect(result.current.error).toEqual({ kind: "query", message: "permission denied" });
  // The list read before stays; the failing read is not repeated every two seconds.
  expect(result.current.list).toEqual(listOf(1, 2));
  await advance(60_000);
  expect(ipc.processesList).toHaveBeenCalledTimes(2);

  vi.mocked(ipc.processesList).mockResolvedValue(listOf(4));
  await act(() => result.current.refresh());
  expect(result.current.error).toBeNull();
  await advance(2000);
  expect(ipc.processesList).toHaveBeenCalledTimes(4);
});

test("connection_lost_reopens_once", async () => {
  vi.mocked(ipc.processesList).mockRejectedValueOnce(lost);
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  // The lost session is closed, a new one opened, and the read tried again on it.
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(2);
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(vi.mocked(ipc.processesList).mock.calls).toEqual([["s1"], ["s2"]]);
  expect(result.current).toMatchObject({ error: null, sessionId: "s2", loading: false });
  expect(result.current.list).toEqual(listOf(1, 2));

  // Lost again on the new session: once only, then the error is shown (no reconnect loop).
  vi.mocked(ipc.processesList).mockRejectedValue(lost);
  await act(() => result.current.refresh());
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(3);
  expect(ipc.processesList).toHaveBeenCalledTimes(4);
  expect(result.current.error).toEqual(lost);
  expect(result.current.loading).toBe(false);
});

test("closing_cancels_and_closes_the_session", async () => {
  const { result, unmount } = renderHook(() => useProcessList("w1"));
  await flush();
  const slow = deferred<ProcessList>();
  vi.mocked(ipc.processesList).mockReturnValue(slow.promise);
  act(() => void result.current.refresh());
  expect(result.current.loading).toBe(true);

  const order: string[] = [];
  vi.mocked(ipc.sqlCancel).mockImplementation(async () => void order.push("cancel"));
  vi.mocked(ipc.sqlSessionClose).mockImplementation(async () => void order.push("close"));
  unmount();
  await flush();
  // The read in flight is cancelled first, then the session is closed.
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(order).toEqual(["cancel", "close"]);

  // Its late answer starts nothing more.
  await act(async () => slow.reject({ kind: "cancelled", message: "cancelled" }));
  await advance(60_000);
  expect(ipc.processesList).toHaveBeenCalledTimes(2);
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
});

test("closing an idle list closes the session without a cancel, and stops the auto refresh", async () => {
  const { result, unmount } = renderHook(() => useProcessList("w1"));
  await flush();
  act(() => result.current.setAutoRefresh(2));
  unmount();
  await flush();
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).toHaveBeenCalledTimes(1);
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  await advance(60_000);
  expect(ipc.processesList).toHaveBeenCalledTimes(1);
});

test("a session still opening when the list closes is closed as soon as it exists", async () => {
  const opening = deferred<string>();
  vi.mocked(ipc.sqlSessionOpen).mockReturnValue(opening.promise);
  const { unmount } = renderHook(() => useProcessList("w1"));
  unmount();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
  await act(async () => opening.resolve("s9"));
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s9");
  expect(ipc.processesList).not.toHaveBeenCalled();
});

test("a disconnected workspace stops the reads and closes the session; reconnecting reads again", async () => {
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  act(() => result.current.setAutoRefresh(2));

  act(() => useWorkspaces.setState({ workspaces: [workspace({ status: "disconnected" })] }));
  await flush();
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(result.current).toMatchObject({ loading: false, sessionId: null });
  expect(result.current.error).toEqual({ kind: "connection", message: strings.processes.disconnected });
  expect(result.current.list).toEqual(listOf(1, 2));
  await advance(60_000);
  await act(() => result.current.refresh());
  expect(ipc.processesList).toHaveBeenCalledTimes(1);
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);

  act(() => useWorkspaces.setState({ workspaces: [workspace()] }));
  await flush();
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(2);
  expect(result.current).toMatchObject({ error: null, sessionId: "s2" });
  // The chosen interval is back with the connection.
  await advance(2000);
  expect(ipc.processesList).toHaveBeenCalledTimes(3);
});

test("a failed open is shown and the next refresh tries again", async () => {
  vi.mocked(ipc.sqlSessionOpen).mockRejectedValueOnce({ kind: "connection", message: "too many connections" });
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  expect(result.current).toMatchObject({ loading: false, sessionId: null, list: null });
  expect(result.current.error).toEqual({ kind: "connection", message: "too many connections" });
  expect(ipc.processesList).not.toHaveBeenCalled();
  await act(() => result.current.refresh());
  expect(result.current).toMatchObject({ error: null, sessionId: "s1" });
});

test("the auto refresh choice is kept per workspace until the app quits", async () => {
  useWorkspaces.setState({ workspaces: [workspace(), workspace({ id: "w2", envTag: "prod" })] });
  const first = renderHook(() => useProcessList("w1"));
  await flush();
  act(() => first.result.current.setAutoRefresh(5));
  first.unmount();
  await flush();

  const again = renderHook(() => useProcessList("w1"));
  expect(again.result.current.autoRefresh).toBe(5);
  again.unmount();
  // Another connection (a prod one) does not inherit it.
  const other = renderHook(() => useProcessList("w2"));
  expect(other.result.current.autoRefresh).toBe(0);
  other.unmount();
  await flush();
});

const killed = (...ids: number[]): KillOutcome[] =>
  ids.map((id) => ({ id, sql: `SELECT pg_cancel_backend(${id})`, error: null }));

test("kill sends the ids confirmed, on the list's session, then reads the list once", async () => {
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  vi.mocked(ipc.processesKillSql).mockResolvedValue(["SELECT pg_cancel_backend(2)"]);
  expect(await result.current.killSql([2], "query")).toEqual(["SELECT pg_cancel_backend(2)"]);
  expect(ipc.processesKillSql).toHaveBeenCalledWith("s1", [2], "query");
  expect(ipc.processesKill).not.toHaveBeenCalled();

  vi.mocked(ipc.processesKill).mockResolvedValue(killed(2));
  vi.mocked(ipc.processesList).mockResolvedValue(listOf(1));
  let outcomes!: KillOutcome[];
  await act(async () => {
    outcomes = await result.current.kill([2], "query");
  });
  expect(outcomes).toEqual(killed(2));
  // Confirmed by the caller's dialog: the backend's safe mode guard gets `confirmed`.
  expect(ipc.processesKill).toHaveBeenCalledTimes(1);
  expect(ipc.processesKill).toHaveBeenCalledWith("s1", [2], "query", true);
  expect(ipc.processesList).toHaveBeenCalledTimes(2);
  expect(result.current.list).toEqual(listOf(1));
  await advance(60_000);
  expect(ipc.processesList).toHaveBeenCalledTimes(2);
});

test("kill waits for the read in flight and no automatic read starts under it", async () => {
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  act(() => result.current.setAutoRefresh(2));
  const slow = deferred<ProcessList>();
  vi.mocked(ipc.processesList).mockReturnValue(slow.promise);
  await advance(2000);
  expect(ipc.processesList).toHaveBeenCalledTimes(2);

  // The session runs one call at a time: the kill is not sent under the read.
  const sending = deferred<KillOutcome[]>();
  vi.mocked(ipc.processesKill).mockReturnValue(sending.promise);
  let done: KillOutcome[] | null = null;
  act(() => {
    void result.current.kill([1], "connection").then((o) => {
      done = o;
    });
  });
  await flush();
  expect(ipc.processesKill).not.toHaveBeenCalled();
  // A second kill while one waits or runs is refused, not queued.
  await expect(result.current.kill([2], "connection")).rejects.toMatchObject({ kind: "invalid" });

  vi.mocked(ipc.processesList).mockResolvedValue(listOf(2));
  await act(async () => slow.resolve(listOf(1, 2)));
  expect(ipc.processesKill).toHaveBeenCalledTimes(1);
  expect(ipc.processesKill).toHaveBeenCalledWith("s1", [1], "connection", true);

  // While the kill runs, neither the timer nor Refresh reads.
  await advance(30_000);
  await act(() => void result.current.refresh());
  expect(ipc.processesList).toHaveBeenCalledTimes(2);

  await act(async () => sending.resolve(killed(1)));
  expect(done).toEqual(killed(1));
  // One read after the kill, then the automatic ones again, from its end.
  expect(ipc.processesList).toHaveBeenCalledTimes(3);
  expect(result.current.list).toEqual(listOf(2));
  await advance(1999);
  expect(ipc.processesList).toHaveBeenCalledTimes(3);
  await advance(1);
  expect(ipc.processesList).toHaveBeenCalledTimes(4);
});

test("a kill request that fails is rejected with its error, and the list is still read once", async () => {
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  vi.mocked(ipc.processesKill).mockRejectedValue(lost);
  let error: unknown;
  await act(async () => {
    error = await result.current.kill([1], "query").catch((e) => e);
  });
  expect(error).toEqual(lost);
  expect(ipc.processesKill).toHaveBeenCalledTimes(1);
  expect(ipc.processesList).toHaveBeenCalledTimes(2);
});

test("without a session nothing is previewed nor sent; closing during a kill cancels it", async () => {
  vi.mocked(ipc.sqlSessionOpen).mockRejectedValue({ kind: "connection", message: "refused" });
  const off = renderHook(() => useProcessList("w1"));
  await flush();
  await expect(off.result.current.killSql([1], "query")).rejects.toMatchObject({ kind: "connection" });
  await expect(off.result.current.kill([1], "query")).rejects.toMatchObject({ kind: "connection" });
  expect(ipc.processesKillSql).not.toHaveBeenCalled();
  expect(ipc.processesKill).not.toHaveBeenCalled();
  off.unmount();

  vi.mocked(ipc.sqlSessionOpen).mockResolvedValue("s9");
  const on = renderHook(() => useProcessList("w1"));
  await flush();
  vi.mocked(ipc.processesKill).mockReturnValue(deferred<KillOutcome[]>().promise);
  act(() => void on.result.current.kill([1], "query").catch(() => {}));
  await flush();
  expect(ipc.processesKill).toHaveBeenCalledTimes(1);
  on.unmount();
  await flush();
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s9");
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s9");
});
