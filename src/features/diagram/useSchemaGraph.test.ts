import { act, renderHook, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { GraphTable, SchemaGraph } from "../../lib/types";
import { useDiagramGraphs } from "../../stores/diagramGraphs";
import {
  MAX_GRAPH_LINKS,
  MAX_GRAPH_NAMES,
  MAX_GRAPH_NOTES,
  MAX_GRAPH_TABLES,
  MAX_MESSAGE_CHARS,
  boundedGraph,
  boundedMessage,
  keepSameGraph,
  useSchemaGraph,
} from "./useSchemaGraph";

vi.mock("../../lib/ipc");

const S = strings.diagram.tab;

const table = (name: string, columns = 1): GraphTable => ({
  name,
  columns: Array.from({ length: columns }, (_, i) => ({ name: `c${i}`, typeName: "int", nullable: false })),
  primaryKey: [],
  uniqueKeys: [],
});
const graph = (over: Partial<SchemaGraph> = {}): SchemaGraph => ({
  schema: "public",
  tables: [table("orders"), table("users")],
  links: [],
  notes: [],
  ...over,
});

/** A promise settled by hand, to hold a call in flight. */
function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const order = (fn: unknown) => vi.mocked(fn as (...a: never[]) => unknown).mock.invocationCallOrder;

/** Session ids in the order they are opened: s1, s2… */
function sessions() {
  let n = 0;
  vi.mocked(ipc.sqlSessionOpen).mockImplementation(async () => `s${++n}`);
}

/** The hook as the diagram tab `tabId` mounts it. */
const mount = (props = { ws: "w1", schema: "public", reload: 0 }, tabId = "d1") =>
  renderHook((p: { ws: string; schema: string; reload: number }) => useSchemaGraph(p.ws, p.schema, p.reload, tabId), {
    initialProps: props,
  });
/** What the store keeps for a tab. */
const kept = (tabId = "d1") => useDiagramGraphs.getState().tabs[tabId];

beforeEach(() => {
  vi.resetAllMocks();
  useDiagramGraphs.setState({ tabs: {} });
  sessions();
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph());
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  vi.mocked(ipc.sqlCancel).mockResolvedValue(undefined);
});

test("opens_reads_and_closes_a_session", async () => {
  const { result } = mount();
  expect(result.current).toMatchObject({ graph: null, loading: true, error: null, cancelled: false });
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current).toMatchObject({ graph: graph(), error: null, cancelled: false });
  // A dedicated session, never the browse connection: opened on the workspace, read, closed.
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  expect(ipc.sqlSessionOpen).toHaveBeenCalledWith("w1");
  expect(ipc.schemaGraph).toHaveBeenCalledTimes(1);
  expect(ipc.schemaGraph).toHaveBeenCalledWith("s1", "public");
  expect(ipc.sqlSessionClose).toHaveBeenCalledTimes(1);
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(order(ipc.schemaGraph)[0]).toBeLessThan(order(ipc.sqlSessionClose)[0]);
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
});

test("cancel_sends_sql_cancel_then_closes", async () => {
  const read = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValue(read.promise);
  const { result } = mount();
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledWith("s1", "public"));
  act(() => result.current.cancel());
  expect(result.current).toMatchObject({ loading: false, cancelled: true, error: null, graph: null });
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  await waitFor(() => expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1"));
  expect(order(ipc.sqlCancel)[0]).toBeLessThan(order(ipc.sqlSessionClose)[0]);
  // The backend ends the read as cancelled: nothing changes, and the session is not closed twice.
  await act(async () => read.reject({ kind: "cancelled", message: "cancelled" }));
  expect(result.current).toMatchObject({ loading: false, cancelled: true, error: null, graph: null });
  expect(ipc.sqlSessionClose).toHaveBeenCalledTimes(1);
  expect(ipc.sqlCancel).toHaveBeenCalledTimes(1);
});

test("a cancelled read that answers anyway is dropped (by request id), and Retry reads again", async () => {
  const first = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValueOnce(first.promise);
  const { result } = mount();
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(1));
  act(() => result.current.cancel());
  act(() => result.current.retry());
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.graph).toEqual(graph());
  expect(ipc.schemaGraph).toHaveBeenLastCalledWith("s2", "public");
  // The first read's late answer: another schema's worth of tables, dropped.
  await act(async () => first.resolve(graph({ tables: [table("late")] })));
  expect(result.current.graph).toEqual(graph());
  expect(result.current).toMatchObject({ loading: false, cancelled: false, error: null });
  expect(vi.mocked(ipc.sqlSessionClose).mock.calls.map((c) => c[0]).sort()).toEqual(["s1", "s2"]);
});

test("unmount_during_open_closes_the_late_session", async () => {
  const opening = deferred<string>();
  vi.mocked(ipc.sqlSessionOpen).mockReturnValue(opening.promise);
  const { unmount } = mount();
  await waitFor(() => expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1));
  unmount();
  // Nothing to cancel or close yet: the session does not exist.
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
  await act(async () => opening.resolve("late"));
  // It is closed at once, and nothing is read on it.
  expect(ipc.sqlSessionClose).toHaveBeenCalledTimes(1);
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("late");
  expect(ipc.schemaGraph).not.toHaveBeenCalled();
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
});

test("the unmount cancels the read in flight and closes its session", async () => {
  const read = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValue(read.promise);
  const errors = vi.spyOn(console, "error").mockImplementation(() => {});
  const { unmount } = mount();
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(1));
  unmount();
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  await waitFor(() => expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1"));
  await act(async () => read.resolve(graph()));
  expect(ipc.sqlSessionClose).toHaveBeenCalledTimes(1);
  // No state update after the unmount.
  expect(errors).not.toHaveBeenCalled();
  errors.mockRestore();
});

test("a session already gone when the read is given up (a disconnect) is not an error", async () => {
  const read = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValue(read.promise);
  vi.mocked(ipc.sqlCancel).mockRejectedValue({ kind: "notFound", message: "unknown session" });
  vi.mocked(ipc.sqlSessionClose).mockRejectedValue({ kind: "notFound", message: "unknown session" });
  const { result } = mount();
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(1));
  act(() => result.current.cancel());
  // The close still follows the failed cancel.
  await waitFor(() => expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1"));
  expect(result.current).toMatchObject({ cancelled: true, error: null });
});

test("reload_key_rereads", async () => {
  const { result, rerender } = mount();
  await waitFor(() => expect(result.current.loading).toBe(false));
  const again = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValue(again.promise);
  rerender({ ws: "w1", schema: "public", reload: 1 });
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(2));
  // A session of its own; the last graph stays while it is read again.
  expect(ipc.schemaGraph).toHaveBeenLastCalledWith("s2", "public");
  expect(result.current).toMatchObject({ loading: true, graph: graph() });
  const next = graph({ tables: [table("orders")] });
  await act(async () => again.resolve(next));
  expect(result.current).toMatchObject({ loading: false, graph: next });
  expect(vi.mocked(ipc.sqlSessionClose).mock.calls.map((c) => c[0])).toEqual(["s1", "s2"]);
  // The same key again reads nothing.
  rerender({ ws: "w1", schema: "public", reload: 1 });
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(2);
});

test("a reload or a retry while a read is in flight does not start a second read", async () => {
  const read = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValue(read.promise);
  const { result, rerender } = mount();
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(1));
  rerender({ ws: "w1", schema: "public", reload: 1 });
  rerender({ ws: "w1", schema: "public", reload: 2 });
  act(() => result.current.retry());
  await act(async () => read.resolve(graph()));
  expect(result.current).toMatchObject({ loading: false, graph: graph() });
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  expect(ipc.schemaGraph).toHaveBeenCalledTimes(1);
  // The read was neither cancelled nor restarted.
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  // Even while the session still opens.
  const opening = deferred<string>();
  vi.mocked(ipc.sqlSessionOpen).mockReturnValue(opening.promise);
  rerender({ ws: "w1", schema: "public", reload: 3 });
  rerender({ ws: "w1", schema: "public", reload: 4 });
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(2);
  await act(async () => opening.resolve("s9"));
  expect(ipc.schemaGraph).toHaveBeenCalledTimes(2);
});

test("error_closes_the_session_and_is_kept", async () => {
  vi.mocked(ipc.schemaGraph).mockRejectedValue({ kind: "connection", message: "connection lost" });
  const { result } = mount();
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current).toMatchObject({
    graph: null,
    cancelled: false,
    error: { kind: "connection", message: "connection lost" },
  });
  expect(ipc.sqlSessionClose).toHaveBeenCalledTimes(1);
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  // Nothing is tried again by itself: the error stays until Retry.
  await act(async () => {});
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph());
  act(() => result.current.retry());
  expect(result.current).toMatchObject({ loading: true, error: null });
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current).toMatchObject({ graph: graph(), error: null });
});

test("a session that cannot open is an error too, with nothing to close", async () => {
  vi.mocked(ipc.sqlSessionOpen).mockRejectedValue({ kind: "connection", message: "too many connections" });
  const { result } = mount();
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.error).toEqual({ kind: "connection", message: "too many connections" });
  expect(ipc.schemaGraph).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
});

test("a failed reread keeps the last graph beside its error", async () => {
  const { result, rerender } = mount();
  await waitFor(() => expect(result.current.loading).toBe(false));
  vi.mocked(ipc.schemaGraph).mockRejectedValue({ kind: "query", message: "permission denied" });
  rerender({ ws: "w1", schema: "public", reload: 1 });
  await waitFor(() => expect(result.current.error).not.toBeNull());
  expect(result.current).toMatchObject({ loading: false, graph: graph(), error: { message: "permission denied" } });
});

test("a read cancelled by the backend is shown as cancelled, not as an error", async () => {
  vi.mocked(ipc.schemaGraph).mockRejectedValue({ kind: "cancelled", message: "cancelled" });
  const { result } = mount();
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current).toMatchObject({ cancelled: true, error: null });
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
});

test("another workspace or schema gives the read up and never shows the old graph", async () => {
  const { result, rerender } = mount();
  await waitFor(() => expect(result.current.loading).toBe(false));
  const other = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValue(other.promise);
  rerender({ ws: "w1", schema: "audit", reload: 0 });
  // At once, before any effect: the graph of `public` is not `audit`'s.
  expect(result.current).toMatchObject({ graph: null, loading: true });
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenLastCalledWith("s2", "audit"));
  // The workspace reconnects under another id while `audit` is read: that read is cancelled.
  rerender({ ws: "w2", schema: "audit", reload: 0 });
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s2");
  await waitFor(() => expect(ipc.sqlSessionOpen).toHaveBeenLastCalledWith("w2"));
  await act(async () => other.resolve(graph({ schema: "audit" })));
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.graph?.schema).toBe("audit");
  expect(vi.mocked(ipc.sqlSessionClose).mock.calls.map((c) => c[0]).sort()).toEqual(["s1", "s2", "s3"]);
});

// ---- The read is kept per tab (a tab switch unmounts the tab) ----

test("a tab shown again shows the graph it read, and asks the backend nothing", async () => {
  const first = mount();
  await waitFor(() => expect(first.result.current.loading).toBe(false));
  expect(kept()).toEqual({ key: "w1\0public", graph: graph(), error: null, cancelled: false });
  first.unmount();
  // Nothing was in flight: leaving cancels nothing.
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  const again = mount();
  // From its first render: the graph, no read.
  expect(again.result.current).toMatchObject({ graph: graph(), loading: false, error: null, cancelled: false });
  await act(async () => {});
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  expect(ipc.schemaGraph).toHaveBeenCalledTimes(1);
  // Reload and Retry still read again.
  const next = graph({ tables: [table("only")] });
  vi.mocked(ipc.schemaGraph).mockResolvedValue(next);
  again.rerender({ ws: "w1", schema: "public", reload: 1 });
  await waitFor(() => expect(again.result.current.graph).toEqual(next));
  act(() => again.result.current.retry());
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(3));
  await waitFor(() => expect(again.result.current.loading).toBe(false));
  // Another tab has its own entry: it reads.
  const other = mount({ ws: "w1", schema: "public", reload: 0 }, "d2");
  expect(other.result.current).toMatchObject({ graph: null, loading: true });
  await waitFor(() => expect(other.result.current.loading).toBe(false));
  expect(ipc.schemaGraph).toHaveBeenCalledTimes(4);
});

test("an error or a cancel is kept too: shown again without a read (no loop), until Retry", async () => {
  vi.mocked(ipc.schemaGraph).mockRejectedValue({ kind: "query", message: "permission denied" });
  const first = mount();
  await waitFor(() => expect(first.result.current.loading).toBe(false));
  first.unmount();
  const again = mount();
  expect(again.result.current).toMatchObject({ loading: false, graph: null, error: { message: "permission denied" } });
  await act(async () => {});
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  // Cancelled by the user: kept as cancelled.
  const read = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValue(read.promise);
  act(() => again.result.current.retry());
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(2));
  act(() => again.result.current.cancel());
  expect(kept()).toEqual({ key: "w1\0public", graph: null, error: null, cancelled: true });
  again.unmount();
  const third = mount();
  expect(third.result.current).toMatchObject({ loading: false, cancelled: true, error: null });
  await act(async () => {});
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(2);
});

test("a first read given up by the unmount keeps nothing: the tab reads when it is shown again", async () => {
  vi.mocked(ipc.schemaGraph).mockReturnValueOnce(new Promise<SchemaGraph>(() => {}));
  const first = mount();
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(1));
  first.unmount();
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  expect(kept()).toBeUndefined();
  const again = mount();
  expect(again.result.current.loading).toBe(true);
  await waitFor(() => expect(again.result.current.loading).toBe(false));
  expect(again.result.current.graph).toEqual(graph());
  // A reread given up by the unmount leaves the graph it had.
  vi.mocked(ipc.schemaGraph).mockReturnValueOnce(new Promise<SchemaGraph>(() => {}));
  again.rerender({ ws: "w1", schema: "public", reload: 1 });
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(3));
  again.unmount();
  expect(kept()).toMatchObject({ graph: graph(), error: null, cancelled: false });
  const third = mount();
  expect(third.result.current).toMatchObject({ graph: graph(), loading: false });
});

test("a graph kept for another workspace id (a reconnect) or a dropped one is read again", async () => {
  const first = mount();
  await waitFor(() => expect(first.result.current.loading).toBe(false));
  first.unmount();
  const reconnected = mount({ ws: "w2", schema: "public", reload: 0 });
  expect(reconnected.result.current).toMatchObject({ graph: null, loading: true });
  await waitFor(() => expect(reconnected.result.current.loading).toBe(false));
  expect(ipc.sqlSessionOpen).toHaveBeenLastCalledWith("w2");
  expect(kept()?.key).toBe("w2\0public");
  reconnected.unmount();
  // The tab closed (the workspaces store drops its entry): a tab of that id starts afresh.
  act(() => useDiagramGraphs.getState().drop("d1"));
  expect(kept()).toBeUndefined();
  const fresh = mount({ ws: "w2", schema: "public", reload: 0 });
  await waitFor(() => expect(fresh.result.current.loading).toBe(false));
  expect(ipc.schemaGraph).toHaveBeenCalledTimes(3);
});

test("an answer that cannot be walked ends the read as an error: Retry and Reload still work", async () => {
  // Not a graph (a backend bug): bounding it throws.
  vi.mocked(ipc.schemaGraph).mockResolvedValueOnce({ schema: "public" } as unknown as SchemaGraph);
  const { result, rerender } = mount();
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.error?.kind).toBe("io");
  expect(result.current.graph).toBeNull();
  // Its session closed, and the read is over: the next ones start.
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  act(() => result.current.retry());
  await waitFor(() => expect(result.current.graph).toEqual(graph()));
  rerender({ ws: "w1", schema: "public", reload: 1 });
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(3));
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(vi.mocked(ipc.sqlSessionClose).mock.calls.map((c) => c[0])).toEqual(["s1", "s2", "s3"]);
});

// ---- What is kept of an answer (the names come from the database) ----

test("a graph within the limits is kept as it is", () => {
  const g = graph({ tables: Array.from({ length: MAX_GRAPH_TABLES }, (_, i) => table(`t${i}`)) });
  expect(boundedGraph(g)).toEqual({ graph: g });
  expect((boundedGraph(g) as { graph: SchemaGraph }).graph).toBe(g);
});

test("more tables than the cap keep no graph and say how many", async () => {
  const over = graph({ tables: Array.from({ length: MAX_GRAPH_TABLES + 1 }, (_, i) => table(`t${i}`, 0)) });
  expect(boundedGraph(over)).toEqual({
    error: { kind: "invalid", message: S.tooManyTables(MAX_GRAPH_TABLES + 1, MAX_GRAPH_TABLES) },
  });
  expect(S.tooManyTables(2001, 2000)).toBe("This schema has 2,001 tables; diagrams show up to 2,000.");
  vi.mocked(ipc.schemaGraph).mockResolvedValue(over);
  const { result } = mount();
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.graph).toBeNull();
  expect(result.current.error?.message).toBe(S.tooManyTables(MAX_GRAPH_TABLES + 1, MAX_GRAPH_TABLES));
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
});

test("more names or relationships than a diagram holds keep no graph", () => {
  const wide = graph({ tables: [table("a", MAX_GRAPH_NAMES), table("b", 1)] });
  expect(boundedGraph(wide)).toEqual({ error: { kind: "invalid", message: S.tooLarge } });
  const keys = graph({ tables: [{ ...table("a"), uniqueKeys: Array.from({ length: MAX_GRAPH_NAMES }, () => ["c0"]) }] });
  expect(boundedGraph(keys)).toEqual({ error: { kind: "invalid", message: S.tooLarge } });
  const link = {
    name: "fk",
    table: "orders",
    columns: ["c0"],
    refSchema: null,
    refTable: "users",
    refColumns: ["c0"],
    onUpdate: "NO ACTION",
    onDelete: "NO ACTION",
  };
  const linked = graph({ links: Array.from({ length: MAX_GRAPH_LINKS + 1 }, () => link) });
  expect(boundedGraph(linked)).toEqual({ error: { kind: "invalid", message: S.tooLarge } });
  expect(boundedGraph(graph({ links: [link] }))).toEqual({ graph: graph({ links: [link] }) });
});

test("notes and messages are cut to what the tab keeps", async () => {
  const long = "x".repeat(MAX_MESSAGE_CHARS + 50);
  expect(boundedMessage("short")).toBe("short");
  expect(boundedMessage(long)).toBe("x".repeat(MAX_MESSAGE_CHARS) + S.ellipsis);
  // Cut between characters, never inside one.
  const emoji = "😀".repeat(MAX_MESSAGE_CHARS + 1);
  expect(boundedMessage(emoji)).toBe("😀".repeat(MAX_MESSAGE_CHARS) + S.ellipsis);
  const noted = graph({
    notes: Array.from({ length: MAX_GRAPH_NOTES + 5 }, () => ({
      kind: "columnsUnreadable" as const,
      table: "vt",
      message: long,
    })),
  });
  const bounded = boundedGraph(noted);
  if (!("graph" in bounded)) throw new Error("the graph is kept");
  expect(bounded.graph.notes).toHaveLength(MAX_GRAPH_NOTES);
  expect(bounded.graph.notes[0].message).toBe(boundedMessage(long));
  expect(bounded.graph.tables).toBe(noted.tables);
  // An error message quoting a huge name is cut in the state.
  vi.mocked(ipc.schemaGraph).mockRejectedValue({ kind: "notFound", message: `schema ${long} not found` });
  const { result } = mount();
  await waitFor(() => expect(result.current.loading).toBe(false));
  expect(result.current.error?.kind).toBe("notFound");
  expect(Array.from(result.current.error?.message ?? "")).toHaveLength(MAX_MESSAGE_CHARS + 1);
});

// ---- keepSameGraph (Task 10): no string of the whole graph is built ----

function atTheCaps(variant = ""): SchemaGraph {
  const tables = Array.from({ length: 2000 }, (_, i) => ({
    name: `table_${i}`,
    columns: Array.from({ length: 70 }, (_, c) => ({ name: `column_${c}${variant}`, typeName: "text", nullable: c % 2 === 0 })),
    primaryKey: ["column_0"],
    uniqueKeys: [["column_1"]],
  }));
  const links = Array.from({ length: 25_000 }, (_, i) => ({
    name: `fk_${i}`,
    table: `table_${i % 2000}`,
    columns: ["column_2"],
    refSchema: null,
    refTable: `table_${(i * 7) % 2000}`,
    refColumns: ["column_0"],
    onUpdate: "NO ACTION",
    onDelete: "CASCADE",
  }));
  return { schema: "public", tables, links, notes: [] };
}

test("keep_same_graph_walks_to_the_first_difference_without_building_strings", () => {
  const a = atTheCaps();
  const same = atTheCaps();
  const stringify = vi.spyOn(JSON, "stringify");
  const all = { count: 0 };
  expect(keepSameGraph(a, same, all)).toBe(a);
  // Every value once (about 2,000 × 70 × 4 + 25,000 × 8), nothing serialised.
  expect(all.count).toBeGreaterThan(500_000);
  expect(all.count).toBeLessThan(2_000_000);
  // A difference in the first table ends the walk there.
  const early = atTheCaps();
  early.tables[0].columns[0] = { ...early.tables[0].columns[0], typeName: "int" };
  const first = { count: 0 };
  expect(keepSameGraph(a, early, first)).toBe(early);
  expect(first.count).toBeLessThan(50);
  // A difference in the last link is found, and a shape that differs is not equal.
  const late = atTheCaps();
  late.links[24_999] = { ...late.links[24_999], onDelete: "RESTRICT" };
  expect(keepSameGraph(a, late)).toBe(late);
  expect(keepSameGraph(a, { ...atTheCaps(), notes: [{ kind: "columnsUnreadable", table: "t", message: "m" }] }).notes).toHaveLength(1);
  expect(stringify).not.toHaveBeenCalled();
  stringify.mockRestore();
});
