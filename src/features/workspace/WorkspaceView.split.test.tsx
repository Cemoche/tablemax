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
import type { Catalog, ConnectionConfig } from "../../lib/types";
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
  DataGrid: (p: DataGridProps) => <div data-testid="grid" data-ready={p.editing ? "yes" : "no"} />,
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
  expect(ipc.changesApply).toHaveBeenCalledWith("w1", users, [{ kind: "insert", values: [] }], false);
  expect(usePendingChanges.getState().count("t2")).toBe(1);

  await user.keyboard("[F6]");
  await user.keyboard("{Control>}s{/Control}");
  await waitFor(() => expect(usePendingChanges.getState().count("t2")).toBe(0));
  expect(ipc.changesApply).toHaveBeenCalledTimes(2);
  expect(ipc.changesApply).toHaveBeenLastCalledWith("w1", orders, [{ kind: "insert", values: [] }], false);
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
  expect(ipc.changesApply).toHaveBeenCalledWith("w1", users, expect.anything(), false);
  expect(usePendingChanges.getState().count("t2")).toBe(1);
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
