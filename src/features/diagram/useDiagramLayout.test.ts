import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { SchemaGraph } from "../../lib/types";
import { useDiagramViews } from "../../stores/diagramViews";
import type { LayoutInput, LayoutResult } from "./layout";
import { buildModel, type Measure } from "./model";
import { runLayout } from "./runLayout";
import type { DiagramModel } from "./types";
import { layoutInput, MEASURE_SLICE, mergePositions, type SavedPlaces, sizesOf, useDiagramLayout } from "./useDiagramLayout";

vi.mock("./runLayout");

const FONTS = { name: "600 13px ui", row: "12px ui" };
/** 7 px per character, whatever the font. */
const measure: Measure = (text) => text.length * 7;

const graph = (names: string[]): SchemaGraph => ({
  schema: "public",
  tables: names.map((name) => ({
    name,
    columns: [
      { name: "id", typeName: "integer", nullable: false },
      { name: "a_rather_long_description_column", typeName: "character varying(255)", nullable: true },
      { name: "parent_id", typeName: "integer", nullable: true },
      { name: "notes", typeName: "text", nullable: true },
    ],
    primaryKey: ["id"],
    uniqueKeys: [],
  })),
  links: [
    {
      name: "fk",
      table: names[0],
      columns: ["parent_id"],
      refSchema: null,
      refTable: names[1] ?? names[0],
      refColumns: ["id"],
      onUpdate: "NO ACTION",
      onDelete: "NO ACTION",
    },
  ],
  notes: [],
});

interface Run {
  input: LayoutInput;
  signal: AbortSignal;
  resolve: (r: LayoutResult) => void;
  reject: (e: unknown) => void;
}
let runs: Run[] = [];

/** A result placing every node of a run in a row. */
const resultOf = (input: LayoutInput): LayoutResult => {
  const positions: LayoutResult["positions"] = Object.create(null);
  input.nodes.forEach((n, i) => {
    positions[n.id] = { x: i * 400, y: 0 };
  });
  return { positions, stats: { components: 1, layers: 1, dummies: 0 } };
};

beforeEach(() => {
  vi.resetAllMocks();
  runs = [];
  useDiagramViews.setState({ views: new Map() });
  vi.mocked(runLayout).mockImplementation(
    (input, signal) =>
      new Promise<LayoutResult>((resolve, reject) => {
        runs.push({ input, signal, resolve, reject });
      }),
  );
});

afterEach(() => {
  vi.useRealTimers();
});

/** A model of `n` tables of two columns, without links (built directly: the sizes are what matter). */
const bigModel = (n: number): DiagramModel => ({
  schema: "public",
  nodes: Array.from({ length: n }, (_, i) => ({
    id: `t${i}`,
    kind: "table" as const,
    schema: "public",
    name: `t${i}`,
    rows: [
      { name: "id", type: "integer", pk: true, fk: false, nullable: false },
      { name: "note", type: "text", pk: false, fk: false, nullable: true },
    ],
    moreRows: 0,
  })),
  edges: [],
});

const hook = (model: DiagramModel | null, tabId = "d1") =>
  renderHook(({ m }) => useDiagramLayout(m, tabId, FONTS, measure), { initialProps: { m: model } });

test("layout_is_aborted_when_the_graph_changes", async () => {
  const first = buildModel(graph(["orders", "users"]), { keysOnly: false });
  const second = buildModel(graph(["orders", "users", "lines"]), { keysOnly: false });
  const view = hook(first);
  expect(view.result.current).toMatchObject({ laying: true, positions: null });
  expect(runs).toHaveLength(1);
  view.rerender({ m: second });
  // The old run is given up (its worker terminated by runLayout), a new one starts.
  expect(runs[0].signal.aborted).toBe(true);
  expect(runs).toHaveLength(2);
  // The old run's late answer is dropped by its run id.
  await act(async () => runs[0].resolve(resultOf(runs[0].input)));
  expect(view.result.current.positions).toBeNull();
  expect(view.result.current.laying).toBe(true);
  await act(async () => runs[1].resolve(resultOf(runs[1].input)));
  expect(view.result.current.laying).toBe(false);
  expect(Object.keys(view.result.current.positions!).sort()).toEqual(["lines", "orders", "users"]);
  // A rejection of an aborted run is not an error either.
  await act(async () => runs[0].reject(new DOMException("aborted", "AbortError")));
  expect(view.result.current).toMatchObject({ failed: false, cancelled: false });
});

test("unmount_aborts_the_run_and_ignores_its_answer", async () => {
  const model = buildModel(graph(["orders", "users"]), { keysOnly: false });
  const view = hook(model);
  view.unmount();
  expect(runs[0].signal.aborted).toBe(true);
  await act(async () => runs[0].resolve(resultOf(runs[0].input)));
  // Nothing was kept from a run given up.
  expect(useDiagramViews.getState().views.get("d1")?.layout ?? null).toBeNull();
});

test("sizes_follow_keys_only", async () => {
  const g = graph(["orders", "users"]);
  const all = buildModel(g, { keysOnly: false });
  const keys = buildModel(g, { keysOnly: true });
  const view = hook(all);
  await act(async () => runs[0].resolve(resultOf(runs[0].input)));
  const full = view.result.current.sizes.get("orders")!;
  view.rerender({ m: keys });
  expect(view.result.current.laying).toBe(true);
  await act(async () => runs[1].resolve(resultOf(runs[1].input)));
  const keysOnly = view.result.current.sizes.get("orders")!;
  // Fewer rows (two columns become one "+ 2 more columns" row), and the long column no
  // longer sets the width.
  expect(keysOnly.h).toBeLessThan(full.h);
  expect(keysOnly.w).toBeLessThan(full.w);
  // The worker is sent those sizes, and nothing of the schema but ids and links.
  expect(runs[1].input).toEqual(layoutInput(keys, sizesOf(keys, FONTS, measure)));
  expect(JSON.stringify(runs[1].input)).not.toContain("description");
});

test("the_layout_survives_a_remount_and_runs_nothing_again", async () => {
  const model = buildModel(graph(["orders", "users"]), { keysOnly: false });
  const view = hook(model);
  await act(async () => runs[0].resolve(resultOf(runs[0].input)));
  const positions = view.result.current.positions;
  // A user's move kept in the store survives too.
  act(() => {
    const layout = useDiagramViews.getState().getView("d1").layout!;
    const moved = Object.assign(Object.create(null), layout.positions, { orders: { x: -5, y: 7 } });
    useDiagramViews.getState().setView("d1", { layout: { ...layout, positions: moved } });
  });
  view.unmount();
  // A tab switch and back: the same model (the graph is kept per tab), the same layout.
  const again = hook(model);
  expect(runs).toHaveLength(1);
  expect(again.result.current.laying).toBe(false);
  expect(again.result.current.positions).not.toBe(positions);
  expect(again.result.current.positions!.orders).toEqual({ x: -5, y: 7 });
  // Another tab's layout is not this one's.
  const other = hook(model, "d2");
  expect(other.result.current.laying).toBe(true);
  expect(runs).toHaveLength(2);
});

test("a_failed_run_is_an_error_with_retry_never_an_unhandled_rejection", async () => {
  const model = buildModel(graph(["orders", "users"]), { keysOnly: false });
  const view = hook(model);
  // A worker that died, a request that could not be cloned (#446): runLayout rejects.
  await act(async () => runs[0].reject(new DOMException("could not be cloned", "DataCloneError")));
  expect(view.result.current).toMatchObject({ laying: false, failed: true, cancelled: false, positions: null });
  // No loop: nothing runs again by itself.
  view.rerender({ m: model });
  expect(runs).toHaveLength(1);
  act(() => view.result.current.retry());
  expect(view.result.current).toMatchObject({ laying: true, failed: false });
  expect(runs).toHaveLength(2);
  await act(async () => runs[1].resolve(resultOf(runs[1].input)));
  expect(view.result.current).toMatchObject({ laying: false, failed: false });
  expect(view.result.current.positions).not.toBeNull();
});

test("cancel_stops_the_run_and_retry_starts_one", async () => {
  const model = buildModel(graph(["orders", "users"]), { keysOnly: false });
  const view = hook(model);
  act(() => view.result.current.cancel());
  expect(runs[0].signal.aborted).toBe(true);
  expect(view.result.current).toMatchObject({ laying: false, cancelled: true, failed: false });
  await act(async () => runs[0].reject(new DOMException("aborted", "AbortError")));
  expect(view.result.current.cancelled).toBe(true);
  act(() => view.result.current.retry());
  expect(view.result.current).toMatchObject({ laying: true, cancelled: false });
  await act(async () => runs[1].resolve(resultOf(runs[1].input)));
  expect(view.result.current.laying).toBe(false);
});

test("tables_named_like_object_members_are_laid_out", async () => {
  const model = buildModel(graph(["__proto__", "constructor"]), { keysOnly: false });
  const view = hook(model);
  // The worker's answer is a structured clone: an ordinary object with an own `__proto__`.
  const clone = structuredClone(resultOf(runs[0].input));
  await act(async () => runs[0].resolve(clone));
  const positions = view.result.current.positions!;
  expect(Object.getPrototypeOf(positions)).toBeNull();
  expect(Object.keys(positions).sort()).toEqual(["__proto__", "constructor"]);
  expect(positions.__proto__).toEqual({ x: 0, y: 0 });
  expect(view.result.current.sizes.has("__proto__")).toBe(true);
});

test("no_model_no_run", () => {
  const view = hook(null);
  expect(view.result.current).toMatchObject({ laying: false, positions: null, failed: false });
  expect(runs).toHaveLength(0);
});

test("a_big_schema_is_measured_in_slices_then_laid_out", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  const counted = vi.fn(measure);
  const n = MEASURE_SLICE * 2 + 50;
  const model = bigModel(n);
  const view = renderHook(() => useDiagramLayout(model, "d1", FONTS, counted));
  // The first slice in the effect; the rest in later tasks: nothing sent to the worker yet.
  expect(view.result.current.laying).toBe(true);
  expect(runs).toHaveLength(0);
  const perTable = counted.mock.calls.length / MEASURE_SLICE;
  expect(perTable).toBe(3);
  await act(async () => void vi.runOnlyPendingTimers());
  expect(counted.mock.calls.length).toBe(perTable * MEASURE_SLICE * 2);
  expect(runs).toHaveLength(0);
  await act(async () => void vi.runOnlyPendingTimers());
  // All measured, in model order: then the one worker run, with every table.
  expect(runs).toHaveLength(1);
  expect(runs[0].input.nodes).toHaveLength(n);
  expect(runs[0].input).toEqual(layoutInput(model, sizesOf(model, FONTS, measure)));
});

test("cancel_while_measuring_never_starts_the_layout", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  const counted = vi.fn(measure);
  const model = bigModel(MEASURE_SLICE * 3);
  const view = renderHook(() => useDiagramLayout(model, "d1", FONTS, counted));
  const measured = counted.mock.calls.length;
  act(() => view.result.current.cancel());
  expect(view.result.current).toMatchObject({ laying: false, cancelled: true });
  await act(async () => void vi.runAllTimers());
  // No slice measured after the cancel, no worker ever started.
  expect(counted.mock.calls.length).toBe(measured);
  expect(runLayout).not.toHaveBeenCalled();
  // Retry measures from the start, then lays out.
  act(() => view.result.current.retry());
  await act(async () => void vi.runAllTimers());
  expect(runs).toHaveLength(1);
  expect(runs[0].input.nodes).toHaveLength(MEASURE_SLICE * 3);

  // Unmounting while measuring stops it too.
  vi.mocked(runLayout).mockClear();
  useDiagramViews.setState({ views: new Map() });
  const other = renderHook(() => useDiagramLayout(bigModel(MEASURE_SLICE * 3), "d2", FONTS, measure));
  other.unmount();
  await act(async () => void vi.runAllTimers());
  expect(runLayout).not.toHaveBeenCalled();
});

// ---- Saved positions (Task 10) ----

const points = (o: Record<string, [number, number]>): Record<string, { x: number; y: number }> => {
  const out = Object.create(null) as Record<string, { x: number; y: number }>;
  for (const [k, [x, y]] of Object.entries(o)) out[k] = { x, y };
  return out;
};
const savedOf = (o: Record<string, [number, number]>, over: Partial<SavedPlaces> = {}): SavedPlaces => ({
  positions: points(o),
  viewport: { x: 5, y: 6, zoom: 0.5 },
  sizes: null,
  ...over,
});
const hookWith = (model: DiagramModel, saved: () => SavedPlaces | null) =>
  renderHook(({ m }) => useDiagramLayout(m, "d1", FONTS, measure, saved), { initialProps: { m: model } });
const overlaps = (
  a: { x: number; y: number; w: number; h: number },
  b: { x: number; y: number; w: number; h: number },
) => a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;

test("saved_positions_skip_the_full_layout", async () => {
  const model = buildModel(graph(["orders", "users"]), { keysOnly: false });
  const view = hookWith(model, () => savedOf({ orders: [10, 20], users: [900, 20] }));
  await act(async () => {});
  // No worker, no cancel to offer: the boxes were measured and the saved places used.
  expect(runs).toHaveLength(0);
  expect(view.result.current).toMatchObject({ laying: false, failed: false, cancelled: false });
  expect(view.result.current.positions).toEqual({ orders: { x: 10, y: 20 }, users: { x: 900, y: 20 } });
  const entry = useDiagramViews.getState().getView("d1");
  // The saved view is the one shown, not a fit; nothing to announce.
  expect(entry.viewport).toEqual({ x: 5, y: 6, zoom: 0.5 });
  expect(entry.layout?.notice ?? null).toBeNull();
});

test("new_tables_are_placed_without_overlap_and_announced", async () => {
  const model = buildModel(graph(["orders", "users", "lines", "zeta"]), { keysOnly: false });
  const view = hookWith(model, () => savedOf({ orders: [0, 0], users: [500, 0] }));
  await act(async () => {});
  expect(runs).toHaveLength(0);
  const { positions, sizes } = view.result.current;
  expect(positions!.orders).toEqual({ x: 0, y: 0 });
  const rect = (id: string) => ({ ...positions![id], ...sizes.get(id)! });
  const ids = Object.keys(positions!);
  expect(ids.sort()).toEqual(["lines", "orders", "users", "zeta"]);
  for (const a of ids) for (const b of ids) if (a < b) expect(overlaps(rect(a), rect(b))).toBe(false);
  // Right of what was saved, and said once (by the entry the tab reads then clears).
  expect(positions!.lines.x).toBeGreaterThan(rect("users").x + rect("users").w);
  expect(useDiagramViews.getState().getView("d1").layout?.notice).toEqual({ placed: 2, separated: 0 });
});

test("dropped_tables_are_forgotten", async () => {
  const model = buildModel(graph(["orders", "users"]), { keysOnly: false });
  const view = hookWith(model, () => savedOf({ orders: [0, 0], users: [500, 0], gone: [900, 0] }));
  await act(async () => {});
  expect(Object.keys(view.result.current.positions!).sort()).toEqual(["orders", "users"]);
  const sizes = sizesOf(model, FONTS, measure);
  expect(mergePositions(points({ a: [0, 0], b: [1, 1] }), sizes, ["a"]).dropped).toEqual(["b"]);
});

test("a_saved_layout_of_other_tables_is_laid_out_in_full", async () => {
  const model = buildModel(graph(["orders", "users"]), { keysOnly: false });
  hookWith(model, () => savedOf({ nothing: [0, 0], here: [1, 1] }));
  await act(async () => {});
  expect(runs).toHaveLength(1);
});

test("saved_boxes_that_changed_size_and_now_collide_are_re_placed", async () => {
  const g = graph(["orders", "users"]);
  const full = buildModel(g, { keysOnly: false });
  const sizes = sizesOf(full, FONTS, measure);
  const h = sizes.get("orders")!.h;
  // Saved one under the other, tightly, with small boxes (Keys only, fewer columns, another font).
  const saved = points({ orders: [0, 0], users: [0, 40] });
  const small = { orders: { w: 160, h: 28 }, users: { w: 160, h: 28 } };
  expect(h).toBeGreaterThan(40);
  const merged = mergePositions(saved, sizes, ["orders", "users"], small);
  expect(merged.separated).toEqual(["users"]);
  expect(merged.positions.orders).toEqual({ x: 0, y: 0 });
  const a = { ...merged.positions.orders, ...sizes.get("orders")! };
  const b = { ...merged.positions.users, ...sizes.get("users")! };
  expect(overlaps(a, b)).toBe(false);
  // Sizes unknown: every box is checked too.
  expect(mergePositions(saved, sizes, ["orders", "users"], null).separated).toEqual(["users"]);
  // Boxes of the size they were saved with stay where the user left them, even a deliberate overlap.
  const same = { orders: sizes.get("orders")!, users: sizes.get("users")! };
  expect(mergePositions(saved, sizes, ["orders", "users"], same).positions.users).toEqual({ x: 0, y: 40 });
  expect(mergePositions(saved, sizes, ["orders", "users"]).positions.users).toEqual({ x: 0, y: 40 });
  // A box that did not change keeps its place over one that grew: the grown one moves.
  const mixed = mergePositions(saved, sizes, ["orders", "users"], { orders: sizes.get("orders")!, users: small.users });
  expect(mixed.positions.orders).toEqual({ x: 0, y: 0 });
  expect(mixed.separated).toEqual(["users"]);
  // Through the hook, said once.
  hookWith(full, () => savedOf({ orders: [0, 0], users: [0, 40] }, { sizes: small }));
  await act(async () => {});
  expect(useDiagramViews.getState().getView("d1").layout?.notice).toEqual({ placed: 0, separated: 1 });
});

test("names_that_are_object_members_merge_correctly", () => {
  const sizes = new Map([["__proto__", { w: 160, h: 50 }], ["constructor", { w: 160, h: 50 }], ["new", { w: 160, h: 50 }]]);
  const saved = JSON.parse('{"__proto__":[0,0],"constructor":[300,0]}') as Record<string, [number, number]>;
  const merged = mergePositions(points(saved), sizes, [
    "__proto__",
    "constructor",
    "new",
  ]);
  expect(Object.getPrototypeOf(merged.positions)).toBeNull();
  expect(merged.positions.constructor).toEqual({ x: 300, y: 0 });
  expect(merged.placed).toEqual(["new"]);
});

test("a_cancel_while_measuring_a_saved_layout_stays_coherent", async () => {
  vi.useFakeTimers();
  const model = bigModel(MEASURE_SLICE * 2 + 1);
  const saved = savedOf(Object.fromEntries(model.nodes.map((n, i) => [n.id, [i * 5, 0] as [number, number]])));
  const view = hookWith(model, () => saved);
  expect(view.result.current.laying).toBe(true);
  act(() => view.result.current.cancel());
  await act(async () => {
    await vi.advanceTimersByTimeAsync(50);
  });
  expect(view.result.current).toMatchObject({ cancelled: true, laying: false, positions: null });
  expect(runs).toHaveLength(0);
  // Retry uses the saved places again, no worker.
  act(() => view.result.current.retry());
  await act(async () => {
    await vi.advanceTimersByTimeAsync(50);
  });
  expect(view.result.current.positions).not.toBeNull();
  expect(runs).toHaveLength(0);
});

test("another_tab_saving_the_same_schema_does_not_lay_this_one_out_again", async () => {
  const model = buildModel(graph(["orders", "users"]), { keysOnly: false });
  let saved = savedOf({ orders: [0, 0], users: [500, 0] });
  const view = hookWith(model, () => saved);
  await act(async () => {});
  const before = view.result.current.positions;
  saved = savedOf({ orders: [7, 7], users: [8, 8] });
  view.rerender({ m: model });
  expect(view.result.current.positions).toBe(before);
});
