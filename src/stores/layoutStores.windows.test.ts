import { afterEach, beforeEach, expect, test, vi } from "vitest";

/**
 * Two windows of the app share one `localStorage` (#575). Each window has its own copy of
 * the stores: a fresh module graph per window stands for that, over jsdom's one storage.
 * The `storage` event only reaches the OTHER documents of the origin: here it is
 * dispatched by hand, and both copies hear it (the writer's own handling must be harmless).
 */
type GridModule = typeof import("./gridViews");
type DiagramModule = typeof import("./diagramLayouts");

async function window_(): Promise<{ grid: GridModule; diagram: DiagramModule }> {
  vi.resetModules();
  const grid = await import("./gridViews");
  const diagram = await import("./diagramLayouts");
  return { grid, diagram };
}

/** What the other windows hear after a write to `key` (the browser sends it to them). */
function storageEvent(key: string | null) {
  window.dispatchEvent(
    new StorageEvent("storage", { key, newValue: key === null ? null : localStorage.getItem(key), storageArea: localStorage }),
  );
}

const W = (n: number) => ({ widths: { id: n }, order: [], hidden: [] });
const K = (table: string, connection = "c1") => JSON.stringify([connection, "app", "public", table]);

beforeEach(() => {
  vi.useFakeTimers();
  localStorage.clear();
});
afterEach(() => {
  vi.restoreAllMocks();
  vi.useRealTimers();
  localStorage.clear();
});

test("column_layouts_of_two_windows_are_both_kept", async () => {
  const a = await window_();
  const b = await window_();
  a.grid.useGridViews.getState().setLayout(K("users"), { widths: { id: 80 } });
  a.grid.flushLayouts();
  // B started before A's write and never heard of it: its write must not erase A's table.
  b.grid.useGridViews.getState().setLayout(K("orders"), { widths: { id: 90 } });
  b.grid.flushLayouts();
  expect(Object.keys(b.grid.loadLayouts())).toEqual([K("users"), K("orders")]);
  // A's next write keeps B's table too.
  a.grid.useGridViews.getState().setLayout(K("items"), { widths: { id: 70 } });
  a.grid.flushLayouts();
  expect(Object.keys(a.grid.loadLayouts())).toEqual([K("users"), K("orders"), K("items")]);
});

test("a_column_layout_dropped_in_one_window_does_not_come_back_from_the_other", async () => {
  const a = await window_();
  a.grid.useGridViews.getState().setLayout(K("users"), W(80));
  a.grid.useGridViews.getState().setLayout(K("orders"), W(90));
  a.grid.flushLayouts();
  const b = await window_();
  expect(Object.keys(b.grid.useGridViews.getState().layouts)).toEqual([K("users"), K("orders")]);
  a.grid.useGridViews.getState().dropLayout(K("users"));
  a.grid.flushLayouts();
  // B still holds the old copy in memory; its write of another table leaves `users` gone.
  b.grid.useGridViews.getState().setLayout(K("items"), W(70));
  b.grid.flushLayouts();
  expect(Object.keys(b.grid.loadLayouts())).toEqual([K("orders"), K("items")]);
});

test("the_storage_event_brings_the_other_windows_column_layouts_without_losing_a_pending_change", async () => {
  const a = await window_();
  const b = await window_();
  b.grid.useGridViews.getState().setLayout(K("orders"), W(90)); // not written yet
  a.grid.useGridViews.getState().setLayout(K("users"), W(80));
  a.grid.flushLayouts();
  storageEvent(b.grid.COLUMN_LAYOUTS_KEY);
  const seen = b.grid.useGridViews.getState().layouts;
  expect(seen[K("users")]).toEqual(W(80));
  expect(seen[K("orders")]).toEqual(W(90));
  // The writer heard it too (here): nothing changes for it.
  expect(Object.keys(a.grid.useGridViews.getState().layouts)).toEqual([K("users")]);
  // A clear() elsewhere (key null) leaves only what B has not written yet.
  localStorage.clear();
  storageEvent(null);
  expect(Object.keys(b.grid.useGridViews.getState().layouts)).toEqual([K("orders")]);
  // An event for another key, or a foreign value, changes nothing and never throws.
  localStorage.setItem(b.grid.COLUMN_LAYOUTS_KEY, "{not json");
  storageEvent("tablemax.theme");
  expect(Object.keys(b.grid.useGridViews.getState().layouts)).toEqual([K("orders")]);
  expect(() => storageEvent(b.grid.COLUMN_LAYOUTS_KEY)).not.toThrow();
  expect(Object.keys(b.grid.useGridViews.getState().layouts)).toEqual([K("orders")]);
});

test("the_same_table_changed_in_both_windows_keeps_the_last_write", async () => {
  const a = await window_();
  const b = await window_();
  a.grid.useGridViews.getState().setLayout(K("users"), W(80));
  b.grid.useGridViews.getState().setLayout(K("users"), W(120));
  a.grid.flushLayouts();
  b.grid.flushLayouts();
  expect(b.grid.loadLayouts()[K("users")]).toEqual(W(120));
});

test("a_failed_column_layout_write_keeps_the_change_for_the_next_one", async () => {
  const a = await window_();
  const set = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new DOMException("full", "QuotaExceededError");
  });
  a.grid.useGridViews.getState().setLayout(K("users"), W(80));
  expect(() => a.grid.flushLayouts()).not.toThrow();
  expect(a.grid.useGridViews.getState().layouts[K("users")]).toEqual(W(80));
  set.mockRestore();
  a.grid.useGridViews.getState().setLayout(K("orders"), W(90));
  a.grid.flushLayouts();
  expect(Object.keys(a.grid.loadLayouts())).toEqual([K("users"), K("orders")]);
});

test("a_deleted_connection_takes_its_column_layouts_in_every_window", async () => {
  const a = await window_();
  a.grid.useGridViews.getState().setLayout(K("users", "c1"), W(80));
  a.grid.useGridViews.getState().setLayout(K("users", "c2"), W(90));
  a.grid.flushLayouts();
  const b = await window_();
  b.grid.useGridViews.getState().setLayout(K("orders", "c1"), W(70));
  b.grid.flushLayouts();
  // A never saw B's `orders` of c1: forgetting c1 still removes it from the storage.
  a.grid.useGridViews.getState().forgetConnectionLayouts("c1");
  expect(Object.keys(a.grid.useGridViews.getState().layouts)).toEqual([K("users", "c2")]);
  a.grid.flushLayouts();
  expect(Object.keys(a.grid.loadLayouts())).toEqual([K("users", "c2")]);
});

const D = (connection: string, schema = "public") => JSON.stringify([connection, "app", schema]);
const P = (x: number) => ({ t: { x, y: 0 } });

test("diagram_layouts_of_two_windows_are_both_kept_and_a_reset_is_honoured", async () => {
  const a = await window_();
  const b = await window_();
  a.diagram.useDiagramLayouts.getState().setPositions(D("c1"), P(10));
  a.diagram.useDiagramLayouts.getState().setPositions(D("c1", "audit"), P(20));
  a.diagram.flushDiagramLayouts();
  b.diagram.useDiagramLayouts.getState().setPositions(D("c2"), P(30));
  b.diagram.flushDiagramLayouts();
  expect([...b.diagram.loadDiagramLayouts().keys()]).toEqual([D("c1"), D("c1", "audit"), D("c2")]);
  // B's write brought A's layouts into its memory.
  expect(b.diagram.useDiagramLayouts.getState().get(D("c1"))?.positions?.t).toEqual([10, 0]);
  a.diagram.useDiagramLayouts.getState().reset(D("c1"));
  a.diagram.flushDiagramLayouts();
  b.diagram.useDiagramLayouts.getState().setViewport(D("c2"), { x: 1, y: 2, zoom: 1 });
  b.diagram.flushDiagramLayouts();
  expect([...b.diagram.loadDiagramLayouts().keys()]).toEqual([D("c1", "audit"), D("c2")]);
});

test("the_storage_event_syncs_diagram_layouts_and_the_last_writer_wins_on_one_diagram", async () => {
  const a = await window_();
  const b = await window_();
  b.diagram.useDiagramLayouts.getState().setPositions(D("c2"), P(30)); // pending in B
  a.diagram.useDiagramLayouts.getState().setPositions(D("c1"), P(10));
  a.diagram.flushDiagramLayouts();
  storageEvent(a.diagram.DIAGRAM_LAYOUTS_KEY);
  expect([...b.diagram.useDiagramLayouts.getState().layouts.keys()]).toEqual([D("c1"), D("c2")]);
  // Both move a table of the same diagram: the later write wins for that diagram only.
  a.diagram.useDiagramLayouts.getState().setPositions(D("c1"), P(11));
  b.diagram.useDiagramLayouts.getState().setPositions(D("c1"), P(12));
  a.diagram.flushDiagramLayouts();
  b.diagram.flushDiagramLayouts();
  const saved = b.diagram.loadDiagramLayouts();
  expect(saved.get(D("c1"))?.positions?.t).toEqual([12, 0]);
  expect(saved.get(D("c2"))?.positions?.t).toEqual([30, 0]);
});

test("a_deleted_connection_takes_its_diagram_layouts_in_every_window", async () => {
  const a = await window_();
  const b = await window_();
  b.diagram.useDiagramLayouts.getState().setPositions(D("c1"), P(10));
  b.diagram.useDiagramLayouts.getState().setPositions(D("c2"), P(20));
  b.diagram.flushDiagramLayouts();
  a.diagram.useDiagramLayouts.getState().forgetConnection("c1");
  a.diagram.flushDiagramLayouts();
  expect([...a.diagram.loadDiagramLayouts().keys()]).toEqual([D("c2")]);
});

test("a_failed_diagram_write_keeps_the_change_and_says_so", async () => {
  const a = await window_();
  const set = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new DOMException("full", "QuotaExceededError");
  });
  a.diagram.useDiagramLayouts.getState().setPositions(D("c1"), P(10));
  expect(() => a.diagram.flushDiagramLayouts()).not.toThrow();
  expect(a.diagram.diagramLayoutsSaveFailed()).toBe(true);
  expect(a.diagram.useDiagramLayouts.getState().get(D("c1"))).toBeDefined();
  set.mockRestore();
  a.diagram.useDiagramLayouts.getState().setPositions(D("c2"), P(20));
  a.diagram.flushDiagramLayouts();
  expect(a.diagram.diagramLayoutsSaveFailed()).toBe(false);
  expect([...a.diagram.loadDiagramLayouts().keys()]).toEqual([D("c1"), D("c2")]);
});

test("an_unreadable_storage_at_write_time_still_writes_this_windows_whole_map", async () => {
  const a = await window_();
  a.grid.useGridViews.getState().setLayout(K("users"), W(80));
  a.grid.flushLayouts();
  a.grid.useGridViews.getState().setLayout(K("orders"), W(90));
  const get = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
    throw new DOMException("blocked", "SecurityError");
  });
  a.grid.flushLayouts();
  get.mockRestore();
  expect(Object.keys(a.grid.loadLayouts())).toEqual([K("users"), K("orders")]);
});
