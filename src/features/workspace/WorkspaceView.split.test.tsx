import { EditorView } from "@codemirror/view";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useRef, useState } from "react";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { CellValue, ResultSet } from "../../lib/types";
import { useCatalog } from "../../stores/catalog";
import { useChrome } from "../../stores/chrome";
import { usePendingChanges } from "../../stores/pendingChanges";
import { useQueryRuns } from "../../stores/queryRuns";
import { restoreSession, snapshot } from "../../stores/session";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { type Tab, type Workspace, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { tableInfo } from "../../test/tableInfo";
import type { Catalog, ConnectionConfig, WorkspaceInfo } from "../../lib/types";
import { useModalFocus } from "../../lib/useModalFocus";
import { useConnections } from "../../stores/connections";
import { AppToolbar } from "../chrome/AppToolbar";
import type { DataGridProps } from "../grid/DataGrid";
import { CommandPalette } from "../palette/CommandPalette";
import { restoreFocusOnClose } from "../sidebar/ContextMenu";
import { CloseConfirm } from "./CloseConfirm";
import { restoreFocus } from "./focusActiveTab";
import { tabPanelDomId } from "./tabDom";
import { TabContent, WorkspaceView } from "./WorkspaceView";

// Split view (#266): the real table tabs and SQL tabs (CodeMirror) in two panes, the canvas
// grid stubbed. Two tabs are mounted at once, so every tab shortcut must act once.
vi.mock("../../lib/ipc");
vi.mock("../grid/DataGrid", () => ({
  DataGrid: (p: DataGridProps) => (
    <div data-testid="grid" data-ready={p.editing ? "yes" : "no"} data-focus-request={p.focusRequest ?? 0} />
  ),
}));
vi.mock("../sidebar/Sidebar", () => ({ Sidebar: () => null, useSidebarShortcuts: () => {} }));
vi.mock("../../lib/windowResize", () => ({ onWindowResized: vi.fn(async () => () => {}) }));
// CodeMirror measures text ranges, which jsdom does not lay out.
if (!Range.prototype.getClientRects) {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
}

const users = { schema: "public", name: "users" };
const orders = { schema: "public", name: "orders" };
const int = (v: number): CellValue => ({ t: "int", v });
const page: ResultSet = {
  columns: [{ name: "id", typeName: "int" }],
  rows: [[int(1)], [int(2)]],
  truncated: false,
};
const T1: Tab = { id: "t1", kind: "table", object: users, title: "users", preview: false };
const Q1: Tab = { id: "q1", kind: "query", title: "Query 1", sql: "select 1", sqlSessionId: null };
const T2: Tab = { id: "t2", kind: "table", object: orders, title: "orders", preview: false, pane: 1 };

const ws = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  capabilities: sqlCapabilities("postgres"),
  status: "connected",
  database: null,
  schemas: ["public"],
  currentSchema: "public",
  tabs: [T1, Q1, T2],
  activeTabId: "t1",
  mru: ["t1", "t2", "q1"],
  split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "t2" },
  ...over,
});
/** One pane: the same tabs without their pane. */
const single = (over: Partial<Workspace> = {}) =>
  ws({ tabs: [T1, Q1, { ...T2, pane: undefined }], split: null, ...over });

function Live() {
  const w = useWorkspaces((s) => s.workspaces.find((x) => x.id === s.activeWorkspaceId));
  return w ? <WorkspaceView key={w.id} workspace={w} /> : null;
}

const current = () => useWorkspaces.getState().workspaces[0];
const PANE_NAMES: string[] = [...strings.workspace.paneNames.right, ...strings.workspace.paneNames.down];
/** The pane groups on screen (a table tab has groups of its own). */
const paneGroups = () => screen.queryAllByRole("group").filter((g) => PANE_NAMES.includes(g.getAttribute("aria-label") ?? ""));
/** The workspace tabs of a tab bar (a table tab has its own view tabs: Data, Structure…). */
const barTabs = (root: HTMLElement) =>
  within(within(root).getByRole("tablist", { name: strings.workspace.tabsLabel })).getAllByRole("tab");
const left = () => screen.getByRole("group", { name: strings.workspace.paneNames.right[0] });
const right = () => screen.getByRole("group", { name: strings.workspace.paneNames.right[1] });
/** The pane's tab panel (the active tab's content). */
const panelOf = (pane: HTMLElement) => pane.querySelector<HTMLElement>("[data-tab-content]") as HTMLElement;
/** The capsule of a tab (the tab button's box). */
const capsule = (pane: HTMLElement, name: string) =>
  within(pane).getByRole("tab", { name }).closest("[data-tab-id]") as HTMLElement;
/** Both table tabs' grids loaded, ready to edit. */
const gridsReady = (n = 2) =>
  waitFor(() => expect(screen.getAllByTestId("grid").filter((g) => g.dataset.ready === "yes")).toHaveLength(n));
const rowDetails = () => screen.queryAllByRole("complementary", { name: strings.grid.rowDetails });

/** The SQL editor on screen, once mounted. */
async function editor(): Promise<EditorView> {
  let view: EditorView | null = null;
  await waitFor(() => {
    const content = document.querySelector(".cm-content");
    view = content ? EditorView.findFromDOM(content as HTMLElement) : null;
    expect(view).not.toBeNull();
  });
  return view as unknown as EditorView;
}

function setup(w: Workspace = ws()) {
  useWorkspaces.setState({ workspaces: [w], activeWorkspaceId: "w1", closeRequest: null });
  return render(<Live />);
}

beforeEach(() => {
  vi.resetAllMocks();
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  useSettings.setState({ settings: DEFAULT_SETTINGS });
  useChrome.setState(useChrome.getInitialState());
  useQueryRuns.setState({ runs: {} });
  useCatalog.setState({ catalogs: {}, errors: {}, loading: {} });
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
  vi.mocked(ipc.tableInfo).mockResolvedValue(tableInfo());
  vi.mocked(ipc.tablePage).mockResolvedValue(page);
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "exact", v: 2 });
  vi.mocked(ipc.changesPreview).mockResolvedValue([]);
  vi.mocked(ipc.tableDdl).mockResolvedValue("");
  vi.mocked(ipc.changesApply).mockResolvedValue({ applied: true, affected: [1], failedIndex: null, error: null });
  useConnections.setState({ items: [] });
});

/** The SQL editors on screen (their views), in DOM order. */
const editors = () =>
  [...document.querySelectorAll<HTMLElement>(".cm-content")].map((el) => EditorView.findFromDOM(el) as EditorView);
/** Types `text` at the end of an editor's document, as the keyboard would (its change listener sees it). */
const typeIn = (view: EditorView, text: string) =>
  act(() => view.dispatch({ changes: { from: view.state.doc.length, insert: text }, userEvent: "input.type" }));
const sqlOf = (tabId: string) => {
  const t = current().tabs.find((x) => x.id === tabId);
  return t?.kind === "query" ? t.sql : undefined;
};

test("one_pane_renders_as_today: no pane group, no separator, one tab bar and its panel", async () => {
  setup(single());
  await gridsReady(1);
  expect(paneGroups()).toEqual([]);
  expect(screen.queryByRole("separator")).toBeNull();
  expect(screen.getAllByRole("tablist", { name: strings.workspace.tabsLabel })).toHaveLength(1);
  const panel = screen.getByRole("tabpanel", { name: "users" });
  expect(panel.id).toBe(tabPanelDomId("w1", 0));
  expect(screen.getByRole("tab", { name: "users" })).toHaveAttribute("aria-controls", panel.id);
  // The lone tab bar shows every tab, the active capsule filled.
  expect(barTabs(document.body).map((t) => t.textContent)).toEqual(["users", "Query 1", "orders"]);
  expect(capsule(document.body, "users")).toHaveClass("bg-tab-sel");
});

test("split_renders_two_panes_with_their_active_tabs", async () => {
  setup();
  await gridsReady();
  expect(paneGroups()).toEqual([left(), right()]);
  expect(barTabs(left()).map((t) => t.textContent)).toEqual(["users", "Query 1"]);
  expect(barTabs(right()).map((t) => t.textContent)).toEqual(["orders"]);
  expect(within(left()).getByRole("tabpanel", { name: "users" })).toBeInTheDocument();
  expect(within(right()).getByRole("tabpanel", { name: "orders" })).toBeInTheDocument();
  const sep = screen.getByRole("separator", { name: strings.workspace.resizePanes });
  expect(sep).toHaveAttribute("aria-orientation", "vertical");
  expect(sep).toHaveAttribute("aria-valuenow", "50");
  // The tab list of each pane lists that pane's tabs.
  await userEvent.click(within(right()).getByRole("button", { name: strings.workspace.tabList }));
  expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual([`orders${strings.workspace.tabKind.table} · public`]);
});

test("pointer_or_focus_in_a_pane_focuses_it", async () => {
  const user = userEvent.setup();
  setup();
  await gridsReady();
  await user.click(panelOf(right()));
  expect(current().split?.focused).toBe(1);
  expect(current().activeTabId).toBe("t2");
  expect(panelOf(right())).toHaveFocus();
  act(() => within(left()).getByRole("tab", { name: "users" }).focus());
  expect(current().split?.focused).toBe(0);
  expect(current().activeTabId).toBe("t1");
  // A click on a tab of the other pane activates it there, that pane focused.
  await userEvent.click(within(right()).getByRole("tab", { name: "orders" }));
  expect(current().split?.focused).toBe(1);
  expect(current().activeTabId).toBe("t2");
  expect(current().split?.otherActiveTabId).toBe("t1");
});

test("f6_moves_focus_to_other_pane_and_its_content (and Shift+F6 back; the SQL editor takes it)", async () => {
  const user = userEvent.setup();
  setup();
  await gridsReady();
  await user.keyboard("[F6]");
  expect(current().split?.focused).toBe(1);
  expect(panelOf(right())).toHaveFocus();
  await user.keyboard("{Shift>}[F6]{/Shift}");
  expect(current().split?.focused).toBe(0);
  expect(panelOf(left())).toHaveFocus();
  // F6 once more is Next pane again (two panes: the other one).
  await user.keyboard("[F6]");
  expect(current().split?.focused).toBe(1);
  // The left pane shows its SQL tab: F6 into it puts the focus in its editor.
  act(() => useWorkspaces.setState({ workspaces: [{ ...current(), split: { ...current().split!, otherActiveTabId: "q1" } }] }));
  const view = await editor();
  await user.keyboard("[F6]");
  expect(current().split?.focused).toBe(0);
  expect(current().activeTabId).toBe("q1");
  expect(view.hasFocus).toBe(true);
});

test("F6 without a split does nothing and is left to the system", async () => {
  setup(single());
  await gridsReady(1);
  const before = current();
  const f6 = new KeyboardEvent("keydown", { key: "F6", code: "F6", bubbles: true, cancelable: true });
  act(() => {
    window.dispatchEvent(f6);
  });
  expect(f6.defaultPrevented).toBe(false);
  expect(current()).toBe(before);
});

test("mod_shift_d_toggles_the_split: a new SQL tab on the right, focused; again, one pane and no tab closed", async () => {
  const user = userEvent.setup();
  setup(single());
  await gridsReady(1);
  await user.keyboard("{Control>}{Shift>}d{/Shift}{/Control}");
  const w = current();
  expect(w.split).toMatchObject({ direction: "right", focused: 1, otherActiveTabId: "t1" });
  expect(w.tabs).toHaveLength(4);
  const added = w.tabs[3];
  expect(added).toMatchObject({ kind: "query", pane: 1 });
  expect(w.activeTabId).toBe(added.id);
  expect(within(right()).getByRole("tabpanel", { name: added.title })).toBeInTheDocument();
  await waitFor(async () => expect((await editor()).hasFocus).toBe(true));

  await user.keyboard("{Control>}{Shift>}d{/Shift}{/Control}");
  expect(current().split ?? null).toBeNull();
  expect(current().tabs.map((t) => t.id)).toEqual(["t1", "q1", "t2", added.id]);
  expect(current().activeTabId).toBe(added.id);
  expect(paneGroups()).toEqual([]);
});

test("Mod+Shift+D typed in the SQL editor reaches the app's Split pane (keymap precedence)", async () => {
  setup(single({ activeTabId: "q1", mru: ["q1", "t1", "t2"] }));
  const view = await editor();
  act(() => view.focus());
  const doc = view.state.doc.toString();
  const event = new KeyboardEvent("keydown", {
    key: "D",
    code: "KeyD",
    keyCode: 68,
    ctrlKey: true,
    shiftKey: true,
    bubbles: true,
    cancelable: true,
  });
  act(() => {
    view.contentDOM.dispatchEvent(event);
  });
  expect(event.defaultPrevented).toBe(true);
  expect(current().split).toMatchObject({ direction: "right", focused: 1 });
  // The editor did nothing with the key on its way.
  expect(view.state.doc.toString()).toBe(doc);
});

test("two_table_tabs_add_row_once: Mod+I adds one row, in the focused pane's table", async () => {
  const user = userEvent.setup();
  setup();
  await gridsReady();
  const count = (tabId: string) => usePendingChanges.getState().count(tabId);
  await user.keyboard("{Control>}i{/Control}");
  expect(count("t1")).toBe(1);
  expect(count("t2")).toBe(0);
  await user.keyboard("[F6]");
  await user.keyboard("{Control>}i{/Control}");
  expect(count("t1")).toBe(1);
  expect(count("t2")).toBe(1);
});

test("a capture-phase action (Alt+2, Alt+3: the table views) acts only in the focused pane", async () => {
  const user = userEvent.setup();
  setup();
  await gridsReady();
  await user.keyboard("{Alt>}2{/Alt}");
  expect(useChrome.getState().tableViews).toEqual({ t1: "structure" });
  await user.keyboard("[F6]");
  await user.keyboard("{Alt>}3{/Alt}");
  expect(useChrome.getState().tableViews).toEqual({ t1: "structure", t2: "index" });
});

test("view_kept_per_tab (#52): each table tab keeps its Data / Structure / Index view across tab switches and a pane move", async () => {
  const user = userEvent.setup();
  setup(single());
  await gridsReady(1);
  const v = strings.grid.view;
  const selected = (pane: HTMLElement, name: string) => within(pane).getByRole("tab", { name }).getAttribute("aria-selected");
  // One pane: no pane group yet.
  const only = () => document.body;
  await user.keyboard("{Alt>}2{/Alt}");
  expect(selected(only(), v.structure)).toBe("true");
  // Another table tab: its own view (the rows), then the indexes.
  act(() => useWorkspaces.getState().activateTab("w1", "t2"));
  await waitFor(() => expect(selected(only(), v.data)).toBe("true"));
  await user.keyboard("{Alt>}3{/Alt}");
  expect(selected(only(), v.index)).toBe("true");
  // A SQL tab in between, then back: the structure is still shown.
  act(() => useWorkspaces.getState().activateTab("w1", "q1"));
  act(() => useWorkspaces.getState().activateTab("w1", "t1"));
  await waitFor(() => expect(selected(only(), v.structure)).toBe("true"));
  expect(within(only()).getByRole("tabpanel", { name: v.structure })).toBeVisible();
  // Moved to a pane of its own: the same view there, and the other tab keeps its own.
  act(() => useWorkspaces.getState().moveTabToOtherPane("w1", "t1"));
  await waitFor(() => expect(paneGroups()).toHaveLength(2));
  await waitFor(() => expect(selected(right(), v.structure)).toBe("true"));
  act(() => useWorkspaces.getState().activateTab("w1", "t2"));
  await waitFor(() => expect(selected(left(), v.index)).toBe("true"));
  expect(useChrome.getState().tableViews).toEqual({ t1: "structure", t2: "index" });
});

test("alt1_focus_in_focused_pane (#52): Alt+1 from the structure puts the focus back in the focused pane's grid only", async () => {
  const user = userEvent.setup();
  setup();
  await gridsReady();
  const asked = (pane: HTMLElement) => Number(within(pane).getByTestId("grid").dataset.focusRequest);
  const columnsTab = (pane: HTMLElement) => within(pane).getByRole("tab", { name: strings.structure.tabs.columns });
  // The right pane: its structure, the focus inside it, then back to the rows.
  await user.keyboard("[F6]");
  await user.keyboard("{Alt>}2{/Alt}");
  const before = { left: asked(left()), right: asked(right()) };
  act(() => columnsTab(right()).focus());
  await user.keyboard("{Alt>}1{/Alt}");
  expect(useChrome.getState().tableViews).toEqual({ t2: "data" });
  expect(asked(right())).toBe(before.right + 1);
  expect(asked(left())).toBe(before.left);
  expect(current().split?.focused).toBe(1);
  // The same from the left pane: only its own grid is asked.
  await user.keyboard("[F6]");
  await user.keyboard("{Alt>}2{/Alt}");
  act(() => columnsTab(left()).focus());
  await user.keyboard("{Alt>}1{/Alt}");
  expect(asked(left())).toBe(before.left + 1);
  expect(asked(right())).toBe(before.right + 1);
  expect(current().split?.focused).toBe(0);
});

test("commit_shortcut_targets_the_focused_pane: Mod+S commits the focused pane's table tab only", async () => {
  const user = userEvent.setup();
  setup();
  await gridsReady();
  act(() => {
    usePendingChanges.getState().addInsert("t1", users);
    usePendingChanges.getState().addInsert("t2", orders);
  });
  await user.keyboard("{Control>}s{/Control}");
  await waitFor(() => expect(usePendingChanges.getState().count("t1")).toBe(0));
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  expect(ipc.changesApply).toHaveBeenCalledWith("w1", null, null, users, [{ kind: "insert", values: [] }], null, false);
  expect(usePendingChanges.getState().count("t2")).toBe(1);

  await user.keyboard("[F6]");
  await user.keyboard("{Control>}s{/Control}");
  await waitFor(() => expect(usePendingChanges.getState().count("t2")).toBe(0));
  expect(ipc.changesApply).toHaveBeenCalledTimes(2);
  expect(ipc.changesApply).toHaveBeenLastCalledWith("w1", null, null, orders, [{ kind: "insert", values: [] }], null, false);
});

test("only_focused_pane_shows_row_details; Ctrl+Space toggles the one switch once", async () => {
  const user = userEvent.setup();
  act(() => useChrome.getState().setRowDetails(true));
  setup();
  await gridsReady();
  expect(rowDetails()).toHaveLength(1);
  expect(left()).toContainElement(rowDetails()[0]);
  await user.keyboard("[F6]");
  expect(rowDetails()).toHaveLength(1);
  expect(right()).toContainElement(rowDetails()[0]);
  // Two table tabs mounted, one switch flipped once.
  await user.keyboard("{Control>} {/Control}");
  expect(useChrome.getState().rowDetailsOpen).toBe(false);
  expect(rowDetails()).toHaveLength(0);
  await user.keyboard("{Control>} {/Control}");
  expect(useChrome.getState().rowDetailsOpen).toBe(true);
  expect(right()).toContainElement(rowDetails()[0]);
});

test("tab_panel_ids_are_unique_per_pane: each pane's active tab controls its own panel", async () => {
  setup();
  await gridsReady();
  const panels = [...document.querySelectorAll<HTMLElement>("[data-tab-content]")];
  expect(panels.every((p) => p.getAttribute("role") === "tabpanel")).toBe(true);
  expect(panels.map((p) => p.id)).toEqual([tabPanelDomId("w1", 0), tabPanelDomId("w1", 1)]);
  expect(within(left()).getByRole("tab", { name: "users" })).toHaveAttribute("aria-controls", tabPanelDomId("w1", 0));
  expect(within(right()).getByRole("tab", { name: "orders" })).toHaveAttribute("aria-controls", tabPanelDomId("w1", 1));
  expect(new Set(panels.map((p) => p.getAttribute("aria-labelledby"))).size).toBe(2);
});

test("focused_pane_cue_is_not_colour_only: the active capsule is filled in the focused pane, outlined in the other", async () => {
  const user = userEvent.setup();
  setup();
  await gridsReady();
  // The outline is an inset ring, not a border: the label does not move when the focus swaps.
  const filled = (el: HTMLElement) => {
    expect(el).toHaveClass("bg-tab-sel");
    expect(el).not.toHaveClass("ring-1");
  };
  const outlined = (el: HTMLElement) => {
    expect(el).toHaveClass("ring-1", "ring-inset");
    expect(el).not.toHaveClass("bg-tab-sel");
    expect(el.className).not.toMatch(/\bborder\b/);
  };
  filled(capsule(left(), "users"));
  outlined(capsule(right(), "orders"));
  // An inactive capsule is neither.
  expect(capsule(left(), "Query 1")).not.toHaveClass("ring-1");
  await user.keyboard("[F6]");
  outlined(capsule(left(), "users"));
  filled(capsule(right(), "orders"));
});

test("stacked_direction_uses_horizontal_separator, the panes named top and bottom", async () => {
  setup(ws({ split: { direction: "down", ratio: 0.3, focused: 0, otherActiveTabId: "t2" } }));
  await gridsReady();
  const top = screen.getByRole("group", { name: strings.workspace.paneNames.down[0] });
  const bottom = screen.getByRole("group", { name: strings.workspace.paneNames.down[1] });
  expect(top.compareDocumentPosition(bottom) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  const sep = screen.getByRole("separator", { name: strings.workspace.resizePanes });
  expect(sep).toHaveAttribute("aria-orientation", "horizontal");
  expect(sep).toHaveAttribute("aria-valuenow", "30");
  expect(top.parentElement).toHaveClass("flex-col");
  expect(top.style.flexGrow).toBe("0.3");
  expect(bottom.style.flexGrow).toBe("0.7");
  // At most half the box each, so a short window never pushes a pane out of view.
  expect(top.style.minHeight).toBe("min(160px, 50% - 1px)");
  expect(sep).toHaveAttribute("aria-controls", top.id);
});

test("the separator moves the split from the keyboard (store ratio, pane sizes)", async () => {
  const user = userEvent.setup();
  setup();
  await gridsReady();
  const sep = screen.getByRole("separator", { name: strings.workspace.resizePanes });
  act(() => sep.focus());
  await user.keyboard("{ArrowRight}");
  expect(current().split?.ratio).toBe(0.55);
  expect(left().style.flexGrow).toBe("0.55");
  expect(right().style.flexGrow).toBe("0.45");
  expect(left().style.minWidth).toBe("min(280px, 50% - 1px)");
  expect(right().style.minWidth).toBe("min(280px, 50% - 1px)");
  expect(sep).toHaveAttribute("aria-controls", left().id);
  await user.keyboard("{End}");
  expect(current().split?.ratio).toBe(0.8);
  // Focusing the separator focuses neither pane's content: the focused pane stays.
  expect(current().split?.focused).toBe(0);
});

test("Ctrl+Tab cycles the focused pane's tabs only (most recently used first)", async () => {
  const user = userEvent.setup();
  setup();
  await gridsReady();
  await user.keyboard("{Control>}{Tab}");
  expect(screen.getAllByRole("option").map((o) => o.textContent)).toEqual([
    `users${strings.workspace.tabKind.table}`,
    `Query 1${strings.workspace.tabKind.query}`,
  ]);
  await user.keyboard("{/Control}");
  expect(current().activeTabId).toBe("q1");
  expect(current().split?.focused).toBe(0);
  expect(current().split?.otherActiveTabId).toBe("t2");
});

// ---- Review of #407: the store's focused pane and the DOM focus always agree. ----

/** Left: users (a pending row) and items; right: a SQL tab, focused, its editor holding the caret. */
const Q2: Tab = { id: "q2", kind: "query", title: "Query 2", sql: "select 2", sqlSessionId: null, pane: 1 };
const items = { schema: "public", name: "items" };
const T3: Tab = { id: "t3", kind: "table", object: items, title: "items", preview: false };
const caretRight = () =>
  ws({
    tabs: [T1, T3, Q2],
    activeTabId: "q2",
    mru: ["q2", "t1", "t3"],
    split: { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: "t1" },
  });

test("safety: a middle click closing a tab of the other pane leaves the keys with the caret (no commit of that pane's table)", async () => {
  const user = userEvent.setup();
  useWorkspaces.setState({ workspaces: [caretRight()], activeWorkspaceId: "w1", closeRequest: null });
  render(
    <>
      <AppToolbar workspace={current()} onEditConnection={vi.fn()} />
      <Live />
    </>,
  );
  await gridsReady(1);
  act(() => usePendingChanges.getState().addInsert("t1", users));
  const view = (await editor()) as EditorView;
  act(() => view.focus());
  // Middle click on the left pane's "items": it closes, the caret stays in the right editor.
  await user.pointer({ keys: "[MouseMiddle]", target: within(left()).getByRole("tab", { name: "items" }) });
  expect(current().tabs.map((t) => t.id)).toEqual(["t1", "q2"]);
  expect(current().split?.focused).toBe(1);
  expect(view.hasFocus).toBe(true);
  // Ctrl+S (save the query, not the left table's commit), Discard, Delete row, Run: none
  // touches the left table's pending row.
  await user.keyboard("{Control>}s{/Control}");
  await user.keyboard("{Escape}"); // the query's Save as… dialog
  act(() => view.focus());
  await user.keyboard("{Control>}{Shift>}{Backspace}{/Shift}{/Control}");
  expect(screen.queryByRole("dialog", { name: strings.grid.discardTitle })).toBeNull();
  await user.keyboard("{Control>}{Backspace}{/Control}");
  await user.keyboard("{Control>}{Enter}{/Control}");
  expect(ipc.changesApply).not.toHaveBeenCalled();
  expect(usePendingChanges.getState().count("t1")).toBe(1);
  expect(current().split?.focused).toBe(1);
  expect(right()).toContainElement(document.activeElement as HTMLElement);
});

test("a pane focused by the store takes a focus left in the other pane or nowhere, not one outside the panes", async () => {
  setup();
  await gridsReady();
  act(() => panelOf(left()).focus());
  // orders is open in the right pane: opening it (sidebar, palette) focuses that pane.
  act(() => useWorkspaces.getState().openTableTab("w1", orders, { preview: true }));
  expect(current().split?.focused).toBe(1);
  await waitFor(() => expect(panelOf(right())).toHaveFocus());
  // Back to the left pane with the focus nowhere: it follows.
  act(() => (document.activeElement as HTMLElement).blur());
  act(() => useWorkspaces.getState().openTableTab("w1", users, { preview: true }));
  await waitFor(() => expect(panelOf(left())).toHaveFocus());
  // A focus outside the panes (the sidebar, the toolbar) stays there.
  const outside = document.createElement("button");
  document.body.append(outside);
  act(() => outside.focus());
  act(() => useWorkspaces.getState().openTableTab("w1", orders, { preview: true }));
  expect(current().split?.focused).toBe(1);
  expect(outside).toHaveFocus();
  outside.remove();
});

test("a press on a spot of the other pane that takes no focus (its tab bar's gap) focuses that pane's content", async () => {
  const user = userEvent.setup();
  setup();
  await gridsReady();
  act(() => panelOf(left()).focus());
  await user.pointer({ keys: "[MouseLeft]", target: within(right()).getByRole("tablist", { name: strings.workspace.tabsLabel }) });
  expect(current().split?.focused).toBe(1);
  expect(panelOf(right())).toHaveFocus();
});

test("focus given back by a closing dialog or menu never lands in the pane that is not the focused one", async () => {
  setup();
  await gridsReady();
  const opener = within(left()).getByRole("tab", { name: "users" });
  act(() => opener.focus());
  act(() => useWorkspaces.getState().focusPane("w1", 1));
  await waitFor(() => expect(panelOf(right())).toHaveFocus());
  act(() => restoreFocus(opener));
  expect(current().split?.focused).toBe(1);
  expect(panelOf(right())).toHaveFocus();
  // In the focused pane it goes back as usual.
  const there = within(right()).getByRole("tab", { name: "orders" });
  act(() => restoreFocus(there));
  expect(there).toHaveFocus();
});

test("a closing dialog (useModalFocus) or menu (restoreFocusOnClose) never puts the focus in the pane that is not the focused one", async () => {
  setup();
  await gridsReady();
  const opener = within(left()).getByRole("tab", { name: "users" });
  act(() => opener.focus());
  function Dialog() {
    const ref = useRef<HTMLDivElement>(null);
    useModalFocus(ref);
    return (
      <div ref={ref} role="dialog" aria-modal="true" aria-label="dialog">
        <button type="button" autoFocus>
          ok
        </button>
      </div>
    );
  }
  const dialog = render(<Dialog />);
  expect(screen.getByRole("button", { name: "ok" })).toHaveFocus();
  // While it is open, the store focuses the other pane (an action of the dialog, say).
  act(() => useWorkspaces.getState().focusPane("w1", 1));
  dialog.unmount();
  expect(current().split?.focused).toBe(1);
  expect(panelOf(right())).toHaveFocus();
  // A menu's give-back follows the same rule, at once (Escape) or after a press outside.
  act(() => restoreFocusOnClose("escape", () => opener.focus()));
  expect(current().split?.focused).toBe(1);
  expect(panelOf(right())).toHaveFocus();
  act(() => (document.activeElement as HTMLElement).blur());
  act(() => restoreFocusOnClose("outside", () => opener.focus()));
  await waitFor(() => expect(panelOf(right())).toHaveFocus());
  expect(current().split?.focused).toBe(1);
  // In the focused pane a menu gives the focus back as before.
  const there = within(right()).getByRole("tab", { name: "orders" });
  act(() => restoreFocusOnClose("escape", () => there.focus()));
  expect(there).toHaveFocus();
});

test("the palette opening a table already open in the other pane leaves that pane focused, the focus in it", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.catalogGet).mockResolvedValue({
    schema: "public",
    tables: ["users", "orders"].map((name) => ({ name, kind: "table", columns: [] })),
  } as Catalog);
  useWorkspaces.setState({ workspaces: [ws()], activeWorkspaceId: "w1", closeRequest: null });
  render(
    <>
      <Live />
      <CommandPalette onOpenConnection={vi.fn()} onNewConnection={vi.fn()} onShowConnections={vi.fn()} onOpenSqliteFile={vi.fn()} onShowWorkspace={vi.fn()} />
    </>,
  );
  await gridsReady();
  act(() => within(left()).getByRole("tab", { name: "users" }).focus());
  await user.keyboard("{Control>}p{/Control}");
  await user.type(await screen.findByRole("combobox"), "orders");
  const option = await waitFor(() => {
    const o = screen.getAllByRole("option").find((x) => x.getAttribute("data-value")?.startsWith("object:") && /orders/.test(x.textContent ?? ""));
    expect(o).toBeDefined();
    return o as HTMLElement;
  });
  await user.click(option);
  await waitFor(() => expect(screen.queryByRole("combobox")).toBeNull());
  // The palette's give-back runs after a tick: the right pane keeps the focus.
  await act(() => new Promise((r) => setTimeout(r, 10)));
  expect(current().split?.focused).toBe(1);
  expect(current().activeTabId).toBe("t2");
  expect(right()).toContainElement(document.activeElement as HTMLElement);
});

// ---- Process list entry points (process list plan, Task 5): the focus goes back to the pane that had it. ----

/** A split workspace whose connection lists its processes: a table on the left, a SQL tab on the right, focused. */
const processesWs = (over: Partial<Workspace> = {}) =>
  ws({
    capabilities: { ...sqlCapabilities("postgres"), processes: true },
    tabs: [T1, { ...Q1, pane: 1 }],
    activeTabId: "q1",
    mru: ["q1", "t1"],
    split: { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: "t1" },
    ...over,
  });
const processList = () => screen.queryByRole("dialog", { name: strings.processes.title });
function mockProcessList() {
  vi.mocked(ipc.sqlSessionOpen).mockResolvedValue("s1");
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  vi.mocked(ipc.sqlCancel).mockResolvedValue(undefined);
  vi.mocked(ipc.processesList).mockResolvedValue({ processes: [], truncated: false });
}
const ctrlPeriod = () =>
  new KeyboardEvent("keydown", { key: ".", code: "Period", keyCode: 190, ctrlKey: true, bubbles: true, cancelable: true });

test("process_list_shortcut_in_the_sql_editor: Ctrl+. typed in the focused pane's editor opens the dialog, and closing it gives the caret back", async () => {
  const user = userEvent.setup();
  mockProcessList();
  setup(processesWs());
  await gridsReady(1);
  const view = await editor();
  act(() => view.focus());
  expect(current().split?.focused).toBe(1);
  const doc = view.state.doc.toString();
  const event = ctrlPeriod();
  act(() => {
    view.contentDOM.dispatchEvent(event);
  });
  // The app took the key; CodeMirror has no binding on it and typed nothing.
  expect(event.defaultPrevented).toBe(true);
  expect(view.state.doc.toString()).toBe(doc);
  const dialog = await screen.findByRole("dialog", { name: strings.processes.title });
  expect(dialog).toContainElement(document.activeElement as HTMLElement);
  await waitFor(() => expect(ipc.sqlSessionOpen).toHaveBeenCalledWith("w1"));
  // The session of the dialog, not one of the SQL tab's.
  expect(current().tabs.find((t) => t.id === "q1")).toMatchObject({ sqlSessionId: null });
  await user.keyboard("{Escape}");
  expect(processList()).toBeNull();
  expect(view.hasFocus).toBe(true);
  expect(current().split?.focused).toBe(1);
  expect(current().activeTabId).toBe("q1");
});

test("process_list_shortcut_restores_focus_to_the_pane_that_had_it, in either pane, never the other one", async () => {
  const user = userEvent.setup();
  mockProcessList();
  setup(processesWs());
  await gridsReady(1);
  // From the left pane (a table tab): its tab gets the focus back.
  const opener = within(left()).getByRole("tab", { name: "users" });
  act(() => opener.focus());
  expect(current().split?.focused).toBe(0);
  act(() => {
    opener.dispatchEvent(ctrlPeriod());
  });
  await screen.findByRole("dialog", { name: strings.processes.title });
  await user.click(screen.getByRole("button", { name: strings.processes.close }));
  expect(processList()).toBeNull();
  expect(opener).toHaveFocus();
  expect(current().split?.focused).toBe(0);

  // The store focuses the other pane while the dialog is open: the focus given back follows
  // it there (guardFocusRestore), it never lands in the pane that is not the focused one.
  act(() => {
    opener.dispatchEvent(ctrlPeriod());
  });
  await screen.findByRole("dialog", { name: strings.processes.title });
  act(() => useWorkspaces.getState().focusPane("w1", 1));
  await user.keyboard("{Escape}");
  expect(processList()).toBeNull();
  expect(current().split?.focused).toBe(1);
  expect(right()).toContainElement(document.activeElement as HTMLElement);
  expect(left()).not.toContainElement(document.activeElement as HTMLElement);
});

test("process_list_from_the_palette_restores_focus_to_the_focused_pane: the palette's field is gone, the pane that had the focus takes it", async () => {
  const user = userEvent.setup();
  mockProcessList();
  vi.mocked(ipc.catalogGet).mockResolvedValue({ schema: "public", tables: [] } as Catalog);
  useWorkspaces.setState({ workspaces: [processesWs()], activeWorkspaceId: "w1", closeRequest: null });
  render(
    <>
      <Live />
      <CommandPalette onOpenConnection={vi.fn()} onNewConnection={vi.fn()} onShowConnections={vi.fn()} onOpenSqliteFile={vi.fn()} onShowWorkspace={vi.fn()} />
    </>,
  );
  await gridsReady(1);
  const view = await editor();
  act(() => view.focus());
  expect(current().split?.focused).toBe(1);
  await user.keyboard("{Control>}p{/Control}");
  await user.type(await screen.findByRole("combobox"), ">process");
  const option = await waitFor(() => {
    const o = screen.getAllByRole("option").find((x) => x.getAttribute("data-value") === "action:processes.open");
    expect(o).toBeDefined();
    return o as HTMLElement;
  });
  await user.click(option);
  const dialog = await screen.findByRole("dialog", { name: strings.processes.title });
  expect(screen.queryByRole("dialog", { name: strings.palette.label })).toBeNull();
  // The palette's own give-back runs after a tick: the dialog keeps the focus.
  await act(() => new Promise((r) => setTimeout(r, 10)));
  expect(dialog).toContainElement(document.activeElement as HTMLElement);
  await user.keyboard("{Escape}");
  expect(processList()).toBeNull();
  // Back in the pane that had the focus when the palette opened: its SQL editor, not the body, not the left pane.
  expect(view.hasFocus).toBe(true);
  expect(current().split?.focused).toBe(1);
  expect(current().activeTabId).toBe("q1");
});

// ---- Review of #407: a tab that changes pane stays mounted. ----

test("ending the split keeps the moved SQL tab mounted: same editor, its unsaved text kept", async () => {
  const user = userEvent.setup();
  setup(single());
  await gridsReady(1);
  await user.keyboard("{Control>}{Shift>}d{/Shift}{/Control}");
  const added = current().activeTabId as string;
  const view = (await editor()) as EditorView;
  typeIn(view, "select 42");
  // Within the save debounce: the store still has "" for the new tab.
  expect(sqlOf(added)).toBe("");
  await user.keyboard("{Control>}{Shift>}d{/Shift}{/Control}");
  expect(current().split ?? null).toBeNull();
  expect(view.dom.isConnected).toBe(true);
  expect(editors()).toEqual([view]);
  expect(view.state.doc.toString()).toBe("select 42");
  await waitFor(() => expect(sqlOf(added)).toBe("select 42"));
});

test("closing the first pane's last tab keeps the second pane's tab mounted", async () => {
  setup(ws({ tabs: [T1, { ...Q1, pane: 1 }], activeTabId: "q1", mru: ["q1", "t1"], split: { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: "t1" } }));
  await gridsReady(1);
  const view = (await editor()) as EditorView;
  typeIn(view, " -- kept");
  act(() => useWorkspaces.getState().closeTab("w1", "t1"));
  expect(current().split ?? null).toBeNull();
  expect(view.dom.isConnected).toBe(true);
  expect(view.state.doc.toString()).toBe("select 1 -- kept");
  expect(paneGroups()).toEqual([]);
});

test("ending the split from the second pane keeps its table tab's grid (no reload)", async () => {
  const user = userEvent.setup();
  setup();
  await gridsReady();
  await user.keyboard("[F6]");
  const grid = within(right()).getByTestId("grid");
  const pages = vi.mocked(ipc.tablePage).mock.calls.length;
  await user.keyboard("{Control>}{Shift>}d{/Shift}{/Control}");
  expect(current().activeTabId).toBe("t2");
  expect(screen.getByTestId("grid")).toBe(grid);
  expect(vi.mocked(ipc.tablePage).mock.calls.length).toBe(pages);
});

test("a SQL tab remounted elsewhere starts from the text its old editor flushed, not from the older prop", async () => {
  useWorkspaces.setState({ workspaces: [single({ activeTabId: "q1", mru: ["q1", "t1", "t2"] })], activeWorkspaceId: "w1" });
  let move = () => {};
  /** The tab's content, moved to another parent (a remount) on `move`, as a change of pane may do. */
  function Host() {
    const [moved, setMoved] = useState(false);
    move = () => setMoved(true);
    const w = useWorkspaces((s) => s.workspaces[0]);
    const tab = w.tabs.find((t) => t.id === "q1") as Tab;
    const content = <TabContent workspace={w} tab={tab} />;
    return moved ? <section>{content}</section> : <div>{content}</div>;
  }
  render(<Host />);
  const view = (await editor()) as EditorView;
  typeIn(view, " + 41");
  // Within the save debounce: the new editor mounts with the store's older text as its prop.
  expect(sqlOf("q1")).toBe("select 1");
  act(() => move());
  const fresh = editors()[0];
  expect(fresh).not.toBe(view);
  await waitFor(() => expect(fresh.state.doc.toString()).toBe("select 1 + 41"));
  expect(sqlOf("q1")).toBe("select 1 + 41");
});

// ---- Review of #407: nits. ----

test("a disconnected split workspace shows one Reconnect, in the first pane", async () => {
  useConnections.setState({ items: [{ id: "c1", name: "PG" } as ConnectionConfig] });
  setup(ws({ status: "disconnected" }));
  const reconnect = screen.getAllByRole("button", { name: strings.session.reconnect });
  expect(reconnect).toHaveLength(1);
  expect(left()).toContainElement(reconnect[0]);
});

// ---- Re-review of #407. ----

/** Users and Query 1 on the left, orders on the right, focused; the history went q1 → t1 → t2. */
const rightFocused = () =>
  ws({
    activeTabId: "t2",
    mru: ["t2", "t1", "q1"],
    split: { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: "t1" },
    nav: { entries: [{ tabId: "q1" }, { tabId: "t1", object: users }, { tabId: "t2", object: orders }], index: 2 },
  });
const focusInside = (pane: HTMLElement) => expect(pane).toContainElement(document.activeElement as HTMLElement);

test("macOS: a press on the other pane's Back that moves no focus focuses that pane first, and Back acts from it", async () => {
  setup(rightFocused());
  await gridsReady();
  act(() => panelOf(right()).focus());
  // fireEvent moves no focus: a button pressed in WebKit on macOS takes none.
  const back = within(left()).getByRole("button", { name: strings.workspace.back });
  fireEvent.mouseDown(back);
  expect(current().split?.focused).toBe(0);
  focusInside(left());
  fireEvent.click(back);
  // From the left pane, whose users tab is shown, Back goes to the step before it.
  expect(current().split?.focused).toBe(0);
  expect(current().activeTabId).toBe("q1");
  focusInside(left());
  // A click alone (no press first) on the left pane's Forward, the right pane focused: the
  // bar's own pane still takes the focus before it acts.
  act(() => useWorkspaces.getState().focusPane("w1", 1));
  await waitFor(() => focusInside(right()));
  fireEvent.click(within(left()).getByRole("button", { name: strings.workspace.forward }));
  expect(current().split?.focused).toBe(0);
  expect(current().activeTabId).toBe("t1");
  await waitFor(() => focusInside(left()));
});

test("macOS: a press on a grid button of the other pane that moves no focus acts there, and Ctrl+S then commits that pane's table", async () => {
  const user = userEvent.setup();
  setup(rightFocused());
  await gridsReady();
  act(() => panelOf(right()).focus());
  act(() => usePendingChanges.getState().addInsert("t2", orders));
  const add = within(left()).getByRole("button", { name: strings.grid.addRow });
  fireEvent.mouseDown(add);
  fireEvent.click(add);
  expect(current().split?.focused).toBe(0);
  focusInside(left());
  expect(usePendingChanges.getState().count("t1")).toBe(1);
  expect(usePendingChanges.getState().count("t2")).toBe(1);
  await user.keyboard("{Control>}s{/Control}");
  await waitFor(() => expect(usePendingChanges.getState().count("t1")).toBe(0));
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  expect(ipc.changesApply).toHaveBeenCalledWith("w1", null, null, users, expect.anything(), null, false);
  expect(usePendingChanges.getState().count("t2")).toBe(1);
});

/** A press as WebKit on macOS delivers it on a button: the events, and no focus change. */
const pressLikeWebKit = (el: Element) => {
  fireEvent.mouseDown(el);
  fireEvent.mouseUp(el);
  fireEvent.click(el);
};
/** Lets a closed menu's give-back run (it waits for the press to be over). */
const menuSettled = () => act(() => new Promise((r) => setTimeout(r, 20)));

test("macOS: a press on a grid button of the OTHER pane while a tab menu is open focuses that pane, never the menu's tab (#158)", async () => {
  setup();
  await gridsReady();
  const trigger = within(left()).getByRole("tab", { name: "users" });
  fireEvent.contextMenu(trigger);
  expect(screen.getByRole("menu")).toBeInTheDocument();
  expect(current().split?.focused).toBe(0);
  const focused: string[] = [];
  trigger.addEventListener("focus", () => focused.push("trigger"));
  // The pressed control is not held to the give-back rule (restoreFocusOnClose): PaneView
  // focuses its pane first, in the capture phase, so the menu finds the focus taken.
  const add = within(right()).getByRole("button", { name: strings.grid.addRow });
  pressLikeWebKit(add);
  await menuSettled();
  expect(screen.queryByRole("menu")).toBeNull();
  expect(current().split?.focused).toBe(1);
  focusInside(right());
  expect(trigger).not.toHaveFocus();
  expect(focused).toEqual([]);
  // The button acted in its own pane.
  expect(usePendingChanges.getState().count("t2")).toBe(1);
  expect(usePendingChanges.getState().count("t1")).toBe(0);
});

test("macOS: a press on a grid button of the focused pane while a tab menu is open leaves the focus on that button, the pane unchanged (#158)", async () => {
  setup();
  await gridsReady();
  const trigger = within(left()).getByRole("tab", { name: "users" });
  fireEvent.contextMenu(trigger);
  expect(screen.getByRole("menu")).toBeInTheDocument();
  const focused: string[] = [];
  trigger.addEventListener("focus", () => focused.push("trigger"));
  const add = within(left()).getByRole("button", { name: strings.grid.addRow });
  pressLikeWebKit(add);
  await menuSettled();
  expect(screen.queryByRole("menu")).toBeNull();
  expect(add).toHaveFocus();
  expect(focused).toEqual([]);
  expect(current().split?.focused).toBe(0);
  expect(usePendingChanges.getState().count("t1")).toBe(1);
  expect(usePendingChanges.getState().count("t2")).toBe(0);
});

test("the Discard and close questions name the table (two panes, two tables with pending changes)", async () => {
  const user = userEvent.setup();
  useWorkspaces.setState({ workspaces: [ws()], activeWorkspaceId: "w1", closeRequest: null });
  function Toolbar() {
    const w = useWorkspaces((st) => st.workspaces[0]);
    return <AppToolbar workspace={w} onEditConnection={vi.fn()} />;
  }
  render(
    <>
      <Toolbar />
      <Live />
      <CloseConfirm />
    </>,
  );
  await gridsReady();
  act(() => {
    usePendingChanges.getState().addInsert("t1", users);
    usePendingChanges.getState().addInsert("t2", orders);
    usePendingChanges.getState().addInsert("t2", orders);
  });
  act(() => panelOf(left()).focus());
  await user.keyboard("{Control>}{Shift>}{Backspace}{/Shift}{/Control}");
  const ask = screen.getByRole("dialog", { name: strings.grid.discardTitle });
  expect(ask).toHaveTextContent(strings.grid.discardConfirm(1, "public.users"));
  await user.click(within(ask).getByRole("button", { name: strings.grid.discardCancel }));
  // Closing the right pane's table asks about that one.
  await user.keyboard("[F6]");
  await user.keyboard("{Control>}w{/Control}");
  const close = await screen.findByRole("dialog", { name: strings.grid.discardTitle });
  expect(close).toHaveTextContent(strings.grid.discardConfirm(2, "public.orders"));
  expect(strings.grid.discardConfirm(2, "public.orders")).toBe("Discard 2 pending changes to public.orders?");
});

test("a split restored from the session (#404) obeys the focus rule on first paint", async () => {
  const saved = ws({
    tabs: [Q1, T1, Q2],
    activeTabId: "q2",
    mru: ["q2", "q1", "t1"],
    split: { direction: "right", ratio: 0.4, focused: 1, otherActiveTabId: "q1" },
  });
  vi.mocked(ipc.sessionLoad).mockResolvedValue(JSON.stringify(snapshot({ workspaces: [saved], activeWorkspaceId: "w1" })));
  // The saved connection the workspace comes back for.
  useConnections.setState({
    items: [{ id: "c1", name: "PG", color: "swatch-1", envTag: "local", kind: "postgres" } as ConnectionConfig],
  });
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, closeRequest: null });
  await restoreSession();
  const restored = current();
  expect(restored.split).toMatchObject({ direction: "right", ratio: 0.4, focused: 1 });
  // Connected (as the connect flow leaves it): the first paint shows both panes' SQL tabs.
  act(() => useWorkspaces.setState({ workspaces: [{ ...restored, status: "connected" }], activeWorkspaceId: restored.id }));
  render(<Live />);
  await waitFor(() => expect(editors()).toHaveLength(2));
  await waitFor(() => focusInside(right()));
  expect(current().split?.focused).toBe(1);
  // The left pane's editor did not take the idle focus (both panes mount at once).
  const leftEditor = editors().find((v) => left().contains(v.dom));
  expect(leftEditor?.hasFocus).toBe(false);
  expect(within(right()).getByRole("tabpanel", { name: "Query 2" })).toBeInTheDocument();
});

// ---- Task 5 (#267): the split button, the tab menu and the palette entries. ----

const follows = (a: Node, b: Node) => (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
/** The DOM order (Tab key, screen readers) is the screen's: left pane, separator, right pane. */
const expectScreenOrder = () => {
  const sep = screen.getByRole("separator", { name: strings.workspace.resizePanes });
  expect(paneGroups()).toEqual([left(), right()]);
  expect(follows(left(), sep)).toBe(true);
  expect(follows(sep, right())).toBe(true);
  expect(follows(panelOf(left()), panelOf(right()))).toBe(true);
  expect([...document.querySelectorAll("[data-tab-content]")].map((p) => p.id)).toEqual([
    tabPanelDomId("w1", 0),
    tabPanelDomId("w1", 1),
  ]);
};
const splitButton = (pane: HTMLElement) => within(pane).getByRole("button", { name: strings.workspace.split });
/** Opens the tab menu of `name` in `pane` and clicks `entry`, without a press (fireEvent moves no focus). */
const tabMenu = (pane: HTMLElement, name: string, entry: string) => {
  fireEvent.contextMenu(within(pane).getByRole("tab", { name }));
  fireEvent.click(screen.getByRole("menuitem", { name: entry }));
};
const announced = () => document.querySelector("[data-split-announce]")?.textContent;
/** Query 1 (shown, its editor) and users on the left, orders on the right; the left pane focused. */
const sqlLeft = () =>
  ws({ activeTabId: "q1", mru: ["q1", "t2", "t1"], split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "t2" } });

test("the split button splits (a new SQL tab on the right, its editor focused) and ends the split, no tab closed", async () => {
  const user = userEvent.setup();
  setup(single());
  await gridsReady(1);
  const button = screen.getByRole("button", { name: strings.workspace.split });
  expect(button).toHaveAttribute("aria-pressed", "false");
  await user.click(button);
  const added = current().activeTabId as string;
  expect(current().split).toMatchObject({ direction: "right", focused: 1, otherActiveTabId: "t1" });
  expect(current().tabs.map((t) => t.id)).toEqual(["t1", "q1", "t2", added]);
  expectScreenOrder();
  const view = await editor();
  await waitFor(() => expect(view.hasFocus).toBe(true));
  expect(splitButton(left())).toHaveAttribute("aria-pressed", "true");
  expect(splitButton(right())).toHaveAttribute("aria-pressed", "true");
  expect(announced()).toBe(strings.workspace.splitAnnounce.right);
  typeIn(view, "select 7");

  await user.click(splitButton(right()));
  expect(current().split ?? null).toBeNull();
  expect(current().tabs.map((t) => t.id)).toEqual(["t1", "q1", "t2", added]);
  expect(current().activeTabId).toBe(added);
  // The same editor, with what was typed.
  expect(editors()).toEqual([view]);
  expect(view.state.doc.toString()).toBe("select 7");
  expect(announced()).toBe(strings.workspace.splitAnnounce.closed);
  expect(screen.getByRole("button", { name: strings.workspace.split })).toHaveAttribute("aria-pressed", "false");
});

test("macOS: the other pane's split button, pressed without taking the focus, acts from its own pane and the focus is never left nowhere", async () => {
  useWorkspaces.setState({ workspaces: [rightFocused()], activeWorkspaceId: "w1", closeRequest: null });
  render(
    <>
      <Live />
      <CloseConfirm />
    </>,
  );
  await gridsReady();
  act(() => {
    usePendingChanges.getState().addInsert("t1", users);
    usePendingChanges.getState().addInsert("t2", orders);
    usePendingChanges.getState().addInsert("t2", orders);
  });
  act(() => panelOf(right()).focus());
  const leftGrid = within(left()).getByTestId("grid");
  const pages = vi.mocked(ipc.tablePage).mock.calls.length;
  // The press focuses the left pane first (PaneView), the click ends the split from it.
  const button = splitButton(left());
  fireEvent.mouseDown(button);
  expect(current().split?.focused).toBe(0);
  focusInside(left());
  fireEvent.click(button);
  expect(current().split ?? null).toBeNull();
  expect(current().activeTabId).toBe("t1");
  expect(current().tabs.map((t) => t.id)).toEqual(["t1", "q1", "t2"]);
  // Nothing lost, nothing asked, nothing reloaded: the left table's grid stayed mounted.
  expect(usePendingChanges.getState().count("t1")).toBe(1);
  expect(usePendingChanges.getState().count("t2")).toBe(2);
  expect(useWorkspaces.getState().closeRequest).toBeNull();
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.getByTestId("grid")).toBe(leftGrid);
  expect(vi.mocked(ipc.tablePage).mock.calls.length).toBe(pages);
  expect(ipc.changesApply).not.toHaveBeenCalled();
  expect(document.activeElement).not.toBe(document.body);
  expect(document.querySelector("[data-pane]")).toContainElement(document.activeElement as HTMLElement);
});

test("a click alone on the other pane's split button (no press) still ends the split from its pane, the focus in the pane left", async () => {
  const user = userEvent.setup();
  useWorkspaces.setState({ workspaces: [rightFocused()], activeWorkspaceId: "w1", closeRequest: null });
  render(
    <>
      <Live />
      <CloseConfirm />
    </>,
  );
  await gridsReady();
  act(() => {
    usePendingChanges.getState().addInsert("t1", users);
    usePendingChanges.getState().addInsert("t2", orders);
  });
  act(() => panelOf(right()).focus());
  fireEvent.click(splitButton(left()));
  expect(current().split ?? null).toBeNull();
  // The pane the button is in keeps its tab; the focus left the closed pane's content for it.
  expect(current().activeTabId).toBe("t1");
  await waitFor(() => expect(document.querySelector("[data-tab-content]")).toHaveFocus());
  // The keys now act on the table on screen: closing it asks, and names it.
  await user.keyboard("{Control>}w{/Control}");
  const ask = await screen.findByRole("dialog", { name: strings.grid.discardTitle });
  expect(ask).toHaveTextContent(strings.grid.discardConfirm(1, "public.users"));
  await user.click(within(ask).getByRole("button", { name: strings.grid.discardCancel }));
  expect(usePendingChanges.getState().count("t1")).toBe(1);
  expect(usePendingChanges.getState().count("t2")).toBe(1);
});

test("Move to Other Pane: the moved SQL tab keeps its editor and unsaved text, and the DOM order follows the screen (compareDocumentPosition)", async () => {
  setup(sqlLeft());
  await gridsReady(1);
  const view = await editor();
  typeIn(view, " -- unsaved");
  // Within the save debounce: the store still has the older text.
  expect(sqlOf("q1")).toBe("select 1");
  act(() => view.focus());
  expectScreenOrder();
  tabMenu(left(), "Query 1", strings.workspace.tabMenu.moveToOtherPane);
  expect(current().tabs.map((t) => [t.id, t.pane])).toEqual([
    ["t1", undefined],
    ["t2", 1],
    ["q1", 1],
  ]);
  expect(current().split).toMatchObject({ focused: 1, otherActiveTabId: "t1" });
  expect(current().activeTabId).toBe("q1");
  // The same editor (no remount), now in the right pane, with the text typed.
  expect(editors()).toEqual([view]);
  expect(view.dom.isConnected).toBe(true);
  expect(right()).toContainElement(view.dom);
  expect(view.state.doc.toString()).toBe("select 1 -- unsaved");
  await waitFor(() => expect(sqlOf("q1")).toBe("select 1 -- unsaved"));
  // Left pane before right pane in the DOM, though the two slots swapped panes.
  expectScreenOrder();
  expect(barTabs(left()).map((t) => t.textContent)).toEqual(["users"]);
  expect(barTabs(right()).map((t) => t.textContent)).toEqual(["orders", "Query 1"]);
  // The focus followed the tab into the focused pane's bar: never in the pane it left.
  expect(within(right()).getByRole("tab", { name: "Query 1" })).toHaveFocus();
  expect(current().split?.focused).toBe(1);
  // And back: right to left, the order still the screen's, the editor still the same.
  tabMenu(right(), "Query 1", strings.workspace.tabMenu.moveToOtherPane);
  expect(current().tabs.find((t) => t.id === "q1")?.pane).toBeUndefined();
  expect(current().split).toMatchObject({ focused: 0, otherActiveTabId: "t2" });
  expectScreenOrder();
  expect(editors()).toEqual([view]);
  expect(left()).toContainElement(view.dom);
  expect(view.state.doc.toString()).toBe("select 1 -- unsaved");
  expect(within(left()).getByRole("tab", { name: "Query 1" })).toHaveFocus();
});

/**
 * jsdom keeps the focus and the scroll offsets of a node that moves in the DOM; a browser
 * drops both (the node leaves the document for an instant). For the test, a connected node
 * that is inserted again loses them, as in WebKit.
 */
function movesDropFocusAndScroll() {
  const proto = Node.prototype;
  const { insertBefore, appendChild } = proto;
  const drop = (node: Node) => {
    if (!(node instanceof Element) || !node.isConnected) return;
    const active = document.activeElement;
    if (active instanceof HTMLElement && node.contains(active)) active.blur();
    for (const el of [node, ...node.querySelectorAll("*")]) {
      if (el.scrollTop !== 0) el.scrollTop = 0;
      if (el.scrollLeft !== 0) el.scrollLeft = 0;
    }
  };
  proto.insertBefore = function <T extends Node>(this: Node, node: T, ref: Node | null) {
    drop(node);
    return insertBefore.call(this, node, ref) as T;
  };
  proto.appendChild = function <T extends Node>(this: Node, node: T) {
    drop(node);
    return appendChild.call(this, node) as T;
  };
  onTestFinished(() => {
    proto.insertBefore = insertBefore;
    proto.appendChild = appendChild;
  });
}

test("Move to Other Pane: the DOM reorder gives the focus back to the element that had it, and keeps scroll offsets", async () => {
  setup(sqlLeft());
  await gridsReady(1);
  const view = await editor();
  movesDropFocusAndScroll();
  // A control of the tab that is not where the pane's focus goes by default (the editor).
  const run = within(left()).getByRole("button", { name: strings.query.runCurrent });
  act(() => run.focus());
  expect(current().split?.focused).toBe(0);
  const scroller = view.scrollDOM;
  scroller.scrollTop = 120;
  act(() => useWorkspaces.getState().moveTabToOtherPane("w1", "q1"));
  expectScreenOrder();
  expect(right()).toContainElement(run);
  expect(run).toHaveFocus();
  expect(current().split?.focused).toBe(1);
  expect(scroller.scrollTop).toBe(120);
  expect(editors()).toEqual([view]);
});

test("Move to Other Pane from the other pane's tab menu: a table tab keeps its pending changes and its grid (no reload, nothing asked)", async () => {
  // The right pane is focused, the caret in it; the menu is the left pane's.
  useWorkspaces.setState({ workspaces: [rightFocused()], activeWorkspaceId: "w1", closeRequest: null });
  render(
    <>
      <Live />
      <CloseConfirm />
    </>,
  );
  await gridsReady();
  act(() => {
    usePendingChanges.getState().addInsert("t1", users);
    usePendingChanges.getState().addInsert("t1", users);
    usePendingChanges.getState().addInsert("t2", orders);
  });
  act(() => panelOf(right()).focus());
  const grid = within(left()).getByTestId("grid");
  const pages = vi.mocked(ipc.tablePage).mock.calls.length;
  // The menu opens without a press (fireEvent): it takes the focus, so its pane is the focused one.
  fireEvent.contextMenu(within(left()).getByRole("tab", { name: "users" }));
  expect(current().split?.focused).toBe(0);
  focusInside(left());
  fireEvent.click(screen.getByRole("menuitem", { name: strings.workspace.tabMenu.moveToOtherPane }));
  expect(current().tabs.find((t) => t.id === "t1")).toMatchObject({ pane: 1 });
  expect(usePendingChanges.getState().count("t2")).toBe(1);
  expect(current().split).toMatchObject({ focused: 1, otherActiveTabId: "q1" });
  expectScreenOrder();
  expect(within(right()).getByTestId("grid")).toBe(grid);
  expect(vi.mocked(ipc.tablePage).mock.calls.length).toBe(pages);
  expect(usePendingChanges.getState().count("t1")).toBe(2);
  expect(useWorkspaces.getState().closeRequest).toBeNull();
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(ipc.changesApply).not.toHaveBeenCalled();
  focusInside(right());
});

test("a tab moved or left by Close split while its query or its commit runs keeps running: nothing is cancelled", async () => {
  setup(sqlLeft());
  await gridsReady(1);
  act(() => {
    useQueryRuns.getState().start("q1", ["select pg_sleep(60)"]);
    usePendingChanges.getState().addInsert("t2", orders);
    usePendingChanges.setState({ committing: { t2: true } });
  });
  const run = useQueryRuns.getState().runs.q1;
  tabMenu(left(), "Query 1", strings.workspace.tabMenu.moveToOtherPane);
  expect(current().tabs.find((t) => t.id === "q1")).toMatchObject({ pane: 1 });
  // orders (committing) is no longer the tab shown on the right: its commit goes on.
  fireEvent.click(splitButton(left()));
  expect(current().split ?? null).toBeNull();
  expect(current().tabs.map((t) => t.id)).toEqual(["t1", "t2", "q1"]);
  expect(useQueryRuns.getState().runs.q1).toBe(run);
  expect(run.running).toBe(true);
  expect(usePendingChanges.getState().committing).toEqual({ t2: true });
  expect(usePendingChanges.getState().count("t2")).toBe(1);
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(ipc.changesCancel).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
});

test("the tab menu's Split Right, without a split: the active SQL tab opens the right pane with its editor and text; the left pane comes first in the DOM", async () => {
  setup(single({ activeTabId: "q1", mru: ["q1", "t1", "t2"] }));
  const view = await editor();
  typeIn(view, " + 1");
  tabMenu(document.body, "Query 1", strings.workspace.tabMenu.splitRight);
  expect(current().split).toMatchObject({ direction: "right", focused: 1, otherActiveTabId: "t1" });
  await gridsReady(1);
  expectScreenOrder();
  expect(editors()).toEqual([view]);
  expect(right()).toContainElement(view.dom);
  expect(view.state.doc.toString()).toBe("select 1 + 1");
  expect(within(right()).getByRole("tab", { name: "Query 1" })).toHaveFocus();
  expect(announced()).toBe(strings.workspace.splitAnnounce.right);
});

test("the tab menu closing never gives the focus to the pane that is not the focused one (Escape, after the other pane took the focus)", async () => {
  const user = userEvent.setup();
  setup();
  await gridsReady();
  fireEvent.contextMenu(within(left()).getByRole("tab", { name: "users" }));
  expect(screen.getByRole("menuitem", { name: strings.workspace.tabMenu.moveToOtherPane })).toBeInTheDocument();
  // While the menu is open the store focuses the right pane (a table opened there, say).
  act(() => useWorkspaces.getState().focusPane("w1", 1));
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("menu")).toBeNull();
  expect(current().split?.focused).toBe(1);
  focusInside(right());
});

/** The workspace with the palette; `pick` opens it, lists the actions and clicks one without a press. */
function withPalette(w: Workspace) {
  useWorkspaces.setState({ workspaces: [w], activeWorkspaceId: "w1", closeRequest: null });
  render(
    <>
      <Live />
      <CommandPalette onOpenConnection={vi.fn()} onNewConnection={vi.fn()} onShowConnections={vi.fn()} onOpenSqliteFile={vi.fn()} onShowWorkspace={vi.fn()} />
    </>,
  );
  const user = userEvent.setup();
  return async (title: string) => {
    await user.keyboard("{Control>}p{/Control}");
    await user.type(await screen.findByRole("combobox"), `>${title}`);
    const option = await waitFor(() => {
      const o = screen.getAllByRole("option").find((x) => x.textContent?.startsWith(title));
      expect(o).toBeDefined();
      return o as HTMLElement;
    });
    fireEvent.click(option);
    await waitFor(() => expect(screen.queryByRole("combobox")).toBeNull());
    // The palette's give-back runs after a tick.
    await act(() => new Promise((r) => setTimeout(r, 10)));
  };
}
const P = strings.palette.action;

test("palette: Split Pane Down, Split Pane Right, Focus Other Pane and Close Split Pane; the focus ends in the focused pane each time", async () => {
  vi.mocked(ipc.catalogGet).mockResolvedValue({ schema: "public", tables: [] } as Catalog);
  const pick = await withPalette(single());
  await gridsReady(1);
  act(() => screen.getByRole("tab", { name: "users" }).focus());
  expect(announced()).toBe("");

  await pick(P.splitDown);
  const added = current().activeTabId as string;
  expect(current().split).toMatchObject({ direction: "down", focused: 1, otherActiveTabId: "t1" });
  const top = screen.getByRole("group", { name: strings.workspace.paneNames.down[0] });
  const bottom = screen.getByRole("group", { name: strings.workspace.paneNames.down[1] });
  expect(follows(top, bottom)).toBe(true);
  expect(screen.getByRole("separator")).toHaveAttribute("aria-orientation", "horizontal");
  // The direction chosen is said (a screen reader hears it), and the button shows it.
  expect(announced()).toBe(strings.workspace.splitAnnounce.down);
  expect(splitButton(top).querySelector("svg")).toHaveAttribute("data-split-icon", "down");
  const view = await editor();
  await waitFor(() => expect(view.hasFocus).toBe(true));
  focusInside(bottom);

  // With a split, the direction entry only turns it: no tab added, the same editor.
  await pick(P.splitRight);
  expect(current().split).toMatchObject({ direction: "right", focused: 1 });
  expect(current().tabs).toHaveLength(4);
  expect(announced()).toBe(strings.workspace.splitAnnounce.right);
  expectScreenOrder();
  expect(editors()).toEqual([view]);
  focusInside(right());

  await pick(P.focusOtherPane);
  expect(current().split?.focused).toBe(0);
  expect(current().activeTabId).toBe("t1");
  focusInside(left());

  await pick(P.closeSplit);
  expect(current().split ?? null).toBeNull();
  expect(current().tabs.map((t) => t.id)).toEqual(["t1", "q1", "t2", added]);
  expect(current().activeTabId).toBe("t1");
  expect(announced()).toBe(strings.workspace.splitAnnounce.closed);
  expect(document.activeElement).not.toBe(document.body);
  expect(document.querySelector("[data-pane]")).toContainElement(document.activeElement as HTMLElement);
});

test("palette: Move Tab to Other Pane moves the focused pane's tab with its editor; the focus follows it and the DOM order is the screen's", async () => {
  vi.mocked(ipc.catalogGet).mockResolvedValue({ schema: "public", tables: [] } as Catalog);
  const pick = await withPalette(sqlLeft());
  await gridsReady(1);
  const view = await editor();
  typeIn(view, " -- kept");
  act(() => view.focus());
  await pick(P.moveTabToOtherPane);
  expect(current().tabs.find((t) => t.id === "q1")).toMatchObject({ pane: 1 });
  expect(current().split).toMatchObject({ focused: 1, otherActiveTabId: "t1" });
  expectScreenOrder();
  expect(editors()).toEqual([view]);
  expect(right()).toContainElement(view.dom);
  expect(view.state.doc.toString()).toBe("select 1 -- kept");
  // The opener (the editor) is in the focused pane now: it takes the focus back.
  expect(view.hasFocus).toBe(true);
  focusInside(right());
});

test("a workspace that is not connected: the split button and the tab menu change the layout only, one Reconnect, no connect asked", async () => {
  useConnections.setState({ items: [{ id: "c1", name: "PG" } as ConnectionConfig] });
  setup(single({ status: "disconnected" }));
  const tabsBefore = current().tabs.length;
  fireEvent.click(screen.getByRole("button", { name: strings.workspace.split }));
  expect(current().split).toMatchObject({ direction: "right", focused: 1 });
  // An empty second pane, not a dead SQL tab (#371).
  expect(current().tabs).toHaveLength(tabsBefore);
  expect(paneGroups()).toEqual([left(), right()]);
  expect(screen.getAllByRole("button", { name: strings.session.reconnect })).toHaveLength(1);
  expect(left()).toContainElement(screen.getByRole("button", { name: strings.session.reconnect }));
  tabMenu(left(), "users", strings.workspace.tabMenu.moveToOtherPane);
  expect(current().tabs.find((t) => t.id === "t1")).toMatchObject({ pane: 1 });
  fireEvent.click(splitButton(right()));
  expect(current().split ?? null).toBeNull();
  expect(current().tabs).toHaveLength(tabsBefore);
  // Layout only: no connect was asked, nothing reached the backend with the placeholder id.
  expect(useWorkspaces.getState().connectRequest).toBeNull();
  expect(current().status).toBe("disconnected");
  for (const call of [ipc.tablePage, ipc.tableInfo, ipc.sqlSessionOpen, ipc.catalogGet, ipc.changesApply]) {
    expect(call).not.toHaveBeenCalled();
  }
  // While it connects (or reconnects in place), the same: the layout changes, the content waits.
  act(() => useWorkspaces.setState({ workspaces: [{ ...current(), status: "connecting" }] }));
  fireEvent.click(screen.getByRole("button", { name: strings.workspace.split }));
  expect(current().split).toMatchObject({ direction: "right" });
  expect(screen.getAllByText(strings.session.connecting)).toHaveLength(1);
  expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
});

test("a split restored on first paint is not announced; only a change of layout is", async () => {
  setup();
  await gridsReady();
  expect(announced()).toBe("");
  act(() => useWorkspaces.getState().splitPane("w1", "down"));
  expect(announced()).toBe(strings.workspace.splitAnnounce.down);
  const region = document.querySelector("[data-split-announce]") as HTMLElement;
  expect(region).toHaveAttribute("aria-live", "polite");
  expect(region).toHaveClass("sr-only");
});

test("reconnect_recovers_both_panes (#123): one Reconnect, both panes load their tabs again, the split kept", async () => {
  setup();
  await gridsReady();
  const loads = vi.mocked(ipc.tablePage).mock.calls.length;
  let done!: (v: WorkspaceInfo) => void;
  vi.mocked(ipc.workspaceReconnect).mockReturnValue(new Promise((r) => (done = r)));
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  let reconnecting!: Promise<void>;
  act(() => {
    reconnecting = useWorkspaces.getState().reconnectWorkspace("w1");
  });
  // One "Connecting…" for the workspace; neither pane shows a stale grid meanwhile.
  expect(screen.getAllByText(strings.session.connecting)).toHaveLength(1);
  expect(screen.queryAllByTestId("grid")).toHaveLength(0);
  const info: WorkspaceInfo = {
    workspaceId: "w1",
    security: { tls: "unknown" as const, sshTunnel: false },
    connectionId: "c1",
    dialect: "postgres",
    serverVersion: "16",
    database: null,
    target: "server-1",
    capabilities: sqlCapabilities("postgres"),
  };
  await act(async () => {
    done(info);
    await reconnecting;
  });
  await gridsReady();
  expect(vi.mocked(ipc.tablePage).mock.calls.length).toBeGreaterThanOrEqual(loads + 2);
  expect(paneGroups()).toEqual([left(), right()]);
  expect(within(left()).getByRole("tabpanel", { name: "users" })).toBeInTheDocument();
  expect(within(right()).getByRole("tabpanel", { name: "orders" })).toBeInTheDocument();
  expect(current().split).toEqual(ws().split);
  expect(current().tabs.find((t) => t.id === "t2")?.pane).toBe(1);
});
