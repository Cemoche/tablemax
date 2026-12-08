import { act, renderHook, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import type { KeyScan, KeyScanPage } from "../../lib/types";
import { KEY_CAP, useKeyBrowser } from "../../stores/keyBrowser";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import { useKeyScan } from "./useKeyScan";

vi.mock("../../lib/ipc");

const workspace: Workspace = {
  id: "w1",
  connectionId: "c1",
  name: "Redis",
  color: "swatch-1",
  envTag: "local",
  dialect: null,
  kind: "redis",
  status: "connected",
  database: "db0",
  schemas: ["db0", "db1"],
  currentSchema: "db0",
  tabs: [],
  activeTabId: null,
  mru: [],
};

const page = (keys: string[], cursor: string): KeyScanPage => ({
  keys: keys.map((key) => ({ key, kind: "string", ttlMs: null })),
  cursor,
});

/** A page the test hands over when it chooses. */
function deferred() {
  let resolve!: (p: KeyScanPage) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<KeyScanPage>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const scans = () => vi.mocked(ipc.keysScan).mock.calls.map(([ws, schema, scan]) => ({ ws, schema, ...scan }));
const lastScan = (): KeyScan => vi.mocked(ipc.keysScan).mock.calls.slice(-1)[0][2];
const names = (keys: { key: string }[]) => keys.map((k) => k.key);
const mount = (schema: string | null = "db0") =>
  renderHook(({ db }: { db: string | null }) => useKeyScan("w1", db), { initialProps: { db: schema } });

beforeEach(() => {
  vi.resetAllMocks();
  useKeyBrowser.setState({ scans: {}, keyspaces: {} });
  useWorkspaces.setState({ workspaces: [workspace], activeWorkspaceId: "w1" });
  vi.mocked(ipc.keyspaceList).mockResolvedValue([
    { schema: "db0", keys: 1234, expires: 2 },
    { schema: "db1", keys: 0, expires: 0 },
  ]);
});

test("loads_first_page_then_more: one SCAN step at the start, one per Load more, until the cursor is 0", async () => {
  vi.mocked(ipc.keysScan)
    .mockResolvedValueOnce(page(["a", "b"], "12"))
    .mockResolvedValueOnce(page(["c"], "99"))
    .mockResolvedValueOnce(page(["d"], "0"));
  const { result } = mount();
  expect(result.current.loading).toBe(true);
  await waitFor(() => expect(result.current.loaded).toBe(2));
  expect(result.current).toMatchObject({ loading: false, done: false, error: null });
  await waitFor(() => expect(result.current.total).toBe(1234));
  expect(scans()).toEqual([{ ws: "w1", schema: "db0", cursor: "0", search: "", kind: null }]);

  act(() => result.current.loadMore());
  await waitFor(() => expect(result.current.loaded).toBe(3));
  expect(lastScan()).toEqual({ cursor: "12", search: "", kind: null });
  expect(result.current.done).toBe(false);

  act(() => result.current.loadMore());
  await waitFor(() => expect(result.current.done).toBe(true));
  expect(lastScan().cursor).toBe("99");
  expect(names(result.current.keys)).toEqual(["a", "b", "c", "d"]);
  // Nothing more to ask.
  act(() => result.current.loadMore());
  act(() => result.current.loadAll());
  expect(ipc.keysScan).toHaveBeenCalledTimes(3);
});

test("dedupes_scan_duplicates: a key SCAN returns twice is held once", async () => {
  vi.mocked(ipc.keysScan)
    .mockResolvedValueOnce(page(["a", "b", "a"], "3"))
    .mockResolvedValueOnce(page(["b", "c"], "0"));
  const { result } = mount();
  await waitFor(() => expect(result.current.loaded).toBe(2));
  act(() => result.current.loadMore());
  await waitFor(() => expect(result.current.done).toBe(true));
  expect(names(result.current.keys)).toEqual(["a", "b", "c"]);
});

test("load_all_stops_at_cap: page after page, then no more than KEY_CAP keys and no more calls", async () => {
  let n = 0;
  vi.mocked(ipc.keysScan).mockImplementation(async () => {
    const from = n++ * 30_000;
    return page(Array.from({ length: 30_000 }, (_, i) => `k${from + i}`), String(n));
  });
  const { result } = mount();
  await waitFor(() => expect(result.current.loaded).toBe(30_000));
  act(() => result.current.loadAll());
  expect(result.current.loadingAll).toBe(true);
  await waitFor(() => expect(result.current.capped).toBe(true));
  expect(result.current).toMatchObject({ loaded: KEY_CAP, loading: false, loadingAll: false, done: false });
  // 4 pages of 30,000 fill it; the cursors were chained.
  expect(ipc.keysScan).toHaveBeenCalledTimes(4);
  expect(scans().map((s) => s.cursor)).toEqual(["0", "1", "2", "3"]);
  act(() => result.current.loadMore());
  act(() => result.current.loadAll());
  expect(ipc.keysScan).toHaveBeenCalledTimes(4);
});

test("load_all runs to the end of the scan", async () => {
  vi.mocked(ipc.keysScan)
    .mockResolvedValueOnce(page(["a"], "1"))
    .mockResolvedValueOnce(page([], "2"))
    .mockResolvedValueOnce(page(["b"], "3"))
    .mockResolvedValueOnce(page(["c"], "0"));
  const { result } = mount();
  await waitFor(() => expect(result.current.loaded).toBe(1));
  act(() => result.current.loadAll());
  await waitFor(() => expect(result.current.done).toBe(true));
  expect(names(result.current.keys)).toEqual(["a", "b", "c"]);
  expect(result.current).toMatchObject({ loading: false, loadingAll: false, capped: false });
});

test("new_search_ignores_late_pages: another search or type starts from zero, the old answer is dropped", async () => {
  const slow = deferred();
  vi.mocked(ipc.keysScan).mockReturnValueOnce(slow.promise).mockResolvedValueOnce(page(["user:1"], "5"));
  const { result } = mount();
  act(() => result.current.setSearch("user"));
  await waitFor(() => expect(result.current.loaded).toBe(1));
  expect(lastScan()).toEqual({ cursor: "0", search: "user", kind: null });
  // The page of the first scan arrives now.
  await act(async () => slow.resolve(page(["late:1", "late:2"], "77")));
  expect(names(result.current.keys)).toEqual(["user:1"]);
  expect(result.current.search).toBe("user");
  expect(useKeyBrowser.getState().scans.w1.cursor).toBe("5");

  // Same for the type: zero again, the search kept; and a late page of the search before.
  const slowMore = deferred();
  vi.mocked(ipc.keysScan).mockReturnValueOnce(slowMore.promise).mockResolvedValueOnce(page(["user:h"], "0"));
  act(() => result.current.loadMore());
  act(() => result.current.setKind("hash"));
  await waitFor(() => expect(result.current.done).toBe(true));
  expect(lastScan()).toEqual({ cursor: "0", search: "user", kind: "hash" });
  await act(async () => slowMore.resolve(page(["user:2"], "0")));
  expect(names(result.current.keys)).toEqual(["user:h"]);
  expect(result.current.kind).toBe("hash");
  // The same search or type again asks nothing.
  act(() => result.current.setSearch("user"));
  act(() => result.current.setKind("hash"));
  expect(ipc.keysScan).toHaveBeenCalledTimes(4);
});

test("stop_stops: Load all asks nothing after Stop, and the page in flight is dropped", async () => {
  const inFlight = deferred();
  vi.mocked(ipc.keysScan)
    .mockResolvedValueOnce(page(["a"], "1"))
    .mockResolvedValueOnce(page(["b"], "2"))
    .mockReturnValueOnce(inFlight.promise)
    .mockResolvedValue(page(["never"], "0"));
  const { result } = mount();
  await waitFor(() => expect(result.current.loaded).toBe(1));
  act(() => result.current.loadAll());
  await waitFor(() => expect(ipc.keysScan).toHaveBeenCalledTimes(3));
  expect(result.current).toMatchObject({ loading: true, loadingAll: true, loaded: 2 });
  act(() => result.current.stop());
  expect(result.current).toMatchObject({ loading: false, loadingAll: false });
  await act(async () => inFlight.resolve(page(["c"], "3")));
  expect(names(result.current.keys)).toEqual(["a", "b"]);
  expect(ipc.keysScan).toHaveBeenCalledTimes(3);
  // Load more goes on from where the loaded keys end.
  act(() => result.current.loadMore());
  await waitFor(() => expect(result.current.done).toBe(true));
  expect(lastScan().cursor).toBe("2");
});

test("another database starts from zero: its own scan, the page in flight of the old one dropped", async () => {
  const slow = deferred();
  vi.mocked(ipc.keysScan).mockReturnValueOnce(slow.promise).mockResolvedValueOnce(page(["one"], "0"));
  const { result, rerender } = mount("db0");
  rerender({ db: "db1" });
  await waitFor(() => expect(result.current.loaded).toBe(1));
  expect(scans().map((s) => `${s.schema} ${s.cursor}`)).toEqual(["db0 0", "db1 0"]);
  await waitFor(() => expect(result.current.total).toBe(0));
  await act(async () => slow.resolve(page(["zero:1", "zero:2"], "9")));
  expect(names(result.current.keys)).toEqual(["one"]);
  expect(useKeyBrowser.getState().scans.w1).toMatchObject({ schema: "db1", done: true });
  // Back to the first one: from zero again (a workspace holds one database's keys).
  vi.mocked(ipc.keysScan).mockResolvedValueOnce(page(["zero:1"], "0"));
  rerender({ db: "db0" });
  await waitFor(() => expect(names(result.current.keys)).toEqual(["zero:1"]));
  expect(lastScan().cursor).toBe("0");
});

test("hidden (unmounted): Load all stops and the page in flight is dropped; shown again, the keys are there", async () => {
  const inFlight = deferred();
  vi.mocked(ipc.keysScan)
    .mockResolvedValueOnce(page(["a"], "1"))
    .mockReturnValueOnce(inFlight.promise)
    .mockResolvedValue(page(["z"], "0"));
  const first = mount();
  await waitFor(() => expect(first.result.current.loaded).toBe(1));
  act(() => first.result.current.loadAll());
  await waitFor(() => expect(ipc.keysScan).toHaveBeenCalledTimes(2));
  first.unmount();
  await act(async () => inFlight.resolve(page(["b"], "2")));
  expect(names(useKeyBrowser.getState().scans.w1.keys)).toEqual(["a"]);
  expect(ipc.keysScan).toHaveBeenCalledTimes(2);

  // Shown again: the loaded keys, no scan from zero, not loading.
  const again = mount();
  expect(names(again.result.current.keys)).toEqual(["a"]);
  expect(again.result.current).toMatchObject({ loading: false, done: false });
  expect(ipc.keysScan).toHaveBeenCalledTimes(2);
  act(() => again.result.current.loadMore());
  await waitFor(() => expect(again.result.current.done).toBe(true));
  expect(lastScan().cursor).toBe("1");
});

test("a first page dropped by a hide is asked again when the keys are shown", async () => {
  const slow = deferred();
  vi.mocked(ipc.keysScan).mockReturnValueOnce(slow.promise).mockResolvedValueOnce(page(["a"], "0"));
  mount().unmount();
  await act(async () => slow.resolve(page(["late"], "4")));
  expect(useKeyBrowser.getState().scans.w1.keys).toHaveLength(0);
  const again = mount();
  await waitFor(() => expect(names(again.result.current.keys)).toEqual(["a"]));
  expect(scans().map((s) => s.cursor)).toEqual(["0", "0"]);
});

test("a closed or disconnected workspace: its keys are forgotten and its late page is dropped", async () => {
  const slow = deferred();
  vi.mocked(ipc.keysScan).mockResolvedValueOnce(page(["a"], "1")).mockReturnValueOnce(slow.promise);
  const { result } = mount();
  await waitFor(() => expect(result.current.loaded).toBe(1));
  act(() => result.current.loadAll());
  await waitFor(() => expect(ipc.keysScan).toHaveBeenCalledTimes(2));
  // The workspace disconnects while the hook is still mounted (the sidebar goes right after).
  act(() => useWorkspaces.setState({ workspaces: [{ ...workspace, status: "disconnected" }] }));
  expect(useKeyBrowser.getState().scans.w1).toBeUndefined();
  await act(async () => slow.resolve(page(["b"], "2")));
  expect(useKeyBrowser.getState().scans.w1).toBeUndefined();
  expect(result.current).toMatchObject({ loaded: 0, loading: false, loadingAll: false });
  expect(ipc.keysScan).toHaveBeenCalledTimes(2);
});

test("a failed page shows its error; Load more asks the same cursor again", async () => {
  vi.mocked(ipc.keysScan)
    .mockResolvedValueOnce(page(["a"], "7"))
    .mockRejectedValueOnce({ kind: "connectionLost", message: "connection lost" })
    .mockResolvedValueOnce(page(["b"], "0"));
  const { result } = mount();
  await waitFor(() => expect(result.current.loaded).toBe(1));
  act(() => result.current.loadAll());
  await waitFor(() => expect(result.current.error).toBe("connection lost"));
  expect(result.current).toMatchObject({ loading: false, loadingAll: false, loaded: 1 });
  act(() => result.current.loadMore());
  await waitFor(() => expect(result.current.done).toBe(true));
  expect(result.current.error).toBeNull();
  expect(scans().map((s) => s.cursor)).toEqual(["0", "7", "7"]);
});

test("refresh scans again from zero with the same filter and counts the databases again", async () => {
  vi.mocked(ipc.keysScan).mockResolvedValue(page(["a"], "0"));
  const { result } = mount();
  await waitFor(() => expect(result.current.done).toBe(true));
  act(() => result.current.setSearch("a*"));
  await waitFor(() => expect(lastScan().search).toBe("a*"));
  await waitFor(() => expect(result.current.done).toBe(true));
  vi.mocked(ipc.keyspaceList).mockResolvedValue([{ schema: "db0", keys: 7, expires: 0 }]);
  vi.mocked(ipc.keysScan).mockResolvedValue(page(["a", "a2"], "0"));
  act(() => result.current.refresh());
  await waitFor(() => expect(result.current.loaded).toBe(2));
  expect(lastScan()).toEqual({ cursor: "0", search: "a*", kind: null });
  await waitFor(() => expect(result.current.total).toBe(7));
  expect(ipc.keyspaceList).toHaveBeenCalledTimes(2);
  expect(result.current.keyspace).toEqual([{ schema: "db0", keys: 7, expires: 0 }]);
});

test("no database (schema null): nothing is asked", () => {
  const { result } = mount(null);
  expect(ipc.keysScan).not.toHaveBeenCalled();
  expect(result.current).toMatchObject({ loaded: 0, loading: false, total: null });
  act(() => result.current.loadAll());
  act(() => result.current.refresh());
  expect(ipc.keysScan).not.toHaveBeenCalled();
});

test("the databases that cannot be counted: an error, the keys still load", async () => {
  vi.mocked(ipc.keyspaceList).mockRejectedValue({ kind: "query", message: "NOPERM" });
  vi.mocked(ipc.keysScan).mockResolvedValue(page(["a"], "0"));
  const { result } = mount();
  await waitFor(() => expect(result.current.keyspaceError).toBe("NOPERM"));
  await waitFor(() => expect(result.current.loaded).toBe(1));
  expect(result.current.total).toBeNull();
});
