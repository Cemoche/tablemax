// Split view étape 1, Task 1: two panes in the workspace store (no interface yet).
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import { strings } from "../lib/strings";
import type { Capabilities, ConnectionConfig, ObjectRef, WorkspaceInfo } from "../lib/types";
import { useChrome } from "./chrome";
import { useConnections } from "./connections";
import { useFlags } from "./flags";
import { useGridViews } from "./gridViews";
import { usePendingChanges } from "./pendingChanges";
import { useQueryRuns } from "./queryRuns";
import {
  type PaneIndex,
  SPLIT_RATIO_DEFAULT,
  SPLIT_RATIO_MAX,
  SPLIT_RATIO_MIN,
  type Tab,
  type Workspace,
  focusedPane,
  keyValueCapabilities,
  normalizeSplit,
  paneActiveTabId,
  paneMru,
  paneOf,
  paneTabs,
  sqlCapabilities,
  useWorkspaces,
} from "./workspaces";

vi.mock("../lib/ipc");

const cfg: ConnectionConfig = {
  id: "c1",
  name: "Local PG",
  color: "swatch-1",
  envTag: "dev",
  kind: "postgres",
  host: "localhost",
  port: 5432,
  user: "u",
  database: null,
  sqlitePath: null,
  passwordMode: "keyring",
  group: null,
  ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null },
  ssh: null,
};

const PG_CAPS: Capabilities = { ...sqlCapabilities("postgres") };

const DOC_CAPS: Capabilities = {
  ...PG_CAPS,
  sqlEditor: false,
  gridEditing: false,
  routines: false,
  ddl: false,
  foreignKeys: false,
  documents: true,
  databaseSwitch: false,
};

const info = (over: Partial<WorkspaceInfo> = {}): WorkspaceInfo => ({
  workspaceId: "w1",
  security: { tls: "unknown" as const, sshTunnel: false },
  connectionId: "c1",
  dialect: "postgres",
  serverVersion: "16",
  database: null,
  target: "server-1",
  capabilities: PG_CAPS,
  ...over,
});

beforeEach(() => {
  vi.resetAllMocks();
  vi.restoreAllMocks();
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, closeRequest: null, connectRequest: null });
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
  useGridViews.setState({ views: {} });
  useConnections.setState({ items: [cfg] });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info());
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  vi.mocked(ipc.workspaceClose).mockResolvedValue(undefined);
});

const open = async () => {
  await useWorkspaces.getState().openWorkspace("c1");
  return useWorkspaces.getState().workspaces[0].id;
};
const s = () => useWorkspaces.getState();
const ws = () => useWorkspaces.getState().workspaces[0];
const table = (name: string): ObjectRef => ({ schema: "public", name });
/** The id of the tab showing table `name`. */
const tab = (name: string) => {
  const t = ws().tabs.find((x) => x.kind === "table" && x.object.name === name);
  if (!t) throw new Error(`no tab for ${name}`);
  return t.id;
};
const ids = (pane: PaneIndex) => paneTabs(ws(), pane).map((t) => t.id);
const active = () => ws().activeTabId;

/** Pane 0: tables a, b (b active); pane 1 (focused): the split's query tab. */
const splitWithQuery = async () => {
  const id = await open();
  s().openTableTab(id, table("a"));
  s().openTableTab(id, table("b"));
  s().splitPane(id, "right");
  const q = active() as string;
  return { id, a: tab("a"), b: tab("b"), q };
};

test("split_right_opens_a_focused_pane_with_a_sql_tab", async () => {
  const id = await open();
  s().openTableTab(id, table("users"));
  const users = tab("users");
  s().splitPane(id, "right");
  const w = ws();
  expect(w.split).toEqual({ direction: "right", ratio: SPLIT_RATIO_DEFAULT, focused: 1, otherActiveTabId: users });
  expect(focusedPane(w)).toBe(1);
  expect(ids(0)).toEqual([users]);
  const [q] = paneTabs(w, 1);
  expect(q).toMatchObject({ kind: "query", pane: 1 });
  expect(paneTabs(w, 1)).toHaveLength(1);
  expect(w.activeTabId).toBe(q.id);
  expect(paneActiveTabId(w, 0)).toBe(users);
  expect(paneActiveTabId(w, 1)).toBe(q.id);
  // Down splits the same way, below.
  s().closeSplit(id);
  s().splitPane(id, "down");
  expect(ws().split).toMatchObject({ direction: "down", focused: 1 });
  // toggleSplit closes a split, and splits to the right without one.
  s().toggleSplit(id);
  expect(ws().split).toBeNull();
  s().toggleSplit(id);
  expect(ws().split).toMatchObject({ direction: "right", focused: 1 });
});

test("split_without_sql_editor_opens_an_empty_pane", async () => {
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ dialect: null, capabilities: DOC_CAPS }));
  const id = await open();
  s().openTableTab(id, { schema: "app", name: "users" });
  const users = tab("users");
  s().splitPane(id, "right");
  expect(ws().split).toMatchObject({ focused: 1, otherActiveTabId: users });
  expect(ws().tabs).toHaveLength(1);
  expect(ids(1)).toEqual([]);
  expect(active()).toBeNull();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
  // What opens next goes to the new pane.
  s().openTableTab(id, { schema: "app", name: "logs" });
  expect(ids(1)).toEqual([tab("logs")]);
});

test("split_again_only_changes_direction", async () => {
  const { id, q } = await splitWithQuery();
  s().setSplitRatio(id, 0.3);
  const before = ws();
  s().splitPane(id, "down");
  expect(ws().split).toEqual({ ...before.split, direction: "down" });
  expect(ws().tabs).toEqual(before.tabs);
  expect(active()).toBe(q);
});

test("focus_pane_swaps_active_tabs", async () => {
  const { id, b, q } = await splitWithQuery();
  const { mru, nav } = ws();
  s().focusPane(id, 0);
  expect(active()).toBe(b);
  expect(ws().split).toMatchObject({ focused: 0, otherActiveTabId: q });
  expect(ws().mru).toEqual(mru);
  expect(ws().nav).toEqual(nav);
  // The pane already focused: nothing changes.
  const same = ws();
  s().focusPane(id, 0);
  expect(ws()).toBe(same);
  s().focusOtherPane(id);
  expect(active()).toBe(q);
  expect(ws().split).toMatchObject({ focused: 1, otherActiveTabId: b });
  expect(ws().mru).toEqual(mru);
  expect(ws().nav).toEqual(nav);
  // Without a split there is no other pane.
  s().closeSplit(id);
  const one = ws();
  s().focusPane(id, 1);
  s().focusOtherPane(id);
  expect(ws()).toBe(one);
});

test("open_table_goes_to_focused_pane", async () => {
  const { id, a, b, q } = await splitWithQuery();
  s().openTableTab(id, table("c"));
  const c = tab("c");
  expect(ids(1)).toEqual([q, c]);
  expect(active()).toBe(c);
  expect(paneOf(ws().tabs.find((t) => t.id === c) as Tab)).toBe(1);
  s().focusPane(id, 0);
  s().openTableTab(id, table("d"));
  expect(ids(0)).toEqual([a, b, tab("d")]);
  expect(active()).toBe(tab("d"));
  // Query tabs too, and a saved query opened as a new tab.
  s().focusPane(id, 1);
  s().openQueryTab(id);
  s().openSavedQueryTab(id, "report", "select 1");
  expect(ids(1)).toHaveLength(4);
  expect(paneTabs(ws(), 1).map((t) => t.kind)).toEqual(["query", "table", "query", "query"]);
  expect(ids(0)).toHaveLength(3);
});

test("open_table_open_in_other_pane_focuses_it", async () => {
  const { id, a, b, q } = await splitWithQuery();
  const count = ws().tabs.length;
  // A single click on a table open on the left goes there; nothing new opens.
  s().openTableTab(id, table("a"), { preview: true });
  expect(ws().tabs).toHaveLength(count);
  expect(active()).toBe(a);
  expect(ws().split).toMatchObject({ focused: 0, otherActiveTabId: q });
  expect(ids(1)).toEqual([q]);
  // A saved query already linked to a tab of the other pane is activated there.
  s().focusPane(id, 1);
  s().updateTab(id, q, { savedName: "report", savedSql: "select 1" });
  s().focusPane(id, 0);
  s().openSavedQueryTab(id, "report", "select 1");
  expect(active()).toBe(q);
  expect(ws().split).toMatchObject({ focused: 1, otherActiveTabId: a });
  expect(ids(0)).toEqual([a, b]);
});

test("preview_tab_is_per_pane", async () => {
  const id = await open();
  s().openTableTab(id, table("left"), { preview: true });
  const left = tab("left");
  s().splitPane(id, "right");
  const dropView = vi.spyOn(useGridViews.getState(), "dropView");
  s().openTableTab(id, table("one"), { preview: true });
  const one = tab("one");
  // The right pane gets its own preview tab: the left one stays.
  expect(ids(0)).toEqual([left]);
  expect(ids(1)).toContain(one);
  s().openTableTab(id, table("two"), { preview: true });
  const two = tab("two");
  expect(ws().tabs.some((t) => t.id === one)).toBe(false);
  expect(ids(0)).toEqual([left]);
  expect(ids(1)).toContain(two);
  expect(active()).toBe(two);
  expect(dropView).toHaveBeenCalledWith(one);
  expect(dropView).not.toHaveBeenCalledWith(left);
  // Back on the left, a single click replaces the left preview only.
  s().focusPane(id, 0);
  s().openTableTab(id, table("three"), { preview: true });
  expect(ids(0)).toEqual([tab("three")]);
  expect(ids(1)).toContain(two);
});

test("close_last_tab_of_a_pane_ends_the_split", async () => {
  const { id, a, b, q } = await splitWithQuery();
  s().closeTab(id, q);
  expect(ws().split).toBeNull();
  expect(ws().tabs.map((t) => t.id)).toEqual([a, b]);
  expect(active()).toBe(b);
  // The last tab of the focused pane: the other pane's tab becomes active, without `pane`.
  s().splitPane(id, "right");
  const q2 = active() as string;
  s().focusPane(id, 0);
  s().closeTab(id, a);
  s().closeTab(id, b);
  expect(ws().split).toBeNull();
  expect(ws().tabs.map((t) => t.id)).toEqual([q2]);
  expect(ws().tabs[0].pane).toBeUndefined();
  expect(active()).toBe(q2);
});

test("closing the active tab of a pane activates another tab of that pane", async () => {
  const { id, a, b, q } = await splitWithQuery();
  s().openTableTab(id, table("c"));
  const c = tab("c");
  // a is more recent than q in the workspace's mru, but sits in the other pane.
  s().activateTab(id, a);
  s().activateTab(id, c);
  s().closeTab(id, c);
  expect(active()).toBe(q);
  expect(ws().split).toMatchObject({ focused: 1, otherActiveTabId: a });
  // Closing the active tab of the pane not focused picks in that pane, focus stays.
  s().closeTab(id, a);
  expect(active()).toBe(q);
  expect(ws().split).toMatchObject({ focused: 1, otherActiveTabId: b });
});

test("close_split_moves_tabs_and_keeps_focus_tab", async () => {
  const { id, a, b, q } = await splitWithQuery();
  s().openTableTab(id, table("c"));
  const c = tab("c");
  s().focusPane(id, 0);
  s().openTableTab(id, table("d"));
  const d = tab("d");
  s().focusPane(id, 1);
  // Bar order interleaves the panes: a, b, q, c, d.
  expect(ws().tabs.map((t) => t.id)).toEqual([a, b, q, c, d]);
  const { mru, nav } = ws();
  s().closeSplit(id);
  expect(ws().split).toBeNull();
  expect(ws().tabs.map((t) => t.id)).toEqual([a, b, d, q, c]);
  expect(ws().tabs.every((t) => t.pane === undefined)).toBe(true);
  expect(active()).toBe(c);
  expect(ws().mru).toEqual(mru);
  expect(ws().nav).toEqual(nav);
  // The left pane focused: its active tab stays active.
  s().moveTabToOtherPane(id, q);
  s().focusPane(id, 0);
  const left = active();
  s().closeSplit(id);
  expect(active()).toBe(left);
  // Two preview tabs (one per pane) leave one preview tab: the active one.
  s().openTableTab(id, table("p0"), { preview: true });
  s().splitPane(id, "right");
  s().openTableTab(id, table("p1"), { preview: true });
  s().closeSplit(id);
  const previews = ws().tabs.filter((t) => t.kind === "table" && t.preview).map((t) => t.id);
  expect(previews).toEqual([tab("p1")]);
  expect(active()).toBe(tab("p1"));
});

test("move_tab_to_other_pane", async () => {
  const id = await open();
  s().openTableTab(id, table("a"));
  s().openTableTab(id, table("b"));
  s().openTableTab(id, table("c"));
  const [a, b, c] = [tab("a"), tab("b"), tab("c")];
  // Without a split: a new pane on the right with that tab alone, focused.
  s().moveTabToOtherPane(id, b);
  expect(ws().split).toEqual({ direction: "right", ratio: SPLIT_RATIO_DEFAULT, focused: 1, otherActiveTabId: c });
  expect(ids(0)).toEqual([a, c]);
  expect(ids(1)).toEqual([b]);
  expect(active()).toBe(b);
  // With a split: the tab goes to the end of the other pane, active there, focused.
  s().moveTabToOtherPane(id, a);
  expect(ids(0)).toEqual([c]);
  expect(ids(1)).toEqual([b, a]);
  expect(active()).toBe(a);
  expect(ws().split).toMatchObject({ focused: 1, otherActiveTabId: c });
  // Moving the active tab of a pane: that pane activates its most recently used tab.
  s().moveTabToOtherPane(id, a);
  expect(ids(0)).toEqual([c, a]);
  expect(ids(1)).toEqual([b]);
  expect(active()).toBe(a);
  expect(ws().split).toMatchObject({ focused: 0, otherActiveTabId: b });
  expect(ws().tabs.find((t) => t.id === a)?.pane).toBeUndefined();
  // A moved preview tab is pinned (the other pane may already have its own preview).
  s().openTableTab(id, table("p"), { preview: true });
  s().focusPane(id, 1);
  s().openTableTab(id, table("r"), { preview: true });
  s().moveTabToOtherPane(id, tab("p"));
  const previewOf = (name: string) => (ws().tabs.find((t) => t.id === tab(name)) as Tab & { kind: "table" }).preview;
  expect(previewOf("p")).toBe(false);
  expect(previewOf("r")).toBe(true);
});

test("move_only_tab_of_pane_is_refused", async () => {
  const id = await open();
  s().openTableTab(id, table("a"));
  const one = ws();
  s().moveTabToOtherPane(id, tab("a"));
  expect(ws()).toEqual(one);
  expect(ws().split).toBeUndefined();
  s().splitPane(id, "right");
  const q = active() as string;
  const split = ws();
  s().moveTabToOtherPane(id, q);
  s().moveTabToOtherPane(id, tab("a"));
  expect(ws()).toEqual(split);
  // An unknown tab: nothing either.
  s().moveTabToOtherPane(id, "nope");
  expect(ws()).toEqual(split);
});

test("cycle_goto_and_mru_stay_in_focused_pane", async () => {
  const { id, a, b, q } = await splitWithQuery();
  s().openTableTab(id, table("c"));
  const c = tab("c");
  s().cycleTab(id, 1);
  expect(active()).toBe(q);
  s().cycleTab(id, 1);
  expect(active()).toBe(c);
  s().cycleTab(id, -1);
  expect(active()).toBe(q);
  // Mod+1…9 count the tabs of the focused pane.
  s().activateTabAt(id, 1);
  expect(active()).toBe(c);
  s().activateTabAt(id, 2);
  expect(active()).toBe(c);
  s().focusPane(id, 0);
  s().activateTabAt(id, 0);
  expect(active()).toBe(a);
  s().cycleTab(id, -1);
  expect(active()).toBe(b);
  expect(ws().split).toMatchObject({ focused: 0, otherActiveTabId: c });
  // Each pane's mru is the workspace's, filtered to the pane.
  expect(paneMru(ws(), 0)).toEqual([b, a]);
  expect(paneMru(ws(), 1)).toEqual([c, q]);
  expect(paneMru(ws(), 0).concat(paneMru(ws(), 1)).sort()).toEqual([...ws().mru].sort());
});

test("close_others_stays_in_the_pane", async () => {
  const { id, a, b, q } = await splitWithQuery();
  s().openTableTab(id, table("c"));
  s().openTableTab(id, table("d"));
  const [c, d] = [tab("c"), tab("d")];
  s().closeOtherTabs(id, c);
  expect(ids(1)).toEqual([c]);
  expect(ids(0)).toEqual([a, b]);
  expect(active()).toBe(c);
  expect(ws().tabs.some((t) => t.id === q || t.id === d)).toBe(false);
  expect(ws().split).toMatchObject({ focused: 1, otherActiveTabId: b });
});

test("navigate_crosses_panes", async () => {
  const { id, a, b, q } = await splitWithQuery();
  s().openTableTab(id, table("c"));
  const c = tab("c");
  // History: a, b, q, c (the split's query tab was a visit).
  expect(s().navigate(id, -1)).toBe(true);
  expect(active()).toBe(q);
  expect(focusedPane(ws())).toBe(1);
  expect(s().navigate(id, -1)).toBe(true);
  expect(active()).toBe(b);
  expect(ws().split).toMatchObject({ focused: 0, otherActiveTabId: q });
  expect(s().navigate(id, -1)).toBe(true);
  expect(active()).toBe(a);
  expect(s().navigate(id, 1)).toBe(true);
  expect(active()).toBe(b);
  expect(s().navigate(id, 1)).toBe(true);
  expect(active()).toBe(q);
  expect(ws().split).toMatchObject({ focused: 1, otherActiveTabId: b });
  expect(s().navigate(id, 1)).toBe(true);
  expect(active()).toBe(c);
  expect(s().navigate(id, 1)).toBe(false);
});

test("switch_database_may_end_the_split", async () => {
  const { id, a, q } = await splitWithQuery();
  s().openTableTab(id, table("c"));
  // Pane 0: a, b, q; pane 1: c (only a table).
  s().moveTabToOtherPane(id, q);
  expect(ids(1)).toEqual([tab("c")]);
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info({ database: "other" }));
  await s().switchDatabase(id, "other");
  expect(ws().split).toBeNull();
  expect(ws().tabs.map((t) => t.id)).toEqual([q]);
  expect(ws().tabs[0].pane).toBeUndefined();
  expect(active()).toBe(q);
  expect(ws().tabs.some((t) => t.id === a)).toBe(false);
});

test("switch_database_may_end_the_split_also_when_the_schemas_fail (#40)", async () => {
  const { id, a, q } = await splitWithQuery();
  s().openTableTab(id, table("c"));
  s().moveTabToOtherPane(id, q);
  expect(ids(1)).toEqual([tab("c")]);
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info({ database: "other" }));
  vi.mocked(ipc.schemasList).mockRejectedValue({ kind: "io", message: "boom" });
  await s().switchDatabase(id, "other");
  expect(ws().split).toBeNull();
  expect(ws().tabs.map((t) => t.id)).toEqual([q]);
  expect(ws().tabs[0].pane).toBeUndefined();
  expect(active()).toBe(q);
  expect(ws().tabs.some((t) => t.id === a)).toBe(false);
  expect(ws()).toMatchObject({
    database: "other",
    schemas: [],
    currentSchema: null,
    notice: strings.workspace.schemasFailedAfterSwitch("other", "boom"),
  });
});

test.each([
  ["the schemas load", false],
  ["the schemas fail", true],
])("switch_database_with_only_table_tabs_in_both_panes_ends_the_split (%s, #40)", async (_, fail) => {
  const { id, q } = await splitWithQuery();
  s().openTableTab(id, table("c"));
  s().closeTab(id, q);
  // Pane 0: a, b; pane 1: c.
  expect(ids(1)).toEqual([tab("c")]);
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info({ database: "other" }));
  if (fail) vi.mocked(ipc.schemasList).mockRejectedValue({ kind: "io", message: "boom" });
  await s().switchDatabase(id, "other");
  expect(ws().split).toBeNull();
  expect(ws().tabs).toEqual([]);
  expect(active()).toBeNull();
  expect(ws().database).toBe("other");
});

test("switch_database_keeps_a_split_whose_panes_keep_tabs", async () => {
  const { id, q } = await splitWithQuery();
  s().focusPane(id, 0);
  s().openQueryTab(id);
  const q0 = active() as string;
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info({ database: "other" }));
  await s().switchDatabase(id, "other");
  expect(ws().split).toMatchObject({ focused: 0, otherActiveTabId: q });
  expect(ids(0)).toEqual([q0]);
  expect(ids(1)).toEqual([q]);
  expect(active()).toBe(q0);
});

test("close_workspace_counts_pending_of_both_panes", async () => {
  const { id, a, q } = await splitWithQuery();
  s().openTableTab(id, table("c"));
  const c = tab("c");
  usePendingChanges.getState().addInsert(a, table("a"));
  usePendingChanges.getState().addInsert(c, table("c"));
  usePendingChanges.getState().addInsert(c, table("c"));
  expect(ids(1)).toEqual([q, c]);
  await s().closeWorkspace(id);
  expect(s().closeRequest).toEqual({ wsId: id, tabId: null, count: 3, tabs: 2 });
  expect(ipc.workspaceClose).not.toHaveBeenCalled();
});

test("pane_actions_never_touch_per_tab_state", async () => {
  const { id, a, b, q } = await splitWithQuery();
  usePendingChanges.getState().addInsert(a, table("a"));
  usePendingChanges.getState().addInsert(b, table("b"));
  const dropView = vi.spyOn(useGridViews.getState(), "dropView");
  const dropPending = vi.spyOn(usePendingChanges.getState(), "drop");
  const dropRun = vi.spyOn(useQueryRuns.getState(), "drop");
  // Every way the chrome store forgets a tab (dropTableView, or forget once #153 lands).
  const chrome = useChrome.getState() as unknown as Record<string, (...args: unknown[]) => unknown>;
  const forgetters = Object.keys(chrome)
    .filter((k) => /^(drop|forget)/.test(k) && typeof chrome[k] === "function")
    .map((k) => vi.spyOn(chrome, k));
  expect(forgetters.length).toBeGreaterThan(0);
  const tabsBefore = new Set(ws().tabs.map((t) => t.id));

  s().focusPane(id, 0);
  s().focusOtherPane(id);
  s().moveTabToOtherPane(id, a);
  s().moveTabToOtherPane(id, q);
  s().setSplitRatio(id, 0.7);
  s().splitPane(id, "down");
  s().closeSplit(id);
  s().moveTabToOtherPane(id, b);
  s().toggleSplit(id);
  s().toggleSplit(id);
  s().splitPane(id, "right");
  s().closeSplit(id);

  expect(dropView).not.toHaveBeenCalled();
  expect(dropPending).not.toHaveBeenCalled();
  expect(dropRun).not.toHaveBeenCalled();
  for (const f of forgetters) expect(f).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
  expect(usePendingChanges.getState().count(a)).toBe(1);
  expect(usePendingChanges.getState().count(b)).toBe(1);
  // No tab closed (splits only add query tabs).
  for (const t of tabsBefore) expect(ws().tabs.some((x) => x.id === t)).toBe(true);
});

test("ratio_is_clamped", async () => {
  const id = await open();
  s().openTableTab(id, table("a"));
  s().setSplitRatio(id, 0.3);
  expect(ws().split).toBeUndefined();
  s().splitPane(id, "right");
  expect(ws().split?.ratio).toBe(SPLIT_RATIO_DEFAULT);
  s().setSplitRatio(id, 0.05);
  expect(ws().split?.ratio).toBe(SPLIT_RATIO_MIN);
  s().setSplitRatio(id, 0.95);
  expect(ws().split?.ratio).toBe(SPLIT_RATIO_MAX);
  s().setSplitRatio(id, 0.333);
  expect(ws().split?.ratio).toBe(0.33);
  s().setSplitRatio(id, 0.6789);
  expect(ws().split?.ratio).toBe(0.68);
  s().setSplitRatio(id, Number.NaN);
  expect(ws().split?.ratio).toBe(0.68);
});

const restored = (over: Partial<Workspace> = {}): Workspace => ({
  id: "restored:1",
  connectionId: "c1",
  name: "Local PG",
  color: "swatch-1",
  envTag: "dev",
  dialect: "postgres",
  status: "disconnected",
  database: null,
  schemas: ["public"],
  currentSchema: "public",
  tabs: [
    { id: "t1", kind: "table", object: table("a"), title: "a", preview: false },
    { id: "t2", kind: "table", object: table("b"), title: "b", preview: false, pane: 1 },
    { id: "t3", kind: "query", title: "Query 1", sql: "", sqlSessionId: null, pane: 1 },
  ],
  activeTabId: "t1",
  mru: ["t1", "t3", "t2"],
  split: { direction: "right", ratio: 0.4, focused: 0, otherActiveTabId: "t3" },
  ...over,
});

test("normalize_split_repairs_inconsistent_state", () => {
  // A consistent workspace comes back as is.
  const ok = restored();
  expect(normalizeSplit(ok)).toBe(ok);
  const plain = restored({
    split: undefined,
    tabs: restored().tabs.map(({ id, title }): Tab => ({ id, kind: "query", title, sql: "", sqlSessionId: null })),
  });
  expect(normalizeSplit(plain)).toBe(plain);

  // An empty pane ends the split.
  const empty = normalizeSplit(restored({ tabs: restored().tabs.slice(0, 1), split: { direction: "down", ratio: 0.5, focused: 1, otherActiveTabId: "t1" }, activeTabId: null }));
  expect(empty.split).toBeNull();
  expect(empty.tabs.map((t) => t.id)).toEqual(["t1"]);
  expect(empty.activeTabId).toBe("t1");

  // Active tabs in the wrong pane are taken from each pane's mru.
  const wrong = normalizeSplit(restored({ activeTabId: "t2", split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "t1" } }));
  expect(wrong.activeTabId).toBe("t1");
  expect(wrong.split?.otherActiveTabId).toBe("t3");
  const gone = normalizeSplit(restored({ activeTabId: "zz", split: { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: null } }));
  expect(gone.activeTabId).toBe("t3");
  expect(gone.split?.otherActiveTabId).toBe("t1");

  // `pane: 1` without a split.
  const stray = normalizeSplit(restored({ split: null }));
  expect(stray.tabs.every((t) => t.pane === undefined)).toBe(true);
  expect(stray.tabs.map((t) => t.id)).toEqual(["t1", "t2", "t3"]);
  expect(stray.activeTabId).toBe("t1");

  // Two preview tabs in a pane: the active one stays a preview.
  const two = normalizeSplit(
    restored({
      tabs: [
        { id: "t1", kind: "table", object: table("a"), title: "a", preview: true },
        { id: "t4", kind: "table", object: table("d"), title: "d", preview: true },
        { id: "t2", kind: "table", object: table("b"), title: "b", preview: true, pane: 1 },
      ],
      activeTabId: "t4",
      mru: ["t4", "t2", "t1"],
      split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "t2" },
    }),
  );
  const previews = two.tabs.filter((t) => t.kind === "table" && t.preview).map((t) => t.id);
  expect(previews).toEqual(["t4", "t2"]);

  // A ratio out of bounds is clamped; a split that makes no sense is dropped.
  expect(normalizeSplit(restored({ split: { ...restored().split!, ratio: 3 } })).split?.ratio).toBe(SPLIT_RATIO_MAX);
  expect(normalizeSplit(restored({ split: { ...restored().split!, ratio: Number.NaN } })).split?.ratio).toBe(SPLIT_RATIO_DEFAULT);
  const bad = normalizeSplit(restored({ split: { ...restored().split!, direction: "left" as never } }));
  expect(bad.split).toBeNull();
  expect(bad.tabs.every((t) => t.pane === undefined)).toBe(true);
  expect(bad.activeTabId).toBe("t1");

  // restoreWorkspaces repairs what it receives.
  useWorkspaces.getState().restoreWorkspaces([restored({ activeTabId: "t2" })], "restored:1");
  expect(ws().activeTabId).toBe("t1");
  expect(ws().split).toMatchObject({ focused: 0, otherActiveTabId: "t3", ratio: 0.4 });
});

test("normalize_split_drops_pane_values_other_than_1", () => {
  // From elsewhere (a hand-edited session, a later version): "1" or 2 is no pane, the tab is
  // in the first pane, and the result is stable (normalizing twice changes nothing more).
  const odd = (pane: unknown): Tab => ({ id: "t9", kind: "query", title: "Query 9", sql: "", sqlSessionId: null, pane: pane as 1 });
  const ended = normalizeSplit(
    restored({
      tabs: [{ ...restored().tabs[0], pane: "1" as never }, odd(2)],
      activeTabId: "t1",
      mru: ["t1", "t9"],
      split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: null },
    }),
  );
  expect(ended.split).toBeNull();
  expect(ended.tabs.map((t) => [t.id, t.pane])).toEqual([
    ["t1", undefined],
    ["t9", undefined],
  ]);
  expect(normalizeSplit(ended)).toBe(ended);

  const kept = normalizeSplit(restored({ tabs: [...restored().tabs, odd("1"), { ...odd(2), id: "t8" }] }));
  expect(kept.split).toMatchObject({ focused: 0, otherActiveTabId: "t3" });
  expect(kept.tabs.map((t) => [t.id, t.pane])).toEqual([
    ["t1", undefined],
    ["t2", 1],
    ["t3", 1],
    ["t9", undefined],
    ["t8", undefined],
  ]);
  expect(normalizeSplit(kept)).toBe(kept);
  // Without a split as well.
  const plain = normalizeSplit(restored({ split: null, tabs: [restored().tabs[0], odd(0)] }));
  expect(plain.tabs.every((t) => !("pane" in t))).toBe(true);
  expect(normalizeSplit(plain)).toBe(plain);
});

test("restore_and_connect_pick_an_active_tab_when_none_is_valid", async () => {
  // Behaviour change of Task 1: restoreWorkspaces and connectInPlace run normalizeSplit, so a
  // workspace with tabs but no valid active tab gets its most recently used one (before the
  // split view it stayed without an active tab).
  const unsplit = (over: Partial<Workspace>) =>
    restored({
      split: undefined,
      tabs: restored().tabs.map((t): Tab => {
        const copy = { ...t };
        delete copy.pane;
        return copy;
      }),
      mru: ["t3", "t1", "t2"],
      ...over,
    });
  s().restoreWorkspaces([unsplit({ activeTabId: null })], "restored:1");
  expect(active()).toBe("t3");
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null });
  s().restoreWorkspaces([unsplit({ activeTabId: "gone", mru: ["t2", "t3"] })], "restored:1");
  expect(active()).toBe("t2");

  // A disconnected workspace that did not come through restoreWorkspaces: its connect repairs it.
  useWorkspaces.setState({ workspaces: [unsplit({ activeTabId: null })], activeWorkspaceId: "restored:1" });
  await s().openWorkspace("c1");
  expect(ws()).toMatchObject({ id: "w1", status: "connected", activeTabId: "t3" });
  expect(ws().tabs.map((t) => t.id)).toEqual(["t1", "t2", "t3"]);
});

// ---- Random walk: the invariants of the plan (I1 to I4) after every action ----

/** mulberry32: a small seeded generator, so a failure replays. */
function seededRandom(seed: number) {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** What breaks I1 to I3 in `w` (empty when nothing). */
function broken(w: Workspace): string[] {
  const out: string[] = [];
  if (!w.split && w.tabs.some((t) => t.pane !== undefined)) out.push("I1: pane 1 without a split");
  const f = focusedPane(w);
  const panes: PaneIndex[] = w.split ? [0, 1] : [0];
  for (const p of panes) {
    const tabs = paneTabs(w, p);
    const act = paneActiveTabId(w, p);
    if (act !== null && !tabs.some((t) => t.id === act)) out.push(`I2: active tab of pane ${p} not in it`);
    if (act === null && tabs.length > 0) out.push(`I2: pane ${p} has tabs and no active one`);
    if (tabs.filter((t) => t.kind === "table" && t.preview).length > 1) out.push(`I3: two previews in pane ${p}`);
  }
  if (w.activeTabId !== null && !paneTabs(w, f).some((t) => t.id === w.activeTabId)) out.push("I2: activeTabId not in the focused pane");
  if (new Set(w.tabs.map((t) => t.id)).size !== w.tabs.length) out.push("a tab twice");
  return out;
}

/** The walk's seed (a failure prints it, with the last actions taken). */
const WALK_SEED = 17;

test("split_invariants_hold_after_every_action", async () => {
  vi.mocked(ipc.workspaceSwitchDatabase).mockImplementation(async (_ws, database) => info({ database }));
  const id = await open();
  const random = seededRandom(WALK_SEED);
  const pick = <T>(xs: readonly T[]): T => xs[Math.floor(random() * xs.length)];
  // A pane first, then one of its tabs: a pane's last tab comes up often.
  const anyTab = () => {
    const w = ws();
    const tabs = paneTabs(w, w.split ? pick([0, 1] as const) : 0);
    return tabs.length ? pick(tabs).id : (w.tabs[0]?.id ?? "none");
  };
  const pending = (tabId: string) => usePendingChanges.getState().count(tabId);
  /** A tab as the failure message names it: its title (tables and query tabs have unique ones). */
  const label = (tabId: string) => ws().tabs.find((t) => t.id === tabId)?.title ?? tabId;
  /** Every action taken, with its arguments, for the failure message. */
  const log: string[] = [];
  const note = (what: string) => log.push(what);
  const onTab = (name: string, act: (tabId: string) => unknown) => () => {
    const t = anyTab();
    note(`${name}(${label(t)})`);
    return act(t);
  };
  const names = ["a", "b", "c", "d", "e", "f", "g"];
  const actions: Record<string, () => unknown> = {
    openTable: () => {
      const n = pick(names);
      note(`openTableTab(${n})`);
      s().openTableTab(id, table(n));
    },
    preview: () => {
      const n = pick(names);
      note(`openTableTab(${n}, preview)`);
      s().openTableTab(id, table(n), { preview: true });
    },
    query: () => {
      note("openQueryTab()");
      s().openQueryTab(id);
    },
    close: onTab("closeTab", (t) => s().closeTab(id, t)),
    closeOthers: onTab("closeOtherTabs", (t) => s().closeOtherTabs(id, t)),
    // A pending edit (it pins a preview tab), then the close gate's two answers.
    pending: onTab("addInsert", (t) => {
      const tab = ws().tabs.find((x) => x.id === t);
      if (tab?.kind === "table") usePendingChanges.getState().addInsert(t, tab.object);
    }),
    confirm: () => {
      const req = s().closeRequest;
      note(`confirmClose(${req ? (req.tabIds ?? [req.tabId ?? "workspace"]).map(label).join(", ") : "nothing asked"})`);
      return s().confirmClose();
    },
    cancel: () => {
      note("cancelClose()");
      s().cancelClose();
    },
    switchDatabase: () => {
      const db = pick(["app", "other"]);
      note(`switchDatabase(${db})`);
      // Refused while a table tab has pending changes.
      return s().switchDatabase(id, db).catch(() => {});
    },
    move: onTab("moveTabToOtherPane", (t) => s().moveTabToOtherPane(id, t)),
    split: () => {
      const dir = pick(["right", "down"] as const);
      note(`splitPane(${dir})`);
      s().splitPane(id, dir);
    },
    closeSplit: () => {
      note("closeSplit()");
      s().closeSplit(id);
    },
    focus: () => {
      if (random() < 0.5) {
        note("focusOtherPane()");
        s().focusOtherPane(id);
      } else {
        const p = pick([0, 1] as const);
        note(`focusPane(${p})`);
        s().focusPane(id, p);
      }
    },
    navigate: () => {
      const dir = pick([-1, 1] as const);
      note(`navigate(${dir})`);
      s().navigate(id, dir);
    },
    cycle: () => {
      const dir = pick([-1, 1] as const);
      note(`cycleTab(${dir})`);
      s().cycleTab(id, dir);
    },
    activate: onTab("activateTab", (t) => s().activateTab(id, t)),
    goto: () => {
      const i = Math.floor(random() * 4);
      note(`activateTabAt(${i})`);
      s().activateTabAt(id, i);
    },
  };
  // Closing twice as often as the rest keeps the panes small.
  const kinds = [...Object.keys(actions), "close"];
  const seen = new Set<string>();
  /** What the walk went through, besides each kind of action. */
  const reached = new Set<string>();
  let splitSteps = 0;
  for (let step = 0; step < 800; step++) {
    const kind = pick(kinds);
    const before = ws();
    const request = s().closeRequest;
    const counts = new Map(before.tabs.map((t) => [t.id, pending(t.id)]));
    const target = log.length;
    await actions[kind]();
    const after = ws();
    const where = `seed ${WALK_SEED}, step ${step} (${kind}); last actions:\n  ${log.slice(-10).join("\n  ")}`;
    expect(log.length, where).toBe(target + 1);
    expect(broken(after), where).toEqual([]);
    const lost = before.tabs.filter((t) => !after.tabs.some((x) => x.id === t.id));
    // No tab lost but by a close, a database switch (its table tabs), or a single click
    // replacing the focused pane's preview tab.
    if (kind === "close") {
      expect(lost.length, where).toBeLessThanOrEqual(1);
    } else if (kind === "confirm") {
      const asked = request ? (request.tabIds ?? [request.tabId]) : [];
      for (const t of lost) expect(asked, where).toContain(t.id);
    } else if (kind === "closeOthers") {
      expect(new Set(lost.map((t) => paneOf(t))).size, where).toBeLessThanOrEqual(1);
    } else if (kind === "switchDatabase") {
      for (const t of lost) expect(t.kind, where).toBe("table");
    } else if (kind === "preview" || kind === "navigate") {
      expect(lost.length, where).toBeLessThanOrEqual(1);
      for (const t of lost) {
        expect(t.kind === "table" && t.preview, where).toBe(true);
        expect(paneTabs(before, focusedPane(before)).some((x) => x.id === t.id), where).toBe(true);
      }
    } else {
      expect(lost, where).toEqual([]);
    }
    // Pending changes go only with their tab, and only after the user agreed to discard them.
    for (const t of lost) if ((counts.get(t.id) ?? 0) > 0) expect(kind, where).toBe("confirm");
    if (kind === "confirm" && lost.some((t) => (counts.get(t.id) ?? 0) > 0)) reached.add("discarded");
    if (kind === "cancel" && request) reached.add("cancelled");
    if (kind === "closeOthers" && s().closeRequest?.tabIds) reached.add("asked for others");
    if (kind === "switchDatabase") reached.add(lost.length > 0 ? "switched" : [...counts.values()].some((n) => n > 0) ? "switch refused" : "switch");
    for (const t of after.tabs) {
      const was = counts.get(t.id);
      if (was !== undefined && kind !== "pending") expect(pending(t.id), `${where}: ${label(t.id)}`).toBe(was);
    }
    // I4: a pane emptied by a close or a move ends the split.
    if (["close", "closeOthers", "confirm", "move"].includes(kind) && before.split && after.split) {
      for (const p of [0, 1] as const) {
        if (paneTabs(before, p).length > 0) expect(paneTabs(after, p).length, `${where}: pane ${p} emptied`).toBeGreaterThan(0);
      }
    }
    if (after.split) splitSteps++;
    seen.add(kind);
  }
  // The walk did exercise the split, and the close gate both ways.
  expect(seen.size).toBe(Object.keys(actions).length);
  expect([...reached].sort()).toEqual(
    expect.arrayContaining(["asked for others", "cancelled", "discarded", "switch refused", "switched"]),
  );
  expect(splitSteps).toBeGreaterThan(150);
});

// ---- What follows a structure commit, with the table open in both panes (plan 2026-12-08, Task 13).

test("structure_commit_follow_ups_happen_once_in_both_panes", async () => {
  const { patchColumn, renameTable, toggleDropColumn } = await import("../features/structure/draft");
  const { col, tableInfo } = await import("../test/tableInfo");
  const { tableKey } = await import("./pendingChanges");
  const { id, a, q } = await splitWithQuery();
  // Pane 1 (focused): a table tab that reached `a` through a foreign key. `a` is now shown
  // in both panes, by two tabs.
  s().openTableTab(id, table("c"));
  const other = tab("c");
  const view = { page: 0, sort: null, filters: [] };
  s().navigateTableTab(id, other, table("a"), view, []);
  expect(paneOf(ws().tabs.find((t) => t.id === a) as Tab)).toBe(0);
  expect(paneOf(ws().tabs.find((t) => t.id === other) as Tab)).toBe(1);
  const eq = (column: string) => ({ column, op: "eq" as const, values: ["1"] });
  for (const t of [a, other]) {
    useGridViews.getState().setView(t, { page: 3, sort: ["note", "asc"], filters: [eq("note"), eq("data")] });
  }
  useGridViews.getState().setView(q, { sort: ["note", "asc"] });
  const focused = ws().split?.focused;
  const reloads = useChrome.getState().reloads[id] ?? 0;
  // One commit, from the pane that is not focused: a column renamed, one dropped, the table renamed.
  const p = usePendingChanges.getState();
  const info = tableInfo({ object: table("a") });
  p.editStructure(a, table("a"), [], (d) => patchColumn(d, col("note"), { name: "remark" }));
  p.editStructure(a, table("a"), [], (d) => toggleDropColumn(d, "data"));
  p.editStructure(a, table("a"), [], (d) => renameTable(d, info, "z"));
  p.reviewStructure(a, id, table("a"), p.structureList(a), { statements: ["x"], transactional: true, notes: [] });
  vi.mocked(ipc.structureApply).mockResolvedValueOnce({ applied: true, failedIndex: null, error: null, committed: 0 });
  const seen: string[] = [];
  const unsubscribe = useWorkspaces.subscribe((st, prev) => {
    if (st.workspaces !== prev.workspaces) seen.push(JSON.stringify(st.workspaces[0].tabs.map((t) => t.title)));
  });
  await expect(p.commit(a, id, table("a"))).resolves.toBe(true);
  unsubscribe();
  // Both tabs show the renamed table, each still in its pane, and the focus did not move.
  for (const t of [a, other]) {
    expect(ws().tabs.find((x) => x.id === t)).toMatchObject({ kind: "table", object: table("z"), title: "z" });
  }
  expect(paneOf(ws().tabs.find((t) => t.id === a) as Tab)).toBe(0);
  expect(paneOf(ws().tabs.find((t) => t.id === other) as Tab)).toBe(1);
  expect(ws().split?.focused).toBe(focused);
  expect(ws().activeTabId).toBe(other);
  // The sort and filters of both follow the columns; a tab of another kind is left alone.
  for (const t of [a, other]) {
    expect(useGridViews.getState().getView(t)).toMatchObject({ page: 0, sort: ["remark", "asc"], filters: [eq("remark")] });
  }
  expect(useGridViews.getState().getView(q).sort).toEqual(["note", "asc"]);
  // Once: one change of the tabs, one sidebar reload, one revision of the table for both panes.
  expect(seen).toHaveLength(1);
  expect((useChrome.getState().reloads[id] ?? 0) - reloads).toBe(1);
  expect(usePendingChanges.getState().revisions[tableKey(id, table("a"))]).toBe(1);
  expect(ipc.structureApply).toHaveBeenCalledTimes(1);
});

test("a structure commit waits while the table's other pane holds row changes: none is dropped", async () => {
  const { toggleDropColumn } = await import("../features/structure/draft");
  const { id, a } = await splitWithQuery();
  s().openTableTab(id, table("c"));
  const other = tab("c");
  s().navigateTableTab(id, other, table("a"), { page: 0, sort: null, filters: [] }, []);
  const p = usePendingChanges.getState();
  // Row changes of `a` in pane 1, made for its columns as they are.
  p.setCell(other, table("a"), [["id", { t: "int", v: 1 }]], "note", { t: "text", v: "x" }, [{ t: "int", v: 1 }, { t: "null" }], [
    "id",
    "note",
  ]);
  p.editStructure(a, table("a"), [], (d) => toggleDropColumn(d, "note"));
  p.reviewStructure(a, id, table("a"), p.structureList(a), { statements: ["x"], transactional: true, notes: [] });
  await expect(p.commit(a, id, table("a"))).resolves.toBe(false);
  expect(ipc.structureApply).not.toHaveBeenCalled();
  // The tab holding them is named: it shows `a` too (it came by a foreign key, its title
  // followed), in the other pane.
  expect(usePendingChanges.getState().tabs[a].refusal).toBe(strings.structureEdit.changes.rowChangesElsewhere("a", true));
  expect(usePendingChanges.getState().rowCount(other)).toBe(1);
  expect(usePendingChanges.getState().count(a)).toBe(1);
  // The same table name on another connection's workspace would not hold it.
  usePendingChanges.getState().discard(other);
  usePendingChanges.getState().toggleDelete("a tab of no workspace", table("a"), [["id", { t: "int", v: 1 }]]);
  vi.mocked(ipc.structureApply).mockResolvedValueOnce({ applied: true, failedIndex: null, error: null, committed: 0 });
  await expect(p.commit(a, id, table("a"))).resolves.toBe(true);
  usePendingChanges.getState().drop("a tab of no workspace");
});

test("splitPane opens a query tab in the new pane wherever a workspace has query tabs: a console on key-value", async () => {
  await open();
  const key: Tab = { id: "k", kind: "table", object: { schema: "db0", name: "user:1" }, title: "user:1", preview: false };
  const base = ws();
  const set = (capabilities: Capabilities) =>
    useWorkspaces.setState({
      workspaces: [{ ...base, dialect: null, capabilities, tabs: [key], activeTabId: "k", mru: ["k"], split: null }],
    });
  // Not without the experimental flag: the new pane stays empty.
  onTestFinished(() => useFlags.setState({ redis: false }));
  set(keyValueCapabilities);
  useWorkspaces.getState().splitPane(base.id, "right");
  expect(useWorkspaces.getState().workspaces[0].tabs.map((t) => t.kind)).toEqual(["table"]);
  useFlags.setState({ redis: true });
  set(keyValueCapabilities);
  useWorkspaces.getState().splitPane(base.id, "right");
  expect(useWorkspaces.getState().workspaces[0].tabs.map((t) => [t.kind, t.pane ?? 0])).toEqual([["table", 0], ["query", 1]]);
  // Without query tabs (documents) the new pane stays empty, as before.
  set(DOC_CAPS);
  useWorkspaces.getState().splitPane(base.id, "right");
  expect(useWorkspaces.getState().workspaces[0].tabs.map((t) => t.kind)).toEqual(["table"]);
});
