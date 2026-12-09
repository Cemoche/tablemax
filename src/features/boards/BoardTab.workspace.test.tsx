// The Metrics Board tab in the real workspace view (tab bar, panes, palette): every way to
// close it ends its runs, a change of pane does not, and the palette opens it where the user is.
import { act, configure, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR, TIP_OVERFLOW_ATTR } from "../../lib/tooltip";
import type { Capabilities, StatementOutcome } from "../../lib/types";
import { useBoardDocs } from "../../stores/boardDocs";
import { useBoardRuns } from "../../stores/boardRuns";
import { useCatalog } from "../../stores/catalog";
import { useChrome } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { usePendingChanges } from "../../stores/pendingChanges";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { type Tab, type Workspace, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { fakeBoardStore, testBoard, testWidget } from "../../test/boards";
import { CommandPalette } from "../palette/CommandPalette";
import { CloseConfirm } from "../workspace/CloseConfirm";
import { WorkspaceView } from "../workspace/WorkspaceView";

vi.mock("../../lib/ipc");
vi.mock("../sidebar/Sidebar", () => ({ Sidebar: () => null, useSidebarShortcuts: () => {} }));
vi.mock("../grid/TableDataTab", () => ({ TableDataTab: () => <button type="button">grid cell</button> }));
vi.mock("../editor/QueryTab", () => ({
  QueryTab: ({ tab }: { tab: { title: string } }) => <button type="button">{`editor of ${tab.title}`}</button>,
}));
configure({ asyncUtilTimeout: 5000 });

const S = strings.boards;
const W = strings.workspace;
const BOARDS: Capabilities = { ...sqlCapabilities("postgres"), boards: true };
const Q1: Tab = { id: "q1", kind: "query", title: "Query 1", sql: "", sqlSessionId: null };
const Q2: Tab = { id: "q2", kind: "query", title: "Query 2", sql: "", sqlSessionId: null };
const BOARD: Tab = { id: "bt", kind: "board", title: S.tabTitle, boardId: "b1" };

const ws = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  kind: "postgres",
  capabilities: BOARDS,
  status: "connected",
  database: "app",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [Q1, BOARD, Q2],
  activeTabId: "bt",
  mru: ["bt", "q1", "q2"],
  ...over,
});

function App() {
  const w = useWorkspaces((s) => s.workspaces.find((x) => x.id === s.activeWorkspaceId));
  return (
    <>
      {w ? <WorkspaceView key={w.id} workspace={w} /> : <p>no workspace</p>}
      <CloseConfirm />
      <CommandPalette onOpenConnection={vi.fn()} onNewConnection={vi.fn()} onShowConnections={vi.fn()} onOpenSqliteFile={vi.fn()} onShowWorkspace={vi.fn()} />
    </>
  );
}

const current = () => useWorkspaces.getState().workspaces[0];
const kinds = () => current().tabs.map((t) => t.kind);
const runs = () => useBoardRuns.getState().tabs;
const barTab = (name: string) => screen.getByRole("tab", { name });
const left = () => screen.getByRole("group", { name: W.paneNames.right[0] });
const right = () => screen.getByRole("group", { name: W.paneNames.right[1] });
const boardList = () => screen.getByRole("region", { name: S.listLabel });
const flush = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 10)));

const ONE: StatementOutcome = {
  result: { columns: [{ name: "n", typeName: "int" }], rows: [[{ t: "int", v: 1 }]], truncated: false },
  rowsAffected: null,
  elapsedMs: 1,
};

/**
 * The board tab on screen, its runner holding a session (the tab was shown before). When it
 * is shown now, the live board runs on that session: its one widget (refresh Off) has
 * answered before the test goes on, so the run state no longer changes by itself.
 */
async function setup(w: Workspace = ws(), shown = "Sales") {
  useWorkspaces.setState({ workspaces: [w], activeWorkspaceId: "w1", closeRequest: null });
  useBoardRuns.getState().ensure("bt");
  useBoardRuns.getState().update("bt", { sessionId: "s1", sessionDatabase: "app", started: true });
  const view = render(<App />);
  if (shown && w.tabs.some((t) => t.id === "bt" && (t.id === w.activeTabId || t.id === w.split?.otherActiveTabId))) {
    await screen.findByRole("heading", { level: 2, name: shown });
    await waitFor(() => expect(runs().bt.widgets.w1?.status).toBe("ok"));
  }
  return view;
}

async function expectDropped() {
  expect(kinds()).not.toContain("board");
  expect(runs().bt).toBeUndefined();
  await flush();
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(vi.mocked(ipc.sqlCancel).mock.invocationCallOrder[0]).toBeLessThan(
    vi.mocked(ipc.sqlSessionClose).mock.invocationCallOrder[0],
  );
}

function expectRunning() {
  expect(runs().bt).toMatchObject({ sessionId: "s1", started: true });
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
}

beforeEach(() => {
  vi.resetAllMocks();
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  useBoardRuns.setState({ tabs: {} });
  useBoardDocs.setState({ tabs: {} });
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, closeRequest: null, sidebarVisible: true });
  useSettings.setState({ settings: DEFAULT_SETTINGS });
  useChrome.setState(useChrome.getInitialState());
  useCatalog.setState({ catalogs: {}, errors: {}, loading: {} });
  useConnections.setState({ items: [] });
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
  vi.mocked(ipc.sqlCancel).mockResolvedValue(undefined);
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  vi.mocked(ipc.boardSessionOpen).mockResolvedValue("s2");
  vi.mocked(ipc.boardQuery).mockResolvedValue(ONE);
  vi.mocked(ipc.workspaceClose).mockResolvedValue(undefined);
  vi.mocked(ipc.catalogGet).mockResolvedValue({ schema: "public", tables: [] });
  fakeBoardStore([
    testBoard("b1", "Sales", { widgets: [testWidget("w1")], updatedAt: 500 }),
    testBoard("b2", "Costs"),
  ]);
});

test("the tab bar names the board tab after its board, cut with its tooltip; the tab menu does not rename it", async () => {
  const user = userEvent.setup();
  await setup();
  const tab = barTab("Sales");
  expect(tab).toHaveAttribute("aria-selected", "true");
  expect(tab).toHaveAttribute(TIP_ATTR, "Sales");
  expect(tab).toHaveAttribute(TIP_OVERFLOW_ATTR);
  // Shown live on the session the tab already had: no second session, and its widget ran
  // as a board query, never the way a SQL tab runs.
  expect(ipc.boardSessionOpen).not.toHaveBeenCalled();
  expect(vi.mocked(ipc.boardQuery).mock.calls).toEqual([["s1", "select 1", false]]);
  expect(ipc.sqlExecute).not.toHaveBeenCalled();

  tab.focus();
  await user.keyboard("{F2}");
  expect(screen.queryByRole("textbox", { name: W.tabMenu.renameLabel })).toBeNull();
  await user.keyboard("{Shift>}{F10}{/Shift}");
  const menu = screen.getByRole("menu", { name: W.tabMenu.label });
  expect(within(menu).getAllByRole("menuitem").map((m) => m.textContent)).toEqual([
    W.tabMenu.newTab,
    W.tabMenu.close,
    W.tabMenu.closeOthers,
    W.tabMenu.splitRight,
  ]);
  await user.keyboard("{Escape}");
  // A SQL tab still has it.
  barTab("Query 1").focus();
  await user.keyboard("{Shift>}{F10}{/Shift}");
  expect(screen.getByRole("menuitem", { name: W.tabMenu.rename })).toBeInTheDocument();
  await user.keyboard("{Escape}");
  // The list of all tabs names its kind.
  await user.click(screen.getByRole("button", { name: W.tabList }));
  const row = within(screen.getByRole("listbox", { name: W.tabListLabel })).getByRole("option", { name: /Sales/ });
  expect(row).toHaveTextContent(W.tabKind.board);
});

test("the close button ends the board's runs", async () => {
  const user = userEvent.setup();
  await setup();
  const close = barTab("Sales")
    .closest("[data-tab-id]")
    ?.querySelector<HTMLElement>(`[aria-label="${W.closeTab("Sales")}"]`) as HTMLElement;
  await user.click(close);
  await expectDropped();
  // No question: a board tab has no pending changes.
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("a middle click on the tab ends the board's runs", async () => {
  const user = userEvent.setup();
  await setup();
  await user.pointer({ keys: "[MouseMiddle]", target: barTab("Sales") });
  await expectDropped();
});

test("Mod+W ends the board's runs, from its list", async () => {
  const user = userEvent.setup();
  await setup();
  act(() => within(boardList()).getByRole("option", { name: /^Sales/ }).focus());
  await user.keyboard("{Control>}w{/Control}");
  await expectDropped();
  // The tab's content went with it: the tab now shown has the focus, not the page.
  await flush();
  expect(current().tabs.map((t) => t.id)).toEqual(["q1", "q2"]);
});

test("Delete on the tab ends the board's runs", async () => {
  const user = userEvent.setup();
  await setup();
  barTab("Sales").focus();
  await user.keyboard("{Delete}");
  await expectDropped();
});

test("Close others from another tab ends the board's runs; from the board tab it keeps them", async () => {
  const user = userEvent.setup();
  await setup();
  await user.pointer({ keys: "[MouseRight]", target: barTab("Sales") });
  await user.click(screen.getByRole("menuitem", { name: W.tabMenu.closeOthers }));
  expect(current().tabs.map((t) => t.id)).toEqual(["bt"]);
  expectRunning();

  act(() => useWorkspaces.getState().openQueryTab("w1"));
  const added = current().tabs[1].title;
  await user.pointer({ keys: "[MouseRight]", target: barTab(added) });
  await user.click(screen.getByRole("menuitem", { name: W.tabMenu.closeOthers }));
  await expectDropped();
});

test("closing the workspace ends the board's runs, after its question when a table has pending changes", async () => {
  const user = userEvent.setup();
  const users = { schema: "public", name: "users" };
  await setup(ws({ tabs: [Q1, BOARD, { id: "t1", kind: "table", object: users, title: "users", preview: false }] }));
  act(() => usePendingChanges.getState().addInsert("t1", users));
  await act(() => useWorkspaces.getState().closeWorkspace("w1"));
  const ask = screen.getByRole("dialog", { name: strings.grid.discardTitle });
  expectRunning();
  await user.click(within(ask).getByRole("button", { name: strings.grid.discardOk }));
  await waitFor(() => expect(useWorkspaces.getState().workspaces).toEqual([]));
  expect(runs().bt).toBeUndefined();
  await flush();
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
});

test("the board tab moved to the other pane, and back to one pane, stays mounted: nothing is read again, its runs go on", async () => {
  await setup();
  const list = boardList();
  const heading = screen.getByRole("heading", { level: 2, name: "Sales" });
  const reads = () => [vi.mocked(ipc.boardsList).mock.calls.length, vi.mocked(ipc.boardGet).mock.calls.length];
  const before = reads();
  const state = runs().bt;

  act(() => useWorkspaces.getState().moveTabToOtherPane("w1", "bt"));
  expect(current().split?.focused).toBe(1);
  expect(right()).toContainElement(list);
  // The same elements, not a new mount of the tab.
  expect(boardList()).toBe(list);
  expect(screen.getByRole("heading", { level: 2, name: "Sales" })).toBe(heading);
  expect(runs().bt).toBe(state);

  act(() => useWorkspaces.getState().closeSplit("w1"));
  expect(current().split ?? null).toBeNull();
  expect(boardList()).toBe(list);
  await flush();
  expect(reads()).toEqual(before);
  expect(runs().bt).toBe(state);
  expectRunning();
});

test("closing the board tab's pane (its only tab there) ends the split and the board's runs; the other pane's tab stays", async () => {
  const user = userEvent.setup();
  await setup(
    ws({
      tabs: [Q1, Q2, { ...BOARD, pane: 1 }],
      activeTabId: "bt",
      mru: ["bt", "q1", "q2"],
      split: { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: "q1" },
    }),
  );
  const editor = within(left()).getByRole("button", { name: "editor of Query 1" });
  act(() => within(right()).getByRole("option", { name: /^Sales/ }).focus());
  await user.keyboard("{Control>}w{/Control}");
  await expectDropped();
  expect(current().split ?? null).toBeNull();
  expect(screen.getByRole("button", { name: "editor of Query 1" })).toBe(editor);
});

test("closing the other pane keeps the board tab mounted and running", async () => {
  await setup(
    ws({
      tabs: [{ ...Q1, pane: 1 }, BOARD],
      activeTabId: "bt",
      mru: ["bt", "q1"],
      split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "q1" },
    }),
  );
  const list = boardList();
  act(() => useWorkspaces.getState().closeTab("w1", "q1"));
  expect(current().split ?? null).toBeNull();
  expect(boardList()).toBe(list);
  expectRunning();
});

test("keys reach the board only from its own pane: pressed in the other pane they move no widget and refresh nothing", async () => {
  const user = userEvent.setup();
  fakeBoardStore([
    testBoard("b1", "Sales", {
      widgets: [testWidget("w1"), testWidget("w2", { layout: { x: 3, y: 0, w: 3, h: 2 } })],
      updatedAt: 500,
    }),
  ]);
  await setup(
    ws({
      tabs: [Q1, { ...BOARD, pane: 1 }],
      activeTabId: "bt",
      mru: ["bt", "q1"],
      split: { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: "q1" },
    }),
  );
  await waitFor(() => expect(runs().bt.widgets.w2?.status).toBe("ok"));
  const state = runs().bt;
  // The focus (so the focused pane) is in the SQL tab on the left.
  act(() => within(left()).getByRole("button", { name: "editor of Query 1" }).focus());
  expect(current().split?.focused).toBe(0);
  await user.keyboard("{ArrowRight}{ArrowDown}{Enter}{Escape}{F5} ");
  await flush();
  expect(ipc.boardSave).not.toHaveBeenCalled();
  expect(runs().bt).toBe(state);
  expect(vi.mocked(ipc.boardQuery).mock.calls).toHaveLength(2);

  // In the board's pane, on a widget's Move button, the arrows move that widget (and only then).
  act(() => within(right()).getByRole("button", { name: strings.boardLayout.move("Widget w1") }).focus());
  expect(current().split?.focused).toBe(1);
  await user.keyboard("{ArrowRight}");
  await waitFor(() => expect(ipc.boardSave).toHaveBeenCalledTimes(1));
  expect(vi.mocked(ipc.boardSave).mock.calls[0][0].widgets[0].layout).toMatchObject({ x: 1, y: 0 });
  // A layout change restarts nothing.
  expect(vi.mocked(ipc.boardQuery).mock.calls).toHaveLength(2);
  expectRunning();
});

const palette = () => screen.getByRole("dialog", { name: strings.palette.label });

/** Opens the palette's actions from `opener` and picks Metrics Board. */
async function pickMetricsBoard(user: ReturnType<typeof userEvent.setup>, opener: HTMLElement) {
  act(() => opener.focus());
  await user.keyboard("{Control>}p{/Control}");
  await user.type(await screen.findByRole("combobox"), ">");
  await user.click(await within(palette()).findByText(strings.palette.action.metricsBoard));
  await waitFor(() => expect(screen.queryByRole("combobox")).toBeNull());
  // The palette gives the focus back after a tick.
  await flush();
}

test("the palette opens the board tab in the pane the user is in, and the focus stays in that pane", async () => {
  const user = userEvent.setup();
  await setup(
    ws({
      tabs: [Q1, { ...Q2, pane: 1 }],
      activeTabId: "q1",
      mru: ["q1", "q2"],
      split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "q2" },
    }),
  );
  // The focus is in the right pane: that is where the board opens.
  await pickMetricsBoard(user, within(right()).getByRole("button", { name: "editor of Query 2" }));
  const board = current().tabs.find((t) => t.kind === "board") as Tab;
  expect(board.pane).toBe(1);
  expect(current().split?.focused).toBe(1);
  expect(current().activeTabId).toBe(board.id);
  expect(await within(right()).findByRole("heading", { level: 2, name: "Sales" })).toBeInTheDocument();
  // Its opener went with the tab it replaced: the focus is in the same pane, never the other, never the page.
  expect(document.activeElement).not.toBe(document.body);
  expect(right()).toContainElement(document.activeElement as HTMLElement);
  expect(left()).not.toContainElement(document.activeElement as HTMLElement);
  // A new board tab: its own runs, on a session of its own (never the closed tab's).
  await waitFor(() => expect(runs()[board.id]?.widgets.w1?.status).toBe("ok"));
  expect(runs()[board.id]).toMatchObject({ sessionId: "s2", started: true });
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);
});

test("the palette shows the existing board tab where it is: its pane takes the focus", async () => {
  const user = userEvent.setup();
  await setup(
    ws({
      tabs: [Q1, { ...BOARD, pane: 1 }, { ...Q2, pane: 1 }],
      activeTabId: "q1",
      mru: ["q1", "q2", "bt"],
      split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "q2" },
    }),
  );
  await pickMetricsBoard(user, within(left()).getByRole("button", { name: "editor of Query 1" }));
  expect(current().tabs.filter((t) => t.kind === "board")).toHaveLength(1);
  expect(current().split?.focused).toBe(1);
  expect(current().activeTabId).toBe("bt");
  // The opener is in the pane that is no longer the focused one: the focus does not go back there.
  expect(right()).toContainElement(document.activeElement as HTMLElement);
  expectRunning();
});

test("a board's delete question gives the focus back inside its own pane", async () => {
  const user = userEvent.setup();
  await setup(
    ws({
      tabs: [Q1, { ...BOARD, pane: 1 }],
      activeTabId: "bt",
      mru: ["bt", "q1"],
      split: { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: "q1" },
    }),
  );
  act(() => within(right()).getByRole("option", { name: /^Costs/ }).focus());
  await user.keyboard("{Delete}");
  await user.click(within(screen.getByRole("dialog", { name: S.deleteTitle })).getByRole("button", { name: S.deleteConfirm }));
  await waitFor(() => expect(within(right()).queryByRole("option", { name: /^Costs/ })).toBeNull());
  await flush();
  expect(current().split?.focused).toBe(1);
  expect(within(right()).getByRole("option", { name: /^Sales/ })).toHaveFocus();
  expectRunning();
});

test("the palette does not offer Metrics Board without the capability, and a restored board tab degrades without a crash", async () => {
  const user = userEvent.setup();
  await setup(ws({ capabilities: sqlCapabilities("postgres") }), "");
  expect(screen.getByText(S.unavailable)).toBeInTheDocument();
  expect(ipc.boardsList).not.toHaveBeenCalled();
  act(() => screen.getByRole("button", { name: S.closeTab }).focus());
  await user.keyboard("{Control>}p{/Control}");
  await user.type(await screen.findByRole("combobox"), ">");
  expect(await within(palette()).findByText(strings.palette.action.closeTab)).toBeInTheDocument();
  expect(within(palette()).queryByText(strings.palette.action.metricsBoard)).toBeNull();
  await user.keyboard("{Escape}");

  await user.click(screen.getByRole("button", { name: S.closeTab }));
  await expectDropped();
  await flush();
  expect(document.activeElement).not.toBe(document.body);
});
