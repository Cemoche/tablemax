import { beforeEach, expect, test } from "vitest";
import { useQueryRuns } from "./queryRuns";

const rs = { columns: [{ name: "a", typeName: "int" }], rows: [], truncated: false };
const run = () => useQueryRuns.getState().runs.t1;
const ev = (e: Parameters<ReturnType<typeof useQueryRuns.getState>["applyEvent"]>[1]) =>
  useQueryRuns.getState().applyEvent("t1", e);

beforeEach(() => useQueryRuns.setState({ runs: {} }));

test("start marks the tab running and clears old results", () => {
  useQueryRuns.getState().start("t1", ["select 1", "select 2"]);
  expect(run()).toMatchObject({ running: true, results: [], error: null });
});

test("a run keeps the texts of its statements, in order, for the Message view (#156)", () => {
  useQueryRuns.getState().start("t1", ["select 1", "update t set a = 1"]);
  expect(run().statements).toEqual(["select 1", "update t set a = 1"]);
});

test("run_keeps_statements_as_written: the texts sent and, for an export, the texts before the automatic LIMIT", () => {
  useQueryRuns.getState().start("t1", ["select 1 LIMIT 300", "delete from t"], ["select 1", "delete from t"]);
  expect(run().statements).toEqual(["select 1 LIMIT 300", "delete from t"]);
  expect(run().written).toEqual(["select 1", "delete from t"]);
  // Without them, the texts as sent.
  useQueryRuns.getState().start("t1", ["select 2"]);
  expect(run().written).toEqual(["select 2"]);
});

test("events accumulate results, then error with index, then finish", () => {
  useQueryRuns.getState().start("t1", ["a", "b", "c"]);
  ev({ event: "statementStarted", data: { index: 0 } });
  ev({
    event: "statementFinished",
    data: { index: 0, outcome: { result: rs, rowsAffected: null, elapsedMs: 5 } },
  });
  ev({ event: "statementStarted", data: { index: 1 } });
  ev({
    event: "statementFinished",
    data: { index: 1, outcome: { result: null, rowsAffected: 4, elapsedMs: 2 } },
  });
  ev({ event: "statementFailed", data: { index: 2, error: { kind: "query", message: "boom" } } });
  expect(run().running).toBe(true);
  ev({ event: "batchFinished", data: { cancelled: false } });
  expect(run()).toMatchObject({
    running: false,
    cancelled: false,
    error: { index: 2, kind: "query", message: "boom" },
  });
  expect(run().results.map((r) => [r.index, r.outcome.rowsAffected])).toEqual([
    [0, null],
    [1, 4],
  ]);
});

test("the sets a statement sent before its error are kept with the error (#36)", () => {
  useQueryRuns.getState().start("t1", ["call p()"]);
  const received = { result: rs, rowsAffected: null, elapsedMs: 3, more: [rs] };
  ev({ event: "statementFailed", data: { index: 0, error: { kind: "query", message: "boom" }, received } });
  ev({ event: "batchFinished", data: { cancelled: false } });
  expect(run().results).toEqual([{ index: 0, outcome: received }]);
  expect(run().error).toEqual({ index: 0, kind: "query", message: "boom" });
});

test("finished_statement_keeps_every_result_set: `result` then `more`, in order, with the sets not kept (#329)", () => {
  // A MySQL CALL, or (SQL Server) one GO batch with three SELECTs: one statement, three sets.
  const set = (name: string) => ({ ...rs, columns: [{ name, typeName: "int" }] });
  useQueryRuns.getState().start("t1", ["select 1 as a\nselect 2 as b\nselect 3 as c"]);
  const outcome = { result: set("a"), rowsAffected: null, elapsedMs: 4, more: [set("b"), set("c")], setsDropped: 2 };
  ev({ event: "statementFinished", data: { index: 0, outcome } });
  ev({ event: "batchFinished", data: { cancelled: false } });
  const [kept] = run().results;
  expect(kept.index).toBe(0);
  expect(kept.outcome).toEqual(outcome);
  expect([kept.outcome.result, ...(kept.outcome.more ?? [])].map((s) => s?.columns[0].name)).toEqual(["a", "b", "c"]);
});

test("cancelled flag is recorded", () => {
  useQueryRuns.getState().start("t1", ["a"]);
  ev({ event: "batchFinished", data: { cancelled: true } });
  expect(run()).toMatchObject({ running: false, cancelled: true });
});

test("preflight failure stops running with an index-less error", () => {
  useQueryRuns.getState().start("t1", ["a"]);
  useQueryRuns.getState().preflightFailed("t1", { kind: "invalid", message: "a query is already running" });
  expect(run()).toMatchObject({
    running: false,
    error: { index: null, kind: "invalid", message: "a query is already running" },
  });
});

test("preflight failure does not clobber a batch that already finished", () => {
  useQueryRuns.getState().start("t1", ["a"]);
  ev({ event: "batchFinished", data: { cancelled: false } });
  useQueryRuns.getState().preflightFailed("t1", { kind: "io", message: "late" });
  expect(run().error).toBeNull();
});

test("drop removes the run", () => {
  useQueryRuns.getState().start("t1", ["a"]);
  useQueryRuns.getState().drop("t1");
  expect(run()).toBeUndefined();
});
