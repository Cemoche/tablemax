import { EditorView } from "@codemirror/view";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { CellValue, ResultSet } from "../../lib/types";
import { useCatalog } from "../../stores/catalog";
import { useChrome } from "../../stores/chrome";
import { usePendingChanges } from "../../stores/pendingChanges";
import { useQueryRuns } from "../../stores/queryRuns";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { type Tab, type Workspace, useWorkspaces } from "../../stores/workspaces";
import { tableInfo } from "../../test/tableInfo";
import type { DataGridProps } from "../grid/DataGrid";
import { tabPanelDomId } from "./tabDom";
import { WorkspaceView } from "./WorkspaceView";

// Split view (#266): the real table tabs and SQL tabs (CodeMirror) in two panes, the canvas
// grid stubbed. Two tabs are mounted at once, so every tab shortcut must act once.
vi.mock("../../lib/ipc");
vi.mock("../grid/DataGrid", () => ({
  DataGrid: (p: DataGridProps) => <div data-testid="grid" data-ready={p.editing ? "yes" : "no"} />,
}));
vi.mock("../sidebar/Sidebar", () => ({ Sidebar: () => null, useSidebarShortcuts: () => {} }));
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
});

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
  setup();
  await gridsReady();
  fireEvent.pointerDown(panelOf(right()));
  expect(current().split?.focused).toBe(1);
  expect(current().activeTabId).toBe("t2");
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
  const filled = (el: HTMLElement) => {
    expect(el).toHaveClass("bg-tab-sel");
    expect(el).not.toHaveClass("border");
  };
  const outlined = (el: HTMLElement) => {
    expect(el).toHaveClass("border");
    expect(el).not.toHaveClass("bg-tab-sel");
  };
  filled(capsule(left(), "users"));
  outlined(capsule(right(), "orders"));
  // An inactive capsule is neither.
  expect(capsule(left(), "Query 1")).not.toHaveClass("border");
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
  expect(top.style.minHeight).toBe("160px");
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
  expect(left().style.minWidth).toBe("280px");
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
