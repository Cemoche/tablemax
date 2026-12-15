import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import type { DocumentPage, DocumentQuery, ObjectRef } from "../../lib/types";
import { CANCEL_WAIT_MS, EMPTY_QUERY, __resetCancelsForTests, useDocumentTabs } from "../../stores/documentTabs";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { documentCapabilities, useWorkspaces } from "../../stores/workspaces";
import { errorField, nextHeaderSort, shownHeaderSort, sortDocument, useDocumentPage } from "./useDocumentPage";

vi.mock("../../lib/ipc");

const orders: ObjectRef = { schema: "shop", name: "orders" };

function page(rows: number, columns = ["_id", "status"], extra: Partial<DocumentPage> = {}): DocumentPage {
  return {
    columns,
    rows: Array.from({ length: rows }, (_, i) => columns.map(() => ({ t: "int" as const, v: i }))),
    docs: Array.from({ length: rows }, () => ({ ejson: "{}", size: 2 })),
    ids: Array.from({ length: rows }, (_, i) => `{"$oid":"${String(i).padStart(24, "0")}"}`),
    truncated: false,
    columnsCapped: false,
    ...extra,
  };
}

/** A promise settled from outside. */
function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const q = (patch: Partial<DocumentQuery> = {}): DocumentQuery => ({ ...EMPTY_QUERY, ...patch });

/** Lets the pending promise callbacks run (no timer involved). */
const flush = () =>
  act(async () => {
    for (let i = 0; i < 20; i++) await Promise.resolve();
  });

afterEach(() => {
  vi.useRealTimers();
});

beforeEach(() => {
  vi.resetAllMocks();
  __resetCancelsForTests();
  useDocumentTabs.setState({ tabs: {}, queries: {} });
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, pageSize: 300 } });
  vi.mocked(ipc.documentsCount).mockResolvedValue({ t: "exact", v: 2 });
  vi.mocked(ipc.documentsCancel).mockResolvedValue();
  vi.mocked(ipc.documentsFields).mockResolvedValue(["_id", "status"]);
});

test("a tab runs its query when first shown, then counts it apart", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValue(page(2));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.page?.rows).toHaveLength(2));
  expect(ipc.documentsPage).toHaveBeenCalledWith("w1", orders, EMPTY_QUERY, 0, 300, []);
  await waitFor(() => expect(result.current.count).toEqual({ t: "exact", v: 2 }));
  expect(ipc.documentsCount).toHaveBeenCalledWith("w1", orders, EMPTY_QUERY);
  // Not a page request: the count runs after the page, once.
  expect(ipc.documentsPage).toHaveBeenCalledTimes(1);
});

test("the query's texts go to the backend as typed", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValue(page(1));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.ran).toBe(true));
  const typed = q({ filter: "{status: 'paid', total: {$gt: 100},}", sort: "{ total: -1 }", hint: "status_1", limit: 5 });
  act(() => result.current.run(typed));
  await waitFor(() => expect(result.current.applied).toBe(typed));
  expect(vi.mocked(ipc.documentsPage).mock.calls[1][2]).toEqual(typed);
});

test("one page request at a time: a new Find cancels the one running and its late answer is dropped", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(1));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.ran).toBe(true));
  const slow = deferred<DocumentPage>();
  vi.mocked(ipc.documentsPage).mockReturnValueOnce(slow.promise).mockResolvedValueOnce(page(3, ["_id", "b"]));
  act(() => result.current.run(q({ filter: "{a: 1}" })));
  await waitFor(() => expect(result.current.loading).toBe(true));
  act(() => result.current.run(q({ filter: "{b: 1}" })));
  expect(ipc.documentsCancel).toHaveBeenCalledWith("w1", orders);
  await waitFor(() => expect(result.current.page?.rows).toHaveLength(3));
  // The first Find answers last: dropped.
  await act(async () => slow.resolve(page(9)));
  expect(result.current.page?.rows).toHaveLength(3);
  expect(result.current.applied.filter).toBe("{b: 1}");
});

test("a backend error names its input; one naming another field is the query's", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(1));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.ran).toBe(true));
  vi.mocked(ipc.documentsPage).mockRejectedValueOnce({ kind: "invalid", message: "sort: expected an object" });
  act(() => result.current.run(q({ sort: "[1]" })));
  await waitFor(() => expect(result.current.fieldErrors).toEqual({ sort: "sort: expected an object" }));
  // The sort is folded under Options: they open to show it.
  expect(result.current.optionsOpen).toBe(true);
  expect(result.current.error).toBeNull();
  // The page shown is still the one of the query before.
  expect(result.current.page?.rows).toHaveLength(1);
  expect(result.current.applied).toEqual(EMPTY_QUERY);
  vi.mocked(ipc.documentsPage).mockRejectedValueOnce({ kind: "invalid", message: "id: too large" });
  act(() => result.current.run(q({ filter: "{}" })));
  await waitFor(() => expect(result.current.error?.message).toBe("id: too large"));
  expect(result.current.fieldErrors).toEqual({});
});

test("errorField reads the backend's field names only", () => {
  expect(errorField({ kind: "invalid", message: "filter: $where is not allowed" })).toBe("filter");
  expect(errorField({ kind: "invalid", message: "maxTimeMS: must be between 1 and 3600000 milliseconds" })).toBe(
    "maxTimeMS",
  );
  expect(errorField({ kind: "invalid", message: "project: x" })).toBe("project");
  expect(errorField({ kind: "invalid", message: "id: x" })).toBeNull();
  expect(errorField({ kind: "invalid", message: "__proto__: x" })).toBeNull();
  expect(errorField({ kind: "query", message: "filter: x" })).toBeNull();
});

test("Cancel stops the running page and keeps the one shown", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(2));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.ran).toBe(true));
  const slow = deferred<DocumentPage>();
  vi.mocked(ipc.documentsPage).mockReturnValueOnce(slow.promise);
  act(() => result.current.run(q({ filter: "{slow: 1}" })));
  await waitFor(() => expect(result.current.loading).toBe(true));
  await act(async () => result.current.cancel());
  expect(ipc.documentsCancel).toHaveBeenCalledWith("w1", orders);
  expect(result.current.loading).toBe(false);
  expect(result.current.cancelled).toBe(true);
  await act(async () => slow.reject({ kind: "cancelled", message: "cancelled" }));
  expect(result.current.page?.rows).toHaveLength(2);
  expect(result.current.error).toBeNull();
});

test("the result survives a tab switch: shown again without a request", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValue(page(2));
  const first = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(first.result.current.countState).toBe("done"));
  first.unmount();
  const again = renderHook(() => useDocumentPage("w1", "t1", orders));
  expect(again.result.current.page?.rows).toHaveLength(2);
  expect(ipc.documentsPage).toHaveBeenCalledTimes(1);
  expect(ipc.documentsCount).toHaveBeenCalledTimes(1);
});

test("leaving the screen cancels the reads in flight; they run again when the tab is back", async () => {
  const slow = deferred<DocumentPage>();
  vi.mocked(ipc.documentsPage).mockReturnValueOnce(slow.promise).mockResolvedValueOnce(page(4));
  const first = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(first.result.current.loading).toBe(true));
  first.unmount();
  expect(ipc.documentsCancel).toHaveBeenCalledWith("w1", orders);
  // The answer of the cancelled read is dropped.
  await act(async () => slow.resolve(page(9)));
  expect(useDocumentTabs.getState().tabs.t1.page).toBeNull();
  const again = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(again.result.current.page?.rows).toHaveLength(4));
  expect(ipc.documentsPage).toHaveBeenCalledTimes(2);
});

test("pages go on after a page cut at its size cap, and back through the pages seen", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(2, ["_id"], { truncated: true }));
  vi.mocked(ipc.documentsCount).mockResolvedValue({ t: "estimate", v: 1000 });
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.hasNext).toBe(true));
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(300, ["_id", "late"]));
  act(() => result.current.next());
  await waitFor(() => expect(result.current.offset).toBe(2));
  // The columns already shown are kept first.
  expect(ipc.documentsPage).toHaveBeenLastCalledWith("w1", orders, EMPTY_QUERY, 2, 300, ["_id"]);
  expect(result.current.hasPrev).toBe(true);
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(2, ["_id", "late"], { truncated: true }));
  act(() => result.current.prev());
  await waitFor(() => expect(result.current.offset).toBe(0));
  expect(ipc.documentsPage).toHaveBeenLastCalledWith("w1", orders, EMPTY_QUERY, 0, 300, ["_id", "late"]);
  // Paging does not count again.
  expect(ipc.documentsCount).toHaveBeenCalledTimes(1);
});

test("an exact count ends the pages", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValue(page(300));
  vi.mocked(ipc.documentsCount).mockResolvedValue({ t: "exact", v: 300 });
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.countState).toBe("done"));
  expect(result.current.hasNext).toBe(false);
});

test("closing the tab drops its state and cancels its read", async () => {
  const slow = deferred<DocumentPage>();
  vi.mocked(ipc.documentsPage).mockReturnValueOnce(slow.promise);
  renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(useDocumentTabs.getState().tabs.t1?.requestId).not.toBe(0));
  act(() => useDocumentTabs.getState().drop("t1"));
  expect(ipc.documentsCancel).toHaveBeenCalledWith("w1", orders);
  expect(useDocumentTabs.getState().tabs.t1).toBeUndefined();
  await act(async () => slow.resolve(page(1)));
  expect(useDocumentTabs.getState().tabs.t1).toBeUndefined();
});

test("the field sample is fetched once and bounded", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValue(page(1));
  const many = [...Array.from({ length: 1500 }, (_, i) => `f${i}`), "f1"];
  vi.mocked(ipc.documentsFields).mockResolvedValue(many);
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  act(() => result.current.loadFields());
  act(() => result.current.loadFields());
  await waitFor(() => expect(result.current.fields).not.toBeNull());
  expect(ipc.documentsFields).toHaveBeenCalledTimes(1);
  expect(result.current.fields).toHaveLength(1000);
  act(() => result.current.loadFields());
  expect(ipc.documentsFields).toHaveBeenCalledTimes(1);
});

test("a header click writes a sort document the user can read, quoting the name", () => {
  expect(sortDocument("total", "asc")).toBe('{ "total": 1 }');
  expect(sortDocument("total", "desc")).toBe('{ "total": -1 }');
  // Names from the server: the text is valid JSON whatever they hold.
  for (const name of ['a"b', "line\nbreak", "back\\slash", "__proto__", "a$b", "x".repeat(1024 * 1024)]) {
    const text = sortDocument(name, "asc")!;
    const parsed = JSON.parse(text) as Record<string, number>;
    expect(Object.keys(parsed)).toEqual([name]);
    expect(Object.getOwnPropertyDescriptor(parsed, name)?.value).toBe(1);
  }
  // A name it cannot stand for (a lone surrogate): the header does not sort.
  expect(sortDocument("bad\ud800", "asc")).toBeNull();
  expect(nextHeaderSort("bad\udc00", "")).toBeNull();
});

test("R1: a field named a.b is not sortable from its header (the key would be the path a -> b)", () => {
  expect(sortDocument("a.b", "asc")).toBeNull();
  expect(nextHeaderSort("a.b", "")).toBeNull();
});

test("R1b: names starting with $ and the empty name are not sortable (the server refuses them)", () => {
  for (const name of ["$x", "$where", ""]) {
    expect(sortDocument(name, "asc")).toBeNull();
    expect(nextHeaderSort(name, "")).toBeNull();
  }
});

test("header clicks cycle ascending, descending, none", () => {
  const a = nextHeaderSort("total", "")!;
  expect(a.text).toBe('{ "total": 1 }');
  const b = nextHeaderSort("total", a.text)!;
  expect(b.text).toBe('{ "total": -1 }');
  expect(nextHeaderSort("total", b.text)).toEqual({ text: "", sort: null });
  // A sort the user typed by hand starts the cycle over.
  expect(nextHeaderSort("total", "{total: 1}")?.text).toBe('{ "total": 1 }');
  // The arrow shows only while the query is sorted by the text the header wrote.
  expect(shownHeaderSort(a.sort, a.text)).toEqual(["total", "asc"]);
  expect(shownHeaderSort(a.sort, "{total: 1}")).toBeNull();
});

test("a Find pins a preview tab; the tab's own first run does not", async () => {
  useWorkspaces.setState({
    workspaces: [
      {
        id: "w1",
        connectionId: "c1",
        name: "Mongo",
        color: "swatch-1",
        envTag: "local",
        dialect: null,
        kind: "mongoDb",
        capabilities: documentCapabilities,
        status: "connected",
        database: null,
        schemas: ["shop"],
        currentSchema: "shop",
        tabs: [{ id: "t1", kind: "table", object: orders, title: "orders", preview: true }],
        activeTabId: "t1",
        mru: ["t1"],
      },
    ],
    activeWorkspaceId: "w1",
  });
  const preview = () => {
    const t = useWorkspaces.getState().workspaces[0].tabs[0];
    return t.kind === "table" && t.preview;
  };
  vi.mocked(ipc.documentsPage).mockResolvedValue(page(1));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.ran).toBe(true));
  expect(preview()).toBe(true);
  act(() => result.current.run(q({ filter: "{a: 1}" })));
  expect(preview()).toBe(false);
});

// ---- The detail panel's document ----

test("one documentGet at a time: moving through deferred rows leaves one read running, the last row loads next", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValue(page(1));
  const reads = Array.from({ length: 2 }, () => deferred<string>());
  for (const r of reads) vi.mocked(ipc.documentGet).mockReturnValueOnce(r.promise);
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.countState).toBe("done"));
  // Nothing else reads the collection: each newer row cancels the stale read. The rows in
  // between are never asked for: a read waits for the cancel before it (#555), and by then
  // a newer row is wanted.
  for (let i = 0; i < 5; i++) act(() => result.current.wantDocument(`id${i}`));
  await waitFor(() => expect(ipc.documentGet).toHaveBeenCalledTimes(2));
  expect(ipc.documentsCancel).toHaveBeenCalledTimes(4);
  expect(vi.mocked(ipc.documentGet).mock.calls.map((c) => c[2])).toEqual(["id0", "id4"]);
  // The stale answer is dropped; the last row's is shown.
  await act(async () => reads[0].resolve("doc0"));
  expect(result.current.detail).toEqual({ id: "id4", s: "loading" });
  await act(async () => reads[1].resolve("doc4"));
  expect(result.current.detail).toEqual({ id: "id4", s: "ready", text: "doc4" });
  expect(result.current.detailId).toBe(0);
});

test("while the page loads, a newer row waits for the running read instead of cancelling the page", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(1));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.countState).toBe("done"));
  const first = deferred<string>();
  vi.mocked(ipc.documentGet).mockReturnValueOnce(first.promise).mockResolvedValueOnce("doc3");
  act(() => result.current.wantDocument("id1"));
  const slowPage = deferred<DocumentPage>();
  vi.mocked(ipc.documentsPage).mockReturnValueOnce(slowPage.promise);
  act(() => result.current.next());
  // Next does not cancel; wanting other rows while the page runs queues the last one only.
  act(() => result.current.wantDocument("id2"));
  act(() => result.current.wantDocument("id3"));
  await waitFor(() => expect(ipc.documentGet).toHaveBeenCalledTimes(1));
  expect(ipc.documentsCancel).not.toHaveBeenCalled();
  await act(async () => first.resolve("doc1"));
  await waitFor(() => expect(result.current.detail).toEqual({ id: "id3", s: "ready", text: "doc3" }));
  expect(ipc.documentGet).toHaveBeenCalledTimes(2);
  expect(vi.mocked(ipc.documentGet).mock.calls[1][2]).toBe("id3");
});

test("a Find and a closed tab drop the detail read in flight", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValue(page(1));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.countState).toBe("done"));
  const read = deferred<string>();
  vi.mocked(ipc.documentGet).mockReturnValueOnce(read.promise);
  act(() => result.current.wantDocument("id1"));
  act(() => result.current.run(q({ filter: "{a: 1}" })));
  expect(ipc.documentsCancel).toHaveBeenCalledWith("w1", orders);
  await act(async () => read.resolve("late"));
  expect(result.current.detail).toBeNull();
  vi.mocked(ipc.documentsCancel).mockClear();
  vi.mocked(ipc.documentGet).mockReturnValueOnce(new Promise(() => {}));
  await waitFor(() => expect(result.current.loading).toBe(false));
  act(() => result.current.wantDocument("id2"));
  act(() => useDocumentTabs.getState().drop("t1"));
  expect(ipc.documentsCancel).toHaveBeenCalledWith("w1", orders);
});

test("Cancel while the count runs stops it: cancelled, not counting for ever", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(300));
  vi.mocked(ipc.documentsCount).mockReturnValueOnce(new Promise(() => {}));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.countState).toBe("counting"));
  vi.mocked(ipc.documentsPage).mockReturnValueOnce(new Promise(() => {}));
  act(() => result.current.next());
  await act(async () => result.current.cancel());
  expect(result.current.countState).toBe("cancelled");
  expect(result.current.loading).toBe(false);
});

test("a failed count keeps its reason", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(1));
  vi.mocked(ipc.documentsCount).mockRejectedValueOnce({ kind: "query", message: "not authorized" });
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.countState).toBe("failed"));
  expect(result.current.countError).toBe("not authorized");
});

// ---- #555: Retry repeats the request that failed; a cancel is answered before the next read; ----
// ---- a tab whose collection changes starts from nothing. ----

test("#555: Retry re-runs the request that failed (its query and page), not the bar's text", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(300, ["_id", "a"]));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.ran).toBe(true));
  const paid = q({ filter: "{status: 'paid'}", sort: "{ total: -1 }" });
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(300, ["_id", "a"]));
  act(() => result.current.run(paid));
  await waitFor(() => expect(result.current.applied).toBe(paid));
  // Next page fails (the server went away for a moment).
  vi.mocked(ipc.documentsPage).mockRejectedValueOnce({ kind: "query", message: "server selection timeout" });
  act(() => result.current.next());
  await waitFor(() => expect(result.current.error?.message).toBe("server selection timeout"));
  // The user types something else in the bar meanwhile.
  act(() => result.current.setDraft({ filter: "{other: 1}" }));
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(5, ["_id", "a"]));
  act(() => result.current.retry());
  await waitFor(() => expect(result.current.offset).toBe(300));
  expect(vi.mocked(ipc.documentsPage).mock.calls[3]).toEqual(["w1", orders, paid, 300, 300, ["_id", "a"]]);
  expect(result.current.error).toBeNull();
  expect(result.current.applied).toBe(paid);
  // Previous goes back to the first page of that query.
  expect(result.current.hasPrev).toBe(true);
  expect(result.current.draft.filter).toBe("{other: 1}");
});

test("#555: Retry of a failed Find re-runs that Find, its count included", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(1));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.countState).toBe("done"));
  const typed = q({ filter: "{a: 1}" });
  vi.mocked(ipc.documentsPage).mockRejectedValueOnce({ kind: "connectionLost", message: "connection lost" });
  act(() => result.current.run(typed));
  await waitFor(() => expect(result.current.error).not.toBeNull());
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(2));
  act(() => result.current.retry());
  await waitFor(() => expect(result.current.applied).toBe(typed));
  expect(vi.mocked(ipc.documentsPage).mock.calls[2]).toEqual(["w1", orders, typed, 0, 300, ["_id", "status"]]);
  await waitFor(() => expect(ipc.documentsCount).toHaveBeenLastCalledWith("w1", orders, typed));
});

test("#555: a Find waits for the cancel of the read it replaces before asking for its page", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(1));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.countState).toBe("done"));
  const slow = deferred<DocumentPage>();
  vi.mocked(ipc.documentsPage).mockReturnValueOnce(slow.promise).mockResolvedValueOnce(page(3));
  act(() => result.current.run(q({ filter: "{a: 1}" })));
  await waitFor(() => expect(ipc.documentsPage).toHaveBeenCalledTimes(2));
  const cancelled = deferred<void>();
  vi.mocked(ipc.documentsCancel).mockReturnValueOnce(cancelled.promise);
  act(() => result.current.run(q({ filter: "{b: 1}" })));
  expect(ipc.documentsCancel).toHaveBeenCalledWith("w1", orders);
  expect(result.current.loading).toBe(true);
  // The backend has not answered the cancel: the new page is not sent yet (it would be cancelled too).
  await flush();
  expect(ipc.documentsPage).toHaveBeenCalledTimes(2);
  await act(async () => {
    slow.reject({ kind: "cancelled", message: "cancelled" });
    cancelled.resolve();
  });
  await waitFor(() => expect(result.current.page?.rows).toHaveLength(3));
  expect(ipc.documentsPage).toHaveBeenCalledTimes(3);
  expect(result.current.cancelled).toBe(false);
  expect(result.current.applied.filter).toBe("{b: 1}");
});

test("#555: of two Finds made while a cancel is answered, only the last one is sent", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(1));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.countState).toBe("done"));
  const slow = deferred<DocumentPage>();
  vi.mocked(ipc.documentsPage).mockReturnValueOnce(slow.promise).mockResolvedValue(page(2));
  act(() => result.current.run(q({ filter: "{a: 1}" })));
  await waitFor(() => expect(ipc.documentsPage).toHaveBeenCalledTimes(2));
  const cancelled = deferred<void>();
  vi.mocked(ipc.documentsCancel).mockReturnValueOnce(cancelled.promise);
  act(() => result.current.run(q({ filter: "{b: 1}" })));
  act(() => result.current.run(q({ filter: "{c: 1}" })));
  await act(async () => cancelled.resolve());
  await waitFor(() => expect(result.current.applied.filter).toBe("{c: 1}"));
  expect(ipc.documentsPage).toHaveBeenCalledTimes(3);
  expect(vi.mocked(ipc.documentsPage).mock.calls[2][2].filter).toBe("{c: 1}");
});

test("#555: a cancel that fails (still running after 5 s) does not block the next page", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(1));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.countState).toBe("done"));
  const slow = deferred<DocumentPage>();
  vi.mocked(ipc.documentsPage).mockReturnValueOnce(slow.promise).mockResolvedValueOnce(page(3));
  act(() => result.current.run(q({ filter: "{a: 1}" })));
  await waitFor(() => expect(ipc.documentsPage).toHaveBeenCalledTimes(2));
  vi.mocked(ipc.documentsCancel).mockRejectedValueOnce({ kind: "query", message: "still running" });
  act(() => result.current.run(q({ filter: "{b: 1}" })));
  await waitFor(() => expect(result.current.page?.rows).toHaveLength(3));
  // The read that would not stop answers last: dropped.
  await act(async () => slow.resolve(page(9)));
  expect(result.current.page?.rows).toHaveLength(3);
});

/** A tab with a read running, then a Find whose cancel is the given promise; returns what the tests look at. */
async function findWithCancel(cancel: Promise<void>, id = "t1") {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(1));
  const hook = renderHook(() => useDocumentPage("w1", id, orders));
  await waitFor(() => expect(hook.result.current.countState).toBe("done"));
  const slow = deferred<DocumentPage>();
  vi.mocked(ipc.documentsPage).mockReturnValueOnce(slow.promise).mockResolvedValue(page(3));
  act(() => hook.result.current.run(q({ filter: "{a: 1}" })));
  await waitFor(() => expect(ipc.documentsPage).toHaveBeenCalledTimes(2));
  vi.mocked(ipc.documentsCancel).mockReturnValueOnce(cancel);
  return { ...hook, slow };
}

test("#555: a cancel that never answers stops blocking the next page after the bound, not before", async () => {
  const { result, slow } = await findWithCancel(new Promise<void>(() => {}));
  vi.useFakeTimers();
  act(() => result.current.run(q({ filter: "{b: 1}" })));
  await act(async () => {
    await vi.advanceTimersByTimeAsync(CANCEL_WAIT_MS - 1);
  });
  expect(ipc.documentsPage).toHaveBeenCalledTimes(2);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(1);
  });
  expect(ipc.documentsPage).toHaveBeenCalledTimes(3);
  expect(vi.mocked(ipc.documentsPage).mock.calls[2][2].filter).toBe("{b: 1}");
  expect(result.current.page?.rows).toHaveLength(3);
  // The old read answers last: dropped.
  await act(async () => slow.resolve(page(9)));
  expect(result.current.page?.rows).toHaveLength(3);
});

test("#555: a cancel answering after the bound changes nothing", async () => {
  const late = deferred<void>();
  const { result } = await findWithCancel(late.promise);
  vi.useFakeTimers();
  act(() => result.current.run(q({ filter: "{b: 1}" })));
  await act(async () => {
    await vi.advanceTimersByTimeAsync(CANCEL_WAIT_MS);
  });
  expect(ipc.documentsPage).toHaveBeenCalledTimes(3);
  await act(async () => late.resolve());
  await flush();
  expect(ipc.documentsPage).toHaveBeenCalledTimes(3);
  expect(result.current.page?.rows).toHaveLength(3);
  expect(result.current.error).toBeNull();
  expect(vi.getTimerCount()).toBe(0);
});

test("#555: a cancel answered before the bound leaves no timer pending", async () => {
  const cancelled = deferred<void>();
  const { result, slow } = await findWithCancel(cancelled.promise);
  vi.useFakeTimers();
  act(() => result.current.run(q({ filter: "{b: 1}" })));
  expect(vi.getTimerCount()).toBeGreaterThan(0);
  await act(async () => {
    slow.reject({ kind: "cancelled", message: "cancelled" });
    cancelled.resolve();
    await vi.advanceTimersByTimeAsync(0);
  });
  expect(ipc.documentsPage).toHaveBeenCalledTimes(3);
  expect(vi.getTimerCount()).toBe(0);
});

test("#555: a second tab on the same collection is not blocked past the bound by a silent cancel", async () => {
  const { result } = await findWithCancel(new Promise<void>(() => {}));
  vi.useFakeTimers();
  act(() => result.current.run(q({ filter: "{b: 1}" })));
  const other = renderHook(() => useDocumentPage("w1", "t2", orders));
  await flush();
  // Both are held back while the cancel may still answer.
  expect(ipc.documentsPage).toHaveBeenCalledTimes(2);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(CANCEL_WAIT_MS);
  });
  expect(other.result.current.page?.rows).toHaveLength(3);
  expect(result.current.page?.rows).toHaveLength(3);
});

test("#555: a tab shown again while its unmount's cancel is unanswered waits for it", async () => {
  const slow = deferred<DocumentPage>();
  vi.mocked(ipc.documentsPage).mockReturnValueOnce(slow.promise).mockResolvedValueOnce(page(4));
  const cancelled = deferred<void>();
  vi.mocked(ipc.documentsCancel).mockReturnValueOnce(cancelled.promise);
  const first = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(first.result.current.loading).toBe(true));
  first.unmount();
  const again = renderHook(() => useDocumentPage("w1", "t1", orders));
  await flush();
  expect(ipc.documentsPage).toHaveBeenCalledTimes(1);
  await act(async () => {
    slow.reject({ kind: "cancelled", message: "cancelled" });
    cancelled.resolve();
  });
  await waitFor(() => expect(again.result.current.page?.rows).toHaveLength(4));
});

test("#555: the detail read waits for the cancel of the stale one", async () => {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(3));
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.countState).toBe("done"));
  const first = deferred<string>();
  vi.mocked(ipc.documentGet).mockReturnValueOnce(first.promise).mockResolvedValueOnce('{"_id": 2}');
  act(() => result.current.wantDocument("id1"));
  await waitFor(() => expect(ipc.documentGet).toHaveBeenCalledTimes(1));
  const cancelled = deferred<void>();
  vi.mocked(ipc.documentsCancel).mockReturnValueOnce(cancelled.promise);
  act(() => result.current.wantDocument("id2"));
  await flush();
  expect(ipc.documentGet).toHaveBeenCalledTimes(1);
  await act(async () => {
    first.reject({ kind: "cancelled", message: "cancelled" });
    cancelled.resolve();
  });
  await waitFor(() => expect(result.current.detail).toEqual({ id: "id2", s: "ready", text: '{"_id": 2}' }));
});

test("#555: a tab whose collection changes never shows the previous collection's query or results", async () => {
  const customers: ObjectRef = { schema: "shop", name: "customers" };
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(2));
  const { result, rerender } = renderHook(({ o }) => useDocumentPage("w1", "t1", o), { initialProps: { o: orders } });
  await waitFor(() => expect(result.current.countState).toBe("done"));
  const typed = q({ filter: "{status: 'paid'}" });
  const slow = deferred<DocumentPage>();
  vi.mocked(ipc.documentsPage).mockReturnValueOnce(slow.promise);
  act(() => result.current.run(typed));
  act(() => result.current.setDraft({ sort: "{ total: 1 }" }));
  await waitFor(() => expect(result.current.loading).toBe(true));
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(page(7, ["_id", "name"]));
  rerender({ o: customers });
  // Not even for one render: the old page, query and bar text are gone at once.
  expect(result.current.page).toBeNull();
  expect(result.current.draft.filter).toBe("");
  expect(result.current.draft.sort).toBe("");
  expect(result.current.object).toEqual(customers);
  // The old collection's read is cancelled there; the new one runs from an empty query.
  expect(ipc.documentsCancel).toHaveBeenCalledWith("w1", orders);
  await waitFor(() => expect(result.current.page?.rows).toHaveLength(7));
  expect(ipc.documentsPage).toHaveBeenLastCalledWith("w1", customers, EMPTY_QUERY, 0, 300, []);
  await act(async () => slow.resolve(page(9)));
  expect(result.current.page?.rows).toHaveLength(7);
  expect(useDocumentTabs.getState().queries.t1).toEqual(EMPTY_QUERY);
});

test("#555: ensure starts a tab over when its object changes under the same id", () => {
  const customers: ObjectRef = { schema: "shop", name: "customers" };
  const s = useDocumentTabs.getState();
  s.restore("t1", q({ filter: "{old: 1}" }));
  s.ensure("t1", "w1", orders);
  s.update("t1", () => ({ ran: true, columns: ["_id", "old"] }));
  const next = useDocumentTabs.getState().ensure("t1", "w1", customers);
  expect(next.object).toEqual(customers);
  expect(next.applied).toEqual(EMPTY_QUERY);
  expect(next.columns).toEqual([]);
  expect(next.ran).toBe(false);
  // The same object under another workspace id (a reconnect) keeps everything.
  const kept = useDocumentTabs.getState().ensure("t1", "w2", { ...customers });
  expect(kept.workspaceId).toBe("w2");
  expect(kept).toMatchObject({ object: customers, applied: EMPTY_QUERY });
});
