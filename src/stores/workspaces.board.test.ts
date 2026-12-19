// Metrics boards étape 1, Task 8: the `board` tab kind in the workspace store, and the end of
// its runs (`boardRuns`) on every path that removes the tab.
import { beforeEach, expect, test, vi } from "vitest";
import { MAX_NAME_CHARS } from "../features/boards/limits";
import * as ipc from "../lib/ipc";
import { strings } from "../lib/strings";
import type { Capabilities, ConnectionConfig, WorkspaceInfo } from "../lib/types";
import { useBoardRuns } from "./boardRuns";
import { useConnections } from "./connections";
import { useGridViews } from "./gridViews";
import { usePendingChanges } from "./pendingChanges";
import {
  type Tab,
  type Workspace,
  canNavigate,
  canOpenBoards,
  documentCapabilities,
  keyValueCapabilities,
  normalizeSplit,
  paneOf,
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

/** A PostgreSQL connection once metrics boards are on (Task 13 turns the capability on). */
const BOARD_CAPS: Capabilities = { ...sqlCapabilities("postgres"), boards: true };

const info = (over: Partial<WorkspaceInfo> = {}): WorkspaceInfo => ({
  workspaceId: "w1",
  security: { tls: "unknown" as const, sshTunnel: false },
  connectionId: "c1",
  dialect: "postgres",
  serverVersion: "16",
  database: "app",
  target: "server-1",
  capabilities: BOARD_CAPS,
  ...over,
});

const store = () => useWorkspaces.getState();
const ws = () => store().workspaces[0];
const boardTabs = () => ws().tabs.filter((t) => t.kind === "board");
const runs = () => useBoardRuns.getState().tabs;
const flush = async () => {
  for (let i = 0; i < 6; i++) await Promise.resolve();
};

beforeEach(() => {
  vi.resetAllMocks();
  // The runs first: emptying the workspaces would end those of the last test's board tab.
  useBoardRuns.setState({ tabs: {} });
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
  vi.mocked(ipc.sqlCancel).mockResolvedValue(undefined);
  vi.mocked(ipc.workspaceClose).mockResolvedValue(undefined);
});

const open = async () => {
  await store().openWorkspace("c1");
  return ws().id;
};

/** A workspace with a board tab whose runner has a session open (as Task 10 will leave it). */
async function withRunningBoard() {
  const id = await open();
  store().openBoardTab(id);
  const tabId = boardTabs()[0].id;
  useBoardRuns.getState().ensure(tabId);
  useBoardRuns.getState().update(tabId, { sessionId: "s1", sessionDatabase: "app", started: true });
  return { id, tabId };
}

/** The runs of the tab are gone and its session was cancelled, then closed. */
async function expectDropped(tabId: string, sessionId = "s1") {
  expect(runs()[tabId]).toBeUndefined();
  await flush();
  expect(ipc.sqlCancel).toHaveBeenCalledWith(sessionId);
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith(sessionId);
}

function expectKept(tabId: string) {
  expect(runs()[tabId]).toMatchObject({ sessionId: "s1", started: true });
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
}

test("board_tab_is_a_singleton", async () => {
  const id = await open();
  store().openQueryTab(id);
  const query = ws().activeTabId;
  store().openBoardTab(id);
  expect(boardTabs()).toHaveLength(1);
  const board = boardTabs()[0];
  // Pinned (no preview), titled "Metrics Board" until its board is loaded, no board yet.
  expect(board).toEqual({ id: board.id, kind: "board", title: strings.boards.tabTitle, boardId: null });
  expect(ws().activeTabId).toBe(board.id);

  store().activateTab(id, query as string);
  store().openBoardTab(id);
  expect(boardTabs()).toHaveLength(1);
  expect(ws().activeTabId).toBe(board.id);
  expect(ws().mru[0]).toBe(board.id);
});

test("a connection without the boards capability gets no board tab", async () => {
  // Off for every driver until Task 13.
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info({ capabilities: sqlCapabilities("postgres") }));
  const id = await open();
  store().openBoardTab(id);
  expect(ws().tabs).toEqual([]);
  expect(canOpenBoards(sqlCapabilities("postgres"))).toBe(false);
  expect(canOpenBoards(BOARD_CAPS)).toBe(true);
  // Boards need a SQL connection: never documents or keys, whatever a driver would report.
  expect(canOpenBoards({ ...documentCapabilities, boards: true })).toBe(false);
  expect(canOpenBoards({ ...keyValueCapabilities, boards: true })).toBe(false);
});

test("setBoardTabBoard names the board the tab shows, and nothing else", async () => {
  const id = await open();
  store().openQueryTab(id);
  const query = ws().tabs[0];
  store().openBoardTab(id);
  const tabId = boardTabs()[0].id;

  store().setBoardTabBoard(id, tabId, "b1", "  Sales  ");
  expect(boardTabs()[0]).toMatchObject({ boardId: "b1", title: "Sales" });
  // A stored name is not trusted to be short, nor to be there.
  store().setBoardTabBoard(id, tabId, "b2", "x".repeat(MAX_NAME_CHARS + 50));
  expect(boardTabs()[0].title).toHaveLength(MAX_NAME_CHARS);
  store().setBoardTabBoard(id, tabId, null, "   ");
  expect(boardTabs()[0]).toMatchObject({ boardId: null, title: strings.boards.tabTitle });
  // Not a board tab: unchanged.
  store().setBoardTabBoard(id, query.id, "b1", "Sales");
  expect(ws().tabs[0]).toBe(query);
});

test("a board tab is named after its board: renameTab refuses it", async () => {
  const id = await open();
  store().openBoardTab(id);
  const tabId = boardTabs()[0].id;
  expect(store().renameTab(id, tabId, "Mine")).toBe(false);
  expect(boardTabs()[0].title).toBe(strings.boards.tabTitle);
});

test("closing_the_board_tab_drops_its_runs", async () => {
  const { id, tabId } = await withRunningBoard();
  store().closeTab(id, tabId);
  // A board tab has no pending changes: nothing is asked.
  expect(store().closeRequest).toBeNull();
  expect(boardTabs()).toEqual([]);
  await expectDropped(tabId);
});

test("a board tab opened again is a new tab: its id is never reused", async () => {
  const { id, tabId } = await withRunningBoard();
  store().closeTab(id, tabId);
  store().openBoardTab(id);
  expect(boardTabs()[0].id).not.toBe(tabId);
  // The new tab starts with no runs: nothing of the closed one comes back.
  expect(runs()[boardTabs()[0].id]).toBeUndefined();
});

test("Close others drops the runs of a board tab it closes, and keeps those of the one it keeps", async () => {
  const { id, tabId } = await withRunningBoard();
  store().openQueryTab(id);
  const query = ws().activeTabId as string;
  store().closeOtherTabs(id, tabId);
  expect(ws().tabs.map((t) => t.id)).toEqual([tabId]);
  expectKept(tabId);

  store().openQueryTab(id);
  const other = ws().activeTabId as string;
  expect(other).not.toBe(query);
  store().closeOtherTabs(id, other);
  expect(ws().tabs.map((t) => t.id)).toEqual([other]);
  await expectDropped(tabId);
});

test("closing the workspace (Disconnect) drops the runs of its board tab", async () => {
  const { id, tabId } = await withRunningBoard();
  await store().closeWorkspace(id);
  expect(store().workspaces).toEqual([]);
  await expectDropped(tabId);
  expect(ipc.workspaceClose).toHaveBeenCalledWith(id);
});

test("a workspace close waiting for its question keeps the board running until it is confirmed", async () => {
  const { id, tabId } = await withRunningBoard();
  store().openTableTab(id, { schema: "public", name: "users" });
  const table = ws().activeTabId as string;
  usePendingChanges.getState().addInsert(table, { schema: "public", name: "users" });
  expect(usePendingChanges.getState().count(table)).toBeGreaterThan(0);

  await store().closeWorkspace(id);
  expect(store().closeRequest).toMatchObject({ wsId: id, tabId: null });
  expectKept(tabId);
  store().cancelClose();
  expectKept(tabId);

  await store().closeWorkspace(id);
  await store().confirmClose();
  expect(store().workspaces).toEqual([]);
  await expectDropped(tabId);
});

test("moving the board tab to the other pane keeps its id and its runs: nothing is cancelled or restarted", async () => {
  const { id, tabId } = await withRunningBoard();
  store().openQueryTab(id);
  const before = runs()[tabId];

  store().moveTabToOtherPane(id, tabId);
  expect(ws().split).toBeTruthy();
  expect(paneOf(boardTabs()[0])).toBe(1);
  expect(boardTabs()[0].id).toBe(tabId);
  expect(runs()[tabId]).toBe(before);

  store().moveTabToOtherPane(id, ws().tabs.find((t) => t.kind === "query")?.id as string);
  store().moveTabToOtherPane(id, tabId);
  expect(runs()[tabId]).toBe(before);
  // One pane again (the split ends without closing a tab).
  store().closeSplit(id);
  expect(ws().split).toBeFalsy();
  expect(runs()[tabId]).toBe(before);
  expectKept(tabId);
});

test("closing the last tab of a pane ends the split: a board tab in the other pane keeps running", async () => {
  const { id, tabId } = await withRunningBoard();
  store().splitPane(id, "right");
  const query = ws().activeTabId as string;
  expect(paneOf(ws().tabs.find((t) => t.id === query) as Tab)).toBe(1);
  store().closeTab(id, query);
  expect(ws().split).toBeFalsy();
  expectKept(tabId);
});

test("closing a pane's only tab, the board tab, ends the split and drops its runs", async () => {
  const { id, tabId } = await withRunningBoard();
  store().openQueryTab(id);
  store().moveTabToOtherPane(id, tabId);
  store().closeTab(id, tabId);
  expect(ws().split).toBeFalsy();
  expect(boardTabs()).toEqual([]);
  await expectDropped(tabId);
});

test("a board tab opens in the focused pane, and an existing one is shown where it is", async () => {
  const id = await open();
  store().openQueryTab(id);
  store().splitPane(id, "right");
  expect(ws().split?.focused).toBe(1);
  store().openBoardTab(id);
  const board = boardTabs()[0];
  expect(paneOf(board)).toBe(1);
  expect(ws().activeTabId).toBe(board.id);
  expect(normalizeSplit(ws())).toBe(ws());

  // From the first pane: the board tab is shown in its own pane, which takes the focus.
  store().focusPane(id, 0);
  store().openBoardTab(id);
  expect(boardTabs()).toHaveLength(1);
  expect(ws().split?.focused).toBe(1);
  expect(ws().activeTabId).toBe(board.id);
});

test("a board tab opens in an empty second pane (a connection without a SQL editor)", async () => {
  // No such driver today (boards need SQL); the store must still keep the split consistent.
  const id = await open();
  store().openTableTab(id, { schema: "public", name: "users" });
  useWorkspaces.setState((s) => ({
    workspaces: s.workspaces.map((w) => ({
      ...w,
      activeTabId: null,
      split: { direction: "right" as const, ratio: 0.5, focused: 1 as const, otherActiveTabId: w.activeTabId },
    })),
  }));
  store().openBoardTab(id);
  expect(paneOf(boardTabs()[0])).toBe(1);
  expect(normalizeSplit(ws())).toBe(ws());
});

test("a database switch keeps the board tab and its runs (the runner reopens its session itself)", async () => {
  const { id, tabId } = await withRunningBoard();
  store().openTableTab(id, { schema: "public", name: "users" });
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info({ workspaceId: id, database: "other" }));
  await store().switchDatabase(id, "other");
  expect(ws().database).toBe("other");
  // The table tab is closed (it would show another database's table); the board stays.
  expect(ws().tabs.map((t) => t.kind)).toEqual(["board"]);
  expectKept(tabId);
});

test("connecting a restored workspace keeps its board tab's id and runs", async () => {
  const restored: Workspace = {
    id: "restored:1",
    connectionId: "c1",
    name: "Local PG",
    color: "swatch-1",
    envTag: "dev",
    dialect: "postgres",
    kind: "postgres",
    status: "disconnected",
    database: "app",
    schemas: ["public"],
    currentSchema: "public",
    tabs: [{ id: "b-tab", kind: "board", title: strings.boards.tabTitle, boardId: "b1" }],
    activeTabId: "b-tab",
    mru: ["b-tab"],
  };
  store().restoreWorkspaces([restored], "restored:1");
  useBoardRuns.getState().ensure("b-tab");
  useBoardRuns.getState().update("b-tab", { sessionId: "s1", started: true });
  await store().openWorkspace("c1");
  expect(ws().id).toBe("w1");
  expect(boardTabs()[0]).toMatchObject({ id: "b-tab", boardId: "b1" });
  expectKept("b-tab");
});

test("a session restored over an open connection replaces none of its tabs", async () => {
  const { tabId } = await withRunningBoard();
  const again: Workspace = {
    ...ws(),
    id: "restored:2",
    status: "disconnected",
    tabs: [{ id: "other-board-tab", kind: "board", title: strings.boards.tabTitle, boardId: "b9" }],
    activeTabId: "other-board-tab",
    mru: ["other-board-tab"],
  };
  store().restoreWorkspaces([again], "restored:2");
  expect(store().workspaces).toHaveLength(1);
  expect(boardTabs().map((t) => t.id)).toEqual([tabId]);
  expectKept(tabId);
});

test("a board tab that leaves the store by any other path ends its runs too", async () => {
  const { tabId } = await withRunningBoard();
  // Not one of the store's own closes: whatever drops the tab, its session must not outlive it.
  useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, tabs: [], activeTabId: null })) }));
  await expectDropped(tabId);
});

test("runs of a tab the store never held are not its to end", async () => {
  await open();
  useBoardRuns.getState().ensure("elsewhere");
  useBoardRuns.getState().update("elsewhere", { sessionId: "s1", started: true });
  store().openQueryTab(ws().id);
  store().closeTab(ws().id, ws().activeTabId as string);
  expectKept("elsewhere");
});

test("back and forward reach the board tab, and forget it once closed", async () => {
  const id = await open();
  store().openQueryTab(id);
  const query = ws().activeTabId as string;
  store().openBoardTab(id);
  const board = boardTabs()[0].id;
  expect(store().navigate(id, -1)).toBe(true);
  expect(ws().activeTabId).toBe(query);
  expect(store().navigate(id, 1)).toBe(true);
  expect(ws().activeTabId).toBe(board);

  store().closeTab(id, board);
  expect(ws().nav?.entries.some((e) => e.tabId === board)).toBe(false);
  expect(canNavigate(ws(), 1)).toBe(false);
});

test("the tab keys reach the board tab like any other tab", async () => {
  const id = await open();
  store().openQueryTab(id);
  const query = ws().activeTabId as string;
  store().openBoardTab(id);
  const board = boardTabs()[0].id;
  store().cycleTab(id, 1);
  expect(ws().activeTabId).toBe(query);
  store().cycleTab(id, -1);
  expect(ws().activeTabId).toBe(board);
  store().activateTabAt(id, 0);
  expect(ws().activeTabId).toBe(query);
  store().activateTabAt(id, 1);
  expect(ws().activeTabId).toBe(board);
});
