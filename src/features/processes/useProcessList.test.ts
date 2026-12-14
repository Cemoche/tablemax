import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { AppError, KillAction, KillOutcome, KillTarget, ProcessInfo, ProcessList } from "../../lib/types";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import type { KillRequest } from "./processKill";
import { type KillAnswer, forgetProcessListChoices, useProcessList } from "./useProcessList";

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
  started: 1_765_200_000_000_000 + id,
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
  running: true,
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
  ids.map((id) => ({ id, sql: `SELECT pg_cancel_backend(${id})`, kind: "killed", error: null }));

/** A confirmed request for `ids`, frozen on session `sessionId` from the rows of `proc`. */
const request = (ids: number[], action: KillAction = "query", sessionId = "s1"): KillRequest => ({
  action,
  targets: ids.map(proc),
  statements: ids.map((id) => ({ id, sql: `SELECT pg_cancel_backend(${id})`, background: false })),
  sessionId,
  dialect: "postgres",
});
/** The targets the backend is sent for `ids`: each with the start the list showed. */
const tg = (...ids: number[]): KillTarget[] => ids.map((id) => ({ id, started: 1_765_200_000_000_000 + id }));
/** The arguments of a confirmed kill of `ids` (`request`'s statements). */
const killCall = (action: KillAction, ...ids: number[]) =>
  ["s1", tg(...ids), action, true, ids.map((id) => `SELECT pg_cancel_backend(${id})`)] as const;

/** The IPC calls that reached the server, in order. */
const calls = () =>
  [
    ...vi.mocked(ipc.processesList).mock.invocationCallOrder.map((n) => [n, "list"] as const),
    ...vi.mocked(ipc.processesKill).mock.invocationCallOrder.map((n) => [n, "kill"] as const),
  ]
    .sort((a, b) => a[0] - b[0])
    .map(([, name]) => name);

test("kill reads the list once to check its targets, sends the ids confirmed, then reads once more", async () => {
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  const preview = [{ id: 2, sql: "SELECT pg_cancel_backend(2)", background: false }];
  vi.mocked(ipc.processesKillSql).mockResolvedValue(preview);
  // The preview names the session that gave it: the one the targets are frozen on.
  expect(await result.current.killSql(tg(2), "query")).toEqual({ sessionId: "s1", statements: preview });
  expect(ipc.processesKillSql).toHaveBeenCalledWith("s1", tg(2), "query");
  expect(ipc.processesKill).not.toHaveBeenCalled();

  // Auto refresh is off: the list on screen is as old as the dialog. Minutes later…
  await advance(600_000);
  expect(ipc.processesList).toHaveBeenCalledTimes(1);
  vi.mocked(ipc.processesKill).mockResolvedValue(killed(2));
  let answer!: KillAnswer;
  await act(async () => {
    answer = await result.current.kill(request([2]));
  });
  expect(answer).toEqual({ held: new Map(), outcomes: killed(2) });
  // Confirmed by the caller's dialog: the backend's safe mode guard gets `confirmed`.
  expect(ipc.processesKill).toHaveBeenCalledTimes(1);
  expect(ipc.processesKill).toHaveBeenCalledWith(...killCall("query", 2));
  // …the targets were read again right before the kill, on the same session, and once after.
  expect(calls()).toEqual(["list", "list", "kill", "list"]);
  expect(vi.mocked(ipc.processesList).mock.calls.every(([id]) => id === "s1")).toBe(true);
  await advance(60_000);
  expect(ipc.processesList).toHaveBeenCalledTimes(3);
});

test("a target that is not the session confirmed any more is held back by the check; the others are sent", async () => {
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  // Read before the kill: 1 ended and its id went to a session of the same account over the
  // same local socket (no client address), on another database with another application;
  // 3 is gone; 2 is still the session confirmed.
  vi.mocked(ipc.processesList).mockResolvedValue({
    processes: [{ ...proc(1), database: "billing", application: "payroll-batch" }, proc(2)],
    truncated: false,
  });
  vi.mocked(ipc.processesKill).mockResolvedValue([
    { id: 2, sql: "SELECT pg_terminate_backend(2)", kind: "killed", error: null },
  ]);
  let answer!: KillAnswer;
  await act(async () => {
    answer = await result.current.kill(request([1, 2, 3], "connection"));
  });
  expect(ipc.processesKill).toHaveBeenCalledTimes(1);
  expect(ipc.processesKill).toHaveBeenCalledWith(...killCall("connection", 2));
  expect(answer.held).toEqual(
    new Map([
      [1, strings.processes.kill.otherSession],
      [3, strings.processes.kill.gone],
    ]),
  );
  // The list read for the check is the one shown.
  expect(result.current.list?.processes.map((p) => p.id)).toEqual([1, 2]);
});

test("Kill Query on a session gone idle sends nothing and reads nothing more; the auto refresh goes on", async () => {
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  act(() => result.current.setAutoRefresh(2));
  vi.mocked(ipc.processesList).mockResolvedValue({
    processes: [{ ...proc(1), idle: true, running: false, state: "idle" }],
    truncated: false,
  });
  let answer!: KillAnswer;
  await act(async () => {
    answer = await result.current.kill(request([1], "query"));
  });
  expect(answer).toEqual({ held: new Map([[1, strings.processes.kill.idleNow]]), outcomes: [] });
  expect(ipc.processesKill).not.toHaveBeenCalled();
  expect(calls()).toEqual(["list", "list"]);
  await advance(2000);
  expect(calls()).toEqual(["list", "list", "list"]);
});

test("after a reconnect the frozen ids are not sent to the new session", async () => {
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  const frozen = request([1, 2], "connection", "s1");
  // The list's session is lost and reopened (perhaps on a restarted server) before the confirm.
  vi.mocked(ipc.processesList).mockRejectedValueOnce(lost);
  await act(() => result.current.refresh());
  expect(result.current.sessionId).toBe("s2");
  expect(ipc.processesList).toHaveBeenCalledTimes(3);

  let answer!: KillAnswer;
  await act(async () => {
    answer = await result.current.kill(frozen);
  });
  const why = strings.processes.kill.reconnected;
  expect(answer).toEqual({
    held: new Map([
      [1, why],
      [2, why],
    ]),
    outcomes: [],
  });
  expect(ipc.processesKill).not.toHaveBeenCalled();
  expect(ipc.processesList).toHaveBeenCalledTimes(3);
});

test("a check that cannot read the list sends nothing, and does not move the kill to a reopened session", async () => {
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  // The session is dead: the check fails on it, and so does the read that follows.
  vi.mocked(ipc.processesList).mockRejectedValueOnce(lost).mockRejectedValueOnce(lost);
  let error: unknown;
  await act(async () => {
    error = await result.current.kill(request([1])).catch((e) => e);
  });
  expect(error).toEqual({
    kind: "connectionLost",
    message: strings.processes.kill.checkFailed(lost.message),
    sent: false,
  });
  expect(ipc.processesKill).not.toHaveBeenCalled();
  // The list itself recovers as usual (a new session), for the next attempt.
  await flush();
  expect(calls()).toEqual(["list", "list", "list", "list"]);
  expect(vi.mocked(ipc.processesList).mock.calls.map(([id]) => id)).toEqual(["s1", "s1", "s1", "s2"]);
  expect(result.current.sessionId).toBe("s2");
  expect(result.current.list).toEqual(listOf(1, 2));
});

test("kill waits for the read in flight and no automatic read starts under it", async () => {
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  act(() => result.current.setAutoRefresh(2));
  const slow = deferred<ProcessList>();
  vi.mocked(ipc.processesList).mockReturnValue(slow.promise);
  await advance(2000);
  expect(ipc.processesList).toHaveBeenCalledTimes(2);

  // The session runs one call at a time: neither the check nor the kill start under the read.
  const sending = deferred<KillOutcome[]>();
  vi.mocked(ipc.processesKill).mockReturnValue(sending.promise);
  let done: KillAnswer | null = null;
  act(() => {
    void result.current.kill(request([1], "connection")).then((a) => {
      done = a;
    });
  });
  await flush();
  expect(ipc.processesList).toHaveBeenCalledTimes(2);
  expect(ipc.processesKill).not.toHaveBeenCalled();
  // A second kill while one waits or runs is refused, not queued.
  await expect(result.current.kill(request([2], "connection"))).rejects.toMatchObject({ kind: "invalid", sent: false });

  vi.mocked(ipc.processesList).mockResolvedValue(listOf(1, 2));
  await act(async () => slow.resolve(listOf(1, 2)));
  expect(ipc.processesKill).toHaveBeenCalledTimes(1);
  expect(ipc.processesKill).toHaveBeenCalledWith(...killCall("connection", 1));
  expect(calls()).toEqual(["list", "list", "list", "kill"]);

  // While the kill runs, neither the timer nor Refresh reads.
  await advance(30_000);
  await act(() => void result.current.refresh());
  expect(ipc.processesList).toHaveBeenCalledTimes(3);

  vi.mocked(ipc.processesList).mockResolvedValue(listOf(2));
  await act(async () => sending.resolve(killed(1)));
  expect(done).toEqual({ held: new Map(), outcomes: killed(1) });
  // One read after the kill, then the automatic ones again, from its end.
  expect(ipc.processesList).toHaveBeenCalledTimes(4);
  expect(result.current.list).toEqual(listOf(2));
  await advance(1999);
  expect(ipc.processesList).toHaveBeenCalledTimes(4);
  await advance(1);
  expect(ipc.processesList).toHaveBeenCalledTimes(5);
});

test("a kill request that fails says the statements may have been sent, and the list is still read once", async () => {
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  vi.mocked(ipc.processesKill).mockRejectedValue(lost);
  let error: unknown;
  await act(async () => {
    error = await result.current.kill(request([1])).catch((e) => e);
  });
  expect(error).toEqual({ ...lost, sent: true });
  expect(ipc.processesKill).toHaveBeenCalledTimes(1);
  expect(calls().slice(0, 4)).toEqual(["list", "list", "kill", "list"]);
});

test("without a session nothing is previewed nor sent", async () => {
  vi.mocked(ipc.sqlSessionOpen).mockRejectedValue({ kind: "connection", message: "refused" });
  const { result } = renderHook(() => useProcessList("w1"));
  await flush();
  await expect(result.current.killSql(tg(1), "query")).rejects.toMatchObject({ kind: "connection" });
  await expect(result.current.kill(request([1]))).rejects.toMatchObject({ kind: "connection", sent: false });
  expect(ipc.processesKillSql).not.toHaveBeenCalled();
  expect(ipc.processesKill).not.toHaveBeenCalled();
});

test("closing during a kill cancels nothing: the session is closed once the kill has answered", async () => {
  const { result, unmount } = renderHook(() => useProcessList("w1"));
  await flush();
  const sending = deferred<KillOutcome[]>();
  vi.mocked(ipc.processesKill).mockReturnValue(sending.promise);
  let answer: KillAnswer | null = null;
  act(() => {
    void result.current.kill(request([1, 2], "connection")).then((a) => {
      answer = a;
    });
  });
  await flush();
  expect(ipc.processesKill).toHaveBeenCalledTimes(1);

  // A cancel now could stop the batch between the two processes, with nobody told.
  unmount();
  await flush();
  await advance(60_000);
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();

  await act(async () => sending.resolve(killed(1, 2)));
  expect(answer).toEqual({ held: new Map(), outcomes: killed(1, 2) });
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).toHaveBeenCalledTimes(1);
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  // Closed: no read after it.
  expect(calls()).toEqual(["list", "list", "kill"]);
});

test("closing while a kill still waits or checks sends nothing: the read is cancelled as usual", async () => {
  const { result, unmount } = renderHook(() => useProcessList("w1"));
  await flush();
  // The check's read is in flight when the dialog closes.
  const check = deferred<ProcessList>();
  vi.mocked(ipc.processesList).mockReturnValue(check.promise);
  let error: unknown = null;
  act(() => {
    void result.current.kill(request([1], "connection")).catch((e) => {
      error = e;
    });
  });
  await flush();
  expect(ipc.processesList).toHaveBeenCalledTimes(2);
  unmount();
  await flush();
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  expect(ipc.sqlSessionClose).toHaveBeenCalledTimes(1);

  await act(async () => check.resolve(listOf(1, 2)));
  expect(error).toMatchObject({ kind: "connection", sent: false });
  expect(ipc.processesKill).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).toHaveBeenCalledTimes(1);
});
