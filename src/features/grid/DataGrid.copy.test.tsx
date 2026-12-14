import type { DataEditorCoreProps as DataEditorProps, GridSelection } from "@glideapps/glide-data-grid";
import { CompactSelection } from "@glideapps/glide-data-grid";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import type { ResultSet } from "../../lib/types";
import { useGridViews } from "../../stores/gridViews";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { DataGrid } from "./DataGrid";
import { PREVIEW_CHARS } from "./fullCopy";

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
    // Never preventDefault: in WebView2 an empty, committed DataTransfer clears the clipboard.
    expect(clip(type).defaultPrevented).toBe(false);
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

test("Glide's copy order decides what is checked: a current range wins over selected rows", () => {
  const onCopyCells = vi.fn();
  render(<DataGrid data={data} onCopyCells={onCopyCells} />);
  // Row 1 (truncated) selected by its number, and a current range on row 0's note: Glide copies the range.
  act(() => editor!.onGridSelectionChange!({ ...range(1, 0), rows: CompactSelection.fromSingleSelection(1) }));
  screen.getByTestId("canvas").focus();
  clip("copy");
  expect(onCopyCells).not.toHaveBeenCalled();
});

test("a grid without onCopyCells (boards, documents) refuses a truncated copy; Copy anyway is the explicit way out", async () => {
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  const glide = vi.fn();
  window.addEventListener("copy", glide);
  render(<DataGrid data={data} />);
  act(() => editor!.onGridSelectionChange!(range(1, 1)));
  screen.getByTestId("canvas").focus();
  expect(clip("copy").defaultPrevented).toBe(false);
  expect(glide).not.toHaveBeenCalled();
  window.removeEventListener("copy", glide);
  expect(screen.getByRole("alert")).toHaveTextContent(strings.grid.copyRefused.notLoadable(1, PREVIEW_CHARS));
  expect(writeText).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole("button", { name: strings.grid.copyAnyway(1, PREVIEW_CHARS) }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith("abc"));
  expect(screen.getByRole("status")).toHaveTextContent(strings.grid.copiedWithCut(1, PREVIEW_CHARS));
});

test("a cut binary value is refused with no Copy anyway", () => {
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  const bin: ResultSet = { ...data, rows: [[{ t: "int", v: 1 }, { t: "bytes", v: { len: 1000, hexPreview: "00ff" } }]] };
  render(<DataGrid data={bin} />);
  act(() => editor!.onGridSelectionChange!(range(1, 0)));
  screen.getByTestId("canvas").focus();
  clip("copy");
  expect(screen.getByRole("alert")).toHaveTextContent(strings.grid.copyRefused.binary(1));
  expect(screen.queryByRole("button", { name: /Copy anyway/ })).toBeNull();
  expect(writeText).not.toHaveBeenCalled();
});

test("a taken-over Ctrl+C clears a stale DOM text selection, so the default copy cannot copy it", () => {
  const onCopyCells = vi.fn();
  render(
    <>
      <p data-testid="notice">old notice text</p>
      <DataGrid data={data} onCopyCells={onCopyCells} />
    </>,
  );
  const selectNotice = () => {
    const r = document.createRange();
    r.selectNodeContents(screen.getByTestId("notice"));
    window.getSelection()!.removeAllRanges();
    window.getSelection()!.addRange(r);
  };
  screen.getByTestId("canvas").focus();
  // Complete cells: Glide's copy, the page's selection untouched.
  act(() => editor!.onGridSelectionChange!(range(1, 0)));
  selectNotice();
  clip("copy");
  expect(window.getSelection()!.toString()).toBe("old notice text");
  // A cut cell: rerouted, and nothing is left for the default copy.
  act(() => editor!.onGridSelectionChange!(range(1, 1)));
  selectNotice();
  screen.getByTestId("canvas").focus();
  clip("cut");
  expect(onCopyCells).toHaveBeenCalledTimes(1);
  expect(window.getSelection()!.rangeCount).toBe(0);
});

test("this grid's Copy anyway offer is dropped by a new selection or new data", () => {
  Object.defineProperty(navigator, "clipboard", { value: { writeText: vi.fn(async () => {}) }, configurable: true });
  const onSelectionChange = vi.fn();
  const { rerender } = render(<DataGrid data={data} onSelectionChange={onSelectionChange} />);
  const offer = () => screen.queryByRole("button", { name: strings.grid.copyAnyway(1, PREVIEW_CHARS) });
  act(() => editor!.onGridSelectionChange!(range(1, 1)));
  expect(onSelectionChange).toHaveBeenCalled();
  screen.getByTestId("canvas").focus();
  clip("copy");
  expect(offer()).not.toBeNull();
  act(() => editor!.onGridSelectionChange!(range(0, 1)));
  expect(offer()).toBeNull();
  act(() => editor!.onGridSelectionChange!(range(1, 1)));
  screen.getByTestId("canvas").focus();
  clip("copy");
  expect(offer()).not.toBeNull();
  rerender(<DataGrid data={{ ...data, rows: [...data.rows] }} onSelectionChange={onSelectionChange} />);
  expect(offer()).toBeNull();
});
