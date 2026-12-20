// Every place that counts or guards pending changes sees a structure draft (plan
// 2026-12-08, Task 12): the close gates, the quit question, the database switch, the
// commit slot (close, reconnect), the preview tab, foreign key navigation and the palette.
import { beforeEach, expect, test, vi } from "vitest";
import { type ActionCtx, visibleActions } from "../features/palette/actions";
import { openReferenced } from "../features/grid/tableNavigation";
import { patchColumn, toggleDropColumn } from "../features/structure/draft";
import * as ipc from "../lib/ipc";
import { strings } from "../lib/strings";
import type { StructureOutcome } from "../lib/types";
import { tableInfo } from "../test/tableInfo";
import { useGridViews } from "./gridViews";
import { useCatalog } from "./catalog";
import { guardPending, usePendingChanges } from "./pendingChanges";
import { windowCloseTotals } from "./session";
import { type Workspace, useWorkspaces } from "./workspaces";

vi.mock("../lib/ipc");

const obj = { schema: "public", name: "order_lines" };
const other = { schema: "public", name: "orders" };
const note = tableInfo().columns.find((c) => c.name === "note")!;

const workspace = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  status: "connected",
  database: "app",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [
    { id: "t1", kind: "table", object: obj, title: obj.name, preview: false },
    { id: "t2", kind: "table", object: other, title: other.name, preview: false },
    { id: "q1", kind: "query", title: "Query 1", sql: "", sqlSessionId: null },
  ],
  activeTabId: "t1",
  mru: ["t1", "t2", "q1"],
  ...over,
});
const ws = () => useWorkspaces.getState().workspaces[0];
const pending = () => usePendingChanges.getState();
/** Two structure changes on t1's table, their SQL shown (a commit goes out only then). */
const draft = (tabId = "t1", object = obj) => {
  pending().editStructure(tabId, object, [], (d) => patchColumn(d, note, { nullable: false }));
  pending().editStructure(tabId, object, [], (d) => toggleDropColumn(d, "data"));
  pending().reviewStructure(tabId, "w1", object, pending().structureList(tabId), {
    statements: ["ALTER TABLE shown"],
    transactional: true,
    notes: [],
  });
};

beforeEach(() => {
  vi.resetAllMocks();
  usePendingChanges.setState({
    tabs: {},
    blocked: {},
    committing: {},
    committingIn: {},
    confirming: {},
    applied: {},
    editorOpen: {},
    awaitingReload: {},
    epoch: {},
    revisions: {},
    structureCommits: {},
    structureReviews: {},
  });
  useGridViews.setState({ views: {}, trails: {}, ahead: {} });
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1", closeRequest: null, connectRequest: null });
  vi.mocked(ipc.workspaceClose).mockResolvedValue(undefined);
});

test("closing a tab, the other tabs or the workspace asks before dropping a structure draft", async () => {
  draft();
  const s = useWorkspaces.getState();
  s.closeTab("w1", "t1");
  expect(useWorkspaces.getState().closeRequest).toEqual({ wsId: "w1", tabId: "t1", count: 2, tabs: 1 });
  s.cancelClose();
  s.closeOtherTabs("w1", "t2");
  expect(useWorkspaces.getState().closeRequest).toEqual({
    wsId: "w1",
    tabId: null,
    count: 2,
    tabs: 1,
    tabIds: ["t1", "q1"],
  });
  s.cancelClose();
  await s.closeWorkspace("w1");
  expect(useWorkspaces.getState().closeRequest).toEqual({ wsId: "w1", tabId: null, count: 2, tabs: 1 });
  expect(ipc.workspaceClose).not.toHaveBeenCalled();
  s.cancelClose();
  // Confirmed: the tab goes and so does its draft.
  s.closeTab("w1", "t1");
  await useWorkspaces.getState().confirmClose();
  expect(ws().tabs.map((t) => t.id)).toEqual(["t2", "q1"]);
  expect(pending().tabs.t1).toBeUndefined();
  expect(pending().count("t1")).toBe(0);
});

test("switching database refuses while a structure draft is pending, before any backend call", async () => {
  draft();
  await expect(useWorkspaces.getState().switchDatabase("w1", "other")).rejects.toEqual({
    kind: "invalid",
    message: strings.workspace.switchDatabasePending(2),
  });
  expect(ipc.workspaceSwitchDatabase).not.toHaveBeenCalled();
  expect(pending().count("t1")).toBe(2);
});

test("the quit question counts structure drafts, and a running structure commit as unsure", async () => {
  expect(windowCloseTotals()).toMatchObject({ count: 0, tabs: 0, unsure: false });
  draft();
  pending().toggleDelete("t2", other, [["id", { t: "int", v: 1 }]]);
  expect(windowCloseTotals()).toMatchObject({ count: 3, tabs: 2, unsure: false });
  let resolve!: (o: StructureOutcome) => void;
  vi.mocked(ipc.structureApply).mockImplementation(() => new Promise((r) => (resolve = r)));
  const done = pending().commit("t1", "w1", obj);
  expect(windowCloseTotals()).toMatchObject({ count: 3, tabs: 2, unsure: true });
  resolve({ applied: true, failedIndex: null, error: null, committed: 0 });
  await done;
  expect(windowCloseTotals()).toMatchObject({ count: 1, tabs: 1, unsure: false });
});

test("a running structure commit holds its tab and workspace like a row commit (close, reconnect)", async () => {
  draft();
  let resolve!: (o: StructureOutcome) => void;
  vi.mocked(ipc.structureApply).mockImplementation(() => new Promise((r) => (resolve = r)));
  const done = pending().commit("t1", "w1", obj);
  const s = useWorkspaces.getState();
  expect(s.isCommitting("w1")).toBe(true);
  expect(s.isCommitting("w1", "t1")).toBe(true);
  s.closeTab("w1", "t1");
  await s.closeWorkspace("w1");
  expect(useWorkspaces.getState().closeRequest).toBeNull();
  expect(ws().tabs).toHaveLength(3);
  resolve({ applied: true, failedIndex: null, error: null, committed: 0 });
  await done;
  expect(useWorkspaces.getState().isCommitting("w1")).toBe(false);
});

test("a structure change pins a preview tab, as a row change does", () => {
  useWorkspaces.setState({
    workspaces: [workspace({ tabs: [{ id: "t1", kind: "table", object: obj, title: obj.name, preview: true }], mru: ["t1"] })],
  });
  draft();
  expect(ws().tabs[0]).toMatchObject({ id: "t1", preview: false });
});

test("foreign key navigation waits for a structure draft; paging does not", () => {
  draft();
  expect(guardPending("t1")).toBe(true);
  expect(openReferenced("w1", "t1", obj, other, [])).toBe(false);
  expect(ws().tabs[0]).toMatchObject({ object: obj });
  expect(pending().blocked.t1).toBe(true);
  pending().discard("t1");
  expect(openReferenced("w1", "t1", obj, other, [])).toBe(true);
  expect(ws().tabs[0]).toMatchObject({ object: other });
});

test("the palette offers Discard and Preview for a structure draft", () => {
  const ctx = (): ActionCtx => ({
    workspace: ws(),
    tab: ws().tabs[0],
    newConnection: vi.fn(),
    showConnections: vi.fn(),
    openSqliteFile: vi.fn(),
    pickSchema: vi.fn(),
    pickDatabase: vi.fn(),
  });
  // ER diagrams are offered on a table tab since #349: "Show Table in Diagram" reads the catalog
  // store, which earlier tests of this file filled through the mocked ipc (entries with no catalog).
  useCatalog.setState({ catalogs: {} });
  const ids = () => visibleActions(ctx()).map((a) => a.id);
  expect(ids()).not.toContain("grid.discard");
  draft();
  expect(ids()).toContain("grid.discard");
  expect(ids()).toContain("grid.preview");
});
