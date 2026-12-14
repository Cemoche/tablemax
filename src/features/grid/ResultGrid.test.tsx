import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import type { ResultSet } from "../../lib/types";
import type { DataGridProps } from "./DataGrid";
import { PREVIEW_CHARS } from "./fullCopy";
import { ResultGrid } from "./ResultGrid";

let grid: DataGridProps | null = null;
vi.mock("./DataGrid", () => ({
  DataGrid: (p: DataGridProps) => {
    grid = p;
    return <div data-testid="grid" />;
  },
}));

const result = (note = "a'b"): ResultSet => ({
  columns: [
    { name: "id", typeName: "int4" },
    { name: "note", typeName: "text" },
  ],
  rows: [
    [
      { t: "int", v: 1 },
      { t: "text", v: note },
    ],
    [
      { t: "int", v: 2 },
      { t: "longText", v: { preview: "long…", len: 20000 } },
    ],
  ],
  truncated: false,
});

function stubClipboard() {
  const clip = { text: "", writeText: vi.fn(async (t: string) => void (clip.text = t)) };
  Object.defineProperty(navigator, "clipboard", { value: clip, configurable: true });
  return clip;
}

const names = () => screen.getAllByRole("menuitem").map((i) => i.getAttribute("aria-label") ?? i.textContent);

beforeEach(() => {
  grid = null;
});

test("results_cell_menu: a query result's cell menu has Quick Look and the copies, nothing that edits or filters", async () => {
  render(<ResultGrid data={result()} dialect="postgres" />);
  expect(grid!.sortable).toBe(false);
  act(() => grid!.onContextMenu!(0, 1, 5, 5, null, [0, 1]));
  expect(screen.getByRole("menu", { name: strings.grid.resultMenuLabel })).toBeInTheDocument();
  expect(names()).toEqual([
    strings.grid.menu.quickLook,
    strings.grid.menu.copyRows,
    strings.grid.copyAs.tsv,
    strings.grid.copyAs.csv,
    strings.grid.copyAs.csvHeader,
    strings.grid.copyAs.json,
    strings.grid.copyAs.markdown,
    strings.grid.copyAs.insert,
    strings.grid.menu.copyCells,
  ]);
  // The row number's menu: the copies only.
  await userEvent.keyboard("{Escape}");
  act(() => grid!.onContextMenu!(0, null, 5, 5, null, [0, 1]));
  expect(names()).not.toContain(strings.grid.menu.quickLook);
  expect(names()).toContain(strings.grid.menu.copyRows);
});

test("Copy rows as SQL INSERT names a placeholder table, in the connection's dialect; Copy selected cells copies the value", async () => {
  const clip = stubClipboard();
  render(<ResultGrid data={result()} dialect="mySql" />);
  act(() => grid!.onContextMenu!(0, 1, 5, 5, null, [1, 0]));
  await userEvent.click(screen.getByRole("menuitem", { name: strings.grid.copyAs.insert }));
  // The columns as shown (here moved: note first).
  await waitFor(() =>
    expect(clip.text).toBe(`INSERT INTO \`${strings.grid.resultInsertTable}\` (\`note\`, \`id\`) VALUES ('a''b', 1);`),
  );
  act(() => grid!.onContextMenu!(0, 1, 5, 5, null, [0, 1]));
  await userEvent.click(screen.getByRole("menuitem", { name: strings.grid.menu.copyCells }));
  await waitFor(() => expect(clip.text).toBe("a'b"));
});

test("without a dialect there is no SQL INSERT copy", () => {
  render(<ResultGrid data={result()} />);
  act(() => grid!.onContextMenu!(0, 1, 5, 5, null, [0, 1]));
  expect(names()).not.toContain(strings.grid.copyAs.insert);
  expect(names()).toContain(strings.grid.copyAs.json);
});

test("a copy with a truncated value is refused (a result cannot load it whole); Copy anyway writes the previews, said as such", async () => {
  const clip = stubClipboard();
  clip.text = "before";
  render(<ResultGrid data={result()} dialect="postgres" />);
  const refused = `${strings.grid.copyRefused.notLoadable(1, PREVIEW_CHARS)} ${strings.grid.copyRefused.openTableHint}`;
  act(() => grid!.onCopyCells!({ rows: [0, 1], cols: [1] }));
  expect(await screen.findByRole("alert")).toHaveTextContent(refused);
  for (const f of ["tsv", "csv", "json", "markdown", "insert"] as const) {
    act(() => grid!.onContextMenu!(1, 1, 5, 5, null, [0, 1]));
    await userEvent.click(screen.getByRole("menuitem", { name: strings.grid.copyAs[f] }));
    expect(screen.getByRole("alert")).toHaveTextContent(refused);
  }
  expect(clip.writeText).not.toHaveBeenCalled();
  expect(clip.text).toBe("before");
  // The explicit choice: only this click writes the cut value, and the notice says it is cut.
  await userEvent.click(screen.getByRole("button", { name: strings.grid.copyAnyway(1, PREVIEW_CHARS) }));
  await waitFor(() => expect(clip.text).toBe('-- truncated value in column "note": row 1 skipped'));
  expect(await screen.findByRole("status")).toHaveTextContent(strings.grid.copiedInsertWithoutCut(1));
  act(() => grid!.onCopyCells!({ rows: [0, 1], cols: [1] }));
  await userEvent.click(screen.getByRole("button", { name: strings.grid.copyAnyway(1, PREVIEW_CHARS) }));
  await waitFor(() => expect(clip.text).toBe("a'b\nlong…"));
  expect(screen.getByRole("status")).toHaveTextContent(strings.grid.copiedWithCut(1, PREVIEW_CHARS));
  await userEvent.click(screen.getByRole("button", { name: strings.grid.dismiss }));
  expect(screen.queryByRole("status")).toBeNull();
  // Rows without a truncated value copy as before.
  act(() => grid!.onCopyCells!({ rows: [0], cols: [1] }));
  await waitFor(() => expect(clip.text).toBe("a'b"));
});

test("a Copy anyway offer is dropped when the selection or the result changes, and writes nothing after unmount", async () => {
  const clip = stubClipboard();
  const offer = () => screen.queryByRole("button", { name: strings.grid.copyAnyway(1, PREVIEW_CHARS) });
  const { rerender, unmount } = render(<ResultGrid data={result()} dialect="postgres" />);
  act(() => grid!.onCopyCells!({ rows: [1], cols: [1] }));
  expect(offer()).not.toBeNull();
  // Another selection: the refused cells are no longer what the user selected.
  act(() => grid!.onSelectionChange!());
  expect(offer()).toBeNull();
  // A new result (a re-run): the offer's rows belong to the old one.
  act(() => grid!.onCopyCells!({ rows: [1], cols: [1] }));
  expect(offer()).not.toBeNull();
  rerender(<ResultGrid data={result("new")} dialect="postgres" />);
  expect(offer()).toBeNull();
  act(() => grid!.onCopyCells!({ rows: [1], cols: [1] }));
  expect(offer()).not.toBeNull();
  unmount();
  await new Promise((r) => setTimeout(r, 0));
  expect(clip.writeText).not.toHaveBeenCalled();
});

test("Quick Look from the menu and from Enter; a cut value says only its start was loaded", async () => {
  render(<ResultGrid data={result()} dialect="postgres" />);
  act(() => grid!.onContextMenu!(0, 1, 5, 5, null, [0, 1]));
  await userEvent.click(screen.getByRole("menuitem", { name: strings.grid.menu.quickLook }));
  const dialog = screen.getByRole("dialog", { name: strings.grid.quickLook.title("note") });
  expect(dialog).toHaveTextContent("a'b");
  await userEvent.click(screen.getByRole("button", { name: strings.grid.quickLook.close }));
  act(() => grid!.onQuickLook!(1, 1));
  expect(screen.getByRole("dialog", { name: strings.grid.quickLook.title("note") })).toHaveTextContent(
    strings.grid.quickLook.partial,
  );
});

test("another result closes a menu opened on the previous one", () => {
  const { rerender } = render(<ResultGrid data={result()} dialect="postgres" />);
  act(() => grid!.onContextMenu!(0, 1, 5, 5, null, [0, 1]));
  expect(screen.getByRole("menu")).toBeInTheDocument();
  rerender(<ResultGrid data={result("other")} dialect="postgres" />);
  expect(screen.queryByRole("menu")).toBeNull();
});
