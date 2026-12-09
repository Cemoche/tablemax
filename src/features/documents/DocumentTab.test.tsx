import { EditorView } from "@codemirror/view";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { CellValue, DocumentPage, ObjectRef } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { EMPTY_QUERY, useDocumentTabs } from "../../stores/documentTabs";
import { usePendingChanges } from "../../stores/pendingChanges";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import type { DataGridProps } from "../grid/DataGrid";
import { DOCUMENT_RENDER_MAX } from "../grid/RowDetailPanel";
import { DocumentTab, documentTotal } from "./DocumentTab";

vi.mock("../../lib/ipc");
let grid: DataGridProps | null = null;
vi.mock("../grid/DataGrid", () => ({
  DataGrid: (p: DataGridProps) => {
    grid = p;
    // A focusable stand-in for the canvas grid: keys typed in it reach nothing else.
    return <div data-testid="grid" tabIndex={0} />;
  },
}));

// CodeMirror measures text ranges (its placeholder, the cursor), which jsdom does not lay out.
if (!Range.prototype.getClientRects) {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
}

const S = strings.documents;
const orders: ObjectRef = { schema: "shop", name: "orders" };

function page(columns: string[], rows: CellValue[][], extra: Partial<DocumentPage> = {}): DocumentPage {
  return {
    columns,
    rows,
    docs: rows.map(() => ({ ejson: '{\n  "_id": 1\n}', size: 20 })),
    ids: rows.map((_, i) => `{"$numberInt":"${i}"}`),
    truncated: false,
    columnsCapped: false,
    ...extra,
  };
}
const two = page(
  ["_id", "status", "total"],
  [
    [{ t: "text", v: "a" }, { t: "text", v: "paid" }, { t: "int", v: 10 }],
    [{ t: "text", v: "b" }, { t: "absent" }, { t: "int", v: 20 }],
  ],
);

function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** The CodeMirror view of the bar's input labelled `label`. */
function inputView(label: string): EditorView {
  const content = document.querySelector<HTMLElement>(
    `.cm-content[aria-labelledby="${screen.getByText(label, { selector: "span" }).id}"]`,
  );
  const view = content && EditorView.findFromDOM(content);
  if (!view) throw new Error(`no input ${label}`);
  return view;
}
const typeIn = (view: EditorView, text: string) =>
  act(() => view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text } }));
const enter = (view: EditorView) =>
  act(async () => {
    view.focus();
    fireEvent.keyDown(view.contentDOM, { key: "Enter", code: "Enter", keyCode: 13 });
  });
const press = (init: KeyboardEventInit) =>
  act(() => {
    window.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init }));
  });

async function setup(first: DocumentPage = two) {
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(first);
  const r = render(<DocumentTab workspaceId="w1" tabId="t1" object={orders} />);
  await waitFor(() => expect(grid?.data.rows).toBe(first.rows));
  return r;
}

beforeEach(() => {
  vi.resetAllMocks();
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  grid = null;
  useDocumentTabs.setState({ tabs: {}, queries: {} });
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, pageSize: 300 } });
  useChrome.setState({ rowDetailsOpen: false });
  vi.mocked(ipc.documentsCount).mockResolvedValue({ t: "exact", v: 2 });
  vi.mocked(ipc.documentsCancel).mockResolvedValue();
  vi.mocked(ipc.documentsFields).mockResolvedValue(["_id", "status", "total"]);
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

test("runs_query_on_enter_and_shows_page", async () => {
  await setup();
  expect(ipc.documentsPage).toHaveBeenCalledWith("w1", orders, EMPTY_QUERY, 0, 300, []);
  await waitFor(() => expect(screen.getByTestId("footer-range")).toHaveTextContent(S.footerRange(1, 2, "2")));
  const paid = page(["_id", "status", "total"], [[{ t: "text", v: "a" }, { t: "text", v: "paid" }, { t: "int", v: 10 }]]);
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(paid);
  const filter = inputView(S.fields.filter);
  typeIn(filter, "{status: 'paid'}");
  await enter(filter);
  await waitFor(() => expect(grid?.data.rows).toBe(paid.rows));
  expect(ipc.documentsPage).toHaveBeenLastCalledWith(
    "w1",
    orders,
    { ...EMPTY_QUERY, filter: "{status: 'paid'}" },
    0,
    300,
    ["_id", "status", "total"],
  );
  // The bar keeps the text as typed.
  expect(inputView(S.fields.filter).state.doc.toString()).toBe("{status: 'paid'}");
  // A filtered count capped by the backend reads "more than N".
  expect(documentTotal({ t: "estimate", v: 5000 }, true, false)).toBe(S.countMoreThan(5000));
  expect(documentTotal({ t: "estimate", v: 1234 }, false, false)).toBe(`${strings.grid.estimatePrefix}1,234`);
});

test("header_click_cycles_sort_and_updates_sort_field", async () => {
  await setup();
  vi.mocked(ipc.documentsPage).mockResolvedValue(two);
  act(() => grid!.onSort!("total"));
  await waitFor(() => expect(grid?.sort).toEqual(["total", "asc"]));
  expect(vi.mocked(ipc.documentsPage).mock.lastCall?.[2].sort).toBe('{ "total": 1 }');
  // The sort input shows the document the click wrote (options unfolded to see it).
  expect(inputView(S.fields.sort).state.doc.toString()).toBe('{ "total": 1 }');
  act(() => grid!.onSort!("total"));
  await waitFor(() => expect(grid?.sort).toEqual(["total", "desc"]));
  expect(vi.mocked(ipc.documentsPage).mock.lastCall?.[2].sort).toBe('{ "total": -1 }');
  act(() => grid!.onSort!("total"));
  await waitFor(() => expect(vi.mocked(ipc.documentsPage).mock.lastCall?.[2].sort).toBe(""));
  expect(grid?.sort).toBeNull();
  // A name full of syntax is quoted: valid text, the backend decides.
  act(() => grid!.onSort!('a"b\n$where.x'));
  await waitFor(() => expect(vi.mocked(ipc.documentsPage).mock.lastCall?.[2].sort).toBe('{ "a\\"b\\n$where.x": 1 }'));
  // A name the header cannot stand for does not sort.
  const calls = vi.mocked(ipc.documentsPage).mock.calls.length;
  act(() => grid!.onSort!("bad\ud800"));
  expect(vi.mocked(ipc.documentsPage).mock.calls.length).toBe(calls);
});

test("no_edit_actions_on_documents", async () => {
  const commit = vi.spyOn(usePendingChanges.getState(), "commit");
  await setup();
  // A read-only grid: no editing hooks (no cell editor, no pending change), no row actions,
  // no cell menu (copy as INSERT, foreign keys), no row adding.
  expect(grid?.editing).toBeUndefined();
  expect(grid?.onRowsAction).toBeUndefined();
  expect(grid?.onContextMenu).toBeUndefined();
  expect(grid?.onCopyCells).toBeUndefined();
  expect(screen.queryByRole("button", { name: strings.grid.addRow })).toBeNull();
  // Typing in the grid does nothing: no editor opens, nothing is pending.
  const cell = screen.getByTestId("grid");
  cell.focus();
  await userEvent.keyboard("hello{Enter}{Backspace}");
  expect(usePendingChanges.getState().tabs).toEqual({});
  expect(usePendingChanges.getState().editorOpen).toEqual({});
  press({ code: "KeyS", key: "s", ctrlKey: true });
  expect(commit).not.toHaveBeenCalled();
  // Only reads ever reach the backend.
  const called = Object.entries(vi.mocked(ipc))
    .filter(([, fn]) => typeof fn === "function" && "mock" in fn && (fn as { mock: { calls: unknown[] } }).mock.calls.length > 0)
    .map(([name]) => name);
  expect(called.every((n) => ["documentsPage", "documentsCount", "documentsFields", "documentsCancel", "documentGet"].includes(n))).toBe(
    true,
  );
});

test("Mod+I shows the selected document, read only", async () => {
  await setup();
  act(() => grid!.onSelectRow!(0));
  press({ code: "KeyI", key: "i", ctrlKey: true });
  const panel = await screen.findByRole("complementary", { name: S.detail.label });
  expect(panel).toHaveTextContent('"_id": 1');
  // The page carried the document: nothing else was asked.
  expect(ipc.documentGet).not.toHaveBeenCalled();
  expect(panel.querySelector("textarea, input:not([type=search]), [contenteditable=true]")).toBeNull();
  press({ code: "KeyI", key: "i", ctrlKey: true });
  expect(screen.queryByRole("complementary", { name: S.detail.label })).toBeNull();
});

test("deep_document_renders_lazily", async () => {
  // 100 levels: the grid gets the backend's cut cell; the document is deferred.
  let deep = "1";
  for (let i = 0; i < 100; i++) deep = `{"a":${deep}}`;
  const p = page(["_id", "a"], [[{ t: "int", v: 1 }, { t: "json", v: deep.slice(0, 200) }]], {
    docs: [{ ejson: null, size: 900_000 }],
    ids: ['{"$numberInt":"1"}'],
  });
  await setup(p);
  expect(grid?.data.rows[0][1]).toEqual({ t: "json", v: deep.slice(0, 200) });
  expect(ipc.documentGet).not.toHaveBeenCalled();
  expect(screen.queryByTestId("document-text")).toBeNull();
  let pretty = "1";
  for (let i = 0; i < 100; i++) pretty = `{\n"a": ${pretty}\n}`;
  vi.mocked(ipc.documentGet).mockResolvedValue(pretty);
  act(() => grid!.onSelectRow!(0));
  act(() => useChrome.getState().setRowDetails(true));
  await waitFor(() => expect(screen.getByTestId("document-text").textContent).toBe(pretty));
  expect(ipc.documentGet).toHaveBeenCalledTimes(1);
  expect(ipc.documentGet).toHaveBeenCalledWith("w1", orders, '{"$numberInt":"1"}', "relaxedJson");
});

test("a huge document is drawn cut and copied whole", async () => {
  const p = page(["_id"], [[{ t: "int", v: 1 }]], { docs: [{ ejson: null, size: 16 * 1024 * 1024 }] });
  await setup(p);
  const huge = `"${"x".repeat(DOCUMENT_RENDER_MAX + 5000)}"`;
  vi.mocked(ipc.documentGet).mockResolvedValue(huge);
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  act(() => grid!.onSelectRow!(0));
  act(() => useChrome.getState().setRowDetails(true));
  await waitFor(() => expect(screen.getByTestId("document-text").textContent).toHaveLength(DOCUMENT_RENDER_MAX));
  expect(screen.getByText(S.detail.cut(DOCUMENT_RENDER_MAX, huge.length))).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: S.detail.copy }));
  // userEvent's own pointer events may stand in its clipboard: the copy goes to ours.
  await waitFor(() => expect(writeText).toHaveBeenCalledWith(huge));
});

test("an _id the backend cannot load the document by shows its message", async () => {
  const p = page(["_id"], [[{ t: "text", v: "…" }]], { docs: [{ ejson: null, size: 600_000 }] });
  await setup(p);
  const message = "id: too large (1048577 bytes): this document cannot be loaded by its _id; filter on another field";
  vi.mocked(ipc.documentGet).mockRejectedValue({ kind: "invalid", message });
  act(() => grid!.onSelectRow!(0));
  act(() => useChrome.getState().setRowDetails(true));
  expect(await screen.findByText(S.detail.failed(message))).toBeInTheDocument();
});

test("cancel_button_cancels_running_page", async () => {
  await setup();
  const slow = deferred<DocumentPage>();
  vi.mocked(ipc.documentsPage).mockReturnValueOnce(slow.promise);
  const filter = inputView(S.fields.filter);
  typeIn(filter, "{slow: true}");
  await enter(filter);
  await userEvent.click(await screen.findByRole("button", { name: S.cancel }));
  expect(ipc.documentsCancel).toHaveBeenCalledWith("w1", orders);
  expect(await screen.findByText(S.cancelled)).toBeInTheDocument();
  await act(async () => slow.reject({ kind: "cancelled", message: "cancelled" }));
  // The page before stays.
  expect(grid?.data.rows).toBe(two.rows);
  expect(screen.queryByRole("button", { name: S.cancel })).toBeNull();
});

test("an error naming an input goes under it; any other goes on top, the text kept", async () => {
  await setup();
  vi.mocked(ipc.documentsPage).mockRejectedValueOnce({ kind: "invalid", message: "filter: $where is not allowed: it runs JavaScript on the server" });
  const filter = inputView(S.fields.filter);
  typeIn(filter, "{$where: 'x'}");
  await enter(filter);
  const under = await screen.findByText("filter: $where is not allowed: it runs JavaScript on the server");
  expect(inputView(S.fields.filter).contentDOM).toHaveAttribute("aria-describedby", under.id);
  expect(inputView(S.fields.filter).state.doc.toString()).toBe("{$where: 'x'}");
  vi.mocked(ipc.documentsPage).mockRejectedValueOnce({ kind: "invalid", message: "collection: a name cannot hold $" });
  await enter(filter);
  const alert = await screen.findByText("collection: a name cannot hold $");
  expect(alert.closest("[role=alert]")).toHaveTextContent(S.loadFailed);
  expect(screen.queryByText("filter: $where is not allowed: it runs JavaScript on the server")).toBeNull();
});

test("a page cut at its size cap and capped columns are said", async () => {
  await setup(page(["_id"], [[{ t: "int", v: 1 }]], { truncated: true, columnsCapped: true }));
  expect(screen.getByText(S.truncated(1))).toBeInTheDocument();
  expect(screen.getByText(S.columnsCapped)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: strings.grid.next })).not.toHaveAttribute("aria-disabled", "true");
});

test("server names and values reach the grid as they are", async () => {
  const values: CellValue[] = [
    { t: "bigInt", v: "9223372036854775807" },
    { t: "decimal", v: "0.1000000000000000000000000000000001" },
    { t: "text", v: '<img src=x onerror="alert(1)">' },
    { t: "json", v: '{"nested": [1, 2]}' },
    { t: "absent" },
  ];
  const ejson = '{\n  "__proto__": "<img src=x onerror=\\"alert(1)\\">"\n}';
  const odd = page(["__proto__", "constructor", "toString", "a.b", "$x"], [values], { docs: [{ ejson, size: 80 }] });
  await setup(odd);
  expect(grid?.data.columns.map((c) => c.name)).toEqual(["__proto__", "constructor", "toString", "a.b", "$x"]);
  // Never re-read: 64-bit integers and decimals stay the backend's exact text.
  expect(grid?.data.rows[0]).toBe(values);
  // The document's text is text: no markup of it is ever made.
  act(() => grid!.onSelectRow!(0));
  act(() => useChrome.getState().setRowDetails(true));
  expect(await screen.findByTestId("document-text")).toHaveTextContent('"__proto__": "<img src=x onerror=\\"alert(1)\\">"');
  expect(document.querySelector("img[src]")).toBeNull();
});

test("the result survives a tab switch", async () => {
  const r = await setup();
  r.unmount();
  grid = null;
  render(<DocumentTab workspaceId="w1" tabId="t1" object={orders} />);
  expect(grid!.data.rows).toBe(two.rows);
  expect(ipc.documentsPage).toHaveBeenCalledTimes(1);
});
