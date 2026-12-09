import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { AppError, Board, CellValue, SafeMode, StatementOutcome, Widget } from "../../lib/types";
import { useBoardRuns } from "../../stores/boardRuns";
import type { Workspace } from "../../stores/workspaces";
import { MAX_SAMPLES, MAX_SAMPLE_COLUMNS, MAX_WIDGETS, MAX_WIDGET_ROWS, WIDGET_TIMEOUT_SECS } from "./limits";
import { WIDGET_DEADLINE_MS, sampleOf, useBoardRunner } from "./useBoardRunner";

vi.mock("../../lib/ipc");

const SEC = 1000;
const HOUR = 3600 * SEC;
const TAB = "tab1";

const int = (v: number): CellValue => ({ t: "int", v });
/** A one-column result with one row per value. */
const rows = (...values: number[]): StatementOutcome => ({
  result: { columns: [{ name: "n", typeName: "int" }], rows: values.map((v) => [int(v)]), truncated: false },
  rowsAffected: null,
  elapsedMs: 1,
});
const widget = (id: string, sql: string, refreshSecs: number | null = null, over: Partial<Widget> = {}): Widget => ({
  id,
  title: id,
  kind: "value",
  sql,
  refreshSecs,
  layout: { x: 0, y: 0, w: 2, h: 2 },
  options: { labelColumn: null, valueColumns: [], xAxis: "column" },
  ...over,
});
const board = (id: string, widgets: Widget[]): Board => ({
  id,
  connectionId: "c1",
  name: id,
  version: 1,
  locked: false,
  widgets,
  updatedAt: 0,
});
const workspace = (over: Partial<Workspace> = {}): Workspace => ({
  id: "ws1",
  connectionId: "c1",
  name: "db",
  color: "blue",
  envTag: "prod",
  dialect: "postgres",
  status: "connected",
  database: "app",
  schemas: [],
  currentSchema: null,
  tabs: [],
  activeTabId: null,
  mru: [],
  ...over,
});
const lost: AppError = { kind: "connectionLost", message: "connection closed" };

interface Props {
  workspace: Workspace;
  board: Board | null;
  mode: SafeMode;
}
const props = (over: Partial<Props> & { board: Board | null }): Props => ({ workspace: workspace(), mode: "confirmWrites", ...over });
const mount = (over: Partial<Props> & { board: Board | null }, tabId = TAB) =>
  renderHook((p: Props) => useBoardRunner(p.workspace, tabId, p.board, p.mode), { initialProps: props(over) });

/** Lets the timers of the next `ms` fire and every promise settle. */
const advance = (ms: number) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
const settle = () => advance(0);

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** Sets `document.visibilityState` and fires `visibilitychange`, as a minimized window does. */
function setVisibility(state: "visible" | "hidden") {
  Object.defineProperty(document, "visibilityState", { configurable: true, get: () => state });
  document.dispatchEvent(new Event("visibilitychange"));
}

const queries = () => vi.mocked(ipc.boardQuery).mock.calls;
/** The texts sent, in order. */
const sent = () => queries().map((call) => call[1]);
const tabState = () => useBoardRuns.getState().tabs[TAB];

beforeEach(() => {
  vi.useFakeTimers();
  vi.resetAllMocks();
  useBoardRuns.setState({ tabs: {} });
  vi.mocked(ipc.boardSessionOpen).mockResolvedValue("s1");
  vi.mocked(ipc.boardQuery).mockResolvedValue(rows(1));
  vi.mocked(ipc.sqlCancel).mockResolvedValue();
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue();
});

afterEach(() => {
  setVisibility("visible");
  // Ends the engines of the test (their tabs are gone) before the timers are real again.
  useBoardRuns.setState({ tabs: {} });
  vi.useRealTimers();
});

test("nothing runs until the board is started, whatever the time shown", async () => {
  const b = board("b1", [widget("a", "select 1", 1), widget("b", "select 2")]);
  const { result } = mount({ board: b });
  await advance(HOUR);
  expect(ipc.boardSessionOpen).not.toHaveBeenCalled();
  expect(ipc.boardQuery).not.toHaveBeenCalled();
  expect(vi.getTimerCount()).toBe(0);
  expect(result.current).toMatchObject({ started: false, paused: false, blocked: null, pendingConfirm: [] });
  expect(result.current.runs).toMatchObject({ a: { status: "idle" }, b: { status: "idle" } });
  // A refresh asked before the start waits for it too.
  act(() => result.current.refreshAll());
  await advance(HOUR);
  expect(ipc.boardQuery).not.toHaveBeenCalled();
});

test("opens_one_session_and_runs_each_widget", async () => {
  const b = board("b1", [widget("a", "select 1"), widget("b", "select 2", 5), widget("c", "select 3", 1)]);
  const { result } = mount({ board: b });
  act(() => result.current.start());
  await settle();
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);
  expect(ipc.boardSessionOpen).toHaveBeenCalledWith("ws1");
  expect(queries()).toEqual([
    ["s1", "select 1", false],
    ["s1", "select 2", false],
    ["s1", "select 3", false],
  ]);
  expect(result.current.started).toBe(true);
  expect(result.current.runs.a).toMatchObject({ status: "ok", error: null, failures: 0, updatedAt: Date.now() });
  expect(result.current.runs.a.outcome).toEqual(rows(1));
  expect(tabState()).toMatchObject({ boardId: "b1", sessionId: "s1", sessionDatabase: "app" });

  // Then each at its own rate, on the same session; the Off one never again.
  await advance(5 * SEC);
  expect(sent().filter((sql) => sql === "select 1")).toHaveLength(1);
  expect(sent().filter((sql) => sql === "select 2")).toHaveLength(2);
  expect(sent().filter((sql) => sql === "select 3")).toHaveLength(6);
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);
});

test("a slow query never overlaps: one at a time on the board, rounds spaced from the end", async () => {
  let inFlight = 0;
  let most = 0;
  const starts: Array<[string, number]> = [];
  const t0 = Date.now();
  vi.mocked(ipc.boardQuery).mockImplementation((_session, sql) => {
    inFlight += 1;
    most = Math.max(most, inFlight);
    starts.push([sql, Date.now() - t0]);
    return new Promise((resolve) =>
      setTimeout(() => {
        inFlight -= 1;
        resolve(rows(1));
      }, 10 * SEC),
    );
  });
  const b = board("b1", [widget("a", "select a", 1), widget("b", "select b", 1)]);
  const { result } = mount({ board: b });
  act(() => result.current.start());
  await advance(3 * SEC);
  // Asking again and again while a run is in flight adds no run.
  act(() => {
    result.current.refresh("a");
    result.current.refresh("a");
    result.current.refreshAll();
  });
  await advance(56 * SEC);
  expect(most).toBe(1);
  // b was asked for at 3 s and runs once for it, then both alternate, back to back.
  expect(starts).toEqual([
    ["select a", 0],
    ["select b", 10 * SEC],
    ["select a", 20 * SEC],
    ["select b", 30 * SEC],
    ["select a", 40 * SEC],
    ["select b", 50 * SEC],
  ]);
});

test("hidden_window_pauses", async () => {
  const { result } = mount({ board: board("b1", [widget("a", "select 1", 1)]) });
  act(() => result.current.start());
  await advance(2 * SEC);
  expect(queries()).toHaveLength(3);

  act(() => setVisibility("hidden"));
  expect(vi.getTimerCount()).toBe(0);
  await advance(HOUR);
  expect(queries()).toHaveLength(3);

  // Shown again an hour later: the late widget once, not 3,600 times; then its rate.
  act(() => setVisibility("visible"));
  await settle();
  expect(queries()).toHaveLength(4);
  await advance(SEC);
  expect(queries()).toHaveLength(5);
});

test("unmount_pauses_without_closing", async () => {
  const b = board("b1", [widget("a", "select a", 1), widget("off", "select off")]);
  const first = mount({ board: b });
  act(() => first.result.current.start());
  await settle();
  expect(sent()).toEqual(["select a", "select off"]);

  // The tab is left while a query is in flight.
  const slow = deferred<StatementOutcome>();
  vi.mocked(ipc.boardQuery).mockReturnValueOnce(slow.promise);
  await advance(SEC);
  expect(sent()).toHaveLength(3);
  first.unmount();
  // Its result still lands in the store; then nothing is left armed.
  await act(async () => slow.resolve(rows(42)));
  await settle();
  expect(tabState().widgets.a.outcome).toEqual(rows(42));
  expect(vi.getTimerCount()).toBe(0);

  await advance(HOUR);
  expect(sent()).toHaveLength(3);
  expect(vi.getTimerCount()).toBe(0);
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
  expect(tabState()).toMatchObject({ sessionId: "s1", started: true });

  // Back on the tab: the same session, the late widget once, the Off one not again.
  const second = mount({ board: b });
  await settle();
  expect(sent()).toEqual(["select a", "select off", "select a", "select a"]);
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);
  expect(second.result.current.started).toBe(true);
  expect(second.result.current.runs.off.status).toBe("ok");
});

test("unmounting between two rounds leaves no timer behind and sends nothing more", async () => {
  const { result, unmount } = mount({ board: board("b1", [widget("a", "select 1", 30)]) });
  act(() => result.current.start());
  await settle();
  // Waiting for the next round: the board's one timer.
  expect(vi.getTimerCount()).toBe(1);
  unmount();
  expect(vi.getTimerCount()).toBe(0);
  await advance(HOUR);
  expect(queries()).toHaveLength(1);
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
});

test("connection_lost_reopens_once", async () => {
  vi.mocked(ipc.boardSessionOpen).mockResolvedValueOnce("s1").mockResolvedValueOnce("s2").mockResolvedValueOnce("s3");
  vi.mocked(ipc.boardQuery).mockRejectedValueOnce(lost);
  const { result } = mount({ board: board("b1", [widget("a", "select 1", 1)]) });
  act(() => result.current.start());
  await settle();
  // A new session, and the widget again at once.
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(queries()).toEqual([
    ["s1", "select 1", false],
    ["s2", "select 1", false],
  ]);
  expect(result.current).toMatchObject({ blocked: null, paused: false });
  expect(result.current.runs.a).toMatchObject({ status: "ok", failures: 0 });

  // Lost again, and the reopened session too: the board waits for the user.
  vi.mocked(ipc.boardQuery).mockRejectedValueOnce(lost).mockRejectedValueOnce(lost);
  await advance(SEC);
  expect(queries()).toHaveLength(4);
  expect(queries()[3][0]).toBe("s3");
  expect(result.current).toMatchObject({ blocked: "connectionLost", paused: true });
  expect(result.current.runs.a).toMatchObject({ status: "error", error: lost });
  // The last data stays.
  expect(result.current.runs.a.outcome).toEqual(rows(1));
  expect(tabState().sessionId).toBeNull();
  await advance(HOUR);
  expect(queries()).toHaveLength(4);
  expect(vi.getTimerCount()).toBe(0);

  vi.mocked(ipc.boardSessionOpen).mockResolvedValueOnce("s4");
  act(() => result.current.retryConnection());
  await settle();
  expect(queries()[4]).toEqual(["s4", "select 1", false]);
  expect(result.current).toMatchObject({ blocked: null, paused: false });
  expect(result.current.runs.a.status).toBe("ok");
});

test("a session that cannot be opened blocks the board instead of retrying in a loop", async () => {
  vi.mocked(ipc.boardSessionOpen).mockRejectedValue({ kind: "auth", message: "password required" });
  const { result } = mount({ board: board("b1", [widget("a", "select 1", 1), widget("b", "select 2", 1)]) });
  act(() => result.current.start());
  await advance(HOUR);
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);
  expect(ipc.boardQuery).not.toHaveBeenCalled();
  expect(result.current).toMatchObject({ blocked: "connectionLost", paused: true });
  expect(result.current.runs.a).toMatchObject({ status: "error", error: { kind: "auth" } });
});

test("invalid_sql_stops_that_widget_only", async () => {
  const notARead: AppError = { kind: "invalid", message: "a widget runs one read statement" };
  vi.mocked(ipc.boardQuery).mockImplementation((_session, sql) =>
    sql === "delete from t" ? Promise.reject(notARead) : Promise.resolve(rows(1)),
  );
  const b = board("b1", [widget("bad", "delete from t", 1), widget("good", "select 1", 1)]);
  const { result } = mount({ board: b });
  act(() => result.current.start());
  await advance(10 * SEC);
  expect(sent().filter((sql) => sql === "delete from t")).toHaveLength(1);
  expect(sent().filter((sql) => sql === "select 1")).toHaveLength(11);
  expect(result.current.runs.bad).toMatchObject({ status: "stopped", error: notARead });
  expect(result.current.runs.good).toMatchObject({ status: "ok", error: null });
  expect(result.current).toMatchObject({ blocked: null, paused: false });

  // Asked for by hand, it runs once more (and stops again).
  act(() => result.current.refresh("bad"));
  await advance(10 * SEC);
  expect(sent().filter((sql) => sql === "delete from t")).toHaveLength(2);
});

test("a failing widget backs off, never under its rate, and the others keep theirs", async () => {
  const boom: AppError = { kind: "query", message: "relation t does not exist" };
  const t0 = Date.now();
  const failedAt: number[] = [];
  let healthy = true;
  vi.mocked(ipc.boardQuery).mockImplementation((_session, sql) => {
    if (sql === "select 1" || healthy) return Promise.resolve(rows(1));
    failedAt.push(Date.now() - t0);
    return Promise.reject(boom);
  });
  const b = board("b1", [widget("bad", "select * from t", 1), widget("slowBad", "select * from u", 30), widget("good", "select 1", 1)]);
  const { result } = mount({ board: b });
  act(() => result.current.start());
  await settle();
  expect(result.current.runs.bad.status).toBe("ok");
  healthy = false;

  await advance(120 * SEC);
  // 1 s rate: 5 s, 10 s, 20 s, 40 s after each failure. 30 s rate: its rate, longer than the backoff.
  expect(failedAt).toEqual([1, 6, 16, 30, 36, 60, 76, 90, 120].map((t) => t * SEC));
  expect(sent().filter((sql) => sql === "select 1")).toHaveLength(121);
  expect(result.current.runs.bad).toMatchObject({ status: "error", error: boom, failures: 5 });
  // The last good data stays under the error.
  expect(result.current.runs.bad.outcome).toEqual(rows(1));
  expect(result.current.runs.good).toMatchObject({ status: "ok", failures: 0 });

  // A success puts the rate back.
  healthy = true;
  await advance(40 * SEC);
  expect(result.current.runs.bad).toMatchObject({ status: "ok", error: null, failures: 0 });
  const before = sent().filter((sql) => sql === "select * from t").length;
  await advance(5 * SEC);
  expect(sent().filter((sql) => sql === "select * from t").length).toBe(before + 5);
});

test("confirm_all_waits_for_confirmation", async () => {
  const b = board("b1", [widget("a", "select 1", 1), widget("b", "select 2", 1), widget("c", "select 1")]);
  const { result, rerender } = mount({ board: b, mode: "confirmAll" });
  // Even started, nothing is sent (no session either) before the texts are confirmed.
  act(() => result.current.start());
  await advance(HOUR);
  expect(ipc.boardSessionOpen).not.toHaveBeenCalled();
  expect(ipc.boardQuery).not.toHaveBeenCalled();
  expect(result.current.pendingConfirm).toEqual(["select 1", "select 2"]);
  expect(result.current.runs).toMatchObject({
    a: { status: "needsConfirm" },
    b: { status: "needsConfirm" },
    c: { status: "needsConfirm" },
  });

  // Confirmed texts run, sent as confirmed; the other widget keeps waiting.
  act(() => result.current.confirm(["select 1"]));
  await advance(2 * SEC);
  expect(queries().every((call) => call[1] === "select 1" && call[2] === true)).toBe(true);
  expect(queries()).toHaveLength(4);
  expect(result.current.pendingConfirm).toEqual(["select 2"]);
  expect(result.current.runs).toMatchObject({ a: { status: "ok" }, b: { status: "needsConfirm" }, c: { status: "ok" } });

  // An edited query asks again for itself.
  const edited = board("b1", [widget("a", "select 10", 1), widget("b", "select 2", 1), widget("c", "select 1")]);
  const count = queries().length;
  rerender(props({ board: edited, mode: "confirmAll" }));
  await advance(10 * SEC);
  expect(queries()).toHaveLength(count);
  expect(result.current.pendingConfirm).toEqual(["select 10", "select 2"]);
  expect(result.current.runs.a.status).toBe("needsConfirm");
});

test("under confirm-all the confirmation is the start", async () => {
  const b = board("b1", [widget("a", "select 1"), widget("b", "select 2")]);
  const { result } = mount({ board: b, mode: "confirmAll" });
  expect(result.current.started).toBe(false);
  act(() => result.current.confirm(result.current.pendingConfirm));
  await settle();
  expect(queries()).toEqual([
    ["s1", "select 1", true],
    ["s1", "select 2", true],
  ]);
  expect(result.current).toMatchObject({ started: true, pendingConfirm: [] });
});

test("a mode tightened to confirm-all while the board runs stops the unconfirmed widgets", async () => {
  const b = board("b1", [widget("a", "select 1", 1)]);
  const { result, rerender } = mount({ board: b, mode: "off" });
  act(() => result.current.start());
  await advance(2 * SEC);
  expect(queries()).toHaveLength(3);
  rerender(props({ board: b, mode: "confirmAll" }));
  await advance(HOUR);
  expect(queries()).toHaveLength(3);
  expect(result.current.pendingConfirm).toEqual(["select 1"]);
  expect(result.current.runs.a.status).toBe("needsConfirm");
});

test("confirmation_required_pauses_the_board", async () => {
  // The backend enforces a mode the interface has not seen yet.
  vi.mocked(ipc.boardQuery).mockImplementation((_session, _sql, confirmed) =>
    confirmed ? Promise.resolve(rows(1)) : Promise.reject({ kind: "confirmationRequired", message: "0" }),
  );
  const b = board("b1", [widget("a", "select 1", 1), widget("b", "select 2", 1)]);
  const { result } = mount({ board: b, mode: "confirmWrites" });
  act(() => result.current.start());
  await advance(HOUR);
  // One refusal is enough: nothing else was tried.
  expect(queries()).toEqual([["s1", "select 1", false]]);
  expect(result.current).toMatchObject({ blocked: "confirm", paused: true });
  expect(result.current.pendingConfirm).toEqual(["select 1", "select 2"]);
  expect(result.current.runs).toMatchObject({ a: { status: "needsConfirm" }, b: { status: "needsConfirm" } });
  expect(vi.getTimerCount()).toBe(0);

  act(() => result.current.confirm(result.current.pendingConfirm));
  await settle();
  expect(queries().slice(1)).toEqual([
    ["s1", "select 1", true],
    ["s1", "select 2", true],
  ]);
  expect(result.current).toMatchObject({ blocked: null, paused: false, pendingConfirm: [] });
});

test("what unblocks the board does not end a pause the user set", async () => {
  const b = board("b1", [widget("a", "select 1", 1)]);
  const { result } = mount({ board: b });
  act(() => result.current.start());
  await settle();
  // The user pauses while a query is in flight; that query then asks for a confirmation.
  const slow = deferred<StatementOutcome>();
  vi.mocked(ipc.boardQuery).mockReturnValueOnce(slow.promise);
  await advance(SEC);
  act(() => result.current.setPaused(true));
  await act(async () => slow.reject({ kind: "confirmationRequired", message: "0" }));
  await settle();
  expect(result.current).toMatchObject({ blocked: "confirm", paused: true });

  // Confirmed: no longer blocked, still paused, nothing sent.
  act(() => result.current.confirm(["select 1"]));
  await advance(HOUR);
  expect(result.current).toMatchObject({ blocked: null, paused: true, started: true });
  expect(queries()).toHaveLength(2);
  act(() => result.current.setPaused(false));
  await settle();
  expect(queries()[2]).toEqual(["s1", "select 1", true]);

});

test("refresh_time_samples_append_and_cap", async () => {
  let n = 0;
  vi.mocked(ipc.boardQuery).mockImplementation((_session, sql) => {
    if (sql === "select none") return Promise.resolve(rows());
    n += 1;
    // Two rows: only the first one is a reading.
    return Promise.resolve(rows(n, -1));
  });
  const sampled = { options: { labelColumn: null, valueColumns: [], xAxis: "refreshTime" as const } };
  const b = board("b1", [
    widget("line", "select count(*)", 1, { kind: "line", ...sampled }),
    widget("byColumn", "select day, n", 1, { kind: "line" }),
    widget("bar", "select 1", 1, { kind: "bar", ...sampled }),
    widget("empty", "select none", 1, { kind: "line", ...sampled }),
  ]);
  const { result } = mount({ board: b });
  const t0 = Date.now();
  act(() => result.current.start());
  await advance(3 * SEC);
  expect(result.current.runs.line.samples.map((s) => s.at - t0)).toEqual([0, 1, 2, 3].map((t) => t * SEC));
  expect(result.current.runs.line.samples[0]).toEqual({ at: t0, columns: ["n"], row: [int(1)] });
  // Only a line widget on "Time of refresh" keeps readings, and a result without rows adds none.
  expect(result.current.runs.byColumn.samples).toEqual([]);
  expect(result.current.runs.bar.samples).toEqual([]);
  expect(result.current.runs.empty.samples).toEqual([]);

  await advance((MAX_SAMPLES + 10) * SEC);
  const samples = result.current.runs.line.samples;
  expect(samples).toHaveLength(MAX_SAMPLES);
  // The oldest left; the newest is the last.
  expect(samples[MAX_SAMPLES - 1].at - t0).toBe((MAX_SAMPLES + 13) * SEC);
  expect(samples[0].at - t0).toBe(14 * SEC);
});

test("database_switch_reopens_the_session", async () => {
  vi.mocked(ipc.boardSessionOpen).mockResolvedValueOnce("s1").mockResolvedValueOnce("s2");
  const b = board("b1", [widget("a", "select 1", 60), widget("off", "select 2")]);
  const { result, rerender } = mount({ board: b });
  act(() => result.current.start());
  await settle();
  expect(queries()).toHaveLength(2);

  vi.mocked(ipc.boardQuery).mockResolvedValue(rows(2));
  rerender(props({ board: b, workspace: workspace({ database: "other" }) }));
  await settle();
  // The old session is cancelled and closed, a new one opened, and every widget read again.
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(2);
  expect(queries().slice(2)).toEqual([
    ["s2", "select 1", false],
    ["s2", "select 2", false],
  ]);
  expect(tabState()).toMatchObject({ sessionId: "s2", sessionDatabase: "other" });
  expect(result.current.runs.off.outcome).toEqual(rows(2));
});

test("ad_hoc_run_goes_first", async () => {
  const first = deferred<StatementOutcome>();
  vi.mocked(ipc.boardQuery).mockReturnValueOnce(first.promise);
  const b = board("b1", [widget("a", "select a"), widget("b", "select b"), widget("c", "select c")]);
  const { result } = mount({ board: b });
  act(() => result.current.start());
  await settle();
  expect(sent()).toEqual(["select a"]);

  // Asked while a widget runs: it waits for that one only, then passes the others.
  vi.mocked(ipc.boardQuery).mockResolvedValueOnce(rows(99));
  let preview!: Promise<StatementOutcome>;
  act(() => {
    preview = result.current.runAdHoc("select 99", true);
  });
  await settle();
  expect(sent()).toEqual(["select a"]);
  await act(async () => first.resolve(rows(1)));
  await settle();
  expect(queries().slice(1)).toEqual([
    ["s1", "select 99", true],
    ["s1", "select b", false],
    ["s1", "select c", false],
  ]);
  await expect(preview).resolves.toEqual(rows(99));
  // The widgets' runs know nothing of it.
  expect(Object.keys(result.current.runs)).toEqual(["a", "b", "c"]);
});

test("a preview runs on a board that is not started, capped, and its error stays its own", async () => {
  const { result } = mount({ board: board("b1", [widget("a", "select a", 1)]) });
  const big = rows(...Array.from({ length: MAX_WIDGET_ROWS + 1 }, (_, i) => i));
  vi.mocked(ipc.boardQuery).mockResolvedValueOnce(big);
  let preview!: Promise<StatementOutcome>;
  act(() => {
    preview = result.current.runAdHoc("select * from big", false);
  });
  await settle();
  const outcome = await preview;
  expect(outcome.result!.rows).toHaveLength(MAX_WIDGET_ROWS);
  expect(outcome.result!.truncated).toBe(true);
  expect(sent()).toEqual(["select * from big"]);

  const boom: AppError = { kind: "query", message: "syntax error" };
  vi.mocked(ipc.boardQuery).mockRejectedValueOnce(boom);
  act(() => {
    preview = result.current.runAdHoc("selec", false);
  });
  const failure = expect(preview).rejects.toEqual(boom);
  await settle();
  await failure;
  expect(result.current).toMatchObject({ started: false, blocked: null, paused: false });
  expect(result.current.runs.a.status).toBe("idle");
  await advance(HOUR);
  expect(sent()).toEqual(["select * from big", "selec"]);
});

test("a board switch cancels the run in flight and drops its late result", async () => {
  const slow = deferred<StatementOutcome>();
  vi.mocked(ipc.boardQuery).mockReturnValueOnce(slow.promise);
  const a = board("A", [widget("w", "select from a", 1)]);
  // The other board has a widget with the same id: the late result must not land in it.
  const b = board("B", [widget("w", "select from b", 1)]);
  const { result, rerender } = mount({ board: a });
  act(() => result.current.start());
  await settle();
  expect(result.current.runs.w.status).toBe("running");

  rerender(props({ board: b }));
  await settle();
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  // The other board is not started by the switch.
  expect(result.current).toMatchObject({ started: false });
  expect(result.current.runs.w).toMatchObject({ status: "idle", outcome: null });

  await act(async () => slow.resolve(rows(7)));
  await advance(HOUR);
  expect(result.current.runs.w).toMatchObject({ status: "idle", outcome: null, updatedAt: null });
  expect(sent()).toEqual(["select from a"]);

  // Started, it runs on the same session, after the old call has ended.
  act(() => result.current.start());
  await settle();
  expect(queries()[1]).toEqual(["s1", "select from b", false]);
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);
});

test("nothing is sent on the session while a dropped run is still on the wire", async () => {
  const slow = deferred<StatementOutcome>();
  vi.mocked(ipc.boardQuery).mockReturnValueOnce(slow.promise);
  const { result, rerender } = mount({ board: board("A", [widget("a", "select a", 1)]) });
  act(() => result.current.start());
  await settle();
  rerender(props({ board: board("B", [widget("b", "select b", 1)]) }));
  act(() => result.current.start());
  await advance(WIDGET_DEADLINE_MS / 2);
  // The backend refuses a second query on a busy session: the new board waits.
  expect(sent()).toEqual(["select a"]);
  await act(async () => slow.reject({ kind: "cancelled", message: "cancelled" }));
  await settle();
  expect(sent()).toEqual(["select a", "select b"]);
  expect(result.current.runs.b.status).toBe("ok");
});

test("stop cancels the run in flight, drops its result and sends nothing more", async () => {
  const slow = deferred<StatementOutcome>();
  vi.mocked(ipc.boardQuery).mockReturnValueOnce(slow.promise);
  const { result } = mount({ board: board("b1", [widget("a", "select 1", 1)]) });
  act(() => result.current.start());
  await settle();
  act(() => result.current.stop());
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  expect(result.current).toMatchObject({ started: false });
  expect(result.current.runs.a.status).toBe("idle");
  await act(async () => slow.resolve(rows(5)));
  await advance(HOUR);
  expect(result.current.runs.a).toMatchObject({ status: "idle", outcome: null });
  expect(queries()).toHaveLength(1);
  expect(vi.getTimerCount()).toBe(0);
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();

  // Started again: the widget it cancelled is still due.
  act(() => result.current.start());
  await settle();
  expect(queries()).toHaveLength(2);
});

test("pause stops the rounds; a refresh asked meanwhile runs once at resume", async () => {
  const { result } = mount({ board: board("b1", [widget("a", "select 1", 1), widget("off", "select 2")]) });
  act(() => result.current.start());
  await settle();
  act(() => result.current.setPaused(true));
  expect(result.current.paused).toBe(true);
  expect(vi.getTimerCount()).toBe(0);
  act(() => {
    result.current.refresh("off");
    result.current.refresh("off");
  });
  await advance(HOUR);
  expect(queries()).toHaveLength(2);
  act(() => result.current.setPaused(false));
  await settle();
  expect(sent().slice(2)).toEqual(["select 2", "select 1"]);
});

test("a closed tab sends nothing more, even with the hook still mounted", async () => {
  const slow = deferred<StatementOutcome>();
  const { result } = mount({ board: board("b1", [widget("a", "select 1", 1)]) });
  act(() => result.current.start());
  await advance(SEC);
  expect(queries()).toHaveLength(2);
  vi.mocked(ipc.boardQuery).mockReturnValueOnce(slow.promise);
  await advance(SEC);
  expect(queries()).toHaveLength(3);

  act(() => useBoardRuns.getState().drop(TAB));
  await settle();
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(vi.getTimerCount()).toBe(0);
  // The late result does not bring the tab's state back, and no control restarts it.
  await act(async () => slow.resolve(rows(9)));
  act(() => {
    result.current.start();
    result.current.refreshAll();
    result.current.setPaused(false);
    result.current.confirm(["select 1"]);
    result.current.retryConnection();
  });
  await advance(HOUR);
  expect(queries()).toHaveLength(3);
  expect(tabState()).toBeUndefined();
  expect(result.current).toMatchObject({ runs: {}, started: false });
  await expect(result.current.runAdHoc("select 1", false)).rejects.toEqual({
    kind: "cancelled",
    message: strings.boardRunner.cancelled,
  });
  expect(strings.boardRunner.cancelled).not.toBe("");
});

test("a session that opens after its tab was closed is closed, not used", async () => {
  const opening = deferred<string>();
  vi.mocked(ipc.boardSessionOpen).mockReturnValueOnce(opening.promise);
  const { result } = mount({ board: board("b1", [widget("a", "select 1", 1)]) });
  act(() => result.current.start());
  await settle();
  act(() => useBoardRuns.getState().drop(TAB));
  await act(async () => opening.resolve("s1"));
  await advance(HOUR);
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(ipc.boardQuery).not.toHaveBeenCalled();
});

test("a disconnected workspace stops the board and forgets its session", async () => {
  vi.mocked(ipc.boardSessionOpen).mockResolvedValueOnce("s1").mockResolvedValueOnce("s2");
  const b = board("b1", [widget("a", "select 1", 1)]);
  const { result, rerender } = mount({ board: b });
  act(() => result.current.start());
  await advance(SEC);
  expect(queries()).toHaveLength(2);

  rerender(props({ board: b, workspace: workspace({ status: "disconnected" }) }));
  expect(vi.getTimerCount()).toBe(0);
  await advance(HOUR);
  expect(queries()).toHaveLength(2);
  // The backend closed the session with the workspace: nothing to close.
  expect(tabState().sessionId).toBeNull();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();

  // Connected again (a new workspace id): a new session, on that workspace.
  rerender(props({ board: b, workspace: workspace({ id: "ws2" }) }));
  await settle();
  expect(ipc.boardSessionOpen).toHaveBeenLastCalledWith("ws2");
  expect(queries()[2]).toEqual(["s2", "select 1", false]);
});

test("an unknown session (closed behind the tab's back) is reopened like a lost one", async () => {
  vi.mocked(ipc.boardSessionOpen).mockResolvedValueOnce("s1").mockResolvedValueOnce("s2");
  vi.mocked(ipc.boardQuery).mockRejectedValueOnce({ kind: "notFound", message: "no such session" });
  const { result } = mount({ board: board("b1", [widget("a", "select 1")]) });
  act(() => result.current.start());
  await settle();
  expect(queries().map((call) => call[0])).toEqual(["s1", "s2"]);
  expect(result.current.runs.a.status).toBe("ok");
});

test("a saved refresh rate is not trusted: never faster than the fastest rate offered", async () => {
  const b = board("b1", [
    widget("tooFast", "select fast", 0.001),
    widget("zero", "select zero", 0),
    widget("negative", "select negative", -5),
    widget("between", "select between", 3),
    widget("text", "select text", "1" as unknown as number),
  ]);
  const { result } = mount({ board: b });
  act(() => result.current.start());
  await advance(10 * SEC);
  const count = (sql: string) => sent().filter((s) => s === sql).length;
  // 1 s, the fastest rate: 11 runs in 10 s, not 10,000.
  expect(count("select fast")).toBe(11);
  // Not a rate: Off, loaded once.
  expect(count("select zero")).toBe(1);
  expect(count("select negative")).toBe(1);
  expect(count("select text")).toBe(1);
  // Between two rates: the slower one (5 s).
  expect(count("select between")).toBe(3);
});

test("a result is capped before it reaches the store", async () => {
  vi.mocked(ipc.boardQuery).mockResolvedValue(rows(...Array.from({ length: MAX_WIDGET_ROWS + 300 }, (_, i) => i)));
  const { result } = mount({ board: board("b1", [widget("a", "select * from big")]) });
  act(() => result.current.start());
  await settle();
  const kept = result.current.runs.a.outcome!.result!;
  expect(kept.rows).toHaveLength(MAX_WIDGET_ROWS);
  expect(kept.truncated).toBe(true);
});

test("a board with too many widgets, or a repeated id, runs the allowed ones once each", async () => {
  const widgets = Array.from({ length: MAX_WIDGETS + 10 }, (_, i) => widget(`w${i}`, `select ${i}`));
  widgets[1] = widget("w0", "select twin");
  const { result } = mount({ board: board("b1", widgets) });
  act(() => result.current.start());
  await advance(HOUR);
  expect(queries()).toHaveLength(MAX_WIDGETS - 1);
  expect(sent()).not.toContain("select twin");
  expect(sent()).not.toContain(`select ${MAX_WIDGETS}`);
  expect(Object.keys(result.current.runs)).toHaveLength(MAX_WIDGETS - 1);
});

test("an edited query is a new run; a removed widget is forgotten", async () => {
  const sampled = { kind: "line" as const, options: { labelColumn: null, valueColumns: [], xAxis: "refreshTime" as const } };
  const before = board("b1", [widget("a", "select 1", 60, sampled), widget("gone", "select 2", 60)]);
  const { result, rerender } = mount({ board: before });
  act(() => result.current.start());
  await settle();
  expect(result.current.runs.a.samples).toHaveLength(1);

  vi.mocked(ipc.boardQuery).mockResolvedValue(rows(2));
  rerender(props({ board: board("b1", [widget("a", "select 10", 60, sampled)]) }));
  await settle();
  // The new text runs at once, without waiting for the rate, and starts its own readings.
  expect(sent()).toEqual(["select 1", "select 2", "select 10"]);
  expect(result.current.runs.a.outcome).toEqual(rows(2));
  expect(result.current.runs.a.samples).toHaveLength(1);
  expect(result.current.runs.a.samples[0].row).toEqual([int(2)]);
  expect(Object.keys(result.current.runs)).toEqual(["a"]);
  // An unchanged board object changes nothing.
  rerender(props({ board: board("b1", [widget("a", "select 10", 60, sampled)]) }));
  await advance(59 * SEC);
  expect(queries()).toHaveLength(3);
});

test("a board still loading keeps the tab's state and runs nothing", async () => {
  const b = board("b1", [widget("a", "select 1", 1)]);
  const { result, rerender } = mount({ board: b });
  act(() => result.current.start());
  await settle();
  rerender(props({ board: null }));
  expect(vi.getTimerCount()).toBe(0);
  expect(result.current).toMatchObject({ runs: {}, started: false });
  await advance(HOUR);
  expect(queries()).toHaveLength(1);
  // The same board back: still started, its late widget once.
  rerender(props({ board: b }));
  await settle();
  expect(result.current.started).toBe(true);
  expect(queries()).toHaveLength(2);
});

test("a system clock set back does not freeze the board", async () => {
  const { result } = mount({ board: board("b1", [widget("a", "select 1", 1)]) });
  act(() => result.current.start());
  await advance(2 * SEC);
  expect(queries()).toHaveLength(3);
  // One hour back (NTP, the user, a resumed laptop): the rounds go on at 1 per second.
  vi.setSystemTime(Date.now() - HOUR);
  await advance(10 * SEC);
  expect(queries()).toHaveLength(13);
  // And forward again: no burst either.
  vi.setSystemTime(Date.now() + 2 * HOUR);
  await advance(10 * SEC);
  expect(queries()).toHaveLength(23);
  // What is shown is the wall clock's.
  expect(result.current.runs.a.updatedAt).toBe(Date.now());
});

test("a query that never answers blocks the board after the deadline; Retry opens a new session", async () => {
  // Past the backend's own limits: its time limit, 5 s of backstop, 5 s of cancel.
  expect(WIDGET_DEADLINE_MS).toBeGreaterThan((WIDGET_TIMEOUT_SECS + 10) * SEC);
  vi.mocked(ipc.boardSessionOpen).mockResolvedValueOnce("s1").mockResolvedValueOnce("s2");
  vi.mocked(ipc.boardQuery).mockReturnValueOnce(new Promise(() => {}));
  const b = board("b1", [widget("a", "select pg_sleep(1e9)", 1), widget("b", "select 2", 1)]);
  const { result } = mount({ board: b });
  act(() => result.current.start());
  await advance(WIDGET_DEADLINE_MS - 1);
  expect(result.current.runs.a.status).toBe("running");
  expect(result.current.blocked).toBeNull();
  await advance(1);
  // The session is given up (cancelled, closed), the widget says why, the board waits.
  const noAnswer = { kind: "connectionLost", message: strings.boardRunner.noAnswer(WIDGET_DEADLINE_MS / SEC) };
  expect(result.current).toMatchObject({ blocked: "connectionLost", paused: true });
  expect(result.current.runs.a).toMatchObject({ status: "error", error: noAnswer });
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(tabState().sessionId).toBeNull();

  // Nothing reopens on its own, whatever is tried short of Retry.
  act(() => {
    result.current.stop();
    result.current.start();
    result.current.refreshAll();
    result.current.setPaused(false);
  });
  await advance(3 * HOUR);
  expect(queries()).toHaveLength(1);
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);
  expect(vi.getTimerCount()).toBe(0);

  // Retry: a new session (never a second query on the stuck connection), and both widgets run.
  act(() => result.current.retryConnection());
  await settle();
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(2);
  expect(queries().slice(1)).toEqual([
    ["s2", "select pg_sleep(1e9)", false],
    ["s2", "select 2", false],
  ]);
  expect(result.current).toMatchObject({ blocked: null, paused: false });
  expect(result.current.runs.a).toMatchObject({ status: "ok", error: null });
});

test("a session that never opens blocks the board too, and is closed if it opens late", async () => {
  const opening = deferred<string>();
  vi.mocked(ipc.boardSessionOpen).mockReturnValueOnce(opening.promise).mockResolvedValueOnce("s2");
  const { result } = mount({ board: board("b1", [widget("a", "select 1", 1)]) });
  act(() => result.current.start());
  await advance(WIDGET_DEADLINE_MS);
  expect(result.current).toMatchObject({ blocked: "connectionLost", paused: true });
  expect(result.current.runs.a).toMatchObject({ status: "error", error: { kind: "connectionLost" } });
  expect(ipc.boardQuery).not.toHaveBeenCalled();
  // It opens after all: nobody owns it.
  await act(async () => opening.resolve("late"));
  await settle();
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("late");
  expect(tabState().sessionId).toBeNull();
  expect(ipc.boardQuery).not.toHaveBeenCalled();

  act(() => result.current.retryConnection());
  await settle();
  expect(queries()).toEqual([["s2", "select 1", false]]);
});

test("a preview that never answers is rejected after the deadline instead of hanging", async () => {
  vi.mocked(ipc.boardQuery).mockReturnValueOnce(new Promise(() => {}));
  const { result } = mount({ board: board("b1", [widget("a", "select 1", 1)]) });
  let preview!: Promise<StatementOutcome>;
  act(() => {
    preview = result.current.runAdHoc("select pg_sleep(1e9)", false);
  });
  const failure = expect(preview).rejects.toEqual({
    kind: "connectionLost",
    message: strings.boardRunner.noAnswer(WIDGET_DEADLINE_MS / SEC),
  });
  await advance(WIDGET_DEADLINE_MS);
  await failure;
  expect(result.current.blocked).toBe("connectionLost");
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
});

test("the render that brings an edited query never shows the old query's result", async () => {
  const seen: Array<{ sql: string; value: CellValue | null; status: string }> = [];
  vi.mocked(ipc.boardQuery).mockImplementation((_session, sql) => Promise.resolve(rows(sql === "select old" ? 1 : 2)));
  const { result, rerender } = renderHook(
    (p: Props) => {
      const runner = useBoardRunner(p.workspace, TAB, p.board, p.mode);
      const run = runner.runs.a;
      seen.push({
        sql: p.board?.widgets[0].sql ?? "",
        value: run?.outcome?.result?.rows[0]?.[0] ?? null,
        status: run?.status ?? "none",
      });
      return runner;
    },
    { initialProps: props({ board: board("b1", [widget("a", "select old", 60)]) }) },
  );
  act(() => result.current.start());
  await settle();
  expect(seen[seen.length - 1]).toEqual({ sql: "select old", value: int(1), status: "ok" });

  rerender(props({ board: board("b1", [widget("a", "select new", 60)]) }));
  await settle();
  expect(seen[seen.length - 1]).toEqual({ sql: "select new", value: int(2), status: "ok" });
  // Every render with the new text shows its own result or none: never the old 1.
  const withNew = seen.filter((r) => r.sql === "select new");
  expect(withNew.length).toBeGreaterThan(1);
  expect(withNew[0]).toEqual({ sql: "select new", value: null, status: "idle" });
  expect(withNew.filter((r) => r.value !== null).every((r) => r.value?.t === "int" && r.value.v === 2)).toBe(true);
});

test("nothing is sent until the cancel of a dropped run has been answered", async () => {
  const slow = deferred<StatementOutcome>();
  const cancel = deferred<void>();
  vi.mocked(ipc.boardQuery).mockReturnValueOnce(slow.promise);
  vi.mocked(ipc.sqlCancel).mockReturnValueOnce(cancel.promise);
  const { result } = mount({ board: board("b1", [widget("a", "select a"), widget("b", "select b")]) });
  act(() => result.current.start());
  await settle();
  act(() => result.current.stop());
  expect(ipc.sqlCancel).toHaveBeenCalledTimes(1);
  // The query ends (cancelled), the board is started again: the cancel is still on its way,
  // and the backend would apply it to whatever the session runs when it lands.
  await act(async () => slow.reject({ kind: "cancelled", message: "query cancelled" }));
  act(() => result.current.start());
  await advance(WIDGET_DEADLINE_MS / 2);
  expect(sent()).toEqual(["select a"]);

  await act(async () => cancel.resolve());
  await settle();
  expect(sent()).toEqual(["select a", "select a", "select b"]);
  expect(result.current.runs).toMatchObject({ a: { status: "ok" }, b: { status: "ok" } });
});

test("a cancel that is never answered gives the session up instead of holding the board", async () => {
  const slow = deferred<StatementOutcome>();
  vi.mocked(ipc.boardQuery).mockReturnValueOnce(slow.promise);
  vi.mocked(ipc.sqlCancel).mockReturnValueOnce(new Promise(() => {}));
  const { result } = mount({ board: board("b1", [widget("a", "select a", 1)]) });
  act(() => result.current.start());
  await settle();
  act(() => result.current.stop());
  await act(async () => slow.reject({ kind: "cancelled", message: "query cancelled" }));
  await advance(WIDGET_DEADLINE_MS);
  expect(result.current.blocked).toBe("connectionLost");
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(tabState().sessionId).toBeNull();
});

test("a cancel the runner did not ask for is shown as an error, with a way to retry", async () => {
  const cancelled: AppError = { kind: "cancelled", message: "query cancelled" };
  vi.mocked(ipc.boardQuery).mockImplementation((_session, sql) =>
    sql === "select 1" ? Promise.resolve(rows(1)) : Promise.reject(cancelled),
  );
  const b = board("b1", [widget("off", "select off"), widget("timed", "select timed", 1), widget("ok", "select 1", 1)]);
  const { result } = mount({ board: b });
  act(() => result.current.start());
  await advance(4 * SEC);
  // An Off widget does not stay blank for ever, a timed one backs off like any failure.
  expect(result.current.runs.off).toMatchObject({ status: "error", error: cancelled, failures: 1 });
  expect(result.current.runs.timed).toMatchObject({ status: "error", error: cancelled });
  expect(sent().filter((sql) => sql === "select off")).toHaveLength(1);
  expect(sent().filter((sql) => sql === "select timed")).toHaveLength(1);
  expect(sent().filter((sql) => sql === "select 1")).toHaveLength(5);

  vi.mocked(ipc.boardQuery).mockResolvedValue(rows(3));
  act(() => result.current.refresh("off"));
  await settle();
  expect(result.current.runs.off).toMatchObject({ status: "ok", error: null, failures: 0 });
});

test("a reading keeps the columns the widget names, wherever they are in the row", async () => {
  const names = Array.from({ length: 40 }, (_, i) => `c${i}`);
  const wide: StatementOutcome = {
    result: { columns: names.map((name) => ({ name, typeName: "int" })), rows: [names.map((_, i) => int(i))], truncated: false },
    rowsAffected: null,
    elapsedMs: 1,
  };
  vi.mocked(ipc.boardQuery).mockResolvedValue(wide);
  const options = { labelColumn: "c38", valueColumns: ["c35", "nope", "c2"], xAxis: "refreshTime" as const };
  const { result } = mount({ board: board("b1", [widget("line", "select * from wide", 1, { kind: "line", options })]) });
  act(() => result.current.start());
  await settle();
  const [sample] = result.current.runs.line.samples;
  expect(sample.columns).toHaveLength(MAX_SAMPLE_COLUMNS);
  expect(sample.row).toHaveLength(MAX_SAMPLE_COLUMNS);
  // The named ones are there with their own values, in the order of the row; the first columns fill the rest.
  expect(sample.columns.slice(0, 30)).toEqual(names.slice(0, 30));
  expect(sample.columns.slice(30)).toEqual(["c35", "c38"]);
  expect(sample.row[sample.columns.indexOf("c35")]).toEqual(int(35));
  expect(sample.row[sample.columns.indexOf("c38")]).toEqual(int(38));

  // Nothing named: the first columns. A row shorter than its columns: what it has.
  const plain = widget("w", "select 1", 1, { kind: "line" });
  expect(sampleOf(wide, plain, 5)!.columns).toEqual(names.slice(0, MAX_SAMPLE_COLUMNS));
  const short = { ...wide, result: { ...wide.result!, rows: [[int(0), int(1)]] } };
  expect(sampleOf(short, plain, 5)).toEqual({ at: 5, columns: ["c0", "c1"], row: [int(0), int(1)] });
  expect(sampleOf({ ...wide, result: { ...wide.result!, rows: [] } }, plain, 5)).toBeNull();
});

test("a start asked while the board is loading takes effect when it arrives", async () => {
  const { result, rerender } = mount({ board: null });
  act(() => result.current.start());
  await advance(HOUR);
  expect(ipc.boardQuery).not.toHaveBeenCalled();
  expect(result.current.started).toBe(false);

  rerender(props({ board: board("b1", [widget("a", "select 1")]) }));
  await settle();
  expect(result.current.started).toBe(true);
  expect(sent()).toEqual(["select 1"]);

  // Once: the next board shown is not started by that old request, and a stop forgets one.
  rerender(props({ board: board("b2", [widget("z", "select 2")]) }));
  await advance(HOUR);
  expect(result.current.started).toBe(false);
  rerender(props({ board: null }));
  act(() => {
    result.current.start();
    result.current.stop();
  });
  rerender(props({ board: board("b3", [widget("y", "select 3")]) }));
  await advance(HOUR);
  expect(sent()).toEqual(["select 1"]);
});

test("a cancel that throws does not escape stop, and the board can start again", async () => {
  const slow = deferred<StatementOutcome>();
  vi.mocked(ipc.boardQuery).mockReturnValueOnce(slow.promise);
  vi.mocked(ipc.sqlCancel).mockImplementation(() => {
    throw new Error("ipc is gone");
  });
  const { result } = mount({ board: board("b1", [widget("a", "select 1")]) });
  act(() => result.current.start());
  await settle();
  expect(() => act(() => result.current.stop())).not.toThrow();
  expect(result.current.started).toBe(false);
  await act(async () => slow.resolve(rows(1)));
  act(() => result.current.start());
  await settle();
  expect(queries()).toHaveLength(2);
});

test("a result the runner cannot read is that widget's error and frees the board", async () => {
  const malformed = { result: { columns: [{ name: "n", typeName: "int" }], truncated: false }, rowsAffected: null, elapsedMs: 1 };
  vi.mocked(ipc.boardQuery).mockImplementation((_session, sql) =>
    Promise.resolve(sql === "select bad" ? (malformed as unknown as StatementOutcome) : rows(1)),
  );
  const { result } = mount({ board: board("b1", [widget("bad", "select bad", 1), widget("good", "select 1", 1)]) });
  act(() => result.current.start());
  await advance(10 * SEC);
  expect(result.current.runs.bad).toMatchObject({ status: "error", error: { kind: "io" }, outcome: null });
  // The slot was given back: the other widget keeps its rate, the bad one backs off.
  expect(sent().filter((sql) => sql === "select 1")).toHaveLength(11);
  expect(sent().filter((sql) => sql === "select bad")).toHaveLength(2);
});

test("a tab shown twice (both panes) has one loop, and each tab its own", async () => {
  const b = board("b1", [widget("a", "select 1", 1)]);
  const left = mount({ board: b });
  const right = mount({ board: b });
  const other = mount({ board: board("b2", [widget("z", "select other", 1)]) }, "tab2");
  act(() => left.result.current.start());
  await advance(5 * SEC);
  // Not doubled, and the other tab was not started.
  expect(sent()).toEqual(Array(6).fill("select 1"));
  expect(right.result.current.started).toBe(true);
  expect(other.result.current.started).toBe(false);

  // One pane closes it: the other keeps it running. Both: paused.
  left.unmount();
  await advance(SEC);
  expect(queries()).toHaveLength(7);
  right.unmount();
  expect(vi.getTimerCount()).toBe(0);
  await advance(HOUR);
  expect(queries()).toHaveLength(7);

  // The other tab has its own session and state.
  vi.mocked(ipc.boardSessionOpen).mockResolvedValueOnce("s-other");
  act(() => other.result.current.start());
  await settle();
  expect(queries()[7]).toEqual(["s-other", "select other", false]);
  expect(useBoardRuns.getState().tabs.tab2.sessionId).toBe("s-other");
});
