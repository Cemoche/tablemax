import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createRef } from "react";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { useGridViews } from "../../stores/gridViews";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { expectSoftDisabled } from "../../test/softDisabled";
import { TooltipLayer } from "../chrome/TooltipLayer";
import { type BottomBarData, TableBottomBar } from "./TableBottomBar";

const g = strings.grid;

beforeEach(() => {
  useSettings.setState({ settings: DEFAULT_SETTINGS });
  useGridViews.setState({ views: {}, trails: {}, layouts: {} });
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
});

function data(over: Partial<BottomBarData> = {}): BottomBarData {
  return {
    addRow: { onClick: vi.fn(), disabled: false, ref: createRef() },
    counter: "1–300 of 1,250 rows",
    busy: false,
    filters: { open: false, count: 0, controls: "fb", onToggle: vi.fn(), ref: createRef() },
    columns: { names: ["id", "note"], layoutKey: "k", open: false, onOpenChange: vi.fn() },
    paging: {
      hasPrev: false,
      hasNext: true,
      disabled: false,
      onPrev: vi.fn(),
      onNext: vi.fn(),
      offset: 0,
      limit: 300,
      onGo: vi.fn(() => true),
      setting: 300,
    },
    ...over,
  };
}

const ids = { data: "p-data", structure: "p-structure", index: "p-index" };

test("bottom_bar_layout: view switch, + Row, centered counter, Filters, Columns and pagination, in that order", () => {
  render(<TableBottomBar view="data" onView={vi.fn()} panelIds={ids} data={data()} />);
  const bar = screen.getByRole("group", { name: g.bottomBar });
  const names = [...bar.querySelectorAll('[role="tab"], button')].map(
    (el) => el.getAttribute("aria-label") ?? el.textContent,
  );
  expect(names).toEqual([
    g.view.data,
    g.view.structure,
    g.view.index,
    g.addRow,
    strings.filters.button(0),
    g.columns,
    g.prev,
    g.pageSettings,
    g.next,
  ]);
  expect(within(bar).getByText("1–300 of 1,250 rows")).toHaveAttribute("data-testid", "footer-range");
  // Shortcuts are named in tooltips and announced.
  const hasTip = (el: HTMLElement, label: string, key: string) => {
    expect(el).toHaveAttribute("data-tooltip", label);
    expect(el).toHaveAttribute("data-tooltip-key", key);
    expect(el).not.toHaveAttribute("title");
  };
  hasTip(screen.getByRole("button", { name: g.addRow }), g.addRowHint, "Ctrl+I");
  expect(screen.getByRole("button", { name: g.addRow })).toHaveAttribute("aria-keyshortcuts", "Control+I");
  hasTip(screen.getByRole("button", { name: strings.filters.button(0) }), g.filtersHint, "Ctrl+F");
  hasTip(screen.getByRole("button", { name: g.columns }), g.columnsHint, "Alt+F");
  hasTip(screen.getByRole("button", { name: g.prev }), g.prev, "Ctrl+←");
  expect(screen.getByRole("button", { name: g.prev })).toHaveAttribute("aria-disabled", "true");
  expect(screen.getByRole("button", { name: g.next })).not.toHaveAttribute("aria-disabled");
  hasTip(screen.getByRole("tab", { name: g.view.data }), g.view.dataHint, "Alt+1");
  expect(screen.getByRole("tab", { name: g.view.data })).toHaveAttribute("aria-controls", ids.data);
  hasTip(screen.getByRole("tab", { name: g.view.index }), g.view.indexHint, "Alt+3");
  expect(screen.getByRole("tab", { name: g.view.index })).toHaveAttribute("aria-keyshortcuts", "Alt+3");
  expect(screen.getByRole("tab", { name: g.view.index })).toHaveAttribute("aria-controls", ids.index);
});

test("page_buttons_soft_disabled: Prev / Next off at the ends or while loading keep their tooltip and do nothing (#110)", async () => {
  const user = userEvent.setup();
  const d = data();
  const { rerender } = render(
    <>
      <TooltipLayer />
      <TableBottomBar view="data" onView={vi.fn()} panelIds={ids} data={d} />
    </>,
  );
  const prev = screen.getByRole("button", { name: g.prev });
  const next = screen.getByRole("button", { name: g.next });
  const paged = () => vi.mocked(d.paging.onPrev).mock.calls.length + vi.mocked(d.paging.onNext).mock.calls.length > 0;
  // Page 1: Prev is off; Next works.
  await expectSoftDisabled(user, prev, g.prev, paged);
  await user.click(next);
  expect(d.paging.onNext).toHaveBeenCalledTimes(1);

  // The last page: Next is off; Prev works.
  const last = data({ paging: { ...d.paging, hasPrev: true, hasNext: false, onPrev: vi.fn(), onNext: vi.fn() } });
  const ui = (x: BottomBarData) => (
    <>
      <TooltipLayer />
      <TableBottomBar view="data" onView={vi.fn()} panelIds={ids} data={x} />
    </>
  );
  rerender(ui(last));
  await user.unhover(next);
  const lastPaged = () => vi.mocked(last.paging.onNext).mock.calls.length > 0;
  await expectSoftDisabled(user, next, g.next, lastPaged);
  await user.click(prev);
  expect(last.paging.onPrev).toHaveBeenCalledTimes(1);

  // Loading: both are off.
  const loading = data({ paging: { ...last.paging, hasPrev: true, hasNext: true, disabled: true, onPrev: vi.fn(), onNext: vi.fn() } });
  rerender(ui(loading));
  for (const b of [prev, next]) {
    expect(b).toHaveAttribute("aria-disabled", "true");
    await user.click(b);
  }
  expect(loading.paging.onPrev).not.toHaveBeenCalled();
  expect(loading.paging.onNext).not.toHaveBeenCalled();
});

test("the Filters button says how many filters apply and whether the bar is open", () => {
  render(
    <TableBottomBar
      view="data"
      onView={vi.fn()}
      panelIds={ids}
      data={data({ filters: { open: true, count: 2, controls: "fb", onToggle: vi.fn(), ref: createRef() } })}
    />,
  );
  const button = screen.getByRole("button", { name: strings.filters.button(2) });
  expect(button).toHaveAttribute("aria-expanded", "true");
  expect(button).toHaveAttribute("aria-controls", "fb");
});

test("filters_button_accent: Filters has a search icon and is filled with the deeper accent while the bar is open", () => {
  const { rerender } = render(<TableBottomBar view="data" onView={vi.fn()} panelIds={ids} data={data()} />);
  const button = screen.getByRole("button", { name: strings.filters.button(0) });
  expect(button.querySelector("svg.lucide-search")).not.toBeNull();
  expect(button).toHaveAttribute("aria-expanded", "false");
  // The fill applies through aria-expanded (white text on --accent-strong, 4.5:1, #103).
  expect(button.className).toMatch(/aria-expanded:bg-accent-strong/);
  expect(button.className).toMatch(/aria-expanded:text-accent-contrast/);
  expect(button.className).not.toMatch(/aria-expanded:bg-seg-sel/);
  rerender(
    <TableBottomBar
      view="data"
      onView={vi.fn()}
      panelIds={ids}
      data={data({ filters: { open: true, count: 0, controls: "fb", onToggle: vi.fn(), ref: createRef() } })}
    />,
  );
  expect(button).toHaveAttribute("aria-expanded", "true");
});

test("count_cancel: a slow count offers Stop next to the counter; it calls back and keeps its tooltip", async () => {
  const stopCount = vi.fn();
  const { rerender } = render(
    <>
      <TableBottomBar view="data" onView={vi.fn()} panelIds={ids} data={data({ counter: "1–300 of … rows", stopCount })} />
      <TooltipLayer />
    </>,
  );
  const stop = screen.getByRole("button", { name: g.countStop });
  expect(stop).toHaveAttribute("data-tooltip", g.countStopHint);
  expect(stop).not.toHaveAttribute("title");
  // Right after the counter, outside its box: the counter stays where it was.
  expect(screen.getByTestId("footer-range").nextElementSibling).toBe(stop);
  expect(stop.className).toMatch(/(^|\s)absolute(\s|$)/);
  expect(stop.className).toMatch(/(^|\s)left-full(\s|$)/);
  await userEvent.click(stop);
  expect(stopCount).toHaveBeenCalledTimes(1);
  // The count ended: no button, and its focus moves on to Filters.
  stop.focus();
  const filtersRef = createRef<HTMLButtonElement>();
  const ended = data();
  rerender(
    <TableBottomBar view="data" onView={vi.fn()} panelIds={ids} data={{ ...ended, filters: { ...ended.filters, ref: filtersRef } }} />,
  );
  expect(screen.queryByRole("button", { name: g.countStop })).toBeNull();
  expect(screen.getByRole("button", { name: strings.filters.button(0) })).toHaveFocus();
});

test("page_cancel: a slow page offers Stop loading next to the counter, in place of the count's Stop (#946)", async () => {
  const stopPage = vi.fn();
  const stopCount = vi.fn();
  const { rerender } = render(
    <>
      <TableBottomBar view="data" onView={vi.fn()} panelIds={ids} data={data({ counter: g.loading, stopPage, stopCount })} />
      <TooltipLayer />
    </>,
  );
  const stop = screen.getByRole("button", { name: g.pageStop });
  expect(stop).toHaveAttribute("data-tooltip", g.pageStopHint);
  expect(screen.queryByRole("button", { name: g.countStop })).toBeNull();
  expect(screen.getByTestId("footer-range").nextElementSibling).toBe(stop);
  await userEvent.click(stop);
  expect(stopPage).toHaveBeenCalledTimes(1);
  expect(stopCount).not.toHaveBeenCalled();
  // The page ended (the count still runs long): the count's Stop is back.
  rerender(<TableBottomBar view="data" onView={vi.fn()} panelIds={ids} data={data({ stopCount })} />);
  expect(screen.queryByRole("button", { name: g.pageStop })).toBeNull();
  expect(screen.getByRole("button", { name: g.countStop })).toBeInTheDocument();
});

test("a read-only table has no + Row; the structure view shows only the view switch", () => {
  const { rerender } = render(
    <TableBottomBar view="data" onView={vi.fn()} panelIds={ids} data={data({ addRow: undefined })} />,
  );
  expect(screen.queryByRole("button", { name: g.addRow })).toBeNull();
  rerender(<TableBottomBar view="structure" onView={vi.fn()} panelIds={ids} data={null} />);
  expect(screen.getAllByRole("tab")).toHaveLength(3);
  expect(screen.queryByRole("button")).toBeNull();
});

test("the focus ring of the selected view stands out on its fill: the shared two-tone ring inside it (review #103, #135)", () => {
  render(<TableBottomBar view="data" onView={vi.fn()} panelIds={ids} data={data()} />);
  const tab = screen.getByRole("tab", { name: g.view.data });
  // Its inner band reads 3:1 on --accent-strong (tokens.test.ts, focus_ring_contrast): no
  // ring of its own on the selected segment any more.
  expect(tab).toHaveClass("aria-selected:bg-accent-strong", "focus-visible:focus-ring-inset");
  expect(tab.className).not.toContain("outline-accent");
});

test("the view switch is one Tab stop; arrows, Home and End move between Data, Structure and Index", async () => {
  const onView = vi.fn();
  const { rerender } = render(<TableBottomBar view="data" onView={onView} panelIds={ids} data={data()} />);
  const dataTab = screen.getByRole("tab", { name: g.view.data });
  const structureTab = screen.getByRole("tab", { name: g.view.structure });
  expect(dataTab).toHaveAttribute("tabindex", "0");
  expect(structureTab).toHaveAttribute("tabindex", "-1");
  dataTab.focus();
  await userEvent.keyboard("{ArrowRight}");
  expect(onView).toHaveBeenLastCalledWith("structure");
  rerender(<TableBottomBar view="structure" onView={onView} panelIds={ids} data={null} />);
  expect(structureTab).toHaveFocus();
  await userEvent.keyboard("{Home}");
  expect(onView).toHaveBeenLastCalledWith("data");
  rerender(<TableBottomBar view="data" onView={onView} panelIds={ids} data={data()} />);
  expect(dataTab).toHaveFocus();
  await userEvent.keyboard("{End}");
  expect(onView).toHaveBeenLastCalledWith("index");
  rerender(<TableBottomBar view="index" onView={onView} panelIds={ids} data={null} />);
  expect(screen.getByRole("tab", { name: g.view.index })).toHaveFocus();
  // Right from the last view wraps to the first.
  await userEvent.keyboard("{ArrowRight}");
  expect(onView).toHaveBeenLastCalledWith("data");
});

test("buttons act: + Row, Filters, pages; the page popover goes to an offset; Columns opens its popover", async () => {
  const d = data({ paging: { ...data().paging, hasPrev: true } });
  const { rerender } = render(<TableBottomBar view="data" onView={vi.fn()} panelIds={ids} data={d} />);
  await userEvent.click(screen.getByRole("button", { name: g.addRow }));
  expect(d.addRow!.onClick).toHaveBeenCalled();
  await userEvent.click(screen.getByRole("button", { name: strings.filters.button(0) }));
  expect(d.filters.onToggle).toHaveBeenCalled();
  await userEvent.click(screen.getByRole("button", { name: g.prev }));
  await userEvent.click(screen.getByRole("button", { name: g.next }));
  expect(d.paging.onPrev).toHaveBeenCalled();
  expect(d.paging.onNext).toHaveBeenCalled();
  const settings = screen.getByRole("button", { name: g.pageSettings });
  expect(settings).toHaveAttribute("aria-haspopup", "dialog");
  await userEvent.click(settings);
  expect(settings).toHaveAttribute("aria-expanded", "true");
  const limit = screen.getByRole("textbox", { name: g.pagePopover.limit });
  await userEvent.clear(limit);
  await userEvent.type(limit, "50{Enter}");
  expect(d.paging.onGo).toHaveBeenCalledWith(0, 50);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(settings).toHaveFocus();
  // Columns: the parent owns its open state (Alt+F opens it too).
  await userEvent.click(screen.getByRole("button", { name: g.columns }));
  expect(d.columns.onOpenChange).toHaveBeenCalledWith(true);
  rerender(
    <TableBottomBar
      view="data"
      onView={vi.fn()}
      panelIds={ids}
      data={{ ...d, columns: { ...d.columns, open: true } }}
    />,
  );
  expect(screen.getByRole("dialog", { name: g.columnsPopover.label })).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  expect(d.columns.onOpenChange).toHaveBeenLastCalledWith(false);
});

test("structure_view_shows_the_add_button", async () => {
  const user = userEvent.setup();
  const e = strings.structureEdit;
  const add = { label: e.columns.add, hint: e.columns.addHint, onClick: vi.fn(), disabled: false, ref: createRef<HTMLButtonElement>() };
  const { rerender } = render(
    <>
      <TooltipLayer />
      <TableBottomBar view="structure" onView={vi.fn()} panelIds={ids} data={null} add={add} />
    </>,
  );
  const bar = screen.getByRole("group", { name: g.bottomBar });
  // Where + Row sits in the data view, with its shortcut (Ctrl+I, grid.addRow).
  const names = [...bar.querySelectorAll('[role="tab"], button')].map((el) => el.textContent);
  expect(names).toEqual([g.view.data, g.view.structure, g.view.index, e.columns.add]);
  const button = screen.getByRole("button", { name: e.columns.add });
  expect(add.ref.current).toBe(button);
  expect(button).toHaveAttribute("data-tooltip", e.columns.addHint);
  expect(button).toHaveAttribute("data-tooltip-key", "Ctrl+I");
  expect(button).toHaveAttribute("aria-keyshortcuts", "Control+I");
  await user.click(button);
  expect(add.onClick).toHaveBeenCalledTimes(1);
  await user.unhover(button);
  // Off (a commit runs, or row changes are pending): its tooltip still says why.
  const off = { ...add, label: e.indexes.add, hint: e.store.rowChangesFirst, onClick: vi.fn(), disabled: true };
  rerender(
    <>
      <TooltipLayer />
      <TableBottomBar view="index" onView={vi.fn()} panelIds={ids} data={null} add={off} />
    </>,
  );
  await expectSoftDisabled(user, screen.getByRole("button", { name: e.indexes.add }), e.store.rowChangesFirst, () =>
    off.onClick.mock.calls.length > 0,
  );
  // The rows are shown: + Row, never the structure's button.
  rerender(<TableBottomBar view="data" onView={vi.fn()} panelIds={ids} data={data()} add={add} />);
  expect(screen.queryByRole("button", { name: e.columns.add })).toBeNull();
  expect(screen.getByRole("button", { name: g.addRow })).toBeInTheDocument();
});

test("narrow_view_switch: under 14rem of the bar each view shows its icon and keeps its name (#636)", () => {
  render(<TableBottomBar view="structure" onView={vi.fn()} panelIds={ids} data={null} />);
  const bar = screen.getByRole("group", { name: strings.grid.bottomBar });
  // The bar's own width decides (a split pane is narrow in a wide window), not the window's.
  expect(bar).toHaveClass("@container/bottom-bar");
  const tabs = within(screen.getByRole("tablist", { name: strings.grid.view.label })).getAllByRole("tab");
  expect(tabs.map((t) => t.textContent)).toEqual([strings.grid.view.data, strings.grid.view.structure, strings.grid.view.index]);
  for (const [i, view] of (["data", "structure", "index"] as const).entries()) {
    const tab = tabs[i];
    // The name stays the label (visually hidden when narrow), never the icon.
    expect(tab).toHaveAccessibleName(strings.grid.view[view]);
    const icon = tab.querySelector(`[data-view-icon="${view}"]`);
    expect(icon).not.toBeNull();
    expect(icon).toHaveAttribute("aria-hidden", "true");
    // Hidden while wide, shown when narrow; the label the other way round.
    expect(icon).toHaveClass("hidden", "@max-[14rem]/bottom-bar:block");
    expect(tab.querySelector("span")).toHaveClass("@max-[14rem]/bottom-bar:sr-only");
  }
});
