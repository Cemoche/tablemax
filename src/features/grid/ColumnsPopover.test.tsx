import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import { useGridViews } from "../../stores/gridViews";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { ColumnsPopover } from "./ColumnsPopover";

const c = strings.grid.columnsPopover;
const KEY = "layout-key";
const cols = ["id", "status", "total", "notes"];
let onClose: ReturnType<typeof vi.fn<(refocus: boolean) => void>>;

beforeEach(() => {
  onClose = vi.fn<(refocus: boolean) => void>();
  useGridViews.setState({ views: {}, trails: {}, layouts: {} });
});

const layout = () => useGridViews.getState().layouts[KEY];
const box = (name: string) => screen.getByRole("checkbox", { name });

test("columns_popover_hides_columns: unchecking hides a column of the table's layout; Show all brings them back", async () => {
  useGridViews.getState().setLayout(KEY, { order: ["status", "id"], hidden: ["notes"] });
  render(<ColumnsPopover columns={cols} layoutKey={KEY} onClose={onClose} />);
  expect(screen.getByRole("dialog", { name: c.label })).toBeInTheDocument();
  // In display order (new columns appended), checked when shown; the first has the focus.
  expect(screen.getAllByRole("checkbox").map((b) => b.getAttribute("aria-label"))).toEqual([
    "status",
    "id",
    "total",
    "notes",
  ]);
  expect(box("status")).toHaveFocus();
  expect(box("notes")).not.toBeChecked();
  await userEvent.click(box("total"));
  expect(layout().hidden).toEqual(["notes", "total"]);
  expect(box("total")).not.toBeChecked();
  // The keyboard works too (Space on the focused checkbox).
  box("id").focus();
  await userEvent.keyboard(" ");
  expect(layout().hidden).toEqual(["notes", "total", "id"]);
  // The last shown column cannot be hidden.
  expect(box("status")).toBeDisabled();
  expect(box("status")).toHaveAccessibleDescription(c.lastShown);
  await userEvent.click(screen.getByRole("button", { name: c.showAll }));
  expect(layout().hidden).toEqual([]);
  expect(screen.getByRole("button", { name: c.showAll })).toBeDisabled();
  // Widths and order are left alone.
  expect(layout().order).toEqual(["status", "id"]);
});

test("Escape closes it and asks for the focus back", async () => {
  render(<ColumnsPopover columns={cols} layoutKey={KEY} onClose={onClose} />);
  await userEvent.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledWith(true);
});

test("Alt+F (Columns) closes it from a focused checkbox (the key that opened it), and never reaches the tab", async () => {
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  useSettings.setState({ settings: DEFAULT_SETTINGS });
  render(<ColumnsPopover columns={cols} layoutKey={KEY} onClose={onClose} />);
  expect(box("id")).toHaveFocus();
  const outer = vi.fn();
  window.addEventListener("keydown", outer);
  onTestFinished(() => window.removeEventListener("keydown", outer));
  await userEvent.keyboard("{Alt>}f{/Alt}");
  expect(onClose).toHaveBeenCalledWith(true);
  expect(outer.mock.calls.some(([e]) => (e as KeyboardEvent).code === "KeyF")).toBe(false);
});

test("saved_layouts: Reset layout forgets the table's widths, order and hidden columns", async () => {
  render(<ColumnsPopover columns={cols} layoutKey={KEY} onClose={onClose} />);
  // Nothing kept yet: nothing to reset.
  expect(screen.getByRole("button", { name: c.reset })).toBeDisabled();
  useGridViews.getState().setLayout(KEY, { widths: { id: 120 }, order: ["status", "id"], hidden: ["notes"] });
  await userEvent.click(await screen.findByRole("button", { name: c.reset }));
  expect(useGridViews.getState().layouts).not.toHaveProperty(KEY);
  expect(screen.getAllByRole("checkbox").map((b) => b.getAttribute("aria-label"))).toEqual(cols);
  expect(box("notes")).toBeChecked();
  expect(screen.getByRole("button", { name: c.reset })).toBeDisabled();
  // Widths alone count as a layout too.
  useGridViews.getState().setLayout(KEY, { widths: { id: 120 } });
  expect(await screen.findByRole("button", { name: c.reset })).toBeEnabled();
});
