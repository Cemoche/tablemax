import { act, renderHook, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import type { DocumentPage, DocumentQuery, ObjectRef } from "../../lib/types";
import { EMPTY_QUERY, useDocumentTabs } from "../../stores/documentTabs";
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

beforeEach(() => {
  vi.resetAllMocks();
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
  const reads = Array.from({ length: 5 }, () => deferred<string>());
  for (const r of reads) vi.mocked(ipc.documentGet).mockReturnValueOnce(r.promise);
  const { result } = renderHook(() => useDocumentPage("w1", "t1", orders));
  await waitFor(() => expect(result.current.countState).toBe("done"));
  // Nothing else reads the collection: each newer row cancels the stale read.
  for (let i = 0; i < 5; i++) act(() => result.current.wantDocument(`id${i}`));
  await waitFor(() => expect(ipc.documentGet).toHaveBeenCalledTimes(5));
  expect(ipc.documentsCancel).toHaveBeenCalledTimes(4);
  // The stale answers are dropped; the last row's is shown.
  await act(async () => {
    for (let i = 0; i < 4; i++) reads[i].resolve(`doc${i}`);
  });
  expect(result.current.detail).toEqual({ id: "id4", s: "loading" });
  await act(async () => reads[4].resolve("doc4"));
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
