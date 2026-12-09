import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { MAX_ZOOM } from "../features/diagram/metrics";
import {
  DIAGRAM_LAYOUT_SAVE_MS,
  DIAGRAM_LAYOUTS_KEY,
  MAX_DIAGRAM_LAYOUTS,
  MAX_ENTRY_CHARS,
  MAX_SAVED_NAME,
  MAX_SAVED_POSITIONS,
  MAX_TOTAL_CHARS,
  diagramLayoutKey,
  diagramLayoutsSaveFailed,
  flushDiagramLayouts,
  loadDiagramLayouts,
  pointsOf,
  sizesOfLayout,
  serializeDiagramLayouts,
  useDiagramLayouts,
} from "./diagramLayouts";

const KEY = diagramLayoutKey("c1", "app", "public");
const VIEW = { x: 10, y: 20, zoom: 1.5 };
const store = () => useDiagramLayouts.getState();
const stored = () => JSON.parse(localStorage.getItem(DIAGRAM_LAYOUTS_KEY) ?? "null");

beforeEach(() => {
  vi.useFakeTimers();
  localStorage.clear();
  useDiagramLayouts.setState({ layouts: new Map() });
  flushDiagramLayouts();
  localStorage.clear();
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
});

test("nothing_saved_before_a_move", () => {
  const set = vi.spyOn(Storage.prototype, "setItem");
  // The view alone saves nothing for a diagram whose tables were never moved.
  store().setViewport(KEY, VIEW);
  vi.advanceTimersByTime(5 * DIAGRAM_LAYOUT_SAVE_MS);
  expect(set).not.toHaveBeenCalled();
  expect(store().get(KEY)).toBeUndefined();
});

test("positions_saved_after_a_move_debounced", () => {
  const set = vi.spyOn(Storage.prototype, "setItem");
  store().setPositions(KEY, { a: { x: 1.4, y: 2.6 } }, { viewport: VIEW, keysOnly: false });
  vi.advanceTimersByTime(DIAGRAM_LAYOUT_SAVE_MS - 1);
  expect(set).not.toHaveBeenCalled();
  // Another change restarts the wait: one write for both.
  store().setPositions(KEY, { a: { x: 3, y: 4 }, b: { x: 5, y: 6 } });
  vi.advanceTimersByTime(DIAGRAM_LAYOUT_SAVE_MS - 1);
  expect(set).not.toHaveBeenCalled();
  vi.advanceTimersByTime(1);
  expect(set).toHaveBeenCalledTimes(1);
  expect(stored()).toEqual({
    v: 1,
    layouts: [[KEY, { positions: { a: [3, 4], b: [5, 6] }, viewport: VIEW, keysOnly: false }]],
  });
});

test("viewport_saved_and_restored", () => {
  store().setPositions(KEY, { a: { x: 0, y: 0 } });
  store().setViewport(KEY, VIEW);
  flushDiagramLayouts();
  const loaded = loadDiagramLayouts().get(KEY);
  expect(loaded?.viewport).toEqual(VIEW);
  expect(pointsOf(loaded)).toEqual({ a: { x: 0, y: 0 } });
});

test("flushed_on_pagehide", () => {
  store().setPositions(KEY, { a: { x: 1, y: 2 } });
  expect(localStorage.getItem(DIAGRAM_LAYOUTS_KEY)).toBeNull();
  window.dispatchEvent(new Event("pagehide"));
  expect(stored().layouts).toHaveLength(1);
  // The timer that was waiting writes nothing more.
  const set = vi.spyOn(Storage.prototype, "setItem");
  vi.advanceTimersByTime(2 * DIAGRAM_LAYOUT_SAVE_MS);
  expect(set).not.toHaveBeenCalled();
});

test("broken_storage_gives_defaults", () => {
  localStorage.setItem(DIAGRAM_LAYOUTS_KEY, "{not json");
  expect(loadDiagramLayouts().size).toBe(0);
  localStorage.setItem(DIAGRAM_LAYOUTS_KEY, JSON.stringify({ v: 2, layouts: [] }));
  expect(loadDiagramLayouts().size).toBe(0);
  vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
    throw new Error("blocked");
  });
  expect(loadDiagramLayouts().size).toBe(0);
  // A write that throws (quota, blocked): nothing escapes, the session keeps its layout.
  vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new DOMException("quota", "QuotaExceededError");
  });
  store().setPositions(KEY, { a: { x: 1, y: 2 } });
  expect(() => vi.advanceTimersByTime(DIAGRAM_LAYOUT_SAVE_MS)).not.toThrow();
  expect(diagramLayoutsSaveFailed()).toBe(true);
  expect(store().get(KEY)?.positions?.a).toEqual([1, 2]);
});

test("invalid_entries_are_dropped", () => {
  const ok = { positions: { a: [1, 2] }, viewport: VIEW };
  const bad = [
    { positions: { a: [Number.NaN, 2] }, viewport: VIEW },
    { positions: { a: [1e12, 2] }, viewport: VIEW },
    { positions: { a: [1] }, viewport: VIEW },
    { positions: { a: ["1", "2"] }, viewport: VIEW },
    { positions: [[1, 2]], viewport: VIEW },
    { positions: { a: [1, 2] }, viewport: { x: 0, y: 0, zoom: MAX_ZOOM * 2 } },
    { positions: { a: [1, 2] }, viewport: { x: 0, y: 0, zoom: 0 } },
    { positions: { a: [1, 2] }, viewport: { x: null, y: 0, zoom: 1 } },
    { positions: { a: [1, 2] }, viewport: VIEW, keysOnly: "yes" },
    { positions: { ["n".repeat(MAX_SAVED_NAME + 1)]: [1, 2] }, viewport: VIEW },
    { viewport: null },
    "text",
    null,
  ];
  localStorage.setItem(
    DIAGRAM_LAYOUTS_KEY,
    JSON.stringify({
      v: 1,
      layouts: [
        ["good", { ...ok, unknown: { deep: 1 } }],
        ...bad.map((b, i) => [`bad${i}`, b]),
        [7, ok],
        "nope",
        ["k".repeat(5000), ok],
      ],
    }),
  );
  const loaded = loadDiagramLayouts();
  expect([...loaded.keys()]).toEqual(["good"]);
  // Unknown keys are ignored, not carried.
  expect(loaded.get("good")).toEqual({ positions: { a: [1, 2] }, viewport: VIEW });
});

test("table_names_that_are_object_members_round_trip", () => {
  const names = ["__proto__", "constructor", "toString", "hasOwnProperty"];
  const positions = Object.create(null) as Record<string, { x: number; y: number }>;
  names.forEach((n, i) => {
    positions[n] = { x: i, y: -i };
  });
  store().setPositions(KEY, positions);
  flushDiagramLayouts();
  const loaded = loadDiagramLayouts().get(KEY)!;
  expect(Object.getPrototypeOf(loaded.positions)).toBeNull();
  expect(Object.keys(loaded.positions!).sort()).toEqual([...names].sort());
  const points = pointsOf(loaded)!;
  expect(Object.getPrototypeOf(points)).toBeNull();
  expect(points.__proto__).toEqual({ x: 0, y: 0 });
  expect(points.constructor).toEqual({ x: 1, y: -1 });
  // Nothing leaked into Object.prototype.
  expect(({} as Record<string, unknown>).x).toBeUndefined();
});

test("keeps_the_50_most_recently_changed", () => {
  for (let i = 0; i < MAX_DIAGRAM_LAYOUTS + 5; i++) store().setPositions(`k${i}`, { a: { x: i, y: 0 } });
  // Touching an old one makes it the newest.
  store().setPositions("k5", { a: { x: 99, y: 0 } });
  expect(store().layouts.size).toBe(MAX_DIAGRAM_LAYOUTS);
  expect(store().get("k4")).toBeUndefined();
  expect(store().get("k5")).toBeDefined();
  flushDiagramLayouts();
  const keys = stored().layouts.map((e: [string]) => e[0]);
  expect(keys).toHaveLength(MAX_DIAGRAM_LAYOUTS);
  expect(keys.at(-1)).toBe("k5");
  expect(keys[0]).toBe("k6");
});

test("keyed_by_connection_database_and_schema", () => {
  const keys = [
    diagramLayoutKey("c1", "app", "public"),
    diagramLayoutKey("c2", "app", "public"),
    diagramLayoutKey("c1", "other", "public"),
    diagramLayoutKey("c1", null, "public"),
    diagramLayoutKey("c1", "app", "sales"),
  ];
  expect(new Set(keys).size).toBe(5);
  // Names that look alike do not collide.
  expect(diagramLayoutKey("a", "b,c", "d")).not.toBe(diagramLayoutKey("a", "b", "c,d"));
  // A variant (Task 11's Neighbours) is another slot and never the full diagram's.
  const full = diagramLayoutKey("c1", "app", "public");
  expect(diagramLayoutKey("c1", "app", "public", "neighbours")).not.toBe(full);
  store().setPositions(full, { a: { x: 1, y: 1 } });
  store().setPositions(diagramLayoutKey("c1", "app", "public", "neighbours"), { a: { x: 9, y: 9 } });
  expect(store().get(full)?.positions?.a).toEqual([1, 1]);
});

test("reset_forgets_one_layout_and_writes_the_rest", () => {
  store().setPositions(KEY, { a: { x: 1, y: 1 } });
  store().setPositions("other", { a: { x: 2, y: 2 } });
  flushDiagramLayouts();
  store().reset(KEY);
  expect(store().get(KEY)).toBeUndefined();
  flushDiagramLayouts();
  expect(stored().layouts.map((e: [string]) => e[0])).toEqual(["other"]);
});

test("a_deleted_connections_layouts_are_removed", () => {
  store().setPositions(diagramLayoutKey("gone", "app", "public"), { a: { x: 1, y: 1 } });
  store().setPositions(diagramLayoutKey("gone", null, "sales", "neighbours"), { a: { x: 1, y: 1 } });
  store().setPositions(diagramLayoutKey("kept", "app", "public"), { a: { x: 1, y: 1 } });
  store().setPositions("not json", { a: { x: 1, y: 1 } });
  store().forgetConnection("gone");
  expect([...store().layouts.keys()]).toEqual([diagramLayoutKey("kept", "app", "public"), "not json"]);
  flushDiagramLayouts();
  expect(stored().layouts).toHaveLength(2);
});

test("the_worst_case_is_bounded_in_bytes", () => {
  // 2,000 tables and as many ghosts, every name at the cap, every control char escaped.
  const positions: Record<string, { x: number; y: number }> = {};
  for (let i = 0; i < MAX_SAVED_POSITIONS; i++) {
    positions[`${i}`.padStart(6, "0") + "\u0001".repeat(MAX_SAVED_NAME - 6)] = { x: -9_999_999, y: -9_999_999 };
  }
  store().setPositions(KEY, positions);
  expect(store().get(KEY)).toBeDefined();
  const one = JSON.stringify([KEY, store().get(KEY)]).length;
  console.info(`worst case entry: ${one} characters`);
  // Over the entry cap: kept for the session, never written.
  expect(one).toBeGreaterThan(MAX_ENTRY_CHARS);
  expect(JSON.parse(serializeDiagramLayouts(store().layouts)).layouts).toEqual([]);
  // A real schema: 2,000 names of 30 characters.
  const real: Record<string, { x: number; y: number }> = {};
  for (let i = 0; i < 2000; i++) real[`table_${i}`.padEnd(30, "x")] = { x: i * 400, y: i * 30 };
  store().setPositions(KEY, real);
  const text = serializeDiagramLayouts(store().layouts);
  expect(JSON.parse(text).layouts).toHaveLength(1);
  expect(text.length).toBeLessThan(MAX_ENTRY_CHARS / 4);
  // More than the cap of positions is not kept at all, and the old layout goes.
  const many: Record<string, { x: number; y: number }> = {};
  for (let i = 0; i <= MAX_SAVED_POSITIONS; i++) many[`t${i}`] = { x: 0, y: 0 };
  store().setPositions(KEY, many);
  expect(store().get(KEY)).toBeUndefined();
});

test("the_total_written_stays_under_its_cap_dropping_the_oldest", () => {
  // Layouts of about 300,000 characters each: not all of them fit.
  const big: Record<string, { x: number; y: number }> = {};
  for (let i = 0; i < 4000; i++) big[`${i}`.padStart(8, "t") + "n".repeat(30)] = { x: i, y: i };
  for (let i = 0; i < 8; i++) store().setPositions(`k${i}`, big);
  const text = serializeDiagramLayouts(store().layouts);
  expect(text.length).toBeLessThanOrEqual(MAX_TOTAL_CHARS + 100);
  const keys = JSON.parse(text).layouts.map((e: [string]) => e[0]);
  expect(keys.length).toBeGreaterThan(0);
  expect(keys.length).toBeLessThan(8);
  // Read back with the same bounds: what is stored beyond them is not applied.
  localStorage.setItem(
    DIAGRAM_LAYOUTS_KEY,
    JSON.stringify({ v: 1, layouts: [...store().layouts].map((e) => e) }),
  );
  expect(loadDiagramLayouts().size).toBe(keys.length);
  expect([...loadDiagramLayouts().keys()].at(-1)).toBe("k7");
  // The newest are the ones kept.
  expect(keys.at(-1)).toBe("k7");
});

test("sizes_are_saved_with_the_positions_and_checked_on_load", () => {
  store().setPositions(KEY, { a: { x: 1, y: 2 } }, { sizes: new Map([["a", { w: 200.4, h: 99.6 }]]) });
  flushDiagramLayouts();
  const loaded = loadDiagramLayouts().get(KEY)!;
  expect(sizesOfLayout(loaded)).toEqual({ a: { w: 200, h: 100 } });
  localStorage.setItem(
    DIAGRAM_LAYOUTS_KEY,
    JSON.stringify({ v: 1, layouts: [["bad", { positions: { a: [1, 2] }, sizes: { a: [-1, 5] }, viewport: null }]] }),
  );
  expect(loadDiagramLayouts().size).toBe(0);
});

test("a_ghost_id_at_the_longest_the_model_makes_is_saved", () => {
  const name = 'q"'.repeat(64);
  const id = `ext:${JSON.stringify([name, name])}`;
  expect(id.length).toBeLessThanOrEqual(MAX_SAVED_NAME);
  store().setPositions(KEY, { [id]: { x: 1, y: 1 } });
  expect(Object.keys(store().get(KEY)!.positions!)).toEqual([id]);
});
