import { beforeEach, expect, test, vi } from "vitest";
import type { DiagramModel } from "../features/diagram/types";
import { DEFAULT_DIAGRAM_VIEW, useDiagramViews } from "./diagramViews";
import { sqlCapabilities, useWorkspaces, type Workspace } from "./workspaces";

vi.mock("../lib/ipc");

const MODEL: DiagramModel = { schema: "public", nodes: [], edges: [] };

const workspace = (): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  kind: "postgres",
  capabilities: { ...sqlCapabilities("postgres"), diagrams: true },
  status: "connected",
  database: "app",
  schemas: ["public", "audit"],
  currentSchema: "public",
  tabs: [
    { id: "d1", kind: "diagram", title: "Diagram: public", schema: "public" },
    { id: "d2", kind: "diagram", title: "Diagram: audit", schema: "audit" },
  ],
  activeTabId: "d1",
  mru: ["d1", "d2"],
});

beforeEach(() => {
  useDiagramViews.setState({ views: new Map() });
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
});

test("view_per_tab_dropped_on_close", async () => {
  const s = useDiagramViews.getState();
  // A tab without a view has the defaults.
  expect(s.getView("d1")).toEqual(DEFAULT_DIAGRAM_VIEW);
  s.setView("d1", { keysOnly: true, selected: "orders", viewport: { x: 1, y: 2, zoom: 0.5 } });
  s.setView("d2", { selected: "users" });
  // A patch keeps the rest; each tab has its own.
  useDiagramViews.getState().setView("d1", { selected: "lines" });
  expect(useDiagramViews.getState().getView("d1")).toEqual({
    keysOnly: true,
    selected: "lines",
    viewport: { x: 1, y: 2, zoom: 0.5 },
    layout: null,
  });
  expect(useDiagramViews.getState().getView("d2")).toEqual({ ...DEFAULT_DIAGRAM_VIEW, selected: "users" });
  // A layout is kept as given (the same objects: nothing is copied).
  const positions = Object.create(null) as Record<string, { x: number; y: number }>;
  positions.__proto__ = { x: 4, y: 5 };
  const layout = { model: MODEL, fonts: "f", sizes: new Map(), positions };
  useDiagramViews.getState().setView("d2", { layout });
  expect(useDiagramViews.getState().getView("d2").layout).toBe(layout);
  expect(Object.keys(useDiagramViews.getState().getView("d2").layout!.positions)).toEqual(["__proto__"]);

  // Closing a tab drops its view, not the other one's.
  useWorkspaces.getState().closeTab("w1", "d1");
  expect(useDiagramViews.getState().views.has("d1")).toBe(false);
  expect(useDiagramViews.getState().getView("d1")).toEqual(DEFAULT_DIAGRAM_VIEW);
  expect(useDiagramViews.getState().views.has("d2")).toBe(true);
  // Closing the workspace drops the rest.
  await useWorkspaces.getState().closeWorkspace("w1");
  expect(useDiagramViews.getState().views.size).toBe(0);
  // Dropping a tab that has none changes nothing (no new state).
  const before = useDiagramViews.getState();
  before.dropView("nope");
  expect(useDiagramViews.getState()).toBe(before);
});

test("patch_view_changes_only_a_view_the_tab_has", () => {
  const s = useDiagramViews.getState();
  // A closed tab (no view): nothing is created.
  const before = useDiagramViews.getState();
  s.patchView("gone", { viewport: { x: 1, y: 1, zoom: 1 } });
  expect(useDiagramViews.getState()).toBe(before);
  expect(useDiagramViews.getState().views.has("gone")).toBe(false);
  // A tab that has one: changed, the rest kept.
  s.setView("d1", { keysOnly: true });
  useDiagramViews.getState().patchView("d1", { selected: "orders" });
  expect(useDiagramViews.getState().getView("d1")).toEqual({ ...DEFAULT_DIAGRAM_VIEW, keysOnly: true, selected: "orders" });
});
