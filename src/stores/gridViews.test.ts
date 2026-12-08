import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import {
  COLUMN_LAYOUTS_KEY,
  LAYOUT_SAVE_MS,
  MAX_LAYOUTS,
  flushLayouts,
  loadLayouts,
  trimLayouts,
  useGridViews,
} from "./gridViews";
import { useWorkspaces } from "./workspaces";

vi.mock("../lib/ipc");

beforeEach(() => {
  useGridViews.setState({ views: {}, trails: {}, layouts: {} });
  flushLayouts();
  localStorage.removeItem(COLUMN_LAYOUTS_KEY);
});
afterEach(() => {
  vi.useRealTimers();
});

test("views default, patch and drop", () => {
  const v = useGridViews.getState();
  expect(v.getView("t1")).toEqual({ page: 0, sort: null, filters: [] });
  v.setView("t1", { page: 3 });
  v.setView("t1", { sort: ["id", "desc"] });
  expect(useGridViews.getState().getView("t1")).toEqual({ page: 3, sort: ["id", "desc"], filters: [] });
  expect(useGridViews.getState().getView("t2").page).toBe(0);
  useGridViews.getState().dropView("t1");
  expect(useGridViews.getState().getView("t1")).toEqual({ page: 0, sort: null, filters: [] });
});

test("closing a table tab drops its view", () => {
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  useWorkspaces.setState({
    workspaces: [
      {
        id: "w1",
        connectionId: "c1",
        name: "PG",
        color: "swatch-1",
        envTag: "local",
        dialect: "postgres",
        status: "connected",
        database: null,
        schemas: ["public"],
        currentSchema: "public",
        tabs: [{ id: "t1", kind: "table", object: { schema: "public", name: "u" }, title: "u", preview: false }],
        activeTabId: "t1",
        mru: [],
      },
    ],
    activeWorkspaceId: "w1",
  });
  useGridViews.getState().setView("t1", { page: 2 });
  useWorkspaces.getState().closeTab("w1", "t1");
  expect(useGridViews.getState().views).not.toHaveProperty("t1");
});

test("setNavigation replaces view and trail; both are dropped with the view", () => {
  const v = useGridViews.getState();
  const entry = (name: string) => ({
    object: { schema: "public", name },
    view: { page: 1, sort: null, filters: [] },
  });
  expect(v.getTrail("t1")).toEqual([]);
  v.setView("t1", { page: 4 });
  const view = { page: 0, sort: null, filters: [{ column: "id", op: "eq" as const, values: ["1"] }] };
  v.setNavigation("t1", view, [entry("a"), entry("b")]);
  expect(useGridViews.getState().getTrail("t1")).toEqual([entry("a"), entry("b")]);
  expect(useGridViews.getState().getView("t1")).toEqual(view);
  useGridViews.getState().dropView("t1");
  expect(useGridViews.getState().getTrail("t1")).toEqual([]);
  expect(useGridViews.getState().trails).not.toHaveProperty("t1");
});

test("column layouts are kept per table, not per tab, and survive the tab", () => {
  const v = useGridViews.getState();
  const key = "c1|db|public|users";
  const layout = (k: string) => useGridViews.getState().layouts[k];
  expect(layout(key)).toBeUndefined();
  v.setLayout(key, { widths: { id: 80 } });
  v.setLayout(key, { order: ["name", "id"] });
  expect(layout(key)).toEqual({ widths: { id: 80 }, order: ["name", "id"], hidden: [] });
  // Another table is untouched; dropping a tab's view keeps the table's layout.
  expect(layout("c1|db|public|orders")).toBeUndefined();
  useGridViews.getState().dropView("t1");
  expect(layout(key)?.order).toEqual(["name", "id"]);
  // Reset positions forgets the order only.
  useGridViews.getState().resetLayout(key, "order");
  expect(layout(key)).toEqual({ widths: { id: 80 }, order: [], hidden: [] });
  expect("getLayout" in useGridViews.getState()).toBe(false);
});

test("saved_layouts: column layouts are written to localStorage shortly after a change and read back at start", () => {
  vi.useFakeTimers();
  const key = JSON.stringify(["c1", "db", "public", "users"]);
  const v = useGridViews.getState();
  v.setLayout(key, { widths: { id: 80 } });
  v.setLayout(key, { order: ["name", "id"], hidden: ["name"] });
  // A drag reports many widths: written once, after it settles.
  expect(localStorage.getItem(COLUMN_LAYOUTS_KEY)).toBeNull();
  vi.advanceTimersByTime(LAYOUT_SAVE_MS);
  expect(loadLayouts()).toEqual({ [key]: { widths: { id: 80 }, order: ["name", "id"], hidden: ["name"] } });

  // Reset layout forgets the table (and the saved copy) altogether.
  useGridViews.getState().dropLayout(key);
  expect(useGridViews.getState().layouts).not.toHaveProperty(key);
  vi.advanceTimersByTime(LAYOUT_SAVE_MS);
  expect(loadLayouts()).toEqual({});
});

test("saved_layouts: what is read back is checked (a broken or foreign value counts as nothing)", () => {
  const key = JSON.stringify(["c1", null, "main", "t"]);
  localStorage.setItem(COLUMN_LAYOUTS_KEY, "{not json");
  expect(loadLayouts()).toEqual({});
  localStorage.setItem(COLUMN_LAYOUTS_KEY, JSON.stringify({ v: 99, layouts: [[key, { widths: {}, order: [], hidden: [] }]] }));
  expect(loadLayouts()).toEqual({});
  localStorage.setItem(
    COLUMN_LAYOUTS_KEY,
    JSON.stringify({
      v: 1,
      layouts: [
        [key, { widths: { a: 90, b: "wide", c: null }, order: ["a", 3, "b"], hidden: "a" }],
        ["bad", "not a layout"],
        [7, { widths: {}, order: [], hidden: [] }],
      ],
    }),
  );
  expect(loadLayouts()).toEqual({ [key]: { widths: { a: 90 }, order: ["a", "b"], hidden: [] } });
});

test("saved_layouts: past the cap, the tables changed least recently are forgotten", () => {
  const layouts = Object.fromEntries(
    Array.from({ length: MAX_LAYOUTS + 2 }, (_, i) => [`t${i}`, { widths: { a: 60 + i }, order: [], hidden: [] }]),
  );
  const kept = trimLayouts(layouts);
  expect(Object.keys(kept)).toHaveLength(MAX_LAYOUTS);
  expect(kept).not.toHaveProperty("t0");
  expect(kept).not.toHaveProperty("t1");
  expect(kept).toHaveProperty(`t${MAX_LAYOUTS + 1}`);
  // A change makes a table the most recent one.
  useGridViews.setState({ layouts: { a: { widths: {}, order: [], hidden: [] }, b: { widths: {}, order: [], hidden: [] } } });
  useGridViews.getState().setLayout("a", { hidden: ["x"] });
  expect(Object.keys(useGridViews.getState().layouts)).toEqual(["b", "a"]);
});
