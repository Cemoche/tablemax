import { beforeEach, expect, test, vi } from "vitest";
import { MAX_SAMPLES, MAX_WIDGET_ROWS } from "../features/boards/limits";
import * as ipc from "../lib/ipc";
import type { CellValue, StatementOutcome } from "../lib/types";
import { MAX_SAMPLE_COLUMNS, capOutcome, useBoardRuns } from "./boardRuns";

vi.mock("../lib/ipc");

const int = (v: number): CellValue => ({ t: "int", v });
const outcome = (rows: CellValue[][], columns = ["n"], truncated = false): StatementOutcome => ({
  result: { columns: columns.map((name) => ({ name, typeName: "int" })), rows, truncated },
  rowsAffected: null,
  elapsedMs: 3,
});
const store = () => useBoardRuns.getState();
const tab = () => store().tabs.t1;
const flush = async () => {
  for (let i = 0; i < 5; i++) await Promise.resolve();
};

beforeEach(() => {
  vi.resetAllMocks();
  useBoardRuns.setState({ tabs: {} });
  store().ensure("t1");
});

test("a tab starts with nothing running: not started, no session, no widget", () => {
  expect(tab()).toEqual({
    boardId: null,
    started: false,
    sessionId: null,
    sessionDatabase: null,
    paused: false,
    blocked: null,
    confirmedSql: [],
    widgets: {},
  });
  // `ensure` keeps what is there.
  store().update("t1", { started: true, sessionId: "s1" });
  store().ensure("t1");
  expect(tab()).toMatchObject({ started: true, sessionId: "s1" });
});

test("drop_cancels_and_closes_the_session", async () => {
  const calls: string[] = [];
  let cancelDone!: () => void;
  vi.mocked(ipc.sqlCancel).mockImplementation((id) => {
    calls.push(`cancel ${id}`);
    return new Promise<void>((resolve) => (cancelDone = resolve));
  });
  vi.mocked(ipc.sqlSessionClose).mockImplementation((id) => {
    calls.push(`close ${id}`);
    return Promise.resolve();
  });
  store().update("t1", { sessionId: "s1", sessionDatabase: "app", started: true });
  store().setStatus("t1", "w1", "running");

  store().drop("t1");
  // The state goes at once; the session is closed only after the cancel was sent and answered.
  expect(tab()).toBeUndefined();
  await flush();
  expect(calls).toEqual(["cancel s1"]);
  cancelDone();
  await flush();
  expect(calls).toEqual(["cancel s1", "close s1"]);
});

test("drop ignores the errors of both calls and still closes", async () => {
  vi.mocked(ipc.sqlCancel).mockRejectedValue({ kind: "notFound", message: "no such session" });
  vi.mocked(ipc.sqlSessionClose).mockRejectedValue({ kind: "notFound", message: "no such session" });
  store().update("t1", { sessionId: "s1" });
  store().drop("t1");
  await flush();
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
});

test("drop without a session, or of an unknown tab, calls nothing", async () => {
  store().drop("t1");
  store().drop("nope");
  await flush();
  expect(tab()).toBeUndefined();
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
});

test("actions on a dropped tab do not bring its state back", () => {
  store().drop("t1");
  store().update("t1", { started: true });
  store().setStatus("t1", "w1", "running");
  store().succeeded("t1", "w1", outcome([[int(1)]]), 10);
  store().failed("t1", "w1", { kind: "query", message: "boom" }, "error");
  store().confirmSql("t1", ["select 1"]);
  store().showBoard("t1", "b1");
  expect(store().tabs).toEqual({});
});

test("a result is capped before it is kept", () => {
  const rows = Array.from({ length: MAX_WIDGET_ROWS + 500 }, (_, i) => [int(i)]);
  store().succeeded("t1", "w1", outcome(rows), 10);
  const kept = tab().widgets.w1.outcome!.result!;
  expect(kept.rows).toHaveLength(MAX_WIDGET_ROWS);
  expect(kept.rows[MAX_WIDGET_ROWS - 1]).toEqual([int(MAX_WIDGET_ROWS - 1)]);
  expect(kept.truncated).toBe(true);

  // A row wider than the columns loses the cells without a column.
  const ragged = capOutcome(outcome([[int(1), int(2), int(3)], [int(4)]], ["a"]));
  expect(ragged.result!.rows).toEqual([[int(1)], [int(4)]]);
  expect(ragged.result!.truncated).toBe(false);

  // Within the bounds: kept as received (same object), `truncated` as the backend said.
  const small = outcome([[int(1)]], ["n"], true);
  expect(capOutcome(small)).toBe(small);
  const noRows: StatementOutcome = { result: null, rowsAffected: 0, elapsedMs: 1 };
  expect(capOutcome(noRows)).toBe(noRows);
});

test("a success replaces the result, clears the error and keeps the samples bounded", () => {
  store().failed("t1", "w1", { kind: "query", message: "boom" }, "error");
  store().failed("t1", "w1", { kind: "query", message: "boom" }, "error");
  expect(tab().widgets.w1).toMatchObject({ status: "error", failures: 2, outcome: null });

  for (let i = 0; i < MAX_SAMPLES + 20; i++) {
    store().succeeded("t1", "w1", outcome([[int(i)]]), i, { at: i, columns: ["n"], row: [int(i)] });
  }
  const run = tab().widgets.w1;
  expect(run).toMatchObject({ status: "ok", error: null, failures: 0, updatedAt: MAX_SAMPLES + 19 });
  expect(run.samples).toHaveLength(MAX_SAMPLES);
  // The oldest left, the newest is last.
  expect(run.samples[0].at).toBe(20);
  expect(run.samples[MAX_SAMPLES - 1].at).toBe(MAX_SAMPLES + 19);

  // Without a sample the readings stay as they are.
  store().succeeded("t1", "w1", outcome([[int(1)]]), 9999, null);
  expect(tab().widgets.w1.samples).toHaveLength(MAX_SAMPLES);
});

test("a reading keeps a bounded number of columns", () => {
  const width = MAX_SAMPLE_COLUMNS + 10;
  const columns = Array.from({ length: width }, (_, i) => `c${i}`);
  const row = columns.map((_, i) => int(i));
  store().succeeded("t1", "w1", outcome([row], columns), 1, { at: 1, columns, row });
  const [sample] = tab().widgets.w1.samples;
  expect(sample.columns).toEqual(columns.slice(0, MAX_SAMPLE_COLUMNS));
  expect(sample.row).toEqual(row.slice(0, MAX_SAMPLE_COLUMNS));
});

test("a failure keeps the last result (shown stale) and counts", () => {
  store().succeeded("t1", "w1", outcome([[int(7)]]), 10);
  store().failed("t1", "w1", { kind: "query", message: "boom" }, "error");
  expect(tab().widgets.w1).toMatchObject({
    status: "error",
    error: { kind: "query", message: "boom" },
    updatedAt: 10,
    failures: 1,
  });
  expect(tab().widgets.w1.outcome!.result!.rows).toEqual([[int(7)]]);
  store().failed("t1", "w1", { kind: "invalid", message: "not a read" }, "stopped");
  expect(tab().widgets.w1).toMatchObject({ status: "stopped", failures: 2 });
});

test("showing another board forgets the widgets and the start, not the session nor the confirmed texts", () => {
  store().showBoard("t1", "b1");
  store().update("t1", { started: true, paused: true, blocked: "confirm", sessionId: "s1", sessionDatabase: "app" });
  store().confirmSql("t1", ["select 1", "select 1", "select 2"]);
  store().confirmSql("t1", ["select 2"]);
  store().succeeded("t1", "w1", outcome([[int(1)]]), 10);
  expect(tab().confirmedSql).toEqual(["select 1", "select 2"]);

  // The same board again: nothing changes.
  const before = tab();
  store().showBoard("t1", "b1");
  expect(tab()).toBe(before);

  store().showBoard("t1", "b2");
  expect(tab()).toEqual({
    boardId: "b2",
    started: false,
    sessionId: "s1",
    sessionDatabase: "app",
    paused: false,
    blocked: null,
    confirmedSql: ["select 1", "select 2"],
    widgets: {},
  });
});

test("reset and prune touch only the widgets named", () => {
  store().succeeded("t1", "w1", outcome([[int(1)]]), 10, { at: 10, columns: ["n"], row: [int(1)] });
  store().succeeded("t1", "w2", outcome([[int(2)]]), 11);
  store().succeeded("t1", "w3", outcome([[int(3)]]), 12);
  store().resetWidget("t1", "w1");
  expect(tab().widgets.w1).toEqual({
    status: "idle",
    outcome: null,
    error: null,
    updatedAt: null,
    failures: 0,
    samples: [],
  });
  store().pruneWidgets("t1", ["w1", "w3", "w9"]);
  expect(Object.keys(tab().widgets)).toEqual(["w1", "w3"]);
  expect(tab().widgets.w3.updatedAt).toBe(12);
});
