import { EditorView } from "@codemirror/view";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { CellValue, DocumentPage, DocumentQuery, ObjectRef } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { EMPTY_QUERY, useDocumentTabs } from "../../stores/documentTabs";
import { usePendingChanges } from "../../stores/pendingChanges";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { documentCapabilities, useWorkspaces } from "../../stores/workspaces";
import type { DataGridProps } from "../grid/DataGrid";
import { DOCUMENT_RENDER_MAX } from "../grid/RowDetailPanel";
import { DocumentTab, documentTotal } from "./DocumentTab";
import { within } from "@testing-library/react";
import type { CollectionInfo } from "../../lib/types";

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
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null });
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

test("history_popover_recalls_and_runs", async () => {
  useWorkspaces.setState({
    workspaces: [
      {
        id: "w1",
        connectionId: "c1",
        name: "Mongo",
        color: "swatch-1",
        envTag: "prod",
        dialect: null,
        kind: "mongoDb",
        capabilities: documentCapabilities,
        status: "connected",
        database: null,
        schemas: ["shop"],
        currentSchema: "shop",
        tabs: [],
        activeTabId: null,
        mru: [],
      },
    ],
    activeWorkspaceId: "w1",
  });
  await setup();
  // A query as the user typed it (spaces, quotes, numbers), as the backend stored it.
  const stored: DocumentQuery = { ...EMPTY_QUERY, filter: " {email: 'ann@example.com'} ", sort: "{ total: -1 }", limit: 5 };
  vi.mocked(ipc.mongoQueriesList).mockResolvedValue([{ id: 1, query: stored, favoriteName: null, usedAt: 1 }]);
  const again = page(["_id", "status", "total"], [[{ t: "text", v: "a" }, { t: "text", v: "paid" }, { t: "int", v: 10 }]]);
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(again);
  const history = screen.getByRole("button", { name: strings.queryHistory.button });
  await userEvent.click(history);
  expect(ipc.mongoQueriesList).toHaveBeenCalledWith("w1", "c1", "shop", "orders");
  await userEvent.click(await screen.findByRole("button", { name: /ann@example\.com/ }));
  // Run exactly as stored, and the bar shows exactly its texts.
  await waitFor(() => expect(grid?.data.rows).toBe(again.rows));
  expect(vi.mocked(ipc.documentsPage).mock.lastCall?.slice(0, 4)).toEqual(["w1", orders, stored, 0]);
  expect(inputView(S.fields.filter).state.doc.toString()).toBe(stored.filter);
  expect(inputView(S.fields.sort).state.doc.toString()).toBe(stored.sort);
  expect(screen.getByLabelText(S.fields.limit)).toHaveValue("5");
  expect(history).toHaveFocus();
  // Recalled as a Find of its texts: a stored number that is not a safe integer is the
  // bar's own error under its input, and nothing is sent.
  const calls = vi.mocked(ipc.documentsPage).mock.calls.length;
  vi.mocked(ipc.mongoQueriesList).mockResolvedValue([
    { id: 2, query: { ...EMPTY_QUERY, filter: "{a: 1}", skip: 2 ** 60 }, favoriteName: null, usedAt: 2 },
  ]);
  await userEvent.click(history);
  await userEvent.click(await screen.findByRole("button", { name: /\{a: 1\}/ }));
  expect(await screen.findByText(S.notCount("skip"))).toBeInTheDocument();
  expect(vi.mocked(ipc.documentsPage).mock.calls.length).toBe(calls);
  expect(inputView(S.fields.filter).state.doc.toString()).toBe("{a: 1}");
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
  // The backend's cap (the exact count threshold) reads "more than N"; another estimate "≈ N".
  expect(documentTotal({ t: "estimate", v: 50_000 }, 50_000, false)).toBe(S.countMoreThan(50_000));
  expect(documentTotal({ t: "estimate", v: 1234 }, 50_000, false)).toBe(`${strings.grid.estimatePrefix}1,234`);
  expect(documentTotal({ t: "exact", v: 50_000 }, 50_000, false)).toBe("50,000");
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
  // A name full of syntax is quoted: valid text.
  act(() => grid!.onSort!('a"b\n$where'));
  await waitFor(() => expect(vi.mocked(ipc.documentsPage).mock.lastCall?.[2].sort).toBe('{ "a\\"b\\n$where": 1 }'));
  // A name no key can stand for does not sort, and says why.
  const calls = vi.mocked(ipc.documentsPage).mock.calls.length;
  for (const name of ["$x", "", "bad\ud800", "a.b"]) {
    act(() => grid!.onSort!(name));
    expect(grid!.sortBlocked!(name)).toBe(S.notSortableMenu);
  }
  expect(vi.mocked(ipc.documentsPage).mock.calls.length).toBe(calls);
  expect(screen.getByText(S.notSortable("a.b"))).toBeInTheDocument();
  expect(grid!.sortBlocked!("total")).toBeNull();
  // The arrow still shows the sort the header wrote last.
  expect(grid?.sort).toEqual(['a"b\n$where', "asc"]);
});

test("no_edit_actions_on_documents", async () => {
  const commit = vi.spyOn(usePendingChanges.getState(), "commit");
  await setup();
  // A read-only grid: no editing hooks (no cell editor, no pending change), no row actions,
  // no row adding; its cell menu is the value menu (Task 8): reads and copies only, no copy
  // as INSERT, no foreign key.
  expect(grid?.editing).toBeUndefined();
  expect(grid?.onRowsAction).toBeUndefined();
  act(() => grid!.onContextMenu!(0, 1, 10, 10, null, [0, 1, 2]));
  const entries = screen.getAllByRole("menuitem").map((m) => m.textContent ?? "");
  expect(entries).toHaveLength(6);
  [
    S.valueMenu.filter,
    S.valueMenu.copyValue,
    S.valueMenu.copyPath,
    S.valueMenu.copyRelaxed,
    S.valueMenu.copyCanonical,
    S.valueMenu.copyShell,
  ].forEach((label, i) => expect(entries[i].startsWith(label)).toBe(true));
  await userEvent.keyboard("{Escape}");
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

test("R3: the count follows the backend, not the filter's text", async () => {
  vi.mocked(ipc.documentsCount).mockResolvedValue({ t: "estimate", v: 1234 });
  useDocumentTabs.getState().restore("t1", { ...EMPTY_QUERY, filter: "{}" });
  await setup();
  // `{}` is no filter to the backend: its metadata estimate, not a capped count.
  await waitFor(() => expect(screen.getByTestId("footer-range")).toHaveTextContent(S.footerRange(1, 2, "≈ 1,234")));
  expect(screen.getByTestId("footer-range").textContent).not.toMatch(/more than/);
});

test("a count at the backend's cap reads more than N, even without a filter (a view)", async () => {
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, pageSize: 300, exactCountThreshold: 50_000 } });
  vi.mocked(ipc.documentsCount).mockResolvedValue({ t: "estimate", v: 50_000 });
  await setup();
  await waitFor(() =>
    expect(screen.getByTestId("footer-range")).toHaveTextContent(S.footerRange(1, 2, S.countMoreThan(50_000))),
  );
});

test("a failed count says so with its reason; a stopped one says it stopped", async () => {
  vi.mocked(ipc.documentsCount).mockRejectedValueOnce({ kind: "query", message: "not authorized on shop to run this command (Unauthorized)" });
  const r = await setup();
  const footer = screen.getByTestId("footer-range");
  await waitFor(() => expect(footer).toHaveTextContent(S.countFailedNote(S.footerRange(1, 2, S.countNone))));
  expect(footer).toHaveAccessibleDescription(S.countFailedHint("not authorized on shop to run this command (Unauthorized)"));
  r.unmount();
  // A stopped count (Cancel while it ran) is said so, not "…" for ever.
  act(() => useDocumentTabs.getState().update("t1", () => ({ count: null, countState: "cancelled", countError: null })));
  render(<DocumentTab workspaceId="w1" tabId="t1" object={orders} />);
  expect(screen.getByTestId("footer-range")).toHaveTextContent(S.countCancelledNote(S.footerRange(1, 2, S.countNone)));
});

test("Cancel and Retry hand the focus to the filter when they go away", async () => {
  await setup();
  const slow = deferred<DocumentPage>();
  vi.mocked(ipc.documentsPage).mockReturnValueOnce(slow.promise);
  const filter = inputView(S.fields.filter);
  typeIn(filter, "{slow: true}");
  await enter(filter);
  const cancel = await screen.findByRole("button", { name: S.cancel });
  cancel.focus();
  // The page arrives while Cancel holds the focus: Cancel goes, the focus goes to the filter.
  await act(async () => slow.resolve(two));
  expect(screen.queryByRole("button", { name: S.cancel })).toBeNull();
  expect(inputView(S.fields.filter).contentDOM).toHaveFocus();
  vi.mocked(ipc.documentsPage).mockRejectedValueOnce({ kind: "query", message: "boom" });
  await enter(inputView(S.fields.filter));
  const retry = await screen.findByRole("button", { name: strings.grid.retry });
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(two);
  await userEvent.click(retry);
  await waitFor(() => expect(screen.queryByRole("button", { name: strings.grid.retry })).toBeNull());
  await waitFor(() => expect(inputView(S.fields.filter).contentDOM).toHaveFocus());
});

test("hidden and reordering characters of field names are shown as escapes", async () => {
  const name = "price\u202Esu";
  await setup(page(["_id", name], [[{ t: "int", v: 1 }, { t: "int", v: 2 }]]));
  // The name stays the key of sort and layout; only its text is escaped.
  expect(grid?.data.columns.map((c) => c.name)).toEqual(["_id", name]);
  expect(grid!.headerText!(name)).toBe("price\\xe2\\x80\\xaesu");
  await userEvent.click(screen.getByRole("button", { name: strings.grid.columns }));
  expect(screen.getByRole("checkbox", { name: "price\\xe2\\x80\\xaesu" })).toBeInTheDocument();
});

// ---- The Structure view (Task 10) ----

const C = strings.collectionStructure;
const structureInfo: CollectionInfo = {
  kind: "table",
  stats: { count: 2, size: 64, avgObjSize: 32, storageSize: 4096, nindexes: 1, totalIndexSize: 4096, capped: false },
  indexes: [
    {
      name: "_id_",
      keysEjson: '{"_id": 1}',
      kind: "regular",
      unique: false,
      sparse: false,
      hidden: false,
      ttlSeconds: null,
      partialFilterEjson: null,
      collationEjson: null,
      sizeBytes: 4096,
      ops: null,
      since: null,
      idIndex: true,
      cut: false,
    },
  ],
  indexesCapped: false,
  validatorEjson: null,
  validatorCut: false,
  validationLevel: null,
  validationAction: null,
  optionsEjson: "{}",
  optionsCut: false,
  viewOn: null,
  pipelineEjson: null,
  pipelineCut: false,
  unavailable: [{ part: "indexUsage", refused: true, message: "not authorized" }],
};

test("structure_view: Alt+2 shows the structure, Alt+1 the documents again", async () => {
  useChrome.setState({ tableViews: {} });
  vi.mocked(ipc.collectionInfo).mockResolvedValue(structureInfo);
  await setup();
  const tabs = screen.getByRole("tablist", { name: strings.grid.view.label });
  const [data, structure] = within(tabs).getAllByRole("tab");
  expect(data).toHaveAttribute("aria-selected", "true");
  expect(structure).toHaveAttribute("aria-keyshortcuts", "Alt+2");
  press({ code: "Digit2", key: "2", altKey: true });
  const table = await screen.findByRole("table", { name: C.indexes.table });
  expect(ipc.collectionInfo).toHaveBeenCalledExactlyOnceWith("w1", orders);
  expect(table).toHaveTextContent("_id_");
  expect(screen.getByText(C.indexes.usageRefused)).toBeInTheDocument();
  expect(structure).toHaveAttribute("aria-selected", "true");
  // Read only: no query bar, no grid, no page controls, no edit button.
  expect(screen.queryByTestId("grid")).toBeNull();
  expect(screen.queryByTestId("footer-range")).toBeNull();
  expect(screen.queryByRole("button", { name: strings.grid.next })).toBeNull();
  // The toolbar's Reload reads the structure again, not the page.
  const pages = vi.mocked(ipc.documentsPage).mock.calls.length;
  act(() => useChrome.getState().requestReload("t1"));
  await waitFor(() => expect(ipc.collectionInfo).toHaveBeenCalledTimes(2));
  expect(ipc.documentsPage).toHaveBeenCalledTimes(pages);
  // Back to the documents: the page is still there, nothing was cancelled.
  press({ code: "Digit1", key: "1", altKey: true });
  await waitFor(() => expect(grid?.data.rows).toBe(two.rows));
  expect(ipc.documentsCancel).not.toHaveBeenCalled();
  useChrome.setState({ tableViews: {} });
});

test("the sidebar's Open structure shows the structure of the tab", async () => {
  useChrome.setState({ tableViews: {} });
  vi.mocked(ipc.collectionInfo).mockResolvedValue(structureInfo);
  await setup();
  act(() => useChrome.getState().setTableView("t1", "structure"));
  await screen.findByRole("table", { name: C.indexes.table });
  // Alt+3 (a table's Index view) shows the structure too: the indexes are there.
  act(() => useChrome.getState().setTableView("t1", "index"));
  expect(screen.getByRole("table", { name: C.indexes.table })).toBeInTheDocument();
  // Arrows move along the switch.
  const [data, structure] = within(screen.getByRole("tablist", { name: strings.grid.view.label })).getAllByRole("tab");
  structure.focus();
  await userEvent.keyboard("{ArrowLeft}");
  expect(data).toHaveAttribute("aria-selected", "true");
  expect(data).toHaveFocus();
  useChrome.setState({ tableViews: {} });
});

// ---- JSON and tree views, value menu (Task 8) ----

const M = S.valueMenu;
const paidDocs = page(
  ["_id", "status", "total"],
  [
    [{ t: "int", v: 1 }, { t: "text", v: "paid" }, { t: "text", v: "9007199254740993" }],
    [{ t: "int", v: 2 }, { t: "absent" }, { t: "int", v: 20 }],
  ],
  {
    docs: [
      { ejson: '{\n  "_id": 1,\n  "status": "paid",\n  "total": 9007199254740993\n}', size: 60 },
      { ejson: '{\n  "_id": 2,\n  "total": 20\n}', size: 30 },
    ],
  },
);

test("switching_views_keeps_page_and_query: Table / JSON / Tree, kept per tab, beside Data / Structure", async () => {
  useChrome.setState({ tableViews: {} });
  useDocumentTabs.setState({ docViews: {} });
  vi.mocked(ipc.collectionInfo).mockResolvedValue(structureInfo);
  await setup(paidDocs);
  const user = userEvent.setup();
  const views = screen.getByRole("radiogroup", { name: S.viewMode.label });
  const [table, json, tree] = within(views).getAllByRole("radio");
  expect(table).toHaveAttribute("aria-checked", "true");
  expect(screen.getByRole("button", { name: strings.grid.columns })).toBeInTheDocument();
  await user.click(json);
  expect(screen.getByRole("region", { name: S.json.label })).toBeInTheDocument();
  expect(screen.queryByTestId("grid")).toBeNull();
  // The Columns popover is the grid's: not in the other views.
  expect(screen.queryByRole("button", { name: strings.grid.columns })).toBeNull();
  // Arrow keys move along the group.
  await user.keyboard("{ArrowRight}");
  expect(tree).toHaveAttribute("aria-checked", "true");
  expect(tree).toHaveFocus();
  expect(screen.getByRole("tree", { name: S.tree.label })).toBeInTheDocument();
  expect(useDocumentTabs.getState().docViews.t1).toBe("tree");
  // Alt+2, Alt+1: back in the tree.
  press({ code: "Digit2", key: "2", altKey: true });
  await screen.findByRole("table", { name: C.indexes.table });
  expect(screen.queryByRole("radiogroup", { name: S.viewMode.label })).toBeNull();
  press({ code: "Digit1", key: "1", altKey: true });
  expect(await screen.findByRole("tree", { name: S.tree.label })).toBeInTheDocument();
  // The same page throughout: no query was run again.
  expect(ipc.documentsPage).toHaveBeenCalledTimes(1);
  await user.keyboard("{Home}");
  useChrome.setState({ tableViews: {} });
  useDocumentTabs.setState({ docViews: {} });
});

test("docs.cycleView (#738): Alt+V cycles Table / JSON / Tree, announces the view, moves the focus to it", async () => {
  useChrome.setState({ tableViews: {} });
  useDocumentTabs.setState({ docViews: {} });
  await setup(paidDocs);
  const views = screen.getByRole("radiogroup", { name: S.viewMode.label });
  const [table, json, tree] = within(views).getAllByRole("radio");
  // The hint of each segment and its aria-keyshortcuts show the live key.
  expect(table).toHaveAttribute("aria-keyshortcuts", "Alt+V");
  press({ code: "KeyV", key: "v", altKey: true });
  expect(json).toHaveAttribute("aria-checked", "true");
  expect(json).toHaveFocus();
  expect(screen.getByRole("region", { name: S.json.label })).toBeInTheDocument();
  expect(await screen.findByText(S.viewMode.shown(S.viewMode.json))).toBeInTheDocument();
  press({ code: "KeyV", key: "v", altKey: true });
  expect(tree).toHaveAttribute("aria-checked", "true");
  expect(await screen.findByText(S.viewMode.shown(S.viewMode.tree))).toBeInTheDocument();
  press({ code: "KeyV", key: "v", altKey: true });
  expect(table).toHaveAttribute("aria-checked", "true");
  expect(await screen.findByText(S.viewMode.shown(S.viewMode.table))).toBeInTheDocument();
  expect(useDocumentTabs.getState().docViews.t1).toBeUndefined();
  // The same page throughout.
  expect(ipc.documentsPage).toHaveBeenCalledTimes(1);
  useDocumentTabs.setState({ docViews: {} });
});

test("docs.cycleView (#738): inert in the filter field, and in the Structure view", async () => {
  useChrome.setState({ tableViews: {} });
  useDocumentTabs.setState({ docViews: {} });
  vi.mocked(ipc.collectionInfo).mockResolvedValue(structureInfo);
  await setup(paidDocs);
  // jsdom has no isContentEditable (the bar's CodeMirror inputs): a plain text field stands in.
  const field = document.body.appendChild(document.createElement("input"));
  field.focus();
  act(() => {
    field.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, code: "KeyV", key: "v", altKey: true }));
  });
  field.remove();
  expect(useDocumentTabs.getState().docViews.t1).toBeUndefined();
  press({ code: "Digit2", key: "2", altKey: true });
  await screen.findByRole("table", { name: C.indexes.table });
  press({ code: "KeyV", key: "v", altKey: true });
  expect(useDocumentTabs.getState().docViews.t1).toBeUndefined();
  useChrome.setState({ tableViews: {} });
});

test("filter_by_value_appends_condition_and_runs: from a table cell's menu, through the bar's Find", async () => {
  useDocumentTabs.setState({ docViews: {} });
  await setup(paidDocs);
  const user = userEvent.setup();
  typeIn(inputView(S.fields.filter), "{total: {$gt: 5}}");
  vi.mocked(ipc.documentsFilterWith).mockResolvedValue('{"total": {"$gt": 5}, "status": "paid"}');
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(paidDocs);
  act(() => grid!.onContextMenu!(0, 1, 10, 10, null, [0, 1, 2]));
  expect(screen.getByRole("menu", { name: M.label("status") })).toBeInTheDocument();
  await user.click(screen.getByRole("menuitem", { name: M.filter }));
  // The bar's filter as typed, the path, the value's Extended JSON: the backend writes the filter.
  expect(ipc.documentsFilterWith).toHaveBeenCalledWith("{total: {$gt: 5}}", ["status"], '"paid"');
  await waitFor(() => expect(ipc.documentsPage).toHaveBeenCalledTimes(2));
  const sent = vi.mocked(ipc.documentsPage).mock.calls[1][2] as DocumentQuery;
  expect(sent.filter).toBe('{"total": {"$gt": 5}, "status": "paid"}');
  await waitFor(() => expect(inputView(S.fields.filter).state.doc.toString()).toBe('{"total": {"$gt": 5}, "status": "paid"}'));
  // An Int64 past 2^53 goes with its digits.
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(paidDocs);
  act(() => grid!.onContextMenu!(0, 2, 10, 10, null, [0, 1, 2]));
  await user.click(screen.getByRole("menuitem", { name: M.filter }));
  expect(ipc.documentsFilterWith).toHaveBeenLastCalledWith(expect.any(String), ["total"], "9007199254740993");
  // A refusal of the backend shows under the filter, nothing runs.
  await waitFor(() => expect(ipc.documentsPage).toHaveBeenCalledTimes(3));
  vi.mocked(ipc.documentsFilterWith).mockRejectedValueOnce({ kind: "invalid", message: "filter: cannot filter on this value: too deep" });
  act(() => grid!.onContextMenu!(0, 1, 10, 10, null, [0, 1, 2]));
  await user.click(screen.getByRole("menuitem", { name: M.filter }));
  expect(await screen.findByText("filter: cannot filter on this value: too deep")).toBeInTheDocument();
  expect(ipc.documentsPage).toHaveBeenCalledTimes(3);
  // An absent field: off, and why.
  act(() => grid!.onContextMenu!(1, 1, 10, 10, null, [0, 1, 2]));
  expect(screen.getByRole("menuitem", { name: M.filterOff(M.noValue) })).toHaveAttribute("aria-disabled", "true");
});

test("the tree's value menu filters too, and copies the raw value", async () => {
  useDocumentTabs.setState({ docViews: { t1: "tree" } });
  await setup(paidDocs).catch(() => undefined);
  const user = userEvent.setup();
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  await user.click(await screen.findByRole("treeitem", { name: new RegExp(`^${S.tree.document(1)} `) }));
  const total = screen.getByRole("treeitem", { name: /^total 9007199254740993 Int64$/ });
  total.focus();
  await user.keyboard("{Shift>}{F10}{/Shift}");
  await user.click(screen.getByRole("menuitem", { name: M.copyValue }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith("9007199254740993"));
  expect(await screen.findByText(M.copied)).toBeInTheDocument();
  useDocumentTabs.setState({ docViews: {} });
});

test("#555: Retry after a failed Next page asks for that page again, not the bar's text from the start", async () => {
  await setup(page(["_id"], [[{ t: "int", v: 1 }]], { truncated: true }));
  vi.mocked(ipc.documentsPage).mockRejectedValueOnce({ kind: "query", message: "server selection timeout" });
  await userEvent.click(screen.getByRole("button", { name: strings.grid.next }));
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent("server selection timeout");
  expect(alert).not.toHaveTextContent(S.retryOldQuery);
  // The bar now says something else: Retry does not run it, and the error says so.
  typeIn(inputView(S.fields.filter), "{other: 1}");
  await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent(S.retryOldQuery));
  vi.mocked(ipc.documentsPage).mockResolvedValueOnce(two);
  await userEvent.click(within(alert).getByRole("button", { name: strings.grid.retry }));
  await waitFor(() => expect(grid?.data.rows).toBe(two.rows));
  expect(vi.mocked(ipc.documentsPage).mock.calls[2]).toEqual(["w1", orders, EMPTY_QUERY, 1, 300, ["_id"]]);
  expect(inputView(S.fields.filter).state.doc.toString()).toBe("{other: 1}");
});
