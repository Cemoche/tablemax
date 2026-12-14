import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR, TIP_KEY_ATTR, TIP_OVERFLOW_ATTR } from "../../lib/tooltip";
import type { Capabilities, SchemaGraph } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { useDiagramGraphs } from "../../stores/diagramGraphs";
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
  // The flag removed (the capability is off), another driver, a workspace that never connected.
  const without: Partial<Workspace>[] = [
    { capabilities: { ...DIAGRAMS, diagrams: false } },
    { dialect: null, kind: "mongoDb", capabilities: documentCapabilities },
    { dialect: null, kind: "redis", capabilities: keyValueCapabilities },
    { capabilities: undefined },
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

const area = () => screen.getByRole("group", { name: C.area });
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
  await userEvent.setup().click(button(`${C.openData}${C.openDataOf("users")}`));
  expect(openTableTab).toHaveBeenCalledTimes(4);
});

test("laying_out_state_is_shown", async () => {
  const runs = deferredLayout();
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await waitFor(() => expect(status()).toHaveTextContent(C.layingOut));
  // No canvas under it, and the layout can be stopped.
  expect(screen.queryByRole("group", { name: C.area })).toBeNull();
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
  expect(screen.queryByRole("group", { name: C.area })).toBeNull();
  await userEvent.setup().click(button(S.retry));
  await waitFor(() => expect(area()).toBeInTheDocument());
  expect(screen.queryByRole("alert")).toBeNull();
  expect(runLayout).toHaveBeenCalledTimes(2);
});

test("an_empty_schema_says_so", async () => {
  vi.mocked(ipc.schemaGraph).mockResolvedValue(graph(0, 0));
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await waitFor(() => expect(status()).toHaveTextContent(C.empty));
  expect(screen.queryByRole("group", { name: C.area })).toBeNull();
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

test("the_zoom_is_announced_politely_once_it_settles", async () => {
  const user = userEvent.setup();
  render(<DiagramTab workspace={ws()} tab={TAB} />);
  await shown();
  const live = document.querySelector('[aria-live="polite"]') as HTMLElement;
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
    const open = screen.getByRole("button", { name: new RegExp(`^${C.openData}`) });
    expect(open.querySelector("img")).toBeNull();
    expect((open.textContent ?? "").length).toBeLessThan(300);
  }
  expect(document.querySelector("img")).toBeNull();
  // The canvas's own name says counts only.
  expect(document.querySelector("canvas")).toHaveAccessibleName(strings.diagram.scene.canvasLabel(2, 3));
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
