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

// #747: a deletion wins over a later write of a window that still holds the old layouts.
test("a_stale_window_cannot_write_a_deleted_connections_column_layouts_back", async () => {
  const a = await window_();
  a.grid.useGridViews.getState().setLayout(K("users", "c1"), W(80));
  a.grid.useGridViews.getState().setLayout(K("users", "c2"), W(90));
  a.grid.flushLayouts();
  const b = await window_(); // still shows a c1 table
  a.grid.useGridViews.getState().forgetConnectionLayouts("c1");
  a.grid.flushLayouts();
  expect(Object.keys(a.grid.loadLayouts())).toEqual([K("users", "c2")]);
  b.grid.useGridViews.getState().setLayout(K("users", "c1"), W(120));
  b.grid.flushLayouts();
  expect(Object.keys(b.grid.loadLayouts())).toEqual([K("users", "c2")]);
  expect(Object.keys(b.grid.useGridViews.getState().layouts)).toEqual([K("users", "c2")]);
});

test("a_stale_window_cannot_write_a_deleted_connections_diagram_layouts_back", async () => {
  const a = await window_();
  a.diagram.useDiagramLayouts.getState().setPositions(D("c1"), P(10));
  a.diagram.useDiagramLayouts.getState().setPositions(D("c2"), P(20));
  a.diagram.flushDiagramLayouts();
  const b = await window_();
  a.diagram.useDiagramLayouts.getState().forgetConnection("c1");
  a.diagram.flushDiagramLayouts();
  b.diagram.useDiagramLayouts.getState().setPositions(D("c1"), P(11));
  b.diagram.flushDiagramLayouts();
  expect([...b.diagram.loadDiagramLayouts().keys()]).toEqual([D("c2")]);
  expect([...b.diagram.useDiagramLayouts.getState().layouts.keys()]).toEqual([D("c2")]);
});

test("stale_entries_of_a_deleted_connection_already_on_disk_go_at_the_next_write", async () => {
  const a = await window_();
  a.grid.useGridViews.getState().setLayout(K("users", "c1"), W(80));
  a.diagram.useDiagramLayouts.getState().setPositions(D("c1"), P(10));
  a.grid.flushLayouts();
  a.diagram.flushDiagramLayouts();
  // The connection is deleted by a window that crashed before its own layout write.
  const sync = await import("./layoutSync");
  sync.markConnectionDeleted("c1");
  const b = await window_();
  b.grid.useGridViews.getState().setLayout(K("orders", "c2"), W(70));
  b.grid.flushLayouts();
  b.diagram.useDiagramLayouts.getState().setPositions(D("c2"), P(30));
  b.diagram.flushDiagramLayouts();
  expect(Object.keys(b.grid.loadLayouts())).toEqual([K("orders", "c2")]);
  expect([...b.diagram.loadDiagramLayouts().keys()]).toEqual([D("c2")]);
});

test("an_open_window_drops_a_deleted_connections_layouts_when_the_storage_event_tells_it", async () => {
  const a = await window_();
  const b = await window_();
  b.grid.useGridViews.getState().setLayout(K("users", "c1"), W(80));
  b.diagram.useDiagramLayouts.getState().setPositions(D("c1"), P(10));
  a.grid.useGridViews.getState().forgetConnectionLayouts("c1");
  storageEvent((await import("./layoutSync")).DELETED_CONNECTIONS_KEY);
  expect(Object.keys(b.grid.useGridViews.getState().layouts)).toEqual([]);
  expect([...b.diagram.useDiagramLayouts.getState().layouts.keys()]).toEqual([]);
});

test("a_connection_created_again_under_the_same_id_stops_being_deleted", async () => {
  const sync = await import("./layoutSync");
  const a = await window_();
  a.grid.useGridViews.getState().forgetConnectionLayouts("c1");
  expect(sync.deletedConnections().has("c1")).toBe(true);
  sync.markConnectionsPresent(["c1", "c9"]);
  a.grid.useGridViews.getState().connectionPresent("c1");
  expect(sync.deletedConnections().has("c1")).toBe(false);
  // The old layouts are gone; the new connection starts with none and keeps what it saves now.
  a.grid.useGridViews.getState().setLayout(K("users", "c1"), W(60));
  a.grid.flushLayouts();
  expect(Object.keys(a.grid.loadLayouts())).toEqual([K("users", "c1")]);
});

test("the_deleted_connection_list_is_bounded_in_number_and_in_age", async () => {
  const sync = await import("./layoutSync");
  for (let i = 0; i < sync.MAX_DELETED_CONNECTIONS + 20; i++) sync.markConnectionDeleted(`x${i}`);
  const kept = sync.deletedConnections();
  expect(kept.size).toBe(sync.MAX_DELETED_CONNECTIONS);
  expect(kept.has("x0")).toBe(false);
  expect(kept.has(`x${sync.MAX_DELETED_CONNECTIONS + 19}`)).toBe(true);
  vi.advanceTimersByTime(sync.DELETED_CONNECTION_TTL_MS + 1000);
  expect(sync.deletedConnections().size).toBe(0);
  // A foreign or broken value reads as nothing, and the id of a connection is all that is stored.
  localStorage.setItem(sync.DELETED_CONNECTIONS_KEY, "{not json");
  expect(sync.deletedConnections().size).toBe(0);
  sync.markConnectionDeleted("c1");
  expect(localStorage.getItem(sync.DELETED_CONNECTIONS_KEY)).toMatch(/^\{"v":1,"ids":\[\["c1",\d+\]\]\}$/);
});

test("a_write_that_finds_the_storage_changed_since_its_read_merges_again", async () => {
  const a = await window_();
  const b = await window_();
  a.grid.useGridViews.getState().setLayout(K("users"), W(80));
  // B's write lands between A's read of the storage and A's write (the two-process interleaving).
  let injected = false;
  const real = Storage.prototype.getItem;
  vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (this: Storage, k: string) {
    const value = real.call(this, k);
    if (!injected && k === a.grid.COLUMN_LAYOUTS_KEY) {
      injected = true;
      b.grid.useGridViews.getState().setLayout(K("orders"), W(90));
      vi.mocked(Storage.prototype.getItem).mockImplementation(real);
      b.grid.flushLayouts();
      vi.spyOn(Storage.prototype, "getItem").mockImplementation(real);
    }
    return value;
  });
  a.grid.flushLayouts();
  vi.restoreAllMocks();
  expect(Object.keys(a.grid.loadLayouts()).sort()).toEqual([K("orders"), K("users")].sort());
});
