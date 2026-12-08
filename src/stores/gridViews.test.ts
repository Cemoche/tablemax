import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import { useGridViews } from "./gridViews";
import { useWorkspaces } from "./workspaces";

vi.mock("../lib/ipc");

beforeEach(() => useGridViews.setState({ views: {}, trails: {}, ahead: {}, layouts: {} }));

const step = (name: string) => ({ object: { schema: "public", name }, view: { page: 1, sort: null, filters: [] } });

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

/** Workspace w1 with the table tab t1. */
function seedWorkspace() {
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
}

test("closing a table tab drops its view, trail and steps ahead", () => {
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  seedWorkspace();
  useGridViews.getState().setView("t1", { page: 2 });
  useGridViews.getState().setNavigation("t1", { page: 0, sort: null, filters: [] }, [step("a")], [step("c")]);
  useWorkspaces.getState().closeTab("w1", "t1");
  const { views, trails, ahead } = useGridViews.getState();
  expect(views).not.toHaveProperty("t1");
  expect(trails).not.toHaveProperty("t1");
  expect(ahead).not.toHaveProperty("t1");
});

test("closing the workspace drops its tabs' steps ahead (#154)", async () => {
  vi.mocked(ipc.workspaceClose).mockResolvedValue(undefined);
  seedWorkspace();
  useGridViews.getState().setNavigation("t1", { page: 0, sort: null, filters: [] }, [step("a")], [step("c")]);
  await useWorkspaces.getState().closeWorkspace("w1");
  expect(useWorkspaces.getState().workspaces).toEqual([]);
  expect(useGridViews.getState().ahead).not.toHaveProperty("t1");
  expect(useGridViews.getState().trails).not.toHaveProperty("t1");
});

test("setNavigation replaces view, trail and steps ahead; all are dropped with the view", () => {
  const v = useGridViews.getState();
  expect(v.getTrail("t1")).toEqual([]);
  expect(v.getAhead("t1")).toEqual([]);
  v.setView("t1", { page: 4 });
  const view = { page: 0, sort: null, filters: [{ column: "id", op: "eq" as const, values: ["1"] }] };
  v.setNavigation("t1", view, [step("a"), step("b")], [step("d")]);
  expect(useGridViews.getState().getTrail("t1")).toEqual([step("a"), step("b")]);
  expect(useGridViews.getState().getAhead("t1")).toEqual([step("d")]);
  expect(useGridViews.getState().getView("t1")).toEqual(view);
  // A new step (no `ahead`) drops the steps ahead (#154).
  useGridViews.getState().setNavigation("t1", view, [step("a")]);
  expect(useGridViews.getState().getAhead("t1")).toEqual([]);
  useGridViews.getState().setNavigation("t1", view, [step("a")], [step("d")]);
  useGridViews.getState().dropView("t1");
  expect(useGridViews.getState().getTrail("t1")).toEqual([]);
  expect(useGridViews.getState().trails).not.toHaveProperty("t1");
  expect(useGridViews.getState().ahead).not.toHaveProperty("t1");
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
