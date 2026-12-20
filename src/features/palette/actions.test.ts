import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import { isKeymapActionId } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import { strings } from "../../lib/strings";
import type { Capabilities } from "../../lib/types";
import { useCatalog } from "../../stores/catalog";
import { useChrome } from "../../stores/chrome";
import { useDiagramViews } from "../../stores/diagramViews";
import { useFlags } from "../../stores/flags";
import { useGridViews } from "../../stores/gridViews";
import { __resetTransfersForTests, useTransfers } from "../../stores/transfers";
import { usePendingChanges } from "../../stores/pendingChanges";
import { type QueryRun, useQueryRuns } from "../../stores/queryRuns";
import type { Workspace } from "../../stores/workspaces";
import { documentCapabilities, keyValueCapabilities, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { registerEditorCommands } from "../editor/editorCommands";
import { ACTIONS, type ActionCtx, visibleActions } from "./actions";

vi.mock("../../lib/ipc");

const ws = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  status: "connected",
  database: "app",
  schemas: ["public", "audit"],
  currentSchema: "public",
  tabs: [
    { id: "q1", kind: "query", title: "Query 1", sql: "", sqlSessionId: null },
    { id: "q2", kind: "query", title: "Query 2", sql: "", sqlSessionId: null },
  ],
  activeTabId: "q1",
  mru: ["q1", "q2"],
  ...over,
});

const ctx = (w: Workspace | null, over: Partial<ActionCtx> = {}): ActionCtx => ({
  workspace: w,
  tab: w?.tabs.find((t) => t.id === w.activeTabId) ?? null,
  newConnection: vi.fn(),
  showConnections: vi.fn(),
  openSqliteFile: vi.fn(),
  pickSchema: vi.fn(),
  pickDatabase: vi.fn(),
  ...over,
});

const titles = (c: ActionCtx) => visibleActions(c).map((a) => a.title);

beforeEach(() => {
  vi.resetAllMocks();
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, sidebarVisible: true });
  useChrome.setState({ processListHost: null });
});

test("an action whose when() is false is hidden", () => {
  const t = strings.palette.action;
  // Without a workspace only "New connection", "Show connections", "Open SQLite file…" and
  // "Check for Updates…" remain.
  expect(titles(ctx(null))).toEqual([t.newConnection, t.showConnections, t.openSqliteFile, t.checkForUpdates]);
  // "Change database" is PostgreSQL only.
  expect(titles(ctx(ws()))).toContain(t.changeDatabase);
  expect(titles(ctx(ws({ dialect: "sqlite" })))).not.toContain(t.changeDatabase);
  expect(titles(ctx(ws({ dialect: "mySql" })))).not.toContain(t.changeDatabase);
});

/** A connection without SQL (e.g. a document database). */
const NO_SQL: Capabilities = { ...documentCapabilities };

test("capabilities decide: no SQL editor, no New SQL tab; no database switch, no Change database", () => {
  const t = strings.palette.action;
  const docs = titles(ctx(ws({ dialect: null, capabilities: NO_SQL })));
  expect(docs).not.toContain(t.newQuery);
  expect(docs).not.toContain(t.changeDatabase);
  expect(visibleActions(ctx(ws({ dialect: null, capabilities: NO_SQL }))).map((a) => a.id)).not.toContain(
    "query.new",
  );
  // The capabilities win over the dialect.
  const pgNoSwitch = titles(ctx(ws({ capabilities: { ...NO_SQL, sqlEditor: true, documents: false } })));
  expect(pgNoSwitch).toContain(t.newQuery);
  expect(pgNoSwitch).not.toContain(t.changeDatabase);
});

test("Format query and Toggle comment need a registered editor command", () => {
  const t = strings.palette.action;
  expect(titles(ctx(ws()))).not.toContain(t.toggleComment);
  expect(titles(ctx(ws()))).not.toContain(t.format);
  const off = registerEditorCommands("q1", { toggleComment: vi.fn() });
  expect(titles(ctx(ws()))).toContain(t.toggleComment);
  expect(titles(ctx(ws()))).not.toContain(t.format);
  off();
});

test("tab actions need tabs to move between", () => {
  const t = strings.palette.action;
  const one = ws({ tabs: [ws().tabs[0]], mru: ["q1"] });
  expect(titles(ctx(one))).not.toContain(t.nextTab);
  expect(titles(ctx(one))).toContain(t.closeTab);
  expect(titles(ctx(ws({ activeTabId: null })))).not.toContain(t.closeTab);
  expect(titles(ctx(ws()))).toContain(t.nextTab);
});

test("next and previous follow the MRU order like Ctrl+Tab", () => {
  useWorkspaces.setState({ workspaces: [ws()], activeWorkspaceId: "w1" });
  const c = ctx(ws());
  const next = visibleActions(c).find((a) => a.id === "tab.next");
  next?.run(c);
  expect(useWorkspaces.getState().workspaces[0].activeTabId).toBe("q2");
  // From q1 (as in `c`), the previous tab is the least recently used one.
  const prev = visibleActions(c).find((a) => a.id === "tab.previous");
  prev?.run(c);
  expect(useWorkspaces.getState().workspaces[0].activeTabId).toBe("q2");
});

test("next and previous stay in the focused pane of a split workspace (#266)", () => {
  const t = strings.palette.action;
  const q3 = { id: "q3", kind: "query" as const, title: "Query 3", sql: "", sqlSessionId: null };
  // q2 is the most recently used tab after q1, but it sits in the other pane.
  const split = ws({
    tabs: [...ws().tabs.map((x) => (x.id === "q2" ? { ...x, pane: 1 as const } : x)), q3],
    mru: ["q1", "q2", "q3"],
    split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "q2" },
  });
  useWorkspaces.setState({ workspaces: [split], activeWorkspaceId: "w1" });
  const c = ctx(split);
  visibleActions(c).find((a) => a.id === "tab.next")?.run(c);
  expect(useWorkspaces.getState().workspaces[0].activeTabId).toBe("q3");
  expect(useWorkspaces.getState().workspaces[0].split?.focused).toBe(0);
  visibleActions(c).find((a) => a.id === "tab.previous")?.run(c);
  expect(useWorkspaces.getState().workspaces[0].activeTabId).toBe("q3");
  // The focused pane's only tab has nothing to move to, whatever the other pane holds.
  const lone = { ...split, activeTabId: "q2", split: { ...split.split!, focused: 1 as const, otherActiveTabId: "q1" } };
  expect(titles(ctx(lone))).not.toContain(t.nextTab);
  expect(titles(ctx(lone))).not.toContain(t.previousTab);
});

test("the palette actions with a shortcut are the keymap registry's actions of the same id", () => {
  expect(ACTIONS.filter((a) => isKeymapActionId(a.id)).map((a) => a.id)).toEqual([
    "query.new",
    "tab.close",
    "tab.next",
    "tab.previous",
    "connection.new",
    "connection.open",
    "editor.format",
    "editor.comment",
    "nav.back",
    "nav.forward",
    "sidebar.toggle",
    "history.toggle",
    "grid.discard",
    "grid.preview",
    "tab.reload",
    "processes.open",
    // #267: Split Pane Right and Close Split Pane are the two sides of the one toggle
    // (never listed together), Focus Other Pane is Next pane.
    "pane.split",
    "pane.split",
    "pane.focusNext",
  ]);
  expect(ACTIONS.some((a) => "shortcut" in a)).toBe(false);
});

test("shortcuts are rendered per platform", () => {
  expect(formatShortcut("Mod+Shift+F")).toBe("Ctrl+Shift+F");
  expect(formatShortcut("Ctrl+Tab")).toBe("Ctrl+Tab");
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("MacIntel");
  expect(formatShortcut("Mod+Shift+F")).toBe("⌘+Shift+F");
  expect(formatShortcut("Ctrl+Tab")).toBe("Ctrl+Tab");
  spy.mockRestore();
});

test("Open history shows the sidebar on its History tab, in any connected workspace", async () => {
  const { useSidebar } = await import("../../stores/sidebar");
  const t = strings.palette.action;
  useSidebar.setState({ segments: {} });
  useWorkspaces.setState({ sidebarVisible: false });
  const tableTab = ws({
    tabs: [{ id: "t1", kind: "table", object: { schema: "public", name: "x" }, title: "x", preview: false }],
    activeTabId: "t1",
  });
  const action = visibleActions(ctx(tableTab)).find((a) => a.title === t.openHistory);
  expect(action?.id).toBe("history.toggle");
  action?.run(ctx(tableTab));
  expect(useWorkspaces.getState().sidebarVisible).toBe(true);
  expect(useSidebar.getState().segments.w1).toBe("history");
  expect(titles(ctx(ws({ status: "disconnected" })))).not.toContain(t.openHistory);
});

test("Open SQLite file… is in the palette, available anywhere, without a shortcut (#117)", () => {
  const c = ctx(null);
  const action = visibleActions(c).find((a) => a.title === strings.palette.action.openSqliteFile);
  expect(action?.id).toBe("connection.openSqliteFile");
  expect(isKeymapActionId("connection.openSqliteFile")).toBe(false);
  action?.run(c);
  expect(c.openSqliteFile).toHaveBeenCalled();
  expect(titles(ctx(ws()))).toContain(strings.palette.action.openSqliteFile);
});

test("Show connections is connection.open's entry, available anywhere (#119)", () => {
  const c = ctx(null);
  const action = visibleActions(c).find((a) => a.title === strings.palette.action.showConnections);
  expect(action?.id).toBe("connection.open");
  action?.run(c);
  expect(c.showConnections).toHaveBeenCalled();
  expect(titles(ctx(ws()))).toContain(strings.palette.action.showConnections);
});

// ---- #154: Go back / Go forward, Discard / Preview, Reload tab ----

const orders = { schema: "public", name: "orders" };
const customers = { schema: "public", name: "customers" };
const tableWs = (over: Partial<Workspace> = {}) =>
  ws({
    tabs: [{ id: "t1", kind: "table", object: orders, title: "orders", preview: false }, ws().tabs[0]],
    activeTabId: "t1",
    mru: ["t1", "q1"],
    ...over,
  });
const live = () => useWorkspaces.getState().workspaces[0];
const find = (c: ActionCtx, id: string) => visibleActions(c).find((a) => a.id === id);

function resetPending() {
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
  });
}

test("Go back and Go forward walk the tabs visited, shown only when there is a step", () => {
  const t = strings.palette.action;
  useGridViews.setState({ views: {}, trails: {}, ahead: {} });
  useChrome.setState({ tableViews: {} });
  useWorkspaces.setState({ workspaces: [ws()], activeWorkspaceId: "w1" });
  expect(titles(ctx(live()))).not.toContain(t.goBack);
  expect(titles(ctx(live()))).not.toContain(t.goForward);
  useWorkspaces.getState().activateTab("w1", "q2");
  const back = find(ctx(live()), "nav.back");
  expect(back?.title).toBe(t.goBack);
  expect(titles(ctx(live()))).not.toContain(t.goForward);
  back?.run(ctx(live()));
  expect(live().activeTabId).toBe("q1");
  const fwd = find(ctx(live()), "nav.forward");
  expect(fwd?.title).toBe(t.goForward);
  fwd?.run(ctx(live()));
  expect(live().activeTabId).toBe("q2");
});

test("Go back follows the foreign key trail first, and Go forward redoes the step", () => {
  resetPending();
  useChrome.setState({ tableViews: {} });
  const view = { page: 0, sort: null, filters: [] };
  useGridViews.setState({ views: {}, trails: { t1: [{ object: customers, view }] }, ahead: {} });
  useWorkspaces.setState({ workspaces: [tableWs()], activeWorkspaceId: "w1" });
  find(ctx(live()), "nav.back")?.run(ctx(live()));
  expect(live().tabs[0]).toMatchObject({ object: customers });
  expect(titles(ctx(live()))).not.toContain(strings.palette.action.goBack);
  find(ctx(live()), "nav.forward")?.run(ctx(live()));
  expect(live().tabs[0]).toMatchObject({ object: orders });
});

test("Discard and Preview act on the active table tab's pending changes; Reload tab reloads it", () => {
  const t = strings.palette.action;
  resetPending();
  useChrome.setState({ reloads: {}, previews: {} });
  useWorkspaces.setState({ workspaces: [tableWs()], activeWorkspaceId: "w1" });
  // Nothing pending: no Discard, no Preview; Reload tab is there.
  expect(titles(ctx(live()))).not.toContain(t.discardChanges);
  expect(titles(ctx(live()))).not.toContain(t.previewChanges);
  const reload = find(ctx(live()), "tab.reload");
  expect(reload?.title).toBe(t.reloadTab);
  reload?.run(ctx(live()));
  expect(useChrome.getState().reloads.t1).toBe(1);

  usePendingChanges.getState().addInsert("t1", orders);
  const preview = find(ctx(live()), "grid.preview");
  expect(preview?.title).toBe(t.previewChanges);
  preview?.run(ctx(live()));
  expect(useChrome.getState().previews.t1).toBe(1);
  // A commit running or waiting: no Discard (the toolbar's button is off then).
  usePendingChanges.setState({ committing: { t1: true } });
  expect(titles(ctx(live()))).not.toContain(t.discardChanges);
  usePendingChanges.setState({ committing: {} });
  // Discard asks first, like its shortcut (nothing undoes it): the toolbar's dialog answers.
  useChrome.setState({ discardRequest: null });
  const discard = find(ctx(live()), "grid.discard");
  expect(discard?.title).toBe(t.discardChanges);
  discard?.run(ctx(live()));
  expect(useChrome.getState().discardRequest).toEqual({ tabId: "t1", seq: 1 });
  expect(usePendingChanges.getState().count("t1")).toBe(1);
});

test("Discard, Preview and Reload tab are table tab entries of a connected workspace", () => {
  resetPending();
  usePendingChanges.getState().addInsert("q1", orders);
  const ids = (c: ActionCtx) => visibleActions(c).map((a) => a.id);
  // A query tab.
  for (const id of ["grid.discard", "grid.preview", "tab.reload"]) expect(ids(ctx(ws()))).not.toContain(id);
  usePendingChanges.getState().addInsert("t1", orders);
  // A disconnected workspace shows no tab content.
  const off = ids(ctx(tableWs({ status: "disconnected" })));
  for (const id of ["grid.discard", "grid.preview", "tab.reload"]) expect(off).not.toContain(id);
  expect(ids(ctx(tableWs()))).toEqual(expect.arrayContaining(["grid.discard", "grid.preview", "tab.reload"]));
});

test("export_table_action_only_on_sql_table_tabs: a table tab of a connected workspace whose connection exports", () => {
  const t = strings.palette.action;
  const ids = (c: ActionCtx) => visibleActions(c).map((a) => a.id);
  // A query tab, a disconnected workspace: no Export Table….
  expect(ids(ctx(ws()))).not.toContain("transfer.exportTable");
  expect(ids(ctx(tableWs({ status: "disconnected" })))).not.toContain("transfer.exportTable");
  // Documents (MongoDB) and connections the backend does not export: none.
  expect(ids(ctx(tableWs({ dialect: null, capabilities: documentCapabilities })))).not.toContain("transfer.exportTable");
  expect(ids(ctx(tableWs({ dialect: "sqlServer", capabilities: sqlCapabilities("sqlServer") })))).not.toContain(
    "transfer.exportTable",
  );
  for (const dialect of ["postgres", "mySql", "sqlite"] as const) {
    expect(ids(ctx(tableWs({ dialect, capabilities: sqlCapabilities(dialect) })))).toContain("transfer.exportTable");
  }
  // It asks the table tab, which opens the export window on its rows (TableDataTab).
  useChrome.setState({ exports: {} });
  const action = find(ctx(tableWs()), "transfer.exportTable");
  expect(action?.title).toBe(t.exportTable);
  action?.run(ctx(tableWs()));
  expect(useChrome.getState().exports.t1).toBe(1);
  // No shortcut (plan: palette actions without one).
  expect(isKeymapActionId("transfer.exportTable")).toBe(false);
});

test("export_result_action_when_a_result_is_shown: a finished run of the active SQL tab with a result", () => {
  const t = strings.palette.action;
  const ids = (c: ActionCtx) => visibleActions(c).map((a) => a.id);
  const outcome = {
    result: { columns: [{ name: "a", typeName: "int4" }], rows: [], truncated: false },
    rowsAffected: null,
    elapsedMs: 1,
  };
  const runOf = (over: Partial<QueryRun>): QueryRun => ({
    id: 1,
    running: false,
    statements: ["select a"],
    results: [{ index: 0, outcome }],
    error: null,
    cancelled: false,
    ...over,
  });
  const queryId = ws().activeTabId ?? "";
  useQueryRuns.setState({ runs: {} });
  // No run yet: nothing to export.
  expect(ids(ctx(ws()))).not.toContain("transfer.exportResult");
  useQueryRuns.setState({ runs: { [queryId]: runOf({}) } });
  expect(ids(ctx(ws()))).toContain("transfer.exportResult");
  // Running, or only statements without rows: none.
  useQueryRuns.setState({ runs: { [queryId]: runOf({ running: true }) } });
  expect(ids(ctx(ws()))).not.toContain("transfer.exportResult");
  useQueryRuns.setState({
    runs: { [queryId]: runOf({ results: [{ index: 0, outcome: { result: null, rowsAffected: 1, elapsedMs: 1 } }] }) },
  });
  expect(ids(ctx(ws()))).not.toContain("transfer.exportResult");
  // Connections the backend does not export, or a disconnected workspace: none.
  useQueryRuns.setState({ runs: { [queryId]: runOf({}) } });
  expect(ids(ctx(ws({ dialect: "sqlServer", capabilities: sqlCapabilities("sqlServer") })))).not.toContain(
    "transfer.exportResult",
  );
  expect(ids(ctx(ws({ status: "disconnected" })))).not.toContain("transfer.exportResult");
  // It asks the SQL tab, which opens the export window on the result shown (QueryTab).
  useChrome.setState({ exports: {} });
  const action = find(ctx(ws()), "transfer.exportResult");
  expect(action?.title).toBe(t.exportResult);
  action?.run(ctx(ws()));
  expect(useChrome.getState().exports[queryId]).toBe(1);
  expect(isKeymapActionId("transfer.exportResult")).toBe(false);
  useQueryRuns.setState({ runs: {} });
});

// ---- Process list entry point (process list plan, Task 5) ----

/** A connection that lists its server's processes, and the same one without it. */
const WITH_PROCESSES: Capabilities = { ...sqlCapabilities("postgres"), processes: true };
const WITHOUT_PROCESSES: Capabilities = { ...sqlCapabilities("postgres"), processes: false };

test("palette_shows_process_list_only_with_the_capability", () => {
  const t = strings.palette.action;
  const ids = (c: ActionCtx) => visibleActions(c).map((a) => a.id);
  // The workspace's view is on screen and offers its Process List (WorkspaceView sets it).
  useChrome.setState({ processListHost: "w1", processListRequest: 0 });
  const on = ctx(ws({ capabilities: WITH_PROCESSES }));
  expect(titles(on)).toContain(t.processList);
  const action = visibleActions(on).find((a) => a.title === t.processList);
  // The keymap action's id: the palette shows its shortcut.
  expect(action?.id).toBe("processes.open");
  expect(isKeymapActionId("processes.open")).toBe(true);
  // It asks the workspace view for its dialog.
  action?.run(on);
  expect(useChrome.getState().processListRequest).toBe(1);

  // Without the capability the action is not listed.
  expect(ids(ctx(ws({ capabilities: WITHOUT_PROCESSES })))).not.toContain("processes.open");
  expect(ids(ctx(ws({ dialect: "sqlite", capabilities: sqlCapabilities("sqlite") })))).not.toContain("processes.open");
  expect(ids(ctx(ws({ dialect: null, capabilities: documentCapabilities })))).not.toContain("processes.open");
  // Nor without a workspace (the connections screen).
  expect(ids(ctx(null))).not.toContain("processes.open");
});

test("palette_hides_process_list_while_not_connected, and while the workspace's view is not on screen", () => {
  const ids = (c: ActionCtx) => visibleActions(c).map((a) => a.id);
  useChrome.setState({ processListHost: "w1" });
  expect(ids(ctx(ws({ capabilities: WITH_PROCESSES })))).toContain("processes.open");
  for (const status of ["disconnected", "connecting"] as const) {
    expect(ids(ctx(ws({ capabilities: WITH_PROCESSES, status }))), status).not.toContain("processes.open");
  }
  // The connection list is shown over the active workspace: no view would answer the request.
  useChrome.setState({ processListHost: null });
  expect(ids(ctx(ws({ capabilities: WITH_PROCESSES })))).not.toContain("processes.open");
  // Another workspace's view is the one on screen.
  useChrome.setState({ processListHost: "w2" });
  expect(ids(ctx(ws({ capabilities: WITH_PROCESSES })))).not.toContain("processes.open");
});

// ---- Split view (#267): the palette's pane entries. ----

const P = strings.palette.action;
const PANE_TITLES: string[] = [P.splitRight, P.splitDown, P.closeSplit, P.focusOtherPane, P.moveTabToOtherPane];
const paneTitles = (c: ActionCtx) => titles(c).filter((x) => PANE_TITLES.includes(x));
const q3 = { id: "q3", kind: "query" as const, title: "Query 3", sql: "", sqlSessionId: null };
/** q1 (active) and q3 on the left, q2 on the right; the left pane focused. */
const splitWs = (over: Partial<Workspace> = {}) =>
  ws({
    tabs: [ws().tabs[0], { ...ws().tabs[1], pane: 1 as const }, q3],
    mru: ["q1", "q2", "q3"],
    split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "q2" },
    ...over,
  });
/** Replaces the store's pane actions by spies for the test. */
function spyPaneActions() {
  const real = useWorkspaces.getState();
  const spies = {
    splitPane: vi.fn(),
    closeSplit: vi.fn(),
    toggleSplit: vi.fn(),
    focusOtherPane: vi.fn(),
    moveTabToOtherPane: vi.fn(),
  };
  onTestFinished(() =>
    useWorkspaces.setState({
      splitPane: real.splitPane,
      closeSplit: real.closeSplit,
      toggleSplit: real.toggleSplit,
      focusOtherPane: real.focusOtherPane,
      moveTabToOtherPane: real.moveTabToOtherPane,
    }),
  );
  useWorkspaces.setState(spies);
  return spies;
}
const runTitled = (c: ActionCtx, title: string) => {
  const a = visibleActions(c).find((x) => x.title === title);
  expect(a, title).toBeDefined();
  a?.run(c);
  return a;
};

test("palette_split_actions_follow_state: the entries listed follow the split, each calling its store action", () => {
  expect([P.splitRight, P.splitDown, P.closeSplit, P.focusOtherPane, P.moveTabToOtherPane]).toEqual([
    "Split Pane Right",
    "Split Pane Down",
    "Close Split Pane",
    "Focus Other Pane",
    "Move Tab to Other Pane",
  ]);
  const spies = spyPaneActions();
  const calls = () => Object.fromEntries(Object.entries(spies).map(([k, f]) => [k, f.mock.calls]));
  const none = { splitPane: [], closeSplit: [], toggleSplit: [], focusOtherPane: [], moveTabToOtherPane: [] };

  // Without a split: Split Pane Right (the pane.split toggle, with its shortcut) and Split Pane Down.
  const one = ctx(ws());
  expect(paneTitles(one)).toEqual([P.splitRight, P.splitDown]);
  expect(runTitled(one, P.splitRight)?.id).toBe("pane.split");
  expect(calls()).toEqual({ ...none, splitPane: [["w1", "right"]] });
  expect(isKeymapActionId(runTitled(one, P.splitDown)?.id ?? "")).toBe(false);
  expect(calls()).toEqual({ ...none, splitPane: [["w1", "right"], ["w1", "down"]] });
  for (const f of Object.values(spies)) f.mockClear();

  // Split side by side: close, focus the other pane, move the active tab, stack the panes.
  const side = ctx(splitWs());
  expect(paneTitles(side)).toEqual([P.closeSplit, P.focusOtherPane, P.moveTabToOtherPane, P.splitDown]);
  expect(runTitled(side, P.closeSplit)?.id).toBe("pane.split");
  expect(runTitled(side, P.focusOtherPane)?.id).toBe("pane.focusNext");
  expect(isKeymapActionId(runTitled(side, P.moveTabToOtherPane)?.id ?? "")).toBe(false);
  runTitled(side, P.splitDown);
  expect(calls()).toEqual({
    ...none,
    closeSplit: [["w1"]],
    focusOtherPane: [["w1"]],
    moveTabToOtherPane: [["w1", "q1"]],
    splitPane: [["w1", "down"]],
  });
  for (const f of Object.values(spies)) f.mockClear();

  // Stacked: the direction entry is Split Pane Right, and it is not the toggle (no Mod+Shift+D
  // next to it: that key would close the split).
  const stacked = ctx(splitWs({ split: { direction: "down", ratio: 0.5, focused: 0, otherActiveTabId: "q2" } }));
  expect(paneTitles(stacked)).toEqual([P.closeSplit, P.focusOtherPane, P.moveTabToOtherPane, P.splitRight]);
  expect(isKeymapActionId(runTitled(stacked, P.splitRight)?.id ?? "")).toBe(false);
  expect(calls()).toEqual({ ...none, splitPane: [["w1", "right"]] });

  // The only tab of its pane cannot move (the right pane holds q2 alone).
  const lone = ctx(splitWs({ activeTabId: "q2", split: { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: "q1" } }));
  expect(paneTitles(lone)).toEqual([P.closeSplit, P.focusOtherPane, P.splitDown]);
  // The ids listed together are unique (the palette keys its rows by id).
  for (const c of [one, side, stacked, lone]) {
    const ids = visibleActions(c).map((a) => a.id);
    expect(new Set(ids).size).toBe(ids.length);
  }
});

test("the palette's pane entries change the real store: split, stack, focus, move, close, no tab closed", () => {
  useWorkspaces.setState({ workspaces: [ws()], activeWorkspaceId: "w1" });
  const now = () => useWorkspaces.getState().workspaces[0];
  const live = () => ctx(now());
  runTitled(live(), P.splitDown);
  expect(now().split).toMatchObject({ direction: "down", focused: 1, otherActiveTabId: "q1" });
  expect(now().tabs).toHaveLength(3);
  runTitled(live(), P.splitRight);
  expect(now().split).toMatchObject({ direction: "right", focused: 1 });
  runTitled(live(), P.focusOtherPane);
  expect(now().split).toMatchObject({ focused: 0 });
  expect(now().activeTabId).toBe("q1");
  runTitled(live(), P.moveTabToOtherPane);
  expect(now().tabs.find((x) => x.id === "q1")).toMatchObject({ pane: 1 });
  expect(now().split).toMatchObject({ focused: 1, otherActiveTabId: "q2" });
  runTitled(live(), P.closeSplit);
  expect(now().split ?? null).toBeNull();
  expect(now().tabs).toHaveLength(3);
  expect(now().activeTabId).toBe("q1");
});

test("palette_split_actions_need_a_workspace: none without one; a disconnected or connecting one keeps them (layout only)", () => {
  expect(paneTitles(ctx(null))).toEqual([]);
  for (const status of ["disconnected", "connecting"] as const) {
    expect(paneTitles(ctx(ws({ status })))).toEqual([P.splitRight, P.splitDown]);
    expect(paneTitles(ctx(splitWs({ status })))).toEqual([P.closeSplit, P.focusOtherPane, P.moveTabToOtherPane, P.splitDown]);
  }
  // No SQL editor (documents): the split opens an empty pane, the entries are there.
  expect(paneTitles(ctx(ws({ dialect: null, capabilities: NO_SQL })))).toEqual([P.splitRight, P.splitDown]);
  // No tab at all: nothing to move, the rest stays.
  expect(paneTitles(ctx(ws({ tabs: [], activeTabId: null, mru: [] })))).toEqual([P.splitRight, P.splitDown]);
});

test("new_query_offered_on_key_value: as a console, and it opens a query tab", () => {
  const t = strings.palette.action;
  const requestQueryTab = vi.spyOn(useWorkspaces.getState(), "requestQueryTab").mockImplementation(() => {});
  onTestFinished(() => requestQueryTab.mockRestore());
  onTestFinished(() => useFlags.setState({ redis: false }));
  const redis = ctx(ws({ dialect: null, kind: "redis", capabilities: keyValueCapabilities, tabs: [], activeTabId: null, mru: [] }));
  // Without the experimental flag: no entry, connected or restored (key-value by its driver alone).
  const restored = ctx(ws({ dialect: null, kind: "redis", capabilities: undefined, status: "disconnected", tabs: [], activeTabId: null, mru: [] }));
  for (const off of [redis, restored]) {
    expect(visibleActions(off).map((a) => a.id)).not.toContain("query.new");
    expect(titles(off)).not.toContain(strings.console.newConsole);
  }
  useFlags.setState({ redis: true });
  expect(titles(restored)).toContain(strings.console.newConsole);
  const entry = visibleActions(redis).find((a) => a.id === "query.new");
  // Named for what it opens there, with the same shortcut (the same action id).
  expect(entry?.title).toBe(strings.console.newConsole);
  expect(titles(redis)).not.toContain(t.newQuery);
  entry?.run(redis);
  expect(requestQueryTab).toHaveBeenCalledExactlyOnceWith("w1");
  // A SQL workspace keeps its wording; a document one still has neither.
  expect(titles(ctx(ws()))).toContain(t.newQuery);
  expect(titles(ctx(ws()))).not.toContain(strings.console.newConsole);
  const docs = titles(ctx(ws({ dialect: null, capabilities: documentCapabilities })));
  expect(docs).not.toContain(t.newQuery);
  expect(docs).not.toContain(strings.console.newConsole);
});

// ---- Metrics boards étape 1, Task 8 ----

test("metrics_board_action_needs_the_capability", () => {
  const title = strings.palette.action.metricsBoard;
  const boards: Capabilities = { ...sqlCapabilities("postgres"), boards: true };
  // Off on every driver until the feature ships: the palette does not offer it.
  expect(titles(ctx(ws()))).not.toContain(title);
  for (const dialect of ["postgres", "mySql", "sqlite", "sqlServer"] as const) {
    expect(titles(ctx(ws({ dialect, capabilities: sqlCapabilities(dialect) }))), dialect).not.toContain(title);
  }
  expect(titles(ctx(ws({ capabilities: boards })))).toContain(title);
  // Never on documents or keys, whatever the connection reports; never while disconnected.
  expect(titles(ctx(ws({ dialect: null, kind: "mongoDb", capabilities: { ...documentCapabilities, boards: true } })))).not.toContain(title);
  expect(titles(ctx(ws({ dialect: null, kind: "redis", capabilities: { ...keyValueCapabilities, boards: true } })))).not.toContain(title);
  expect(titles(ctx(ws({ dialect: null, kind: "mongoDb" })))).not.toContain(title);
  expect(titles(ctx(ws({ capabilities: boards, status: "disconnected" })))).not.toContain(title);
  expect(titles(ctx(null))).not.toContain(title);
  // No shortcut (spec M16): not an action of the keymap registry.
  expect(isKeymapActionId("boards.open")).toBe(false);
});

test("Metrics Board opens the workspace's board tab, once", () => {
  const w = ws({ capabilities: { ...sqlCapabilities("postgres"), boards: true } });
  useWorkspaces.setState({ workspaces: [w], activeWorkspaceId: w.id });
  const action = ACTIONS.find((a) => a.id === "boards.open");
  const current = () => useWorkspaces.getState().workspaces[0];
  action?.run(ctx(current()));
  action?.run(ctx(current()));
  const board = current().tabs.filter((t) => t.kind === "board");
  expect(board).toHaveLength(1);
  expect(current().activeTabId).toBe(board[0].id);
});

// ---- Users and Privileges (user management plan, Task 5) ----

test("users_action_only_with_the_capability: listed on a connected workspace that reads users while its view is on screen, never otherwise", () => {
  const ids = (c: ActionCtx) => visibleActions(c).map((a) => a.id);
  const withUsers: Capabilities = { ...sqlCapabilities("postgres"), users: true };
  const withoutUsers: Capabilities = { ...sqlCapabilities("postgres"), users: false };
  onTestFinished(() => useChrome.setState({ usersHost: null, usersRequest: null }));
  // The workspace's view is on screen and offers the dialog (WorkspaceView sets it).
  useChrome.setState({ usersHost: "w1", usersRequest: null });
  const on = ctx(ws({ capabilities: withUsers }));
  const action = visibleActions(on).find((a) => a.id === "users.open");
  expect(action?.title).toBe(strings.palette.action.users);
  // No shortcut: it is not a keymap action, so the palette shows no key beside it.
  expect(isKeymapActionId("users.open")).toBe(false);
  // It asks the view of that workspace for its dialog, through the chrome store.
  action?.run(on);
  expect(useChrome.getState().usersRequest).toEqual({ workspaceId: "w1", seq: 1 });
  action?.run(on);
  expect(useChrome.getState().usersRequest).toEqual({ workspaceId: "w1", seq: 2 });

  // Without the capability the action is not listed (today: every engine, until the plan's last task).
  expect(ids(ctx(ws({ capabilities: withoutUsers })))).not.toContain("users.open");
  expect(ids(ctx(ws()))).not.toContain("users.open");
  expect(ids(ctx(ws({ dialect: "sqlite", capabilities: sqlCapabilities("sqlite") })))).not.toContain("users.open");
  expect(ids(ctx(ws({ dialect: null, capabilities: documentCapabilities })))).not.toContain("users.open");
  // Nor without a workspace (the connections screen), nor while it is not connected.
  expect(ids(ctx(null))).not.toContain("users.open");
  for (const status of ["disconnected", "connecting"] as const) {
    expect(ids(ctx(ws({ capabilities: withUsers, status }))), status).not.toContain("users.open");
  }
  // The connection list is shown over the active workspace: no view would answer the request.
  useChrome.setState({ usersHost: null });
  expect(ids(ctx(ws({ capabilities: withUsers })))).not.toContain("users.open");
  // Another workspace's view is the one on screen.
  useChrome.setState({ usersHost: "w2" });
  expect(ids(ctx(ws({ capabilities: withUsers })))).not.toContain("users.open");
});

test("users.open is in the registry once, with no disabled state: an action is listed or it is not", () => {
  expect(ACTIONS.filter((a) => a.id === "users.open")).toHaveLength(1);
  expect(Object.keys(ACTIONS.find((a) => a.id === "users.open") ?? {}).sort()).toEqual(["id", "run", "title", "when"]);
});

// ---- ER diagrams (plan 2026-12-08 ER diagrams, Task 8) ----

test("open_diagram_needs_the_capability_and_a_schema", () => {
  const t = strings.palette.action;
  const DIAGRAMS: Capabilities = { ...sqlCapabilities("postgres"), diagrams: true };
  expect(t.openDiagram).toBe("Open ER Diagram");
  const offered = (w: Workspace | null) => visibleActions(ctx(w)).some((a) => a.id === "diagram.open");
  // Offered where the connection draws diagrams (a SQL driver that has a schema graph reader, no flag since #349).
  const NO_DIAGRAMS: Capabilities = { ...sqlCapabilities("postgres"), diagrams: false };
  expect(offered(ws({ capabilities: NO_DIAGRAMS }))).toBe(false);
  expect(offered(ws({ capabilities: sqlCapabilities("sqlServer") }))).toBe(false);
  expect(offered(ws({ capabilities: sqlCapabilities("postgres") }))).toBe(true);
  expect(offered(ws({ dialect: null, kind: "mongoDb", capabilities: documentCapabilities }))).toBe(false);
  expect(offered(ws({ dialect: null, kind: "redis", capabilities: keyValueCapabilities }))).toBe(false);
  expect(offered(null)).toBe(false);
  expect(offered(ws({ capabilities: DIAGRAMS }))).toBe(true);
  expect(titles(ctx(ws({ capabilities: DIAGRAMS })))).toContain(t.openDiagram);
  // Not without a schema to draw, nor while the workspace is not connected.
  expect(offered(ws({ capabilities: DIAGRAMS, currentSchema: null }))).toBe(false);
  expect(offered(ws({ capabilities: DIAGRAMS, status: "disconnected" }))).toBe(false);
  expect(offered(ws({ capabilities: DIAGRAMS, status: "connecting" }))).toBe(false);
  // It has no shortcut: not an action of the keymap registry.
  expect(isKeymapActionId("diagram.open")).toBe(false);

  // It opens the diagram of the current schema, through the store; again, the same tab.
  const live = ws({ capabilities: DIAGRAMS, currentSchema: "audit" });
  useWorkspaces.setState({ workspaces: [live], activeWorkspaceId: "w1" });
  const run = () => {
    const w = useWorkspaces.getState().workspaces[0];
    const c = ctx(w);
    visibleActions(c).find((a) => a.id === "diagram.open")?.run(c);
  };
  run();
  const now = () => useWorkspaces.getState().workspaces[0];
  const tab = now().tabs[2];
  expect(tab).toEqual({ id: tab.id, kind: "diagram", title: "Diagram: audit", schema: "audit" });
  expect(now().activeTabId).toBe(tab.id);
  run();
  expect(now().tabs).toHaveLength(3);
});

test("show_table_in_diagram_on_a_table_tab", () => {
  const t = strings.palette.action;
  expect(t.showTableInDiagram).toBe("Show Table in Diagram");
  const DIAGRAMS: Capabilities = { ...sqlCapabilities("postgres"), diagrams: true };
  const table = {
    id: "t1",
    kind: "table" as const,
    title: "orders",
    object: { schema: "audit", name: "orders" },
    preview: false,
  } as unknown as Workspace["tabs"][number];
  const withTable = (over: Partial<Workspace> = {}) =>
    ws({ tabs: [table], activeTabId: "t1", mru: ["t1"], capabilities: DIAGRAMS, ...over });
  const offered = (w: Workspace) => visibleActions(ctx(w)).some((a) => a.id === "diagram.showTable");
  // A table tab, on a connection that draws diagrams; not a query tab, not without the capability.
  expect(offered(withTable())).toBe(true);
  expect(offered(withTable({ capabilities: { ...sqlCapabilities("postgres"), diagrams: false } }))).toBe(false);
  expect(offered(ws({ capabilities: DIAGRAMS }))).toBe(false);
  expect(offered(withTable({ status: "disconnected" }))).toBe(false);
  expect(isKeymapActionId("diagram.showTable")).toBe(false);
  // Not on a view's tab (the catalog says what it is): diagrams have tables only.
  useCatalog.setState({
    catalogs: {
      w1: { audit: { catalog: { schema: "audit", tables: [{ name: "orders", kind: "view", columns: [] }] }, loadedAt: 1 } },
    },
  });
  expect(offered(withTable())).toBe(false);
  useCatalog.setState({
    catalogs: {
      w1: { audit: { catalog: { schema: "audit", tables: [{ name: "orders", kind: "table", columns: [] }] }, loadedAt: 1 } },
    },
  });
  expect(offered(withTable())).toBe(true);
  useCatalog.setState({ catalogs: {} });

  // It opens the diagram of the table's own schema, on that table and its neighbours.
  useDiagramViews.setState({ views: new Map() });
  useWorkspaces.setState({ workspaces: [withTable()], activeWorkspaceId: "w1" });
  const c = ctx(useWorkspaces.getState().workspaces[0]);
  visibleActions(c).find((a) => a.id === "diagram.showTable")?.run(c);
  const now = useWorkspaces.getState().workspaces[0];
  const diagram = now.tabs.find((x) => x.kind === "diagram")!;
  expect(diagram).toMatchObject({ schema: "audit" });
  expect(now.activeTabId).toBe(diagram.id);
  expect(useDiagramViews.getState().getView(diagram.id)).toMatchObject({ mode: "neighbours", focus: "orders" });
});

test("New SQL query on a disconnected workspace opens no tab and offers to connect (#371)", () => {
  const off = ws({ status: "disconnected" });
  useWorkspaces.setState({ workspaces: [off], activeWorkspaceId: "w1", queryTabAsk: null, connectRequest: null });
  onTestFinished(() => useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, queryTabAsk: null }));
  visibleActions(ctx(off)).find((a) => a.id === "query.new")?.run(ctx(off));
  expect(useWorkspaces.getState().workspaces[0].tabs).toHaveLength(off.tabs.length);
  expect(useWorkspaces.getState().queryTabAsk).toEqual({ wsId: "w1", request: {} });
  expect(useWorkspaces.getState().connectRequest).toBeNull();
});

test("palette_has_check_for_updates: everywhere, no shortcut, a manual check shown in the update dialog", async () => {
  const ipc = await import("../../lib/ipc");
  const { __resetUpdatesForTests, useUpdates } = await import("../../stores/updates");
  __resetUpdatesForTests();
  vi.mocked(ipc.updateCheck).mockReturnValue(new Promise(() => {}));
  const t = strings.palette.action;
  for (const c of [ctx(null), ctx(ws())]) expect(titles(c)).toContain(t.checkForUpdates);
  const action = ACTIONS.find((a) => a.title === t.checkForUpdates);
  expect(action?.id).toBe("updates.check");
  expect(isKeymapActionId("updates.check")).toBe(false);
  action?.run(ctx(null));
  expect(ipc.updateCheck).toHaveBeenCalledWith(true);
  expect(useUpdates.getState().dialog).toEqual({ kind: "checking" });
});

test("import_csv_action_when_grid_editing: a connected workspace whose connection imports", () => {
  const t = strings.palette.action;
  const ids = (c: ActionCtx) => visibleActions(c).map((a) => a.id);
  __resetTransfersForTests();
  // Not disconnected, not documents, not an engine the backend does not import, not read-only.
  expect(ids(ctx(ws({ status: "disconnected" })))).not.toContain("transfer.importCsv");
  expect(ids(ctx(ws({ dialect: null, capabilities: documentCapabilities })))).not.toContain("transfer.importCsv");
  expect(ids(ctx(ws({ dialect: "sqlServer", capabilities: sqlCapabilities("sqlServer") })))).not.toContain(
    "transfer.importCsv",
  );
  expect(
    ids(ctx(ws({ dialect: "clickHouse", capabilities: sqlCapabilities("clickHouse") }))),
  ).not.toContain("transfer.importCsv");
  expect(
    ids(ctx(ws({ capabilities: { ...sqlCapabilities("postgres"), gridEditing: false } }))),
  ).not.toContain("transfer.importCsv");
  for (const dialect of ["postgres", "mySql", "sqlite"] as const) {
    expect(ids(ctx(ws({ dialect, capabilities: sqlCapabilities(dialect) })))).toContain("transfer.importCsv");
  }
  // From a query tab: the window asks for the table.
  const fromQuery = find(ctx(ws()), "transfer.importCsv");
  expect(fromQuery?.title).toBe(t.importCsv);
  fromQuery?.run(ctx(ws()));
  expect(useTransfers.getState().importDialog).toEqual({ workspaceId: "w1" });
  // From a table tab: its table is preselected.
  find(ctx(tableWs()), "transfer.importCsv")?.run(ctx(tableWs()));
  expect(useTransfers.getState().importDialog).toEqual({ workspaceId: "w1", object: orders });
  expect(isKeymapActionId("transfer.importCsv")).toBe(false);
});
