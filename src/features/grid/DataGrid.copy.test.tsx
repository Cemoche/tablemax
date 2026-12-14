import type { DataEditorCoreProps as DataEditorProps, GridSelection } from "@glideapps/glide-data-grid";
import { CompactSelection } from "@glideapps/glide-data-grid";
import { act, render, screen } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import type { ResultSet } from "../../lib/types";
import { useGridViews } from "../../stores/gridViews";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { DataGrid } from "./DataGrid";

// The canvas grid does not run in jsdom: a focusable stand-in for its canvas, and its props.
let editor: DataEditorProps | null = null;
vi.mock("@glideapps/glide-data-grid", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@glideapps/glide-data-grid")>()),
  DataEditorCore: (p: DataEditorProps) => {
    editor = p;
    return <canvas tabIndex={0} data-testid="canvas" />;
  },
}));

const data: ResultSet = {
  columns: ["id", "note"].map((name) => ({ name, typeName: "x" })),
  rows: [
    [
      { t: "int", v: 1 },
      { t: "text", v: "short" },
    ],
    [
      { t: "int", v: 2 },
      { t: "longText", v: { preview: "abc", len: 20000 } },
    ],
  ],
  truncated: false,
};

const range = (x: number, y: number): GridSelection => ({
  current: { cell: [x, y], range: { x, y, width: 1, height: 1 }, rangeStack: [] },
  rows: CompactSelection.empty(),
  columns: CompactSelection.empty(),
});

/** A clipboard event as the webview sends it on Ctrl+C / Ctrl+X; returns it once dispatched. */
const clip = (type: "copy" | "cut") => {
  const e = new Event(type, { bubbles: true, cancelable: true });
  act(() => void (document.activeElement ?? document.body).dispatchEvent(e));
  return e;
};

beforeEach(() => {
  editor = null;
  useGridViews.setState({ views: {}, trails: {}, layouts: {} });
  useSettings.setState({ settings: DEFAULT_SETTINGS });
});

test("ctrl_c_on_truncated_cell: the grid's copy event goes to onCopyCells, not to Glide's preview copy", () => {
  const onCopyCells = vi.fn();
  const glide = vi.fn();
  window.addEventListener("copy", glide); // where Glide listens (bubble phase, on window)
  render(<DataGrid data={data} onCopyCells={onCopyCells} />);
  act(() => editor!.onGridSelectionChange!(range(1, 1)));
  screen.getByTestId("canvas").focus();
  for (const type of ["copy", "cut"] as const) {
    const e = clip(type);
    expect(e.defaultPrevented).toBe(true);
  }
  expect(onCopyCells).toHaveBeenCalledTimes(2);
  expect(onCopyCells).toHaveBeenCalledWith({ rows: [1], cols: [1] });
  expect(glide).not.toHaveBeenCalled();
  window.removeEventListener("copy", glide);
});

test("complete cells, or the focus outside the grid: Glide copies as before", () => {
  const onCopyCells = vi.fn();
  const glide = vi.fn();
  window.addEventListener("copy", glide);
  render(
    <>
      <input aria-label="elsewhere" />
      <DataGrid data={data} onCopyCells={onCopyCells} />
    </>,
  );
  act(() => editor!.onGridSelectionChange!(range(1, 0)));
  screen.getByTestId("canvas").focus();
  expect(clip("copy").defaultPrevented).toBe(false);
  act(() => editor!.onGridSelectionChange!(range(1, 1)));
  screen.getByLabelText("elsewhere").focus();
  expect(clip("copy").defaultPrevented).toBe(false);
  expect(glide).toHaveBeenCalledTimes(2);
  expect(onCopyCells).not.toHaveBeenCalled();
  window.removeEventListener("copy", glide);
});

test("a grid without onCopyCells (boards, documents) refuses a truncated copy and says why", () => {
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  render(<DataGrid data={data} />);
  act(() => editor!.onGridSelectionChange!(range(1, 1)));
  screen.getByTestId("canvas").focus();
  expect(clip("copy").defaultPrevented).toBe(true);
  expect(screen.getByRole("alert")).toHaveTextContent(strings.grid.copyRefused.notLoadable(1));
  expect(writeText).not.toHaveBeenCalled();
});
