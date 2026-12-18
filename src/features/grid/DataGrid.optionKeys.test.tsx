import type { DataEditorCoreProps as DataEditorProps, GridKeyEventArgs } from "@glideapps/glide-data-grid";
import { CompactSelection } from "@glideapps/glide-data-grid";
import { act, fireEvent, render, screen } from "@testing-library/react";
import type { KeyboardEvent as ReactKeyboardEvent, ReactNode } from "react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { useAction } from "../../lib/keymap";
import type { ResultSet } from "../../lib/types";
import { useGridViews } from "../../stores/gridViews";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { sqlCapabilities } from "../../stores/workspaces";
import { tableInfo } from "../../test/tableInfo";
import { DataGrid, type GridEditing } from "./DataGrid";
import { buildGridModel } from "./editModel";

// #378: on macOS Option+letter types a character (German layout: Option+L is "@"), so Glide's
// type-to-edit took a shortcut rebound to Alt+L. The platform is simulated per test.
/** The platform the webview reports (`isMac` / `isWindows` read it). */
const setPlatform = (name: string) => vi.spyOn(navigator, "platform", "get").mockReturnValue(name);

/** The cell edits Glide's stand-in started, with the character typed. */
const edits: string[] = [];
let editor: DataEditorProps | null = null;

// The canvas grid does not run in jsdom: a stand-in with Glide's own keydown logic
// (data-editor.js): the `onKeyDown` prop first, then, unless it cancelled, type-to-edit on a
// printable ASCII key without Ctrl / Cmd, which stops the event there.
vi.mock("@glideapps/glide-data-grid", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@glideapps/glide-data-grid")>()),
  DataEditorCore: (p: DataEditorProps) => {
    editor = p;
    const onKeyDown = (ev: ReactKeyboardEvent<HTMLCanvasElement>) => {
      let cancelled = false;
      const n = ev.nativeEvent;
      p.onKeyDown?.({
        key: n.key,
        code: n.code,
        keyCode: 0,
        altKey: n.altKey,
        ctrlKey: n.ctrlKey,
        metaKey: n.metaKey,
        shiftKey: n.shiftKey,
        location: undefined,
        bounds: { x: 0, y: 0, width: 100, height: 30 },
        rawEvent: n,
        cancel: () => {
          cancelled = true;
        },
        stopPropagation: () => ev.stopPropagation(),
        preventDefault: () => ev.preventDefault(),
      } as unknown as GridKeyEventArgs);
      if (cancelled) return;
      if (!n.metaKey && !n.ctrlKey && n.key.length === 1 && /[ -~]/.test(n.key)) {
        edits.push(n.key);
        ev.stopPropagation();
        ev.preventDefault();
      }
    };
    return <canvas tabIndex={0} data-testid="canvas" onKeyDown={onKeyDown} />;
  },
}));

const data: ResultSet = {
  columns: ["id", "note"].map((name) => ({ name, typeName: "x" })),
  rows: [
    [
      { t: "int", v: 1 },
      { t: "text", v: "a" },
    ],
  ],
  truncated: false,
};

const editing = (): GridEditing => ({
  model: buildGridModel(data, tableInfo(), undefined, false, sqlCapabilities("postgres")),
  onEdit: vi.fn(),
  loadFull: vi.fn(),
  onContextMenu: vi.fn(),
  linkAt: () => false,
  onOpenLink: vi.fn(),
  onActivate: vi.fn(),
  onEditorOpen: vi.fn(),
  onSelect: vi.fn(),
  selectedRow: null,
  rowSignature: "s",
  rowIdAt: (row) => `r${row}`,
  rowById: (id) => Number(id.slice(1)),
});

const columns = vi.fn();

/** A table tab's part: the Columns action, bound like the tab binds it. */
function Tab({ children }: { children: ReactNode }) {
  useAction("grid.columns", columns);
  return <>{children}</>;
}

beforeEach(() => {
  edits.length = 0;
  editor = null;
  columns.mockReset();
  setPlatform("MacIntel");
  useGridViews.setState({ views: {}, trails: {}, layouts: {} });
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "grid.columns": "Alt+L" } } });
});

afterEach(() => {
  vi.restoreAllMocks();
});

function renderGrid() {
  render(
    <Tab>
      <DataGrid data={data} editing={editing()} />
    </Tab>,
  );
  // A selected cell: Glide types into it.
  act(() =>
    editor!.onGridSelectionChange!({
      current: { cell: [2, 0], range: { x: 2, y: 0, width: 1, height: 1 }, rangeStack: [] },
      rows: CompactSelection.empty(),
      columns: CompactSelection.empty(),
    }),
  );
  const canvas = screen.getByTestId("canvas");
  canvas.focus();
  return canvas;
}

/** Option+L on a German Mac layout types "@" (an ASCII character Glide would type into the cell). */
const optionL = { key: "@", code: "KeyL", altKey: true };

test("macOS: Option+letter bound to an action runs it in the grid and starts no cell edit (#378)", () => {
  const canvas = renderGrid();
  fireEvent.keyDown(canvas, optionL);
  expect(columns).toHaveBeenCalledTimes(1);
  expect(edits).toEqual([]);
});

test("macOS: an Option+letter bound to nothing still types its character into the cell (#378)", () => {
  const canvas = renderGrid();
  // Option+5 on a German Mac layout types "[": no action has Alt+5.
  fireEvent.keyDown(canvas, { key: "[", code: "Digit5", altKey: true });
  expect(edits).toEqual(["["]);
  expect(columns).not.toHaveBeenCalled();
});

test("macOS: the bound Option+letter types its character in the open cell editor (#378)", () => {
  renderGrid();
  act(() => editor!.onCellActivated!([2, 0]));
  const provided = editor!.provideEditor!(editor!.getCellContent([2, 0])) as {
    editor: (p: Record<string, unknown>) => ReactNode;
  };
  const Editor = provided.editor;
  render(<Editor value={editor!.getCellContent([2, 0])} onChange={vi.fn()} onFinishedEditing={vi.fn()} isHighlighted={false} />);
  const area = screen.getByRole("textbox");
  area.focus();
  const typed = fireEvent.keyDown(area, optionL);
  expect(typed).toBe(true); // not prevented: the textarea types "@"
  expect(columns).not.toHaveBeenCalled();
});

/** Glide's keydown args for a raw event (its `onKeyDown` prop); `cancel` keeps Glide from typing. */
function gridKey(raw: Partial<KeyboardEvent> & { altGraph?: boolean }): GridKeyEventArgs {
  const ev = { repeat: false, ctrlKey: false, shiftKey: false, altKey: false, metaKey: false, ...raw };
  return {
    ...ev,
    keyCode: 0,
    bounds: undefined,
    location: undefined,
    cancel: vi.fn(),
    stopPropagation: vi.fn(),
    preventDefault: vi.fn(),
    rawEvent: { ...ev, getModifierState: (k: string) => k === "AltGraph" && raw.altGraph === true },
  } as unknown as GridKeyEventArgs;
}

test("Windows / Linux: AltGr typing a character is left to Glide, even over a bound Ctrl+Alt+letter (#378)", () => {
  setPlatform("Win32");
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "grid.columns": "Ctrl+Alt+Q" } } });
  renderGrid();
  // AltGr+Q on a German layout types "@": Chromium on Windows reports Ctrl, Alt and AltGraph.
  const win = gridKey({ key: "@", code: "KeyQ", ctrlKey: true, altKey: true, altGraph: true });
  act(() => editor!.onKeyDown!(win));
  expect(win.cancel).not.toHaveBeenCalled();
  // Linux (WebKitGTK): AltGraph alone, and Glide types it into the cell.
  setPlatform("Linux x86_64");
  const canvas = screen.getByTestId("canvas");
  const linux = new KeyboardEvent("keydown", { key: "@", code: "KeyQ", bubbles: true, cancelable: true });
  Object.defineProperty(linux, "getModifierState", { value: (k: string) => k === "AltGraph" });
  fireEvent(canvas, linux);
  expect(edits).toEqual(["@"]);
});
