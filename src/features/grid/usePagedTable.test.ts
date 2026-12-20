import { act, renderHook, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import type { ResultSet } from "../../lib/types";
import { useGridViews } from "../../stores/gridViews";
import { usePendingChanges } from "../../stores/pendingChanges";
import { COUNT_STOP_DELAY_MS, PAGE_STOP_DELAY_MS, formatRowCount, pastEndProbe, usePagedTable } from "./usePagedTable";

vi.mock("../../lib/ipc");

const obj = { schema: "public", name: "users" };
const rs = (n: number): ResultSet => ({
  columns: [{ name: "id", typeName: "int" }],
  rows: Array.from({ length: n }, (_, i) => [{ t: "int", v: i }]),
  truncated: false,
});

beforeEach(() => {
  vi.resetAllMocks();
  useGridViews.setState({ views: {} });
  usePendingChanges.setState({
    tabs: {},
    blocked: {},
    committing: {},
    committingIn: {},
    confirming: {},
    applied: {},
    editorOpen: {},
    awaitingReload: {},
    epoch: {},
  });
  vi.mocked(ipc.tablePage).mockResolvedValue(rs(3));
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "exact", v: 650 });
});

test("sort cycles asc, desc, none and resets page", async () => {
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.rowCount).not.toBeNull());
  act(() => result.current.nextPage());
  expect(result.current.page).toBe(1);
  act(() => result.current.setSort("id"));
  expect(result.current.sort).toEqual(["id", "asc"]);
  expect(result.current.page).toBe(0);
  act(() => result.current.setSort("id"));
  expect(result.current.sort).toEqual(["id", "desc"]);
  act(() => result.current.setSort("id"));
  expect(result.current.sort).toBeNull();
  act(() => result.current.setSort("id"));
  act(() => result.current.setSort("name"));
  expect(result.current.sort).toEqual(["name", "asc"]);
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(ipc.tablePage).toHaveBeenLastCalledWith("w1", {
    object: obj,
    limit: 300,
    offset: 0,
    sort: ["name", "asc"],
    filters: [],
    combine: "and",
  }, expect.any(String));
  // Unfiltered: the engine's estimate or a capped exact count, nothing to stop (no id).
  expect(ipc.tableCount).toHaveBeenCalledWith("w1", obj, [], "and", undefined);
});

test("paging bounds and page count", async () => {
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.pageCount).toBe(3));
  act(() => result.current.prevPage());
  expect(result.current.page).toBe(0);
  act(() => result.current.nextPage());
  act(() => result.current.nextPage());
  act(() => result.current.nextPage());
  expect(result.current.page).toBe(2);
  await waitFor(() => expect(ipc.tablePage).toHaveBeenLastCalledWith("w1", expect.objectContaining({ offset: 600 }), expect.any(String)));
});

const offsets = () => vi.mocked(ipc.tablePage).mock.calls.map(([, req]) => req.offset);

test("pastEndProbe: the count's guess first, then halves the gap", () => {
  expect(pastEndProbe(0, 1, null)).toBe(0);
  expect(pastEndProbe(0, 40, null)).toBe(20);
  expect(pastEndProbe(20, 40, null)).toBe(30);
  // A guess below the empty page is tried (never under a page known to have rows)…
  expect(pastEndProbe(0, 40, 3)).toBe(3);
  expect(pastEndProbe(5, 40, 3)).toBe(5);
  // …one at or past it (a count from before the rows went) is not.
  expect(pastEndProbe(0, 40, 41)).toBe(20);
  expect(pastEndProbe(6, 7, 3)).toBe(6);
});

test("a page past the end (its rows deleted) moves to the last page that has rows; the tab stays locked meanwhile", async () => {
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.pageCount).toBe(3));
  act(() => result.current.nextPage());
  act(() => result.current.nextPage());
  await waitFor(() => expect(result.current.loading).toBe(false));
  const shown = result.current.result;
  // The 50 rows of page 3 are deleted and committed: the tab is locked until a page loads.
  usePendingChanges.setState({ awaitingReload: { t1: true }, epoch: { t1: 1 } });
  vi.mocked(ipc.tablePage).mockClear();
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "exact", v: 600 });
  let page2!: (r: ResultSet) => void;
  vi.mocked(ipc.tablePage).mockImplementation((_w, req) =>
    req.offset >= 600 ? Promise.resolve(rs(0)) : new Promise((r) => (page2 = r)),
  );
  act(() => result.current.reload());
  await waitFor(() => expect(offsets()).toEqual([600, 300]));
  // The empty page is neither shown nor unlocking: the deleted rows stay read-only.
  expect(usePendingChanges.getState().awaitingReload.t1).toBe(true);
  expect(result.current.result).toBe(shown);
  expect(result.current.loading).toBe(true);
  await act(async () => page2(rs(300)));
  expect(result.current.page).toBe(1);
  expect(result.current.result?.rows).toHaveLength(300);
  expect(usePendingChanges.getState().awaitingReload.t1).toBe(false);
  expect(result.current.pageCount).toBe(2);
});

test("an empty page jumps to the last page an exact count gives, in one request", async () => {
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "exact", v: 120 });
  vi.mocked(ipc.tablePage).mockImplementation(async (_w, req) => rs(req.offset === 0 ? 120 : 0));
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.rowCount).toEqual({ t: "exact", v: 120 }));
  // A view left on page 4 (its rows deleted elsewhere since).
  act(() => useGridViews.getState().setView("t1", { page: 3 }));
  await waitFor(() => expect(offsets()).toEqual([0, 900, 0]));
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.page).toBe(0);
  expect(result.current.result?.rows).toHaveLength(120);
});

test("with an estimate the search halves the gap: page 41 finds page 3 in a few requests", async () => {
  // 750 rows: pages 1 and 2 full, page 3 has 150; the estimate is far off.
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "estimate", v: 20000 });
  vi.mocked(ipc.tablePage).mockImplementation(async (_w, req) => rs(Math.max(0, Math.min(300, 750 - req.offset))));
  useGridViews.getState().setView("t1", { page: 40 });
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.result?.rows).toHaveLength(150));
  expect(result.current.page).toBe(2);
  // 40 → 20 → 10 → 5 → 2 (empty, empty, empty, empty, 150 rows).
  expect(offsets()).toEqual([12000, 6000, 3000, 1500, 600]);
});

test("a full page below the empty one: the search goes on up, and Next stops on the last full page", async () => {
  // 900 rows: pages 1 to 3 full, page 4 empty; an estimate says more.
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "estimate", v: 5000 });
  vi.mocked(ipc.tablePage).mockImplementation(async (_w, req) => rs(Math.max(0, Math.min(300, 900 - req.offset))));
  useGridViews.getState().setView("t1", { page: 4 });
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.loading).toBe(false));
  // 4 (empty) → 2 (full) → 3 (empty) → 2 again, shown.
  expect(offsets()).toEqual([1200, 600, 900, 600]);
  expect(result.current.page).toBe(2);
  // The page after it is known empty: no Next, though the page is full and the count an estimate.
  expect(result.current.hasNext).toBe(false);
});

test("Next from a full last page under an estimate comes straight back and then stops", async () => {
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "estimate", v: 1000 });
  vi.mocked(ipc.tablePage).mockImplementation(async (_w, req) => rs(req.offset === 0 ? 300 : 0));
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.rowCount).not.toBeNull());
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.hasNext).toBe(true);
  act(() => result.current.nextPage());
  await waitFor(() => expect(offsets()).toEqual([0, 300, 0]));
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.page).toBe(0);
  expect(result.current.hasNext).toBe(false);
  // A reload may find new rows: Next is offered again.
  act(() => result.current.reload());
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.hasNext).toBe(true);
});

test("an empty page with pending changes stays where it is", async () => {
  vi.mocked(ipc.tablePage).mockResolvedValue(rs(0));
  useGridViews.getState().setView("t1", { page: 1 });
  act(() => usePendingChanges.getState().addInsert("t1", obj));
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.page).toBe(1);
  expect(ipc.tablePage).toHaveBeenCalledTimes(1);
  expect(usePendingChanges.getState().blocked.t1).toBeFalsy();
});

test("view state survives remount", async () => {
  const a = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(a.result.current.pageCount).toBe(3));
  act(() => a.result.current.nextPage());
  a.unmount();
  const b = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  expect(b.result.current.page).toBe(1);
});

test("stale responses are ignored", async () => {
  let resolveFirst!: (r: ResultSet) => void;
  vi.mocked(ipc.tablePage)
    .mockImplementationOnce(() => new Promise((r) => (resolveFirst = r)))
    .mockResolvedValue(rs(2));
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  act(() => result.current.setSort("id"));
  await waitFor(() => expect(result.current.result?.rows).toHaveLength(2));
  await act(async () => resolveFirst(rs(9)));
  expect(result.current.result?.rows).toHaveLength(2);
});

test("errors surface and reload retries", async () => {
  vi.mocked(ipc.tablePage).mockRejectedValueOnce({ kind: "connectionLost", message: "gone" });
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.error?.kind).toBe("connectionLost"));
  act(() => result.current.reload());
  await waitFor(() => expect(result.current.error).toBeNull());
  expect(result.current.result?.rows).toHaveLength(3);
  expect(ipc.tableCount).toHaveBeenCalledTimes(2);
});

test("Retry after a failed load asks for the same page again, even with changes pending", async () => {
  vi.mocked(ipc.tablePage).mockRejectedValueOnce({ kind: "connectionLost", message: "gone" });
  act(() => usePendingChanges.getState().addInsert("t1", obj));
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.error?.kind).toBe("connectionLost"));
  // Reload stays refused like paging; Retry replaces no page shown.
  act(() => result.current.reload());
  expect(ipc.tablePage).toHaveBeenCalledTimes(1);
  act(() => result.current.retry());
  await waitFor(() => expect(result.current.error).toBeNull());
  expect(result.current.result?.rows).toHaveLength(3);
  expect(ipc.tablePage).toHaveBeenLastCalledWith("w1", expect.objectContaining({ offset: 0 }), expect.any(String));
  expect(usePendingChanges.getState().count("t1")).toBe(1);
});

test("estimate count renders with ≈", () => {
  expect(formatRowCount({ t: "estimate", v: 1234567 })).toBe("≈ 1,234,567");
  expect(formatRowCount({ t: "exact", v: 1234567 })).toBe("1,234,567");
  expect(formatRowCount(null)).toBe("…");
});

test("a page arriving after unmount is dropped: it does not unlock a tab waiting for its reload", async () => {
  // React drops state updates after an unmount silently: the store is what the guard keeps
  // untouched (a commit locked the tab until a page loads; the next mount loads its own).
  usePendingChanges.setState({ awaitingReload: { t1: true } });
  let resolvePage!: (r: ResultSet) => void;
  vi.mocked(ipc.tablePage).mockImplementation(() => new Promise((r) => (resolvePage = r)));
  let resolveCount!: (c: { t: "exact"; v: number }) => void;
  vi.mocked(ipc.tableCount).mockImplementation(() => new Promise((r) => (resolveCount = r)));
  const spy = vi.spyOn(console, "error").mockImplementation(() => {});
  const { unmount } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  unmount();
  await act(async () => {
    resolvePage(rs(3));
    resolveCount({ t: "exact", v: 3 });
  });
  expect(usePendingChanges.getState().awaitingReload.t1).toBe(true);
  expect(spy).not.toHaveBeenCalled();
});

/** A count that runs until `tableCountCancel` stops it (then `cancelled`, like the backend). */
function countUntilCancelled() {
  let fail!: (e: unknown) => void;
  vi.mocked(ipc.tableCount).mockImplementation(() => new Promise((_, r) => (fail = r)));
  vi.mocked(ipc.tableCountCancel).mockImplementation(async () => fail({ kind: "cancelled", message: "count cancelled" }));
}
/** The id the last count was started with. */
const lastCountId = () => vi.mocked(ipc.tableCount).mock.lastCall?.[4];

const idPositive = [{ column: "id", op: "gt" as const, values: ["0"] }];

test("count_cancel: a filtered count still running after a moment can be stopped; the page then gives an at-least count", async () => {
  vi.mocked(ipc.tablePage).mockResolvedValue(rs(300));
  countUntilCancelled();
  useGridViews.getState().setView("t1", { filters: idPositive });
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  expect(result.current.countState).toBe("counting");
  await waitFor(() => expect(result.current.loading).toBe(false));
  // A quick count never shows a Stop: only one still running after COUNT_STOP_DELAY_MS.
  expect(result.current.countState).toBe("counting");
  await waitFor(() => expect(result.current.countState).toBe("slow"), { timeout: COUNT_STOP_DELAY_MS + 1000 });
  const id = lastCountId();
  expect(id).toEqual(expect.any(String));
  act(() => result.current.cancelCount());
  expect(ipc.tableCountCancel).toHaveBeenCalledWith("w1", id);
  await waitFor(() => expect(result.current.countState).toBe("cancelled"));
  // At least the rows up to the last one shown; a full page still offers the next one.
  expect(result.current.rowCount).toEqual({ t: "estimate", v: 300 });
  expect(result.current.hasNext).toBe(true);
  act(() => result.current.nextPage());
  await waitFor(() => expect(result.current.rowCount).toEqual({ t: "estimate", v: 600 }));
  // Reload counts again, with a new id.
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "exact", v: 650 });
  act(() => result.current.reload());
  await waitFor(() => expect(result.current.countState).toBe("done"));
  expect(result.current.rowCount).toEqual({ t: "exact", v: 650 });
  expect(lastCountId()).not.toBe(id);
});

test("count_cancel: a stopped count on a page that is not full is exact (that page is the last one)", async () => {
  vi.mocked(ipc.tablePage).mockResolvedValue(rs(42));
  countUntilCancelled();
  useGridViews.getState().setView("t1", { filters: idPositive });
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.loading).toBe(false));
  act(() => result.current.cancelCount());
  await waitFor(() => expect(result.current.countState).toBe("cancelled"));
  expect(result.current.rowCount).toEqual({ t: "exact", v: 42 });
  expect(result.current.hasNext).toBe(false);
});

test("count_cancel: an unfiltered count has no id and never offers a Stop", async () => {
  let resolve!: (c: { t: "exact"; v: number }) => void;
  vi.mocked(ipc.tableCount).mockImplementation(() => new Promise((r) => (resolve = r)));
  const { result, unmount } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await new Promise((r) => setTimeout(r, COUNT_STOP_DELAY_MS + 100));
  expect(result.current.countState).toBe("counting");
  expect(lastCountId()).toBeUndefined();
  unmount();
  expect(ipc.tableCountCancel).not.toHaveBeenCalled();
  resolve({ t: "exact", v: 1 });
});

test("count_cancel: a count left running by a filter change or an unmount is stopped; a finished one is not", async () => {
  countUntilCancelled();
  useGridViews.getState().setView("t1", { filters: idPositive });
  const { result, unmount } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  const first = lastCountId();
  expect(first).toEqual(expect.any(String));
  act(() => {
    result.current.setFilters([{ column: "id", op: "eq", values: ["1"] }]);
  });
  expect(ipc.tableCountCancel).toHaveBeenCalledWith("w1", first);
  const second = lastCountId();
  expect(second).not.toBe(first);
  // The stale count's Cancelled does not reach the new one.
  expect(result.current.countState).toBe("counting");
  unmount();
  expect(ipc.tableCountCancel).toHaveBeenLastCalledWith("w1", second);
  expect(ipc.tableCountCancel).toHaveBeenCalledTimes(2);

  vi.mocked(ipc.tableCountCancel).mockClear();
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "exact", v: 3 });
  useGridViews.getState().setView("t2", { filters: idPositive });
  const done = renderHook(() => usePagedTable("w1", obj, "t2", 300));
  await waitFor(() => expect(done.result.current.countState).toBe("done"));
  done.unmount();
  expect(ipc.tableCountCancel).not.toHaveBeenCalled();
});

test("count_cancel: a count that fails is not shown as cancelled", async () => {
  vi.mocked(ipc.tableCount).mockRejectedValue({ kind: "query", message: "boom" });
  useGridViews.getState().setView("t1", { filters: idPositive });
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.countState).toBe("failed"));
  expect(result.current.rowCount).toBeNull();
});

test("pending changes block paging and sorting", async () => {
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.pageCount).toBe(3));
  act(() => usePendingChanges.getState().addInsert("t1", obj));
  act(() => result.current.reload());
  act(() => result.current.nextPage());
  act(() => result.current.setSort("id"));
  expect(result.current.page).toBe(0);
  expect(result.current.sort).toBeNull();
  expect(usePendingChanges.getState().blocked.t1).toBe(true);
  expect(ipc.tablePage).toHaveBeenCalledTimes(1);
  act(() => usePendingChanges.getState().discard("t1"));
  act(() => result.current.nextPage());
  expect(result.current.page).toBe(1);
});

test("changed filters restart at page 0 and go to tablePage and tableCount", async () => {
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.pageCount).toBe(3));
  act(() => result.current.nextPage());
  expect(result.current.page).toBe(1);
  const filters = [{ column: "id", op: "gt" as const, values: ["10"] }];
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "exact", v: 12 });
  let applied = false;
  act(() => {
    applied = result.current.setFilters(filters);
  });
  expect(applied).toBe(true);
  expect(result.current.page).toBe(0);
  expect(result.current.filters).toEqual(filters);
  // The count of the previous filters is not shown while the new one loads.
  expect(result.current.rowCount).toBeNull();
  await waitFor(() => expect(result.current.rowCount).toEqual({ t: "exact", v: 12 }));
  expect(ipc.tablePage).toHaveBeenLastCalledWith("w1", {
    object: obj,
    limit: 300,
    offset: 0,
    sort: null,
    filters,
    combine: "and",
  }, expect.any(String));
  expect(ipc.tableCount).toHaveBeenLastCalledWith("w1", obj, filters, "and", expect.any(String));
  expect(useGridViews.getState().getView("t1").filters).toEqual(filters);
});

test("pending changes block a filter change", async () => {
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.pageCount).toBe(3));
  act(() => usePendingChanges.getState().addInsert("t1", obj));
  let applied = true;
  act(() => {
    applied = result.current.setFilters([{ column: "id", op: "eq", values: ["1"] }]);
  });
  expect(applied).toBe(false);
  expect(result.current.filters).toEqual([]);
  expect(usePendingChanges.getState().blocked.t1).toBe(true);
  expect(ipc.tablePage).toHaveBeenCalledTimes(1);
  expect(ipc.tableCount).toHaveBeenCalledTimes(1);
});

test("a capped filtered count shows 500,000+ and pages on while pages are full", async () => {
  expect(formatRowCount({ t: "estimate", v: 500000 }, true)).toBe("500,000+");
  expect(formatRowCount({ t: "exact", v: 12 }, true)).toBe("12");
  expect(formatRowCount({ t: "estimate", v: 500000 })).toBe("≈ 500,000");
  vi.mocked(ipc.tablePage).mockResolvedValue(rs(300));
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "estimate", v: 600 });
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.rowCount).not.toBeNull());
  act(() => result.current.nextPage());
  await waitFor(() => expect(result.current.loading).toBe(false));
  // Past the estimate, a full page still offers the next one.
  expect(result.current.hasNext).toBe(true);
});

test("with an estimate, only a full page offers the next one", async () => {
  // The estimate says 3 pages, but this page is short: it is the last one.
  vi.mocked(ipc.tablePage).mockResolvedValue(rs(120));
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "estimate", v: 900 });
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.rowCount).not.toBeNull());
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.hasNext).toBe(false);
});

test("a page loaded after a commit settles it; a reload is allowed when the outcome is unknown", async () => {
  const st = usePendingChanges.getState;
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.loading).toBe(false));
  // A commit ended with an unknown outcome: the changes stay pending.
  usePendingChanges.setState((s) => ({
    tabs: {
      ...s.tabs,
      t1: {
        edits: {},
        inserts: [{ tempId: "n1", values: {} }],
        deletes: {},
        errors: {},
        error: "lost",
        refusal: null,
        outcomeUnknown: true,
        object: obj,
      },
    },
    epoch: { t1: 1 },
  }));
  act(() => result.current.reload());
  await waitFor(() => expect(ipc.tablePage).toHaveBeenCalledTimes(2));
  await waitFor(() => expect(st().tabs.t1.outcomeUnknown).toBe(false));
  expect(st().count("t1")).toBe(1);
  // Now a reload is refused again like paging.
  act(() => result.current.reload());
  expect(st().blocked.t1).toBe(true);
  expect(ipc.tablePage).toHaveBeenCalledTimes(2);
});

test("apply_all_and_or: filters joined by OR go to tablePage and tableCount, kept in the view", async () => {
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.rowCount).not.toBeNull());
  const filters = [
    { column: "id", op: "eq" as const, values: ["1"] },
    { column: "id", op: "eq" as const, values: ["2"] },
  ];
  act(() => {
    result.current.setFilters(filters, "or");
  });
  expect(result.current.combine).toBe("or");
  await waitFor(() =>
    expect(ipc.tablePage).toHaveBeenLastCalledWith("w1", expect.objectContaining({ filters, combine: "or" }), expect.any(String)),
  );
  expect(ipc.tableCount).toHaveBeenLastCalledWith("w1", obj, filters, "or", expect.any(String));
  expect(useGridViews.getState().getView("t1").combine).toBe("or");
  // The same filters joined by AND again are another request (and another count).
  vi.mocked(ipc.tableCount).mockClear();
  act(() => {
    result.current.setFilters(filters);
  });
  expect(result.current.combine).toBe("and");
  await waitFor(() => expect(ipc.tableCount).toHaveBeenLastCalledWith("w1", obj, filters, "and", expect.any(String)));
});

test("page_popover_offset_limit: goTo sets the offset and the limit; paging steps from there", async () => {
  vi.mocked(ipc.tablePage).mockResolvedValue(rs(100));
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.rowCount).not.toBeNull());
  expect(result.current.hasPrev).toBe(false);
  let ok = false;
  act(() => {
    ok = result.current.goTo(250, 100);
  });
  expect(ok).toBe(true);
  expect(result.current.offset).toBe(250);
  expect(result.current.pageSize).toBe(100);
  await waitFor(() =>
    expect(ipc.tablePage).toHaveBeenLastCalledWith("w1", expect.objectContaining({ offset: 250, limit: 100 }), expect.any(String)),
  );
  expect(result.current.hasPrev).toBe(true);
  act(() => result.current.nextPage());
  expect(result.current.offset).toBe(350);
  act(() => result.current.prevPage());
  act(() => result.current.prevPage());
  expect(result.current.offset).toBe(150);
  // Back from an offset below one page: the first row.
  act(() => result.current.prevPage());
  expect(result.current.offset).toBe(50);
  act(() => result.current.prevPage());
  expect(result.current.offset).toBe(0);
  expect(result.current.hasPrev).toBe(false);
  // 650 rows from offset 600 by 100: the last page.
  act(() => {
    result.current.goTo(600, 100);
  });
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.hasNext).toBe(false);
  // A filter starts over at the first row, keeping the chosen limit.
  act(() => {
    result.current.setFilters([{ column: "id", op: "gt", values: ["1"] }]);
  });
  expect(result.current.offset).toBe(0);
  expect(result.current.pageSize).toBe(100);
});

test("a limit chosen in the page popover outlives a new page size setting", async () => {
  const { result, rerender } = renderHook(({ size }) => usePagedTable("w1", obj, "t1", size), {
    initialProps: { size: 300 },
  });
  await waitFor(() => expect(result.current.rowCount).not.toBeNull());
  act(() => {
    result.current.goTo(0, 25);
  });
  rerender({ size: 500 });
  await act(async () => {});
  expect(result.current.pageSize).toBe(25);
  expect(ipc.tablePage).toHaveBeenLastCalledWith("w1", expect.objectContaining({ limit: 25 }), expect.any(String));
});

test("goTo is refused while changes are pending, and invalid numbers change nothing", async () => {
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.rowCount).not.toBeNull());
  let ok = true;
  act(() => {
    ok = result.current.goTo(-1, 10);
  });
  expect(ok).toBe(false);
  act(() => {
    ok = result.current.goTo(0, 0);
  });
  expect(ok).toBe(false);
  act(() => usePendingChanges.getState().addInsert("t1", obj));
  act(() => {
    ok = result.current.goTo(10, 10);
  });
  expect(ok).toBe(false);
  expect(usePendingChanges.getState().blocked.t1).toBe(true);
  expect(result.current.offset).toBe(0);
  expect(ipc.tablePage).toHaveBeenCalledTimes(1);
});

test("a structure draft leaves the page size and the past-the-end check free (spec D3)", async () => {
  // A pending rename: structure changes only, no row change.
  act(() => {
    usePendingChanges.getState().editStructure("t1", obj, [], (d) => ({ ...d, rename: "users_v2" }));
  });
  expect(usePendingChanges.getState().count("t1")).toBe(1);
  expect(usePendingChanges.getState().rowCount("t1")).toBe(0);
  // A page left past the end still moves to the last page that has rows.
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "exact", v: 120 });
  vi.mocked(ipc.tablePage).mockImplementation(async (_w, req) => rs(req.offset === 0 ? 120 : 0));
  useGridViews.getState().setView("t1", { page: 3 });
  const { result, rerender } = renderHook(({ size }) => usePagedTable("w1", obj, "t1", size), {
    initialProps: { size: 300 },
  });
  await waitFor(() => expect(result.current.result?.rows).toHaveLength(120));
  expect(offsets()[0]).toBe(900);
  expect(offsets()[offsets().length - 1]).toBe(0);
  expect(result.current.page).toBe(0);
  // A new page size setting is adopted.
  rerender({ size: 50 });
  await waitFor(() => expect(result.current.pageSize).toBe(50));
  await waitFor(() => expect(ipc.tablePage).toHaveBeenLastCalledWith("w1", expect.objectContaining({ limit: 50, offset: 0 }), expect.any(String)));
  expect(usePendingChanges.getState().count("t1")).toBe(1);
});

test("count_cancel: a Stop the server refused is shown while the count runs; its result still arrives (#733)", async () => {
  vi.mocked(ipc.tablePage).mockResolvedValue(rs(300));
  let resolve!: (c: { t: "exact"; v: number }) => void;
  vi.mocked(ipc.tableCount).mockImplementation(() => new Promise((r) => (resolve = r)));
  vi.mocked(ipc.tableCountCancel).mockRejectedValue({ kind: "connection", message: "server refused the cancel" });
  useGridViews.getState().setView("t1", { filters: idPositive });
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.countState).toBe("slow"), { timeout: COUNT_STOP_DELAY_MS + 1000 });
  expect(result.current.countStopError).toBeNull();
  act(() => result.current.cancelCount());
  await waitFor(() => expect(result.current.countStopError?.message).toBe("server refused the cancel"));
  // Still running, not stopped.
  expect(result.current.countState).toBe("slow");
  // The count's own result, arriving after the failed cancel, is shown and the error goes.
  await act(async () => resolve({ t: "exact", v: 777 }));
  await waitFor(() => expect(result.current.countState).toBe("done"));
  expect(result.current.rowCount).toEqual({ t: "exact", v: 777 });
  expect(result.current.countStopError).toBeNull();
});

test("count_cancel: a failed Stop answering after the user moved on is dropped (#733)", async () => {
  vi.mocked(ipc.tablePage).mockResolvedValue(rs(300));
  vi.mocked(ipc.tableCount).mockImplementation(() => new Promise(() => {}));
  let refuse!: (e: unknown) => void;
  vi.mocked(ipc.tableCountCancel).mockImplementation(() => new Promise((_, r) => (refuse = r)));
  useGridViews.getState().setView("t1", { filters: idPositive });
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  await waitFor(() => expect(result.current.countState).toBe("slow"), { timeout: COUNT_STOP_DELAY_MS + 1000 });
  act(() => result.current.cancelCount());
  act(() => {
    result.current.setFilters([{ column: "id", op: "eq", values: ["1"] }]);
  });
  await act(async () => refuse({ kind: "connection", message: "late refusal" }));
  expect(result.current.countStopError).toBeNull();
});

/** Pages that run until `tablePageCancel` stops them (then `cancelled`, like the backend). */
function pagesUntilCancelled() {
  const fails = new Map<string, (e: unknown) => void>();
  vi.mocked(ipc.tablePage).mockImplementation((_w, _req, id) => new Promise((_, r) => fails.set(id ?? "", r)));
  vi.mocked(ipc.tablePageCancel).mockImplementation(async (_w, id) => {
    fails.get(id)?.({ kind: "cancelled", message: "page cancelled" });
  });
}
const lastPageId = () => vi.mocked(ipc.tablePage).mock.lastCall?.[2];

test("page_cancel: a page still loading after a moment can be stopped; it ends as cancelled and Retry loads it again (#946)", async () => {
  pagesUntilCancelled();
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  expect(result.current.loading).toBe(true);
  // A quick page never shows a Stop: only one still loading after PAGE_STOP_DELAY_MS.
  expect(result.current.pageSlow).toBe(false);
  await waitFor(() => expect(result.current.pageSlow).toBe(true), { timeout: PAGE_STOP_DELAY_MS + 1000 });
  const id = lastPageId();
  expect(id).toEqual(expect.any(String));
  act(() => result.current.cancelPage());
  expect(ipc.tablePageCancel).toHaveBeenCalledWith("w1", id);
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.error?.kind).toBe("cancelled");
  expect(result.current.pageSlow).toBe(false);
  vi.mocked(ipc.tablePage).mockResolvedValue(rs(3));
  act(() => result.current.retry());
  await waitFor(() => expect(result.current.result?.rows).toHaveLength(3));
  expect(result.current.error).toBeNull();
  expect(lastPageId()).not.toBe(id);
});

test("page_cancel: a page left loading by a page change or an unmount is stopped; a finished one is not", async () => {
  pagesUntilCancelled();
  const { result, unmount } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  const first = lastPageId();
  act(() => result.current.setSort("id"));
  expect(ipc.tablePageCancel).toHaveBeenCalledWith("w1", first);
  const second = lastPageId();
  expect(second).not.toBe(first);
  // The stale page's Cancelled does not reach the new one.
  expect(result.current.loading).toBe(true);
  expect(result.current.error).toBeNull();
  unmount();
  expect(ipc.tablePageCancel).toHaveBeenLastCalledWith("w1", second);
  expect(ipc.tablePageCancel).toHaveBeenCalledTimes(2);

  vi.mocked(ipc.tablePageCancel).mockClear();
  vi.mocked(ipc.tablePage).mockResolvedValue(rs(3));
  const done = renderHook(() => usePagedTable("w1", obj, "t2", 300));
  await waitFor(() => expect(done.result.current.loading).toBe(false));
  done.unmount();
  expect(ipc.tablePageCancel).not.toHaveBeenCalled();
});

test("page_cancel: a Stop the server did not carry out gives the page up with its error; a late answer is dropped", async () => {
  let answer!: (r: ResultSet) => void;
  vi.mocked(ipc.tablePage).mockImplementation(() => new Promise((r) => (answer = r)));
  vi.mocked(ipc.tablePageCancel).mockRejectedValue({ kind: "connection", message: "cancel timed out" });
  const { result } = renderHook(() => usePagedTable("w1", obj, "t1", 300));
  act(() => result.current.cancelPage());
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.error).toEqual({ kind: "connection", message: "cancel timed out" });
  act(() => answer(rs(3)));
  await new Promise((r) => setTimeout(r, 50));
  expect(result.current.result).toBeNull();
});
