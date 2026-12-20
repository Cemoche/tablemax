import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR, TIP_KEY_ATTR, TIP_OVERFLOW_ATTR } from "../../lib/tooltip";
import type { Capabilities, SchemaGraph } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { useDiagramGraphs } from "../../stores/diagramGraphs";
import {
  DIAGRAM_LAYOUT_SAVE_MS,
  DIAGRAM_LAYOUTS_KEY,
  diagramLayoutKey,
  flushDiagramLayouts,
  useDiagramLayouts,
} from "../../stores/diagramLayouts";
import { useDiagramViews } from "../../stores/diagramViews";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import {
  type Workspace,
  documentCapabilities,
  keyValueCapabilities,
  sqlCapabilities,
  useWorkspaces,
} from "../../stores/workspaces";
import { PaneContext } from "../workspace/paneContext";
import { type CanvasTestEnv, installCanvasEnv } from "./canvasTestEnv";
import { DiagramTab, type DiagramTabData } from "./DiagramTab";
import type { LayoutResult } from "./layout";
import { buildModel } from "./model";
import { runLayout } from "./runLayout";
import { buildScene } from "./scene";
import type { Point } from "./types";
import { MAX_MESSAGE_CHARS } from "./useSchemaGraph";
import { toScreen } from "./viewport";

vi.mock("../../lib/ipc");
// The real layout (on the main thread: jsdom has no Worker) and scene, watched.
vi.mock("./runLayout", async (importOriginal) => {
  const m = await importOriginal<typeof import("./runLayout")>();
  return { runLayout: vi.fn(m.runLayout) };
});
vi.mock("./model", async (importOriginal) => {
  const m = await importOriginal<typeof import("./model")>();
  return { ...m, buildModel: vi.fn(m.buildModel) };
});
vi.mock("./scene", async (importOriginal) => {
  const m = await importOriginal<typeof import("./scene")>();
  return { ...m, buildScene: vi.fn(m.buildScene) };
});

const S = strings.diagram.tab;
const C = strings.diagram.canvas;
const L = strings.diagram.layout;
const DIAGRAMS: Capabilities = { ...sqlCapabilities("postgres"), diagrams: true };
const TAB: DiagramTabData = { id: "d1", kind: "diagram", title: S.title("public"), schema: "public" };

const ws = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  kind: "postgres",
  capabilities: DIAGRAMS,
  status: "connected",
  database: "app",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [TAB],
  activeTabId: "d1",
  mru: ["d1"],
  ...over,
});

const graph = (tables: number, links: number): SchemaGraph => ({
  schema: "public",
  tables: Array.from({ length: tables }, (_, i) => ({ name: `t${i}`, columns: [], primaryKey: [], uniqueKeys: [] })),
  links: Array.from({ length: links }, (_, i) => ({
    name: `fk${i}`,
    table: "t0",
    columns: ["a"],
    refSchema: null,
    refTable: "t1",
    refColumns: ["id"],
    onUpdate: "NO ACTION",
    onDelete: "NO ACTION",
  })),
  notes: [],
});

function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** Every call that would reach the backend from the tab. */
const backendCalls = () =>
  [ipc.sqlSessionOpen, ipc.schemaGraph, ipc.sqlCancel, ipc.sqlSessionClose].reduce(
    (n, fn) => n + vi.mocked(fn).mock.calls.length,
    0,
  );

const status = () => screen.getByRole("status");
const button = (name: string) => screen.getByRole("button", { name });

let env: CanvasTestEnv;

beforeEach(() => {
  vi.resetAllMocks();
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  // An 800 × 600 canvas whose frames run when the test says so.
  env = installCanvasEnv();
  onTestFinished(() => env.restore());
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS });
  useChrome.setState(useChrome.getInitialState());
  useDiagramGraphs.setState({ tabs: {} });
  useDiagramViews.setState({ views: new Map() });
  useDiagramLayouts.setState({ layouts: new Map() });
  flushDiagramLayouts();
  localStorage.clear();
  let n = 0;
  vi.mocked(ipc.sqlSessionOpen).mockImplementation(async () => `s${++n}`);
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph(12, 5));
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  vi.mocked(ipc.sqlCancel).mockResolvedValue(undefined);
});

test("loading_shows_cancel", async () => {
  const read = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValue(read.promise);
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  // Progress in a status region from the first paint, with its Cancel.
  expect(status()).toHaveTextContent(S.reading);
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledWith("s1", "public"));
  await user.click(button(S.cancel));
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  await waitFor(() => expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1"));
  expect(status()).toHaveTextContent(S.cancelled);
  expect(screen.queryByRole("alert")).toBeNull();
  // The same button is now Retry, and kept the focus.
  expect(button(S.retry)).toHaveFocus();
  expect(screen.queryByRole("button", { name: S.cancel })).toBeNull();
  // The cancelled read's late answer changes nothing.
  await act(async () => read.resolve(graph(3, 1)));
  expect(status()).toHaveTextContent(S.cancelled);
  // Retry reads again, on a new session.
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph(12, 5));
  await user.click(button(S.retry));
  await waitFor(() => expect(status()).toHaveTextContent(S.counts(12, 5)));
  expect(ipc.schemaGraph).toHaveBeenLastCalledWith("s2", "public");
});

test("counts_after_load", async () => {
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await waitFor(() => expect(status()).toHaveTextContent("12 tables · 5 relationships"));
  expect(S.counts(1, 1)).toBe("1 table · 1 relationship");
  expect(S.counts(2000, 0)).toBe("2,000 tables · 0 relationships");
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.queryByRole("button", { name: S.cancel })).toBeNull();
  // The session it read on is closed; nothing else was asked.
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  expect(backendCalls()).toBe(3);
  // The diagram replaces the counts' button: the toolbar's Refresh reads again, the counts
  // follow, and the focus comes back to Refresh once the diagram is back.
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph(13, 5));
  await userEvent.setup().click(button(C.refresh));
  await waitFor(() => expect(status()).toHaveTextContent(S.counts(13, 5)));
  await waitFor(() => expect(button(C.refresh)).toHaveFocus());
});

test("error_and_retry", async () => {
  vi.mocked(ipc.schemaGraph).mockRejectedValue({ kind: "notFound", message: "schema public not found" });
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  // The backend's message as it is.
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent("schema public not found");
  expect(status()).toHaveTextContent("");
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  // No loop: the error stays until the user retries.
  await act(async () => {});
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph(2, 1));
  await userEvent.setup().click(button(S.retry));
  await waitFor(() => expect(status()).toHaveTextContent(S.counts(2, 1)));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(2);
});

test("too_many_tables_message", async () => {
  // The cap is the backend's, checked before it reads the columns: its message is shown as it is.
  const message = "schema big has more than 2000 tables; diagrams show up to 2000";
  vi.mocked(ipc.schemaGraph).mockRejectedValue({ kind: "invalid", message });
  render(<DiagramTab workspace={ws()} tab={{ ...TAB, schema: "big" }} />);
  expect(await screen.findByRole("alert")).toHaveTextContent(message);
  expect(button(S.retry)).toBeInTheDocument();
  expect(ipc.schemaGraph).toHaveBeenCalledWith("s1", "big");
});

test("a name of any length in an error is text, cut with the whole of it in the tooltip", async () => {
  const name = `<img src=x onerror=alert(1)>${"n".repeat(MAX_MESSAGE_CHARS * 2)}`;
  vi.mocked(ipc.schemaGraph).mockRejectedValue({ kind: "notFound", message: `schema ${name} not found` });
  render(<DiagramTab workspace={ws()} tab={{ ...TAB, schema: name }} />);
  const alert = await screen.findByRole("alert");
  // A text node: no element comes out of a name.
  expect(alert.children).toHaveLength(0);
  expect(document.querySelector("img")).toBeNull();
  expect(alert.textContent).toContain("<img src=x onerror=alert(1)>");
  // Bounded in the page, clamped on screen, read whole (what is kept of it) in its tooltip.
  expect(Array.from(alert.textContent ?? "")).toHaveLength(MAX_MESSAGE_CHARS + 1);
  expect(alert.className).toContain("line-clamp-3");
  expect(alert.getAttribute(TIP_ATTR)).toBe(alert.textContent);
  expect(alert.hasAttribute(TIP_OVERFLOW_ATTR)).toBe(true);
});

test("a restored tab on a connection without diagrams says so and asks the backend nothing", async () => {
  // A connection that reports no diagrams, another driver (documents, keys, a SQL engine with no
  // schema graph reader: SQL Server, by its dialect alone).
  const without: Partial<Workspace>[] = [
    { capabilities: { ...DIAGRAMS, diagrams: false } },
    { dialect: null, kind: "mongoDb", capabilities: documentCapabilities },
    { dialect: null, kind: "redis", capabilities: keyValueCapabilities },
    { dialect: "sqlServer", kind: "sqlServer", capabilities: undefined },
  ];
  for (const over of without) {
    const view = render(<DiagramTab workspace={ws(over)} tab={TAB} />);
    expect(screen.getByText(S.unavailable)).toBeInTheDocument();
    expect(screen.queryByRole("button")).toBeNull();
    expect(screen.queryByRole("status")).toBeNull();
    // A reload request reads nothing either.
    act(() => useChrome.getState().requestReload("d1"));
    await act(async () => {});
    view.unmount();
  }
  expect(backendCalls()).toBe(0);
});

test("a workspace that is not connected shows nothing of its own and asks the backend nothing", async () => {
  for (const s of ["disconnected", "connecting"] as const) {
    const view = render(<DiagramTab workspace={ws({ id: "restored:1", status: s })} tab={TAB} />);
    expect(view.container).toBeEmptyDOMElement();
    act(() => useChrome.getState().requestReload("d1"));
    await act(async () => {});
    view.unmount();
  }
  expect(backendCalls()).toBe(0);
});

test("the capability going away gives the read up; coming back reads again", async () => {
  const read = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValueOnce(read.promise);
  const view = render(<DiagramTab workspace={ws()} tab={TAB} />);
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(1));
  view.rerender(<DiagramTab workspace={ws({ capabilities: { ...DIAGRAMS, diagrams: false } })} tab={TAB} />);
  expect(screen.getByText(S.unavailable)).toBeInTheDocument();
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  await waitFor(() => expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1"));
  view.rerender(<DiagramTab workspace={ws()} tab={TAB} />);
  await waitFor(() => expect(status()).toHaveTextContent(S.counts(12, 5)));
});

test("the toolbar's reload request reads the tab again; the Reload button shows its key in the focused pane only", async () => {
  const view = render(
    <PaneContext.Provider value={{ focused: true }}>
      <DiagramTab workspace={ws()} tab={TAB} />
    </PaneContext.Provider>,
  );
  await waitFor(() => expect(status()).toHaveTextContent(S.counts(12, 5)));
  expect(button(C.refresh).getAttribute(TIP_KEY_ATTR)).toBe("Ctrl+R");
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph(1, 0));
  act(() => useChrome.getState().requestReload("d1"));
  await waitFor(() => expect(status()).toHaveTextContent(S.counts(1, 0)));
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(2);
  // Another tab's request is not this one's.
  act(() => useChrome.getState().requestReload("other"));
  await act(async () => {});
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(2);
  view.rerender(
    <PaneContext.Provider value={{ focused: false }}>
      <DiagramTab workspace={ws()} tab={TAB} />
    </PaneContext.Provider>,
  );
  expect(button(C.refresh).hasAttribute(TIP_KEY_ATTR)).toBe(false);
  expect(button(C.refresh).getAttribute(TIP_ATTR)).toBe(C.refreshHint);
  // Its own button still acts on its own tab.
  await userEvent.setup().click(button(C.refresh));
  await waitFor(() => expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(3));
});

// ---- The canvas (Task 9) ----

const column = (name: string, nullable = false) => ({ name, typeName: "integer", nullable });

/** orders → users, orders → billing.accounts (another schema), users → gone (missing). */
const richGraph = (names: { orders?: string; users?: string } = {}): SchemaGraph => {
  const orders = names.orders ?? "orders";
  const users = names.users ?? "users";
  const link = (name: string, table: string, refSchema: string | null, refTable: string) => ({
    name,
    table,
    columns: [table === orders ? "user_id" : "id"],
    refSchema,
    refTable,
    refColumns: ["id"],
    onUpdate: "NO ACTION",
    onDelete: "NO ACTION",
  });
  return {
    schema: "public",
    tables: [
      { name: orders, columns: [column("id"), column("user_id"), column("note", true), column("total", true)], primaryKey: ["id"], uniqueKeys: [] },
      { name: users, columns: [column("id")], primaryKey: ["id"], uniqueKeys: [] },
    ],
    links: [link("fk_user", orders, null, users), link("fk_acct", orders, "billing", "accounts"), link("fk_gone", users, null, "gone")],
    notes: [],
  };
};

const area = () => screen.getByRole("listbox", { name: /^Diagram of schema / });
const viewOf = () => useDiagramViews.getState().getView("d1");
const frame = () => act(() => void env.flush());

/** Waits for the canvas, then runs its first frame (the fit). */
async function shown() {
  await waitFor(() => expect(area()).toBeInTheDocument());
  frame();
  expect(viewOf().viewport).not.toBeNull();
}

/** Where a table's header is on screen. */
function headerOf(id: string): Point {
  const { layout, viewport } = viewOf();
  const p = layout!.positions[id];
  const size = layout!.sizes.get(id)!;
  return toScreen(viewport!, { x: p.x + size.w / 2, y: p.y + 10 });
}

const nodeId = (kind: "external" | "missing") => viewOf().layout!.model.nodes.find((n) => n.kind === kind)!.id;

function deferredLayout() {
  const runs: { resolve: (r: LayoutResult) => void; reject: (e: unknown) => void; signal: AbortSignal }[] = [];
  vi.mocked(runLayout).mockImplementation(
    (_input, signal) => new Promise<LayoutResult>((resolve, reject) => runs.push({ resolve, reject, signal })),
  );
  return runs;
}

test("double_click_opens_the_data_tab", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(richGraph());
  const openTableTab = vi.fn();
  const original = useWorkspaces.getState().openTableTab;
  useWorkspaces.setState({ openTableTab });
  onTestFinished(() => useWorkspaces.setState({ openTableTab: original }));
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  // A table of the schema: its data tab, pinned (no preview option).
  const orders = headerOf("orders");
  fireEvent.doubleClick(area(), { clientX: orders.x, clientY: orders.y, button: 0 });
  expect(openTableTab).toHaveBeenLastCalledWith("w1", { schema: "public", name: "orders" });
  // A table of another schema (a ghost): its own schema.
  const other = headerOf(nodeId("external"));
  fireEvent.doubleClick(area(), { clientX: other.x, clientY: other.y, button: 0 });
  expect(openTableTab).toHaveBeenLastCalledWith("w1", { schema: "billing", name: "accounts" });
  // A table that does not exist opens nothing.
  const gone = headerOf(nodeId("missing"));
  fireEvent.doubleClick(area(), { clientX: gone.x, clientY: gone.y, button: 0 });
  expect(openTableTab).toHaveBeenCalledTimes(2);
  // Enter on the selected table, and the toolbar's Open Data, do the same.
  const users = headerOf("users");
  fireEvent.pointerDown(area(), { clientX: users.x, clientY: users.y, button: 0, buttons: 1, pointerId: 1 });
  fireEvent.pointerUp(area(), { clientX: users.x, clientY: users.y, button: 0, buttons: 0, pointerId: 1 });
  expect(viewOf().selected).toBe("users");
  expect(area()).toHaveFocus();
  fireEvent.keyDown(area(), { key: "Enter" });
  expect(openTableTab).toHaveBeenLastCalledWith("w1", { schema: "public", name: "users" });
  await userEvent
    .setup()
    .click(within(screen.getByRole("toolbar", { name: C.toolbar })).getByRole("button", { name: `${C.openData}${C.openDataOf("users")}` }));
  expect(openTableTab).toHaveBeenCalledTimes(4);
});

test("laying_out_state_is_shown", async () => {
  const runs = deferredLayout();
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await waitFor(() => expect(status()).toHaveTextContent(C.layingOut));
  // No canvas under it, and the layout can be stopped.
  expect(screen.queryByRole("listbox", { name: /^Diagram of schema / })).toBeNull();
  await user.click(button(S.cancel));
  expect(runs[0].signal.aborted).toBe(true);
  expect(status()).toHaveTextContent(C.layoutCancelled);
  expect(button(S.retry)).toHaveFocus();
  // Nothing was read again: Retry lays the same graph out.
  await user.click(button(S.retry));
  expect(status()).toHaveTextContent(C.layingOut);
  expect(ipc.schemaGraph).toHaveBeenCalledTimes(1);
  const positions: LayoutResult["positions"] = Object.create(null);
  for (let i = 0; i < 12; i++) positions[`t${i}`] = { x: i * 200, y: 0 };
  await act(async () => runs[1].resolve({ positions, stats: { components: 1, layers: 1, dummies: 0 } }));
  expect(status()).toHaveTextContent(S.counts(12, 5));
  expect(area()).toBeInTheDocument();
  // The focus that was on the state's button went to the canvas, in this tab.
  expect(area()).toHaveFocus();
});

test("a_layout_that_fails_is_an_error_with_retry", async () => {
  // A worker that died, or a graph it could not be sent (#446): runLayout rejects.
  vi.mocked(runLayout).mockRejectedValueOnce(new DOMException("could not be cloned", "DataCloneError"));
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  expect(await screen.findByRole("alert")).toHaveTextContent(C.layoutFailed);
  expect(screen.queryByRole("listbox", { name: /^Diagram of schema / })).toBeNull();
  await userEvent.setup().click(button(S.retry));
  await waitFor(() => expect(area()).toBeInTheDocument());
  expect(screen.queryByRole("alert")).toBeNull();
  expect(runLayout).toHaveBeenCalledTimes(2);
});

test("an_empty_schema_says_so", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph(0, 0));
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await waitFor(() => expect(status()).toHaveTextContent(C.empty));
  expect(screen.queryByRole("listbox", { name: /^Diagram of schema / })).toBeNull();
  expect(runLayout).not.toHaveBeenCalled();
  expect(button(S.reload)).toBeInTheDocument();
});

test("no_state_leaves_a_canvas_under_it", async () => {
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  // Reading again: the old diagram goes.
  const reread = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValue(reread.promise);
  await userEvent.setup().click(button(C.refresh));
  expect(status()).toHaveTextContent(S.reading);
  expect(document.querySelector("canvas")).toBeNull();
  expect(screen.queryByRole("toolbar")).toBeNull();
  // A failed reread keeps the last graph but shows only its error.
  await act(async () => reread.reject({ kind: "io", message: "gone away" }));
  expect(screen.getByRole("alert")).toHaveTextContent("gone away");
  expect(document.querySelector("canvas")).toBeNull();
});

test("keys_only_resizes_the_boxes", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(richGraph());
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  const full = viewOf().layout!.sizes.get("orders")!;
  await user.click(button(C.keysOnly));
  await waitFor(() => expect(button(C.keysOnly)).toHaveAttribute("aria-pressed", "true"));
  const keys = viewOf().layout!.sizes.get("orders")!;
  // note and total become one "+ 2 more columns" row.
  expect(keys.h).toBeLessThan(full.h);
  expect(viewOf().keysOnly).toBe(true);
  // Laid out again for the new boxes, the focus back on the toggle.
  expect(runLayout).toHaveBeenCalledTimes(2);
  expect(button(C.keysOnly)).toHaveFocus();
  // Nothing was read again.
  expect(ipc.schemaGraph).toHaveBeenCalledTimes(1);
});

test("a_tab_switch_keeps_the_layout_the_moves_and_the_view", async () => {
  const user = userEvent.setup();
  const view = render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  // Moved, zoomed, then the tab is left ("Open Data", another tab) and shown again.
  await user.click(button(C.zoomIn));
  const zoomed = viewOf().viewport;
  expect(zoomed?.zoom).toBeGreaterThan(0);
  const layout = viewOf().layout;
  view.unmount();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  // Shown at once: no read, no layout, the same view.
  expect(area()).toBeInTheDocument();
  expect(ipc.schemaGraph).toHaveBeenCalledTimes(1);
  expect(runLayout).toHaveBeenCalledTimes(1);
  frame();
  expect(viewOf().viewport).toBe(zoomed);
  expect(viewOf().layout).toBe(layout);
  expect(button(C.zoomReset(C.zoomPercent(zoomed!.zoom)))).toBeInTheDocument();
});

test("a_drag_rebuilds_the_scene_once_at_the_drop", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(richGraph({ orders: "__proto__", users: "constructor" }));
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  const before = viewOf().layout!.positions;
  const start = headerOf("__proto__");
  vi.mocked(buildScene).mockClear();
  const at = (i: number) => ({ clientX: start.x + i * 2, clientY: start.y + i, pointerId: 1, button: 0, buttons: 1 });
  fireEvent.pointerDown(area(), at(0));
  for (let i = 1; i <= 100; i++) {
    fireEvent.pointerMove(area(), at(i));
    if (i % 10 === 0) frame();
  }
  expect(buildScene).not.toHaveBeenCalled();
  fireEvent.pointerUp(area(), { ...at(100), buttons: 0 });
  // Committed once: one new positions object, this table moved, the others as they were.
  expect(buildScene).toHaveBeenCalledTimes(1);
  const after = viewOf().layout!.positions;
  expect(Object.getPrototypeOf(after)).toBeNull();
  expect(after.__proto__).not.toEqual(before.__proto__);
  expect(after.constructor).toEqual(before.constructor);
  expect(Object.keys(after).sort()).toEqual(Object.keys(before).sort());
  // Not selected by the drag.
  expect(viewOf().selected).toBeNull();
});

test("panning_dragging_hovering_and_keys_never_rebuild_the_model", async () => {
  // #535: the model is made once per graph read; nothing the user does on the canvas
  // (pan, drag and drop, hover, keyboard focus and moves, zoom) builds it again.
  vi.mocked(ipc.schemaGraph).mockResolvedValue(richGraph());
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  vi.mocked(buildModel).mockClear();
  const start = headerOf("orders");
  const at = (i: number, buttons = 1, button = 0) => ({ clientX: start.x + i, clientY: start.y + i, pointerId: 1, button, buttons });
  // (a) 60 pan frames, with the middle button.
  fireEvent.pointerDown(area(), at(0, 4, 1));
  for (let i = 1; i <= 60; i++) {
    fireEvent.pointerMove(area(), at(-i, 4, 1));
    frame();
  }
  fireEvent.pointerUp(area(), at(-60, 0, 1));
  // (b) a drag of 60 frames, dropped (the drop commits the positions once).
  const header = headerOf("orders");
  const drag = (i: number, buttons = 1) => ({ clientX: header.x + i * 2, clientY: header.y + i, pointerId: 1, button: 0, buttons });
  fireEvent.pointerDown(area(), drag(0));
  for (let i = 1; i <= 60; i++) {
    fireEvent.pointerMove(area(), drag(i));
    frame();
  }
  fireEvent.pointerUp(area(), drag(60, 0));
  frame();
  // (c) hover, on and off the tables, 20 times.
  for (let i = 0; i < 20; i++) {
    const p = i % 2 === 0 ? headerOf("users") : { x: 2, y: 2 };
    fireEvent.pointerMove(area(), { clientX: p.x, clientY: p.y, pointerId: 1, button: 0, buttons: 0 });
    frame();
  }
  // (d) 20 keyboard moves: focus moves and Shift + arrow table moves.
  act(() => area().focus());
  const keys = ["ArrowRight", "ArrowLeft", "ArrowDown", "ArrowUp"];
  for (let i = 0; i < 20; i++) {
    fireEvent.keyDown(area(), { key: keys[i % 4], shiftKey: i % 3 === 0 });
    frame();
  }
  await act(async () => {});
  expect(buildModel).not.toHaveBeenCalled();
});

test("the_zoom_is_announced_politely_once_it_settles", async () => {
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  // The zoom's announcer (the export has its own live region).
  const live = document.querySelector('[aria-live="polite"]:not([data-export-status])') as HTMLElement;
  expect(live).not.toBeNull();
  // The first fit is not said.
  expect(live).toHaveTextContent("");
  const level = viewOf().viewport!.zoom;
  await user.click(button(C.zoomIn));
  await user.click(button(C.zoomIn));
  // Said once, with the level it settled on.
  const settled = C.zoomPercent(level * 1.25 * 1.25);
  await waitFor(() => expect(live).toHaveTextContent(C.zoomAnnounce(settled)));
  // A pan is not a zoom: nothing new to say; the status line is not the announcer.
  expect(status()).toHaveTextContent(S.counts(12, 5));
});

test("names_from_the_database_are_text_in_the_page", async () => {
  const name = '<img src=x onerror="alert(1)">';
  const long = "n".repeat(1024 * 1024);
  vi.mocked(ipc.schemaGraph).mockResolvedValue(richGraph({ orders: name, users: long }));
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  for (const id of [name, long]) {
    const p = headerOf(id);
    fireEvent.pointerDown(area(), { clientX: p.x, clientY: p.y, pointerId: 1, button: 0, buttons: 1 });
    fireEvent.pointerUp(area(), { clientX: p.x, clientY: p.y, pointerId: 1, button: 0, buttons: 0 });
    expect(viewOf().selected).toBe(id);
    // Open Data says which table, as a bounded text node.
    const open = within(screen.getByRole("toolbar", { name: C.toolbar })).getByRole("button", {
      name: new RegExp(`^${C.openData}`),
    });
    expect(open.querySelector("img")).toBeNull();
    expect((open.textContent ?? "").length).toBeLessThan(300);
    // The keyboard's option for the table clicked: a bounded text node too.
    const option = within(area()).getByRole("option");
    expect(option.children).toHaveLength(0);
    expect((option.textContent ?? "").length).toBeLessThan(600);
  }
  expect(document.querySelector("img")).toBeNull();
  // The canvas is hidden; the area's name says the schema and the counts only.
  expect(document.querySelector("canvas")).toHaveAttribute("aria-hidden", "true");
  expect(screen.getByRole("listbox", { name: /^Diagram of schema / }).getAttribute("aria-label")).toMatch(
    /: 2 tables, 3 relationships$/,
  );
});

// closeTab and closeWorkspace drop the view BEFORE the tab leaves the store, so the canvas
// unmounts after: its last report must not bring the closed tab's view back (review of #527).
test("closing_the_tab_right_after_a_wheel_leaves_no_view_behind", async () => {
  const view = render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  fireEvent.wheel(area(), { deltaY: 40, clientX: 10, clientY: 10 });
  useDiagramViews.getState().dropView("d1");
  view.unmount();
  expect(useDiagramViews.getState().views.has("d1")).toBe(false);
});

test("closing_the_tab_mid_pan_leaves_no_view_behind", async () => {
  const view = render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  fireEvent.pointerDown(area(), { clientX: 790, clientY: 590, pointerId: 1, button: 0, buttons: 1 });
  fireEvent.pointerMove(area(), { clientX: 700, clientY: 500, pointerId: 1, button: 0, buttons: 1 });
  useDiagramViews.getState().dropView("d1");
  view.unmount();
  expect(useDiagramViews.getState().views.has("d1")).toBe(false);
});

test("the_model_is_built_once_per_graph_and_keys_only_choice", async () => {
  const view = render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  expect(buildModel).toHaveBeenCalledTimes(1);
  // Renders (a selection, a zoom, a new workspace object) and a tab switch build nothing.
  for (let i = 0; i < 5; i++) view.rerender(<DiagramTab workspace={ws()} tab={TAB} />);
  act(() => useDiagramViews.getState().patchView("d1", { selected: "t1" }));
  await userEvent.setup().click(button(C.zoomIn));
  view.unmount();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  expect(area()).toBeInTheDocument();
  expect(buildModel).toHaveBeenCalledTimes(1);
  // Keys only builds its model once; back to all columns reuses the first one.
  await userEvent.setup().click(button(C.keysOnly));
  await waitFor(() => expect(button(C.keysOnly)).toHaveAttribute("aria-pressed", "true"));
  await userEvent.setup().click(button(C.keysOnly));
  await waitFor(() => expect(button(C.keysOnly)).toHaveAttribute("aria-pressed", "false"));
  expect(buildModel).toHaveBeenCalledTimes(2);
});

// ---- Saved positions and Reset layout (Task 10) ----

const KEY = diagramLayoutKey("c1", "app", "public");

/** Drags `id` by (dx, dy) screen pixels with `moves` pointer events, then drops it. */
function drag(id: string, dx: number, dy: number, moves = 100) {
  const start = headerOf(id);
  const at = (i: number) => ({
    clientX: start.x + (dx * i) / moves,
    clientY: start.y + (dy * i) / moves,
    pointerId: 1,
    button: 0,
    buttons: 1,
  });
  fireEvent.pointerDown(area(), at(0));
  for (let i = 1; i <= moves; i++) fireEvent.pointerMove(area(), at(i));
  frame();
  fireEvent.pointerUp(area(), { ...at(moves), buttons: 0 });
}

const saved = () => JSON.parse(localStorage.getItem(DIAGRAM_LAYOUTS_KEY) ?? "null");

test("nothing_is_saved_until_a_table_is_moved_then_one_write_after_the_drop", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  onTestFinished(() => {
    vi.useRealTimers();
  });
  const set = vi.spyOn(Storage.prototype, "setItem");
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await vi.waitFor(() => expect(area()).toBeInTheDocument());
  frame();
  // Viewing, zooming and panning save nothing for a diagram nobody moved.
  fireEvent.wheel(area(), { deltaY: 40, clientX: 10, clientY: 10 });
  await vi.advanceTimersByTimeAsync(2 * DIAGRAM_LAYOUT_SAVE_MS);
  expect(set).not.toHaveBeenCalled();
  expect(useDiagramLayouts.getState().get(KEY)).toBeUndefined();
  // A 100-event drag: no write per move or frame, one after the drop.
  drag("t3", 120, 80);
  await vi.advanceTimersByTimeAsync(DIAGRAM_LAYOUT_SAVE_MS * 2);
  expect(set).toHaveBeenCalledTimes(1);
  const entry = saved().layouts[0];
  expect(entry[0]).toBe(KEY);
  expect(Object.keys(entry[1].positions)).toHaveLength(12);
  expect(entry[1].keysOnly).toBe(false);
});

test("a_reopened_diagram_uses_the_saved_layout_and_view_without_a_layout_run", async () => {
  const first = render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  await userEvent.setup().click(button(C.zoomIn));
  drag("t2", 60, 40, 10);
  await userEvent.setup().click(button(C.zoomIn));
  const positions = viewOf().layout!.positions;
  const viewport = viewOf().viewport;
  flushDiagramLayouts();
  first.unmount();
  // A restored session: nothing in memory but what was written.
  useDiagramViews.setState({ views: new Map() });
  useDiagramGraphs.setState({ tabs: {} });
  useDiagramLayouts.setState({ layouts: (await import("../../stores/diagramLayouts")).loadDiagramLayouts() });
  vi.mocked(runLayout).mockClear();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  expect(runLayout).not.toHaveBeenCalled();
  expect(viewOf().viewport?.zoom).toBeCloseTo(viewport!.zoom);
  for (const id of Object.keys(positions)) {
    expect(viewOf().layout!.positions[id].x).toBeCloseTo(positions[id].x, 0);
    expect(viewOf().layout!.positions[id].y).toBeCloseTo(positions[id].y, 0);
  }
});

test("reset_layout_forgets_and_lays_out_again", async () => {
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  const arranged = viewOf().layout!.positions;
  drag("t2", 200, 150, 10);
  expect(useDiagramLayouts.getState().get(KEY)).toBeDefined();
  expect(runLayout).toHaveBeenCalledTimes(1);
  await user.click(button(L.reset));
  // The saved entry is gone, the full layout runs again and the view fits.
  expect(useDiagramLayouts.getState().get(KEY)).toBeUndefined();
  await waitFor(() => expect(area()).toBeInTheDocument());
  expect(runLayout).toHaveBeenCalledTimes(2);
  frame();
  const after = viewOf().layout!.positions;
  expect(after.t2).toEqual(arranged.t2);
  expect(viewOf().viewport).not.toBeNull();
  // The button, and so the focus, came back with the toolbar.
  expect(button(L.reset)).toHaveFocus();
  // A new write after the reset does not bring the old entry back.
  flushDiagramLayouts();
  expect(saved()?.layouts ?? []).toEqual([]);
});

test("a_refresh_that_reads_the_same_graph_keeps_the_moves_and_the_view", async () => {
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  drag("t2", 90, 60, 10);
  await user.click(button(C.zoomIn));
  const { layout, viewport } = viewOf();
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph(12, 5));
  await user.click(button(C.refresh));
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(2));
  await waitFor(() => expect(area()).toBeInTheDocument());
  expect(runLayout).toHaveBeenCalledTimes(1);
  expect(viewOf().layout).toBe(layout);
  expect(viewOf().viewport).toBe(viewport);
});

test("a_refresh_that_reads_a_new_table_places_it_beside_the_saved_layout_and_says_so_once", async () => {
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  drag("t2", 90, 60, 10);
  const moved = { ...viewOf().layout!.positions.t2 };
  const next = graph(13, 5);
  vi.mocked(ipc.schemaGraph).mockResolvedValue(next);
  vi.mocked(runLayout).mockClear();
  await user.click(button(C.refresh));
  await waitFor(() => expect(status()).toHaveTextContent(L.placed(1)));
  // No full layout: the saved places, the moved table where it was left.
  expect(runLayout).not.toHaveBeenCalled();
  expect(viewOf().layout!.positions.t2.x).toBeCloseTo(moved.x, 0);
  expect(Object.keys(viewOf().layout!.positions)).toHaveLength(13);
  // Said once: a re-render does not repeat it as a new notice; the next change clears it.
  expect(screen.getAllByRole("status")).toHaveLength(1);
  drag("t3", 30, 30, 5);
  expect(status()).not.toHaveTextContent(L.placed(1));
});

test("a_save_after_the_tab_closed_is_not_written_but_what_was_committed_is_kept", async () => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  onTestFinished(() => {
    vi.useRealTimers();
  });
  const view = render(<DiagramTab workspace={ws()} tab={TAB} />);
  await vi.waitFor(() => expect(area()).toBeInTheDocument());
  frame();
  drag("t2", 40, 40, 5);
  const before = useDiagramLayouts.getState().get(KEY)!;
  // The tab closes (its view is dropped first), a wheel was still settling: its report as
  // the canvas unmounts must not change the saved view.
  fireEvent.wheel(area(), { deltaY: 40, clientX: 10, clientY: 10 });
  useDiagramViews.getState().dropView("d1");
  view.unmount();
  expect(useDiagramLayouts.getState().get(KEY)).toBe(before);
  // What the tab committed while it was open is written, once.
  await vi.advanceTimersByTimeAsync(DIAGRAM_LAYOUT_SAVE_MS * 2);
  expect(saved().layouts).toHaveLength(1);
  // And a pagehide with a write waiting does not lose it.
  useDiagramLayouts.getState().setPositions(KEY, { t0: { x: 1, y: 2 } });
  window.dispatchEvent(new Event("pagehide"));
  expect(saved().layouts[0][1].positions).toEqual({ t0: [1, 2] });
});

test("two_tabs_on_one_schema_share_the_saved_layout_and_keep_their_own_view", async () => {
  const other: DiagramTabData = { ...TAB, id: "d2" };
  const user = userEvent.setup();
  const a = render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  drag("t2", 100, 0, 5);
  a.unmount();
  render(<DiagramTab workspace={ws({ tabs: [TAB, other], activeTabId: "d2" })} tab={other} />);
  await waitFor(() => expect(useDiagramViews.getState().getView("d2").layout).not.toBeNull());
  // The second tab laid itself out from the first one's save, with its own live view.
  expect(useDiagramViews.getState().getView("d2").layout!.positions.t2.x).toBeCloseTo(
    useDiagramViews.getState().getView("d1").layout!.positions.t2.x,
    0,
  );
  expect(useDiagramViews.getState().getView("d2")).not.toBe(useDiagramViews.getState().getView("d1"));
  await user.click(button(C.zoomIn));
  expect(useDiagramViews.getState().getView("d1").viewport).not.toBe(useDiagramViews.getState().getView("d2").viewport);
});

const withColumns = (g: SchemaGraph, n: number): SchemaGraph => ({
  ...g,
  tables: g.tables.map((t) => ({
    ...t,
    columns: Array.from({ length: n }, (_, i) => ({ name: `c${i}`, typeName: "integer", nullable: true })),
  })),
});

function overlapping(): string[] {
  const { layout } = viewOf();
  const ids = Object.keys(layout!.positions);
  const r = (id: string) => ({ ...layout!.positions[id], ...layout!.sizes.get(id)! });
  const out: string[] = [];
  for (const a of ids)
    for (const b of ids) {
      if (a >= b) continue;
      const p = r(a);
      const q = r(b);
      if (p.x < q.x + q.w && q.x < p.x + p.w && p.y < q.y + q.h && q.y < p.y + p.h) out.push(`${a}/${b}`);
    }
  return out;
}

test("boxes_that_grew_after_a_refresh_never_overlap_saved_positions", async () => {
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  drag("t2", 5, 5, 5);
  expect(overlapping()).toEqual([]);
  // A table gone and every box taller (thirty columns each).
  vi.mocked(ipc.schemaGraph).mockResolvedValue(withColumns(graph(11, 0), 30));
  vi.mocked(runLayout).mockClear();
  await user.click(button(C.refresh));
  await waitFor(() => expect(viewOf().layout!.sizes.get("t0")?.h).toBeGreaterThan(200));
  await waitFor(() => expect(area()).toBeInTheDocument());
  expect(runLayout).not.toHaveBeenCalled();
  expect(overlapping()).toEqual([]);
  // What had to move is said once.
  expect(status()).toHaveTextContent(/moved to the right to avoid overlap/);
});

// ---- Find, neighbours and the "Tables" panel (Task 11) ----

const P = strings.diagram.panel;

/** a → b → c → d → e, and f alone. */
const chainGraph = (): SchemaGraph => ({
  schema: "public",
  tables: ["a", "b", "c", "d", "e", "f"].map((name) => ({
    name,
    columns: [column("id"), column("ref", true)],
    primaryKey: ["id"],
    uniqueKeys: [],
  })),
  links: [
    ["a", "b"],
    ["b", "c"],
    ["c", "d"],
    ["d", "e"],
  ].map(([table, refTable]) => ({
    name: `fk_${table}`,
    table,
    columns: ["ref"],
    refSchema: null,
    refTable,
    refColumns: ["id"],
    onUpdate: "NO ACTION",
    onDelete: "NO ACTION",
  })),
  notes: [],
});

const shownIds = () => {
  const v = viewOf();
  const entry = v.mode === "neighbours" ? v.neighbourLayout : v.layout;
  return entry ? entry.model.nodes.map((n) => n.id).sort() : [];
};

async function neighboursOf(id: string) {
  act(() => useDiagramViews.getState().focusTable("d1", id, true));
  await waitFor(() => expect(viewOf().neighbourLayout).not.toBeNull());
  await waitFor(() => expect(area()).toBeInTheDocument());
  frame();
}

test("neighbours_shows_the_focus_and_its_neighbours", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(chainGraph());
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  await neighboursOf("c");
  expect(shownIds()).toEqual(["b", "c", "d"]);
  expect(viewOf().selected).toBe("c");
  // The status line says whose neighbours they are and that nothing here is saved.
  expect(status()).toHaveTextContent(P.neighboursOf("c"));
  expect(status()).toHaveTextContent(P.notSaved);
  expect(button(P.neighbours)).toHaveAttribute("aria-pressed", "true");
  // The canvas was centred on the focus (the request is consumed).
  expect(viewOf().center).toBeNull();
});

test("depth_two", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(chainGraph());
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  await neighboursOf("c");
  await userEvent.setup().selectOptions(screen.getByRole("combobox", { name: P.depth }), "2");
  await waitFor(() => expect(shownIds()).toEqual(["a", "b", "c", "d", "e"]));
  expect(viewOf().depth).toBe(2);
});

test("neighbours_positions_are_not_saved", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(chainGraph());
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  // A saved layout first (a move in the view of every table), written out.
  drag("e", 120, 80, 5);
  flushDiagramLayouts();
  const entry = useDiagramLayouts.getState().get(KEY);
  const written = localStorage.getItem(DIAGRAM_LAYOUTS_KEY);
  expect(entry).toBeDefined();
  expect(written).not.toBeNull();
  await neighboursOf("c");
  // A drag and a zoom in the neighbours view: moved there, nothing written.
  const { neighbourLayout, neighbourViewport } = viewOf();
  const p = neighbourLayout!.positions.c;
  const at = toScreen(neighbourViewport!, { x: p.x + neighbourLayout!.sizes.get("c")!.w / 2, y: p.y + 10 });
  fireEvent.pointerDown(area(), { clientX: at.x, clientY: at.y, pointerId: 1, button: 0, buttons: 1 });
  fireEvent.pointerMove(area(), { clientX: at.x + 80, clientY: at.y + 40, pointerId: 1, button: 0, buttons: 1 });
  frame();
  fireEvent.pointerUp(area(), { clientX: at.x + 80, clientY: at.y + 40, pointerId: 1, button: 0, buttons: 0 });
  await userEvent.setup().click(button(C.zoomIn));
  await new Promise((r) => setTimeout(r, DIAGRAM_LAYOUT_SAVE_MS * 2));
  flushDiagramLayouts();
  expect(viewOf().neighbourLayout!.positions.c).not.toEqual(p);
  // The saved entry and what was written are untouched (the same object, the same bytes).
  expect(useDiagramLayouts.getState().get(KEY)).toBe(entry);
  expect(localStorage.getItem(DIAGRAM_LAYOUTS_KEY)).toBe(written);
  // Nor is the view of every table moved by it.
  expect(viewOf().viewport).not.toEqual(viewOf().neighbourViewport);
});

test("reset_layout_in_neighbours_keeps_the_saved_layout", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(chainGraph());
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  drag("e", 120, 80, 5);
  flushDiagramLayouts();
  const entry = useDiagramLayouts.getState().get(KEY);
  const all = viewOf().layout;
  expect(entry).toBeDefined();
  await neighboursOf("c");
  const runs = vi.mocked(runLayout).mock.calls.length;
  await user.click(button(L.reset));
  // Only the neighbours view is laid out again; every table's saved and kept layout stays.
  await waitFor(() => expect(vi.mocked(runLayout).mock.calls.length).toBe(runs + 1));
  await waitFor(() => expect(viewOf().neighbourLayout).not.toBeNull());
  expect(useDiagramLayouts.getState().get(KEY)).toBe(entry);
  expect(viewOf().layout).toBe(all);
  expect(viewOf().mode).toBe("neighbours");
});

test("a_focus_that_is_gone_goes_back_to_every_table_and_says_so", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(chainGraph());
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  await neighboursOf("c");
  // A refresh reads the schema without "c": every table, the toggle off, and a word about it.
  const without = chainGraph();
  without.tables = without.tables.filter((t) => t.name !== "c");
  without.links = without.links.filter((l) => l.table !== "c" && l.refTable !== "c");
  vi.mocked(ipc.schemaGraph).mockResolvedValue(without);
  await user.click(button(C.refresh));
  await waitFor(() => expect(viewOf().mode).toBe("all"));
  await waitFor(() => expect(area()).toBeInTheDocument());
  expect(status()).toHaveTextContent(P.notInDiagram("c"));
  expect(button(P.neighbours)).toHaveAttribute("aria-pressed", "false");
  // The table coming back later does not switch the tab to its neighbours by itself.
  vi.mocked(ipc.schemaGraph).mockResolvedValue(chainGraph());
  await user.click(button(C.refresh));
  await waitFor(() => expect(area()).toBeInTheDocument());
  expect(viewOf().mode).toBe("all");
  // "Show in Diagram" on a table the diagram does not have (a view): said, every table shown.
  act(() => useDiagramViews.getState().focusTable("d1", "a_view", true));
  await waitFor(() => expect(status()).toHaveTextContent(P.notInDiagram("a_view")));
  expect(viewOf().mode).toBe("all");
});

test("show_neighbours_from_the_panel_keeps_the_focus_in_the_tab", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(chainGraph());
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  act(() => useDiagramViews.getState().patchView("d1", { selected: "b" }));
  await user.click(screen.getByRole("button", { name: P.showNeighbours }));
  await waitFor(() => expect(viewOf().neighbourLayout).not.toBeNull());
  await waitFor(() => expect(area()).toBeInTheDocument());
  expect(document.activeElement).not.toBe(document.body);
  expect(document.activeElement).toBe(screen.getByRole("button", { name: P.showNeighbours }));
});

test("the_panel_in_neighbours_lists_every_link_and_finds_every_table", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(chainGraph());
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  await neighboursOf("c");
  // "b" is shown; it is referenced by "a", which is not: the link is listed all the same.
  act(() => useDiagramViews.getState().patchView("d1", { selected: "b" }));
  const by = screen.getByRole("list", { name: P.referencedBy });
  expect(within(by).getByRole("button").textContent).toBe(P.relation("a", "fk_a", "ref"));
  // Find lists a table outside the view; picking it goes back to every table, on it.
  await user.type(screen.getByRole("searchbox", { name: P.find }), "f");
  expect(within(screen.getByRole("listbox", { name: P.list })).getAllByRole("option").map((o) => o.textContent)).toEqual([
    "f",
  ]);
  await user.keyboard("{Enter}");
  await waitFor(() => expect(viewOf().mode).toBe("all"));
  expect(viewOf().selected).toBe("f");
});

test("details_list_every_column_even_with_keys_only", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(richGraph());
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  await user.click(button(C.keysOnly));
  await waitFor(() => expect(area()).toBeInTheDocument());
  act(() => useDiagramViews.getState().patchView("d1", { selected: "orders" }));
  const table = screen.getByRole("table", { name: P.columns });
  expect(within(table).getAllByRole("row").slice(1).map((r) => within(r).getAllByRole("cell")[0].textContent)).toEqual([
    "id",
    "user_id",
    "note",
    "total",
  ]);
});

test("back_to_all_restores_the_saved_layout", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(chainGraph());
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  drag("e", 120, 80, 5);
  const all = viewOf().layout;
  const view = viewOf().viewport;
  const savedBefore = useDiagramLayouts.getState().get(KEY);
  expect(savedBefore).toBeDefined();
  await neighboursOf("c");
  // The neighbours view did not read the saved places: it was laid out by itself.
  expect(runLayout).toHaveBeenCalledTimes(2);
  expect(vi.mocked(runLayout).mock.lastCall![0].nodes.map((n) => n.id).sort()).toEqual(["b", "c", "d"]);
  await user.click(button(P.neighbours));
  await waitFor(() => expect(viewOf().mode).toBe("all"));
  frame();
  // The layout of every table is the same object, with the move; no new run; the saved entry untouched.
  expect(viewOf().layout).toBe(all);
  expect(runLayout).toHaveBeenCalledTimes(2);
  expect(viewOf().viewport).toEqual(view);
  expect(useDiagramLayouts.getState().get(KEY)).toBe(savedBefore);
  expect(shownIds()).toEqual(["a", "b", "c", "d", "e", "f"]);
});

test("find_marks_tables_without_building_the_model_again", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(chainGraph());
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  expect(buildModel).toHaveBeenCalledTimes(1);
  const scenes = vi.mocked(buildScene).mock.calls.length;
  await user.type(screen.getByRole("searchbox", { name: P.find }), "c");
  expect(viewOf().query).toBe("c");
  // The panel's list is filtered; no model or scene was built for the keystrokes.
  expect(within(screen.getByRole("listbox", { name: P.list })).getAllByRole("option").map((o) => o.textContent)).toEqual([
    "c",
  ]);
  expect(buildModel).toHaveBeenCalledTimes(1);
  expect(buildScene).toHaveBeenCalledTimes(scenes);
  // How many were found is said politely once the typing settles.
  // The tab's own region, not the Export menu's (also polite, in the header).
  const live = document.querySelector('[aria-live="polite"]:not([data-export-status])') as HTMLElement;
  await waitFor(() => expect(live).toHaveTextContent(P.found(1)));
  // Enter selects and centres the first match.
  await user.keyboard("{Enter}");
  expect(viewOf().selected).toBe("c");
  expect(viewOf().center).toBeNull();
});

test("the_panel_opens_structure_like_the_sidebar", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(chainGraph());
  const openTableTab = vi.fn();
  const original = useWorkspaces.getState().openTableTab;
  useWorkspaces.setState({ openTableTab });
  onTestFinished(() => useWorkspaces.setState({ openTableTab: original }));
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  act(() => useDiagramViews.getState().patchView("d1", { selected: "b" }));
  await userEvent.setup().click(screen.getByRole("button", { name: `${P.openStructure}${P.of("b")}` }));
  expect(openTableTab).toHaveBeenLastCalledWith("w1", { schema: "public", name: "b" });
});

test("export_saves_the_whole_shown_diagram_from_the_toolbar", async () => {
  const E = strings.diagram.export;
  vi.mocked(ipc.diagramExportSave).mockResolvedValue({ fileName: "public-diagram.svg", bytes: 100 });
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await waitFor(() => expect(status()).toHaveTextContent(S.counts(12, 5)));
  // In the toolbar, reached with the arrow keys like its other buttons.
  const exportButton = button(E.button);
  expect(screen.getByRole("toolbar", { name: C.toolbar })).toContainElement(exportButton);
  await user.click(exportButton);
  await user.click(screen.getByRole("menuitem", { name: E.svg }));
  await waitFor(() => expect(ipc.diagramExportSave).toHaveBeenCalledOnce());
  const [format, name, bytes] = vi.mocked(ipc.diagramExportSave).mock.calls[0];
  expect(format).toBe("svg");
  expect(name).toBe("public-diagram");
  const svg = new TextDecoder().decode(bytes);
  // Every table of the schema, whatever the view shows; titled after the tab.
  for (let i = 0; i < 12; i++) expect(svg).toContain(`>t${i}<`);
  expect(svg).toContain(`<title>${S.title("public")}</title>`);
  await waitFor(() => expect(screen.getByText(E.saved("public-diagram.svg"))).toBeInTheDocument());
  // The tab's own status line is untouched.
  expect(status()).toHaveTextContent(S.counts(12, 5));
});

test("a_big_model_is_built_in_slices_with_laying_out_and_cancel", async () => {
  // Enough links for many slices (#800): the model is built after the render, a slice per task.
  const read = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValue(read.promise);
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  expect(status()).toHaveTextContent(S.reading);
  await act(async () => read.resolve(graph(12, 20_000)));
  // The status region (the same element since the read) says it; the one-go build never ran.
  expect(status()).toHaveTextContent(C.layingOut);
  expect(buildModel).not.toHaveBeenCalled();
  expect(runLayout).not.toHaveBeenCalled();
  fireEvent.click(button(S.cancel));
  expect(status()).toHaveTextContent(C.layoutCancelled);
  // Nothing goes on: no layout starts after the cancelled build.
  await new Promise((r) => setTimeout(r, 50));
  expect(runLayout).not.toHaveBeenCalled();
  expect(status()).toHaveTextContent(C.layoutCancelled);
  // Retry builds it again, then lays it out.
  fireEvent.click(button(S.retry));
  expect(status()).toHaveTextContent(C.layingOut);
  await waitFor(() => expect(status()).toHaveTextContent(S.counts(12, 20_000)), { timeout: 20_000 });
  expect(runLayout).toHaveBeenCalledTimes(1);
  expect(ipc.schemaGraph).toHaveBeenCalledTimes(1);
}, 60_000);
