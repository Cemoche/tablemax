import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, onTestFinished, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import type { Capabilities, ObjectRef } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { useFlags } from "../../stores/flags";
import { useGridViews } from "../../stores/gridViews";
import { usePendingChanges } from "../../stores/pendingChanges";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import {
  type SplitLayout,
  type Tab,
  type Workspace,
  documentCapabilities,
  keyValueCapabilities,
  useWorkspaces,
} from "../../stores/workspaces";
import { expectSoftDisabled } from "../../test/softDisabled";
import { TooltipLayer } from "../chrome/TooltipLayer";
import { CloseConfirm } from "./CloseConfirm";
import { FILTER_HINT_MAX, TabBar } from "./TabBar";

/** Elements whose tooltip (#109) is `label`. */
const byTooltip = (label: string) =>
  [...document.querySelectorAll<HTMLElement>("[data-tooltip]")].filter((e) => e.dataset.tooltip === label);

vi.mock("../../lib/ipc");

const users: ObjectRef = { schema: "public", name: "users" };
const LONG = "a_really_long_table_name_that_never_fits_in_a_capsule_of_the_tab_bar";

const base: Workspace = {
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
  tabs: [],
  activeTabId: null,
  mru: [],
};

const q = (id: string, title: string): Tab => ({ id, kind: "query", title, sql: "", sqlSessionId: null });

/** The bar of the first pane and, for a split workspace, the second pane's under it (#267). */
function setup(tabs: Tab[], activeTabId: string | null = tabs[0]?.id ?? null, split: SplitLayout | null = null) {
  useWorkspaces.setState({
    workspaces: [{ ...base, tabs, activeTabId, mru: tabs.map((t) => t.id), split }],
    activeWorkspaceId: "w1",
    closeRequest: null,
  });
  const Live = () => {
    const w = useWorkspaces((s) => s.workspaces[0]);
    if (!w) return null;
    return (
      <>
        <div data-testid="bar-0">
          <TabBar workspace={w} />
        </div>
        {w.split && (
          <div data-testid="bar-1">
            <TabBar workspace={w} pane={1} />
          </div>
        )}
      </>
    );
  };
  return render(
    <>
      <Live />
      <CloseConfirm />
    </>,
  );
}

const ws = () => useWorkspaces.getState().workspaces[0];
const tab = (name: string) => screen.getByRole("tab", { name });
/** A capsule's close button (mouse only, hidden from assistive tech). */
const closeButtonOf = (tabName: string) =>
  screen
    .getByRole("tab", { name: tabName })
    .closest("[data-tab-id]")
    ?.querySelector<HTMLButtonElement>('button[aria-hidden="true"]') as HTMLButtonElement;


beforeEach(() => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useSettings.setState({ settings: DEFAULT_SETTINGS });
  useGridViews.setState({ views: {}, trails: {}, ahead: {} });
  useChrome.setState({ tableViews: {} });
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
  Element.prototype.scrollIntoView = vi.fn();
});
afterEach(() => {
  vi.restoreAllMocks();
});

test("capsules_share_width_and_scroll: capsules grow equally from 120 px, then the bar scrolls", () => {
  setup([q("a", "Query 1"), q("b", "Query 2")]);
  const list = screen.getByRole("tablist", { name: strings.workspace.tabsLabel });
  expect(list).toHaveClass("overflow-x-auto");
  for (const name of ["Query 1", "Query 2"]) {
    const capsule = tab(name).closest("[data-tab-id]") as HTMLElement;
    expect(capsule.style.flexGrow).toBe("1");
    expect(capsule.style.flexBasis).toBe("0px");
    expect(capsule.style.minWidth).toBe("120px");
    expect(capsule).toHaveClass("rounded-full");
  }
  // The active capsule uses --tab-sel, the others --tab.
  expect(tab("Query 1").closest("[data-tab-id]")).toHaveClass("bg-tab-sel");
  expect(tab("Query 2").closest("[data-tab-id]")).toHaveClass("bg-tab");
});

test("the active tab scrolls into view when it changes", () => {
  setup([q("a", "Query 1"), q("b", "Query 2")]);
  const spy = vi.mocked(Element.prototype.scrollIntoView);
  spy.mockClear();
  act(() => useWorkspaces.getState().activateTab("w1", "b"));
  expect(spy).toHaveBeenCalled();
  expect(spy.mock.contexts[spy.mock.contexts.length - 1]).toBe(tab("Query 2").closest("[data-tab-id]"));
});

test("a vertical wheel over the bar scrolls it sideways", () => {
  setup([q("a", "Query 1")]);
  const list = screen.getByRole("tablist");
  act(() => {
    list.dispatchEvent(new WheelEvent("wheel", { deltaY: 80, bubbles: true, cancelable: true }));
  });
  expect(list.scrollLeft).toBe(80);
});

test("preview_tab_italic: only a preview table tab is in italic", () => {
  setup([
    { id: "p", kind: "table", object: users, title: "users", preview: true },
    q("a", "Query 1"),
  ]);
  expect(within(tab("users")).getByText("users")).toHaveClass("italic");
  expect(within(tab("Query 1")).getByText("Query 1")).not.toHaveClass("italic");
});

test("long_names_truncate: a long name is cut with an ellipsis and shown whole in the tooltip", () => {
  setup([{ id: "t", kind: "table", object: { schema: "public", name: LONG }, title: LONG, preview: false }]);
  const t = tab(LONG);
  expect(t).toHaveAttribute("data-tooltip", LONG);
  expect(t).toHaveAttribute("data-tooltip-overflow");
  expect(within(t).getByText(LONG)).toHaveClass("truncate");
  expect(t.closest("[data-tab-id]")).toHaveClass("min-w-0");
});

test("tabs follow the tablist pattern: one Tab stop, arrows move, Enter activates", async () => {
  setup([q("a", "Query 1"), q("b", "Query 2"), q("c", "Query 3")]);
  expect(tab("Query 1")).toHaveAttribute("aria-selected", "true");
  expect(tab("Query 1")).toHaveAttribute("tabindex", "0");
  expect(tab("Query 2")).toHaveAttribute("tabindex", "-1");
  // The close buttons are not Tab stops (Delete closes the focused tab).
  const closeQ2 = closeButtonOf("Query 2");
  expect(closeQ2).toHaveAttribute("tabindex", "-1");
  tab("Query 1").focus();
  await userEvent.keyboard("{ArrowRight}");
  expect(tab("Query 2")).toHaveFocus();
  await userEvent.keyboard("{End}");
  expect(tab("Query 3")).toHaveFocus();
  await userEvent.keyboard("{ArrowRight}");
  expect(tab("Query 1")).toHaveFocus();
  await userEvent.keyboard("{ArrowLeft}{Enter}");
  expect(ws().activeTabId).toBe("c");
  await userEvent.keyboard("{Delete}");
  expect(ws().tabs.map((t) => t.id)).toEqual(["a", "b"]);
  expect(tab(ws().activeTabId === "a" ? "Query 1" : "Query 2")).toHaveFocus();
});

test("rename_in_place: the menu's Rename edits the name in the capsule; Enter keeps it", async () => {
  setup([q("a", "Query 1"), q("b", "Query 2")]);
  await userEvent.pointer({ keys: "[MouseRight]", target: tab("Query 2") });
  await userEvent.click(screen.getByRole("menuitem", { name: strings.workspace.tabMenu.rename }));
  const input = screen.getByRole("textbox", { name: strings.workspace.tabMenu.renameLabel });
  expect(input).toHaveFocus();
  expect(input).toHaveValue("Query 2");
  await userEvent.clear(input);
  await userEvent.type(input, "Monthly report{Enter}");
  expect(ws().tabs[1].title).toBe("Monthly report");
  expect(tab("Monthly report")).toHaveFocus();
});

test("rename: Escape cancels and an empty name is refused", async () => {
  setup([q("a", "Query 1")]);
  tab("Query 1").focus();
  await userEvent.keyboard("{F2}");
  let input = screen.getByRole("textbox", { name: strings.workspace.tabMenu.renameLabel });
  await userEvent.type(input, "zzz{Escape}");
  expect(ws().tabs[0].title).toBe("Query 1");
  expect(tab("Query 1")).toHaveFocus();

  await userEvent.keyboard("{F2}");
  input = screen.getByRole("textbox", { name: strings.workspace.tabMenu.renameLabel });
  await userEvent.clear(input);
  await userEvent.keyboard("{Enter}");
  // Still editing, marked invalid, nothing renamed.
  expect(input).toBeInTheDocument();
  expect(input).toHaveAttribute("aria-invalid", "true");
  expect(input).toHaveAccessibleDescription(strings.workspace.tabMenu.renameEmpty);
  expect(ws().tabs[0].title).toBe("Query 1");
  // Leaving the field with an empty name cancels.
  await userEvent.tab();
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(ws().tabs[0].title).toBe("Query 1");
});

test("close_others: the tab menu closes the other tabs", async () => {
  setup([q("a", "Query 1"), q("b", "Query 2"), q("c", "Query 3")]);
  await userEvent.pointer({ keys: "[MouseRight]", target: tab("Query 2") });
  const menu = screen.getByRole("menu", { name: strings.workspace.tabMenu.label });
  expect(within(menu).getAllByRole("menuitem").map((m) => m.textContent)).toEqual([
    strings.workspace.tabMenu.newTab,
    strings.workspace.tabMenu.close,
    strings.workspace.tabMenu.closeOthers,
    strings.workspace.tabMenu.splitRight,
    strings.workspace.tabMenu.rename,
  ]);
  await userEvent.click(within(menu).getByRole("menuitem", { name: strings.workspace.tabMenu.closeOthers }));
  expect(ws().tabs.map((t) => t.id)).toEqual(["b"]);
  expect(ws().activeTabId).toBe("b");
});

test("the tab menu opens from the keyboard and gives the focus back on Escape", async () => {
  setup([q("a", "Query 1"), q("b", "Query 2")]);
  tab("Query 1").focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  expect(screen.getByRole("menuitem", { name: strings.workspace.tabMenu.newTab })).toHaveFocus();
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("menu")).toBeNull();
  expect(tab("Query 1")).toHaveFocus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  await userEvent.click(screen.getByRole("menuitem", { name: strings.workspace.tabMenu.newTab }));
  expect(ws().tabs).toHaveLength(3);
});

test("the menu's New tab on a disconnected workspace opens no tab and offers to connect (#371)", async () => {
  setup([q("a", "Query 1")]);
  useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, status: "disconnected" as const })) }));
  tab("Query 1").focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  await userEvent.click(screen.getByRole("menuitem", { name: strings.workspace.tabMenu.newTab }));
  expect(ws().tabs).toHaveLength(1);
  expect(useWorkspaces.getState().queryTabAsk).toEqual({ wsId: "w1", request: {} });
  expect(useWorkspaces.getState().connectRequest).toBeNull();
  useWorkspaces.setState({ queryTabAsk: null });
});

test("closing a tab with pending changes from the menu still asks first", async () => {
  setup([{ id: "t", kind: "table", object: users, title: "users", preview: false }, q("a", "Query 1")]);
  usePendingChanges.getState().addInsert("t", users);
  await userEvent.pointer({ keys: "[MouseRight]", target: tab("users") });
  await userEvent.click(screen.getByRole("menuitem", { name: strings.workspace.tabMenu.close }));
  expect(ws().tabs).toHaveLength(2);
  expect(useWorkspaces.getState().closeRequest).toMatchObject({ tabId: "t", count: 1 });
});

test("back_forward_navigation: the arrows walk the history and are off at its ends", async () => {
  setup([q("a", "Query 1"), q("b", "Query 2")]);
  const back = screen.getByRole("button", { name: strings.workspace.back });
  const forward = screen.getByRole("button", { name: strings.workspace.forward });
  expect(back).toHaveAttribute("aria-disabled", "true");
  expect(forward).toHaveAttribute("aria-disabled", "true");
  expect(back).toHaveAttribute("data-tooltip", strings.workspace.back);
  expect(back).toHaveAttribute("data-tooltip-key", "Alt+←");
  await userEvent.click(tab("Query 2"));
  expect(back).not.toHaveAttribute("aria-disabled");
  await userEvent.click(back);
  expect(ws().activeTabId).toBe("a");
  expect(forward).not.toHaveAttribute("aria-disabled");
  await userEvent.click(forward);
  expect(ws().activeTabId).toBe("b");
});

test("back_forward_soft_disabled: off at the ends, they keep their tooltip and do nothing (#110)", async () => {
  const user = userEvent.setup();
  render(<TooltipLayer />);
  setup([q("a", "Query 1"), q("b", "Query 2")]);
  // The store's navigate is what goBack / goForward call (no trail here): a spy, so the
  // check fails if a press reaches them (navigate itself would refuse at the ends).
  const real = useWorkspaces.getState().navigate;
  onTestFinished(() => useWorkspaces.setState({ navigate: real }));
  const navigate = vi.fn(() => false);
  useWorkspaces.setState({ navigate });
  const back = screen.getByRole("button", { name: strings.workspace.back });
  const forward = screen.getByRole("button", { name: strings.workspace.forward });
  const moved = () => navigate.mock.calls.length > 0 || ws().activeTabId !== "a";
  await expectSoftDisabled(user, back, strings.workspace.back, moved);
  await expectSoftDisabled(user, forward, strings.workspace.forward, moved);
});

test("back first goes back along the foreign key trail of the active table tab", async () => {
  const orders: ObjectRef = { schema: "public", name: "orders" };
  setup([{ id: "t", kind: "table", object: users, title: "users", preview: false }]);
  act(() => useGridViews.setState({ trails: { t: [{ object: orders, view: { page: 0, sort: null, filters: [] } }] } }));
  const back = screen.getByRole("button", { name: strings.workspace.back });
  expect(back).not.toHaveAttribute("aria-disabled");
  await userEvent.click(back);
  expect(ws().tabs[0]).toMatchObject({ object: orders, title: "orders" });
  expect(back).toHaveAttribute("aria-disabled", "true");
  // Forward redoes the foreign key step (#154).
  const forward = screen.getByRole("button", { name: strings.workspace.forward });
  expect(forward).not.toHaveAttribute("aria-disabled");
  await userEvent.click(forward);
  expect(ws().tabs[0]).toMatchObject({ object: users, title: "users" });
  expect(forward).toHaveAttribute("aria-disabled", "true");
  expect(back).not.toHaveAttribute("aria-disabled");
});

// ---- Split view entries (#267): the split button and the tab menu. ----

const splitButtons = () => screen.getAllByRole("button", { name: strings.workspace.split });
const bar = (pane: 0 | 1) => within(screen.getByTestId(`bar-${pane}`));
const menuLabels = () =>
  within(screen.getByRole("menu", { name: strings.workspace.tabMenu.label }))
    .getAllByRole("menuitem")
    .map((m) => m.textContent);
/** Two tabs on the left (a active), one on the right; the left pane focused. */
const twoPanes = (): [Tab[], string, SplitLayout] => [
  [q("a", "Query 1"), q("b", "Query 2"), { ...q("c", "Query 3"), pane: 1 }],
  "a",
  { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "c" },
];

test("split_button_toggles_and_shows_shortcut: a toggle button, its tooltip the next press and the effective shortcut", async () => {
  setup([q("a", "Query 1")]);
  const [split] = splitButtons();
  // On, and a toggle: the name stays, aria-pressed tells the state.
  expect(split).not.toHaveAttribute("aria-disabled");
  expect(split).toBeEnabled();
  expect(split).toHaveAttribute("aria-pressed", "false");
  expect(split).toHaveAttribute("data-tooltip", strings.workspace.splitRight);
  expect(split).toHaveAttribute("data-tooltip-key", "Ctrl+Shift+D");
  expect(strings.workspace.splitRight).toBe("Split Pane Right");
  expect(strings.workspace.closeSplit).toBe("Close Split Pane");

  await userEvent.click(split);
  // A second pane on the right, focused, with a new SQL tab (the store's toggleSplit).
  expect(ws().split).toMatchObject({ direction: "right", focused: 1, otherActiveTabId: "a" });
  expect(ws().tabs).toHaveLength(2);
  expect(ws().tabs[1]).toMatchObject({ kind: "query", pane: 1 });
  // Each pane's bar has the button, pressed, saying what the next press does.
  expect(splitButtons()).toHaveLength(2);
  for (const b of splitButtons()) {
    expect(b).toHaveAttribute("aria-pressed", "true");
    expect(b).toHaveAttribute("data-tooltip", strings.workspace.closeSplit);
    expect(b).toHaveAttribute("data-tooltip-key", "Ctrl+Shift+D");
    expect(b).toHaveAccessibleName(strings.workspace.split);
  }

  await userEvent.click(splitButtons()[0]);
  // One pane again, no tab closed.
  expect(ws().split ?? null).toBeNull();
  expect(ws().tabs).toHaveLength(2);
  expect(splitButtons()).toHaveLength(1);
  expect(splitButtons()[0]).toHaveAttribute("aria-pressed", "false");

  // The tooltip follows the keymap.
  act(() => useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "pane.split": "Mod+Shift+Y" } } }));
  expect(splitButtons()[0]).toHaveAttribute("data-tooltip-key", "Ctrl+Shift+Y");
});

test("the pressed split button differs by a shape and its icon, not only by a colour; the icon follows the direction", () => {
  setup(...twoPanes());
  const [split] = splitButtons();
  // An outline around the pressed button, with its fill. A border kept when off (transparent:
  // the icon does not move), and no ring: its box-shadow would replace the focus ring's band.
  expect(split).toHaveClass("border", "border-transparent", "aria-pressed:border-text-2", "aria-pressed:bg-tab-sel");
  expect(split.className).not.toMatch(/\bring-/);
  expect(split.querySelector("svg")).toHaveAttribute("data-split-icon", "right");
  act(() => useWorkspaces.getState().splitPane("w1", "down"));
  expect(splitButtons()[0].querySelector("svg")).toHaveAttribute("data-split-icon", "down");
  expect(splitButtons()[0]).toHaveAttribute("aria-pressed", "true");
});

test("split_button_has_focus_ring: the shared two-tone ring, and it is a Tab stop", async () => {
  setup([q("a", "Query 1")]);
  const [split] = splitButtons();
  expect(split).toHaveClass("outline-none", "focus-visible:focus-ring");
  expect(split.className).not.toMatch(/focus(-visible)?:(ring|outline|border)-/);
  expect(split.tabIndex).toBe(0);
  // Enter and Space press it (a native button).
  split.focus();
  await userEvent.keyboard("{Enter}");
  expect(ws().split).toMatchObject({ direction: "right" });
});

test("the split button of a pane acts from its own pane: a click that moved no focus still focuses it first", () => {
  // The right pane is focused; the left bar's button is clicked without a press (fireEvent
  // moves no focus, as a button pressed in WebKit on macOS).
  const [tabs] = twoPanes();
  setup(tabs, "c", { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: "a" });
  fireEvent.click(bar(0).getByRole("button", { name: strings.workspace.split }));
  // Closing the split keeps the active tab of the pane the button is in.
  expect(ws().split ?? null).toBeNull();
  expect(ws().activeTabId).toBe("a");
  expect(ws().tabs.map((t) => t.id)).toEqual(["a", "b", "c"]);
});

test("tab_menu_split_right_moves_the_tab: without a split, the tab opens a pane on the right, alone and focused", async () => {
  setup([q("a", "Query 1"), q("b", "Query 2")]);
  await userEvent.pointer({ keys: "[MouseRight]", target: tab("Query 2") });
  expect(menuLabels()).toEqual([
    strings.workspace.tabMenu.newTab,
    strings.workspace.tabMenu.close,
    strings.workspace.tabMenu.closeOthers,
    strings.workspace.tabMenu.splitRight,
    strings.workspace.tabMenu.rename,
  ]);
  expect(strings.workspace.tabMenu.splitRight).toBe("Split Right");
  await userEvent.click(screen.getByRole("menuitem", { name: strings.workspace.tabMenu.splitRight }));
  expect(ws().split).toMatchObject({ direction: "right", focused: 1, otherActiveTabId: "a" });
  expect(ws().tabs.map((t) => [t.id, t.pane])).toEqual([
    ["a", undefined],
    ["b", 1],
  ]);
  expect(ws().activeTabId).toBe("b");
  // The focus follows the tab into its new bar.
  expect(bar(1).getByRole("tab", { name: "Query 2" })).toHaveFocus();
});

test("the tab menu's Move to Other Pane moves the tab to the other pane, from the keyboard too", async () => {
  setup(...twoPanes());
  bar(0).getByRole("tab", { name: "Query 2" }).focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  expect(menuLabels()).toEqual([
    strings.workspace.tabMenu.newTab,
    strings.workspace.tabMenu.close,
    strings.workspace.tabMenu.closeOthers,
    strings.workspace.tabMenu.moveToOtherPane,
    strings.workspace.tabMenu.rename,
  ]);
  expect(strings.workspace.tabMenu.moveToOtherPane).toBe("Move to Other Pane");
  // The shared menu keys reach it: End is Rename…, one up is the entry.
  await userEvent.keyboard("{End}{ArrowUp}");
  expect(screen.getByRole("menuitem", { name: strings.workspace.tabMenu.moveToOtherPane })).toHaveFocus();
  await userEvent.keyboard("{Enter}");
  expect(screen.queryByRole("menu")).toBeNull();
  expect(ws().tabs.map((t) => [t.id, t.pane])).toEqual([
    ["a", undefined],
    ["c", 1],
    ["b", 1],
  ]);
  expect(ws().split).toMatchObject({ focused: 1, otherActiveTabId: "a" });
  expect(ws().activeTabId).toBe("b");
  expect(bar(1).getByRole("tab", { name: "Query 2" })).toHaveFocus();
});

test("tab_menu_move_to_other_pane_hidden_for_only_tab: neither entry for the only tab of its pane", async () => {
  // The only tab of an unsplit workspace: no Split Right.
  const { unmount } = setup([q("a", "Query 1")]);
  await userEvent.pointer({ keys: "[MouseRight]", target: tab("Query 1") });
  expect(menuLabels()).toEqual([
    strings.workspace.tabMenu.newTab,
    strings.workspace.tabMenu.close,
    strings.workspace.tabMenu.rename,
  ]);
  unmount();
  // The only tab of the right pane: no Move to Other Pane (the store would refuse it).
  setup(...twoPanes());
  await userEvent.pointer({ keys: "[MouseRight]", target: bar(1).getByRole("tab", { name: "Query 3" }) });
  expect(menuLabels()).toEqual([
    strings.workspace.tabMenu.newTab,
    strings.workspace.tabMenu.close,
    strings.workspace.tabMenu.rename,
  ]);
  await userEvent.keyboard("{Escape}");
  // A tab of the left pane, which has two, has it.
  await userEvent.pointer({ keys: "[MouseRight]", target: bar(0).getByRole("tab", { name: "Query 1" }) });
  expect(menuLabels()).toContain(strings.workspace.tabMenu.moveToOtherPane);
});

test("a tab moved while it commits or holds pending changes keeps them: no question, nothing dropped", async () => {
  const table: Tab = { id: "t", kind: "table", object: users, title: "users", preview: false };
  setup([table, q("a", "Query 1")]);
  act(() => {
    usePendingChanges.getState().addInsert("t", users);
    usePendingChanges.setState({ committing: { t: true } });
  });
  await userEvent.pointer({ keys: "[MouseRight]", target: tab("users") });
  // A running commit hides Close (the tab cannot close), not the move.
  expect(menuLabels()).toEqual([
    strings.workspace.tabMenu.newTab,
    strings.workspace.tabMenu.closeOthers,
    strings.workspace.tabMenu.splitRight,
    strings.workspace.tabMenu.rename,
  ]);
  await userEvent.click(screen.getByRole("menuitem", { name: strings.workspace.tabMenu.splitRight }));
  expect(ws().tabs.find((t) => t.id === "t")).toMatchObject({ pane: 1 });
  expect(usePendingChanges.getState().count("t")).toBe(1);
  expect(usePendingChanges.getState().committing).toEqual({ t: true });
  expect(useWorkspaces.getState().closeRequest).toBeNull();
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("middle click closes a tab and a double click pins a preview tab", async () => {
  setup([{ id: "p", kind: "table", object: users, title: "users", preview: true }, q("a", "Query 1")]);
  await userEvent.dblClick(tab("users"));
  expect(ws().tabs[0]).toMatchObject({ preview: false });
  await userEvent.pointer({ keys: "[MouseMiddle]", target: tab("Query 1") });
  expect(ws().tabs.map((t) => t.id)).toEqual(["p"]);
});

// ---- Fix round 1 ----

const users2: ObjectRef = { schema: "public", name: "orders" };
const pendingTabs = () => [
  { id: "t", kind: "table" as const, object: users, title: "users", preview: false },
  { id: "o", kind: "table" as const, object: users2, title: "orders", preview: false },
  q("a", "Query 1"),
];
const cancel = () => screen.getByRole("button", { name: strings.grid.discardCancel });

test("Close from the menu with pending changes leaves the focus on the dialog's Cancel", async () => {
  setup(pendingTabs());
  usePendingChanges.getState().addInsert("t", users);
  await userEvent.pointer({ keys: "[MouseRight]", target: tab("users") });
  await userEvent.click(screen.getByRole("menuitem", { name: strings.workspace.tabMenu.close }));
  await act(async () => {});
  expect(cancel()).toHaveFocus();
});

test("Close others from the menu with pending changes leaves the focus on the dialog's Cancel", async () => {
  setup(pendingTabs());
  usePendingChanges.getState().addInsert("t", users);
  await userEvent.pointer({ keys: "[MouseRight]", target: tab("Query 1") });
  await userEvent.click(screen.getByRole("menuitem", { name: strings.workspace.tabMenu.closeOthers }));
  await act(async () => {});
  expect(cancel()).toHaveFocus();
});

test("Delete with pending changes then Cancel: a later update never pulls the focus to the tabs", async () => {
  setup(pendingTabs());
  usePendingChanges.getState().addInsert("t", users);
  tab("users").focus();
  await userEvent.keyboard("{Delete}");
  await userEvent.click(cancel());
  expect(ws().tabs).toHaveLength(3);
  const field = document.createElement("input");
  document.body.appendChild(field);
  field.focus();
  act(() => {
    useWorkspaces.getState().renameTab("w1", "a", "Other name");
  });
  await act(async () => {});
  expect(field).toHaveFocus();
  field.remove();
});

test("a real close from the menu moves the focus to the new active tab", async () => {
  setup([q("a", "Query 1"), q("b", "Query 2")], "b");
  await userEvent.pointer({ keys: "[MouseRight]", target: tab("Query 2") });
  await userEvent.click(screen.getByRole("menuitem", { name: strings.workspace.tabMenu.close }));
  expect(ws().tabs.map((t) => t.id)).toEqual(["a"]);
  expect(tab("Query 1")).toHaveFocus();
});

test("close buttons are hidden from assistive tech; the tabs announce their keys", () => {
  setup([q("a", "Query 1"), q("b", "Query 2")]);
  const list = screen.getByRole("tablist");
  // Only tabs are exposed inside the tablist (aria-required-children).
  expect(within(list).queryAllByRole("button")).toHaveLength(0);
  expect(within(list).getAllByRole("tab")).toHaveLength(2);
  for (const b of within(list).getAllByRole("button", { hidden: true })) {
    expect(b).toHaveAttribute("aria-hidden", "true");
  }
  expect(tab("Query 1")).toHaveAttribute("aria-keyshortcuts", "Delete F2 Shift+F10");
});

test("the close button of the active capsule has a hover colour that differs from the capsule", () => {
  setup([q("a", "Query 1"), q("b", "Query 2")]);
  const activeClose = closeButtonOf("Query 1");
  const otherClose = closeButtonOf("Query 2");
  expect(activeClose).toHaveClass("hover:bg-tab");
  expect(activeClose).not.toHaveClass("hover:bg-tab-sel");
  expect(otherClose).toHaveClass("hover:bg-tab-sel");
});

test("lone_tab: a single tab spans the bar and shows its close button on hover only (#103)", () => {
  setup([q("a", "Query 1")]);
  const capsule = tab("Query 1").closest("[data-tab-id]") as HTMLElement;
  expect(capsule.style.flexGrow).toBe("1");
  const close = closeButtonOf("Query 1");
  expect(close).toHaveClass("opacity-0", "group-hover:opacity-100");
  expect(close).not.toHaveClass("opacity-100");
  // Also while the tab has the keyboard focus (#104).
  // Keyboard focus only: a mouse click on the tab does not count.
  expect(close).toHaveClass("group-has-[:focus-visible]:opacity-100");
  expect(close.className).not.toContain("group-focus-within");
  // Its label is centred across the bar.
  expect(tab("Query 1")).toHaveClass("justify-center");
  // With another tab the active one shows it at once.
  act(() =>
    useWorkspaces.setState((s) => ({
      workspaces: s.workspaces.map((w) => ({ ...w, tabs: [...w.tabs, q("b", "Query 2")] })),
    })),
  );
  expect(closeButtonOf("Query 1")).toHaveClass("opacity-100");
});

test("inactive capsule text and the database badge use the tab text token", () => {
  setup([
    q("a", "Query 1"),
    { id: "b", kind: "query", title: "Query 2", sql: "", sqlSessionId: "s", database: "app" },
  ]);
  act(() =>
    useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, database: "other" })) })),
  );
  const capsule = screen.getByRole("tab", { name: /Query 2/ }).closest("[data-tab-id]");
  expect(capsule).toHaveClass("text-tab-text");
  expect(capsule).not.toHaveClass("text-text-2");
  const [badge] = byTooltip(strings.workspace.tabDatabase("app"));
  expect(badge.className).not.toMatch(/text-text-2/);
});

test("single_tab_layout: the bar's right end has the split button and the tab list, no + (#104)", () => {
  setup([q("a", "Query 1")]);
  // New SQL tabs come from the toolbar's SQL button, the sidebar's + and Mod+T.
  expect(screen.queryByRole("button", { name: /new/i })).toBeNull();
  expect(screen.getByRole("button", { name: strings.workspace.split })).toBeInTheDocument();
});

test("a filtered table tab shows a filter mark beside its title, the filters in its tooltip (#44)", () => {
  const t: Tab = { id: "t1", kind: "table", object: users, title: "users", preview: false };
  useGridViews.setState({ views: {}, trails: {}, ahead: {} });
  setup([t, q("q1", "Query 1")]);
  const tab = screen.getByRole("tab", { name: "users" });
  expect(byTooltip(strings.workspace.tabFiltered("id = 42"))).toEqual([]);
  act(() =>
    useGridViews.getState().setView("t1", {
      filters: [
        { column: "id", op: "eq", values: ["42"] },
        { column: "name", op: "isNull", values: [] },
      ],
    }),
  );
  const summary = "id = 42 AND name IS NULL";
  const [mark] = byTooltip(strings.workspace.tabFiltered(summary));
  expect(tab).toContainElement(mark);
  // Named with the tab, for assistive tech too.
  expect(tab).toHaveAccessibleName(new RegExp(`^users ?${strings.workspace.tabFiltered(summary)}$`));
  act(() => useGridViews.getState().setView("t1", { filters: [] }));
  expect(tab).toHaveAccessibleName("users");
});

test("the filter mark cuts a long filter list (#44)", () => {
  const t: Tab = { id: "t1", kind: "table", object: users, title: "users", preview: false };
  useGridViews.setState({ views: {}, trails: {}, ahead: {} });
  setup([t]);
  const values = Array.from({ length: 400 }, (_, i) => String(i));
  act(() => useGridViews.getState().setView("t1", { filters: [{ column: "id", op: "in", values }] }));
  const [mark] = [...document.querySelectorAll<HTMLElement>("[data-tooltip]")].filter((e) =>
    e.dataset.tooltip?.startsWith(strings.workspace.tabFiltered("")),
  );
  const shown = mark.dataset.tooltip!.slice(strings.workspace.tabFiltered("").length);
  expect(shown).toHaveLength(FILTER_HINT_MAX);
  expect(shown.endsWith("…")).toBe(true);
  expect(mark).toHaveAccessibleName(strings.workspace.tabFiltered(shown));
});

test("the tab menu's New tab follows canOpenQueryTab: a console on a key-value workspace, none on documents", async () => {
  const table: Tab = { id: "k", kind: "table", object: { schema: "db0", name: "user:1" }, title: "user:1", preview: false };
  const menuOf = async (caps: Capabilities) => {
    const r = setup([table]);
    act(() =>
      useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, dialect: null, capabilities: caps })) })),
    );
    await userEvent.pointer({ keys: "[MouseRight]", target: tab("user:1") });
    const names = within(screen.getByRole("menu", { name: strings.workspace.tabMenu.label }))
      .getAllByRole("menuitem")
      .map((m) => m.textContent);
    return { names, r };
  };
  // Not without the experimental flag.
  onTestFinished(() => useFlags.setState({ redis: false }));
  const off = await menuOf(keyValueCapabilities);
  expect(off.names).not.toContain(strings.workspace.tabMenu.newTab);
  await userEvent.keyboard("{Escape}");
  off.r.unmount();
  useFlags.setState({ redis: true });
  const redis = await menuOf(keyValueCapabilities);
  expect(redis.names).toContain(strings.workspace.tabMenu.newTab);
  await userEvent.click(screen.getByRole("menuitem", { name: strings.workspace.tabMenu.newTab }));
  expect(ws().tabs.map((t) => t.kind)).toEqual(["table", "query"]);
  redis.r.unmount();
  const docs = await menuOf(documentCapabilities);
  expect(docs.names).not.toContain(strings.workspace.tabMenu.newTab);
});
