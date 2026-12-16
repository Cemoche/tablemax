import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR, TIP_KEY_ATTR, TIP_OVERFLOW_ATTR } from "../../lib/tooltip";
import type { Capabilities, ConnectionConfig, SchemaGraph } from "../../lib/types";
import { useCatalog } from "../../stores/catalog";
import { useChrome } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { useDiagramGraphs } from "../../stores/diagramGraphs";
import { useDiagramLayouts } from "../../stores/diagramLayouts";
import { useDiagramViews } from "../../stores/diagramViews";
import { usePendingChanges } from "../../stores/pendingChanges";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { type Tab, type Workspace, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { AppToolbar } from "../chrome/AppToolbar";
import { statusText } from "../chrome/StatusPill";
import { CommandPalette } from "../palette/CommandPalette";
import { tabKindLabel, tabSchema } from "../workspace/tabInfo";
import { WorkspaceView } from "../workspace/WorkspaceView";
import { installCanvasEnv } from "./canvasTestEnv";
import { toScreen } from "./viewport";

// The diagram tab in the real workspace view (tab bar, panes, the one Reconnect), with the real
// toolbar (it owns `workspace.reload`) and the real palette. Only the backend, the sidebar and
// the two other tab contents are stand-ins.
vi.mock("../../lib/ipc");
vi.mock("../sidebar/Sidebar", () => ({ Sidebar: () => null, useSidebarShortcuts: () => {} }));
vi.mock("../../lib/windowResize", () => ({ onWindowResized: vi.fn(async () => () => {}) }));
vi.mock("../editor/QueryTab", () => ({
  QueryTab: ({ tab }: { tab: { id: string } }) => <button type="button">{`sql ${tab.id}`}</button>,
}));
vi.mock("../grid/TableDataTab", () => ({
  TableDataTab: ({ tabId }: { tabId: string }) => <button type="button">{`grid ${tabId}`}</button>,
}));

const S = strings.diagram.tab;
const C = strings.diagram.canvas;
const DIAGRAMS: Capabilities = { ...sqlCapabilities("postgres"), diagrams: true };
const Q1: Tab = { id: "q1", kind: "query", title: "Query 1", sql: "", sqlSessionId: null };
const T1: Tab = { id: "t1", kind: "table", object: { schema: "public", name: "orders" }, title: "orders", preview: false };
const D1: Tab = { id: "d1", kind: "diagram", title: S.title("public"), schema: "public" };
const D2: Tab = { id: "d2", kind: "diagram", title: S.title("audit"), schema: "audit" };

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
  schemas: ["public", "audit"],
  currentSchema: "public",
  tabs: [Q1, D1],
  activeTabId: "d1",
  mru: ["d1", "q1"],
  ...over,
});

const graph = (schema: string, tables: number): SchemaGraph => ({
  schema,
  tables: Array.from({ length: tables }, (_, i) => ({ name: `t${i}`, columns: [], primaryKey: [], uniqueKeys: [] })),
  links: [],
  notes: [],
});

function deferred<T>() {
  let resolve!: (v: T) => void;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

function Live() {
  const w = useWorkspaces((s) => s.workspaces.find((x) => x.id === s.activeWorkspaceId));
  if (!w) return null;
  return (
    <>
      <AppToolbar workspace={w} onEditConnection={vi.fn()} />
      <WorkspaceView key={w.id} workspace={w} />
      <CommandPalette
        onOpenConnection={vi.fn()}
        onNewConnection={vi.fn()}
        onShowConnections={vi.fn()}
        onOpenSqliteFile={vi.fn()}
        onShowWorkspace={vi.fn()}
      />
    </>
  );
}

const current = () => useWorkspaces.getState().workspaces[0];
const store = () => useWorkspaces.getState();
const left = () => screen.getByRole("group", { name: strings.workspace.paneNames.right[0] });
const right = () => screen.getByRole("group", { name: strings.workspace.paneNames.right[1] });
/** How many times a schema's graph was asked. */
const reads = (schema: string) => vi.mocked(ipc.schemaGraph).mock.calls.filter((c) => c[1] === schema).length;
const ctrlR = () =>
  act(() => {
    window.dispatchEvent(new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ctrlKey: true, code: "KeyR", key: "r" }));
  });

function setup(w: Workspace) {
  useWorkspaces.setState({ workspaces: [w], activeWorkspaceId: w.id, closeRequest: null, connectRequest: null });
  return render(<Live />);
}

beforeEach(() => {
  vi.resetAllMocks();
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS });
  useChrome.setState(useChrome.getInitialState());
  useDiagramGraphs.setState({ tabs: {} });
  useDiagramViews.setState({ views: new Map() });
  useDiagramLayouts.setState({ layouts: new Map() });
  // jsdom has no canvas: the box sizes are estimated, nothing is drawn.
  const canvas = vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  onTestFinished(() => canvas.mockRestore());
  useCatalog.setState({ catalogs: {}, errors: {}, loading: {} });
  // The workspace's saved connection (one deleted since would offer Close, not Reconnect).
  useConnections.setState({ items: [{ id: "c1", name: "PG" } as ConnectionConfig] });
  usePendingChanges.setState({ tabs: {}, committing: {}, committingIn: {}, confirming: {}, awaitingReload: {}, editorOpen: {} });
  let n = 0;
  vi.mocked(ipc.sqlSessionOpen).mockImplementation(async () => `s${++n}`);
  vi.mocked(ipc.schemaGraph).mockImplementation(async (_s, schema) => graph(schema ?? "", schema === "audit" ? 3 : 7));
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  vi.mocked(ipc.sqlCancel).mockResolvedValue(undefined);
  vi.mocked(ipc.catalogGet).mockResolvedValue({ schema: "public", tables: [] });
});

test("the tab is a tab like the others: its title in the bar (cut with a tooltip), Diagram as its kind", async () => {
  setup(ws());
  const tab = screen.getByRole("tab", { name: S.title("public") });
  expect(tab).toHaveAttribute("aria-selected", "true");
  expect(tab.getAttribute(TIP_ATTR)).toBe("Diagram: public");
  expect(tab.hasAttribute(TIP_OVERFLOW_ATTR)).toBe(true);
  expect(tabKindLabel(D1)).toBe("Diagram");
  // Its panel is named by its tab and shows the read.
  const panel = screen.getByRole("tabpanel", { name: S.title("public") });
  await waitFor(() => expect(within(panel).getByRole("status", { name: "" })).toHaveTextContent(S.counts(7, 0)));
  // Renamed like any tab.
  act(() => void store().renameTab("w1", "d1", "  Sales model "));
  expect(screen.getByRole("tab", { name: "Sales model" })).toBeInTheDocument();
});

test("moving the tab to the other pane neither restarts nor cancels its read", async () => {
  const read = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValue(read.promise);
  setup(ws());
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(1));
  const reading = screen.getByText(S.reading);
  act(() => store().moveTabToOtherPane("w1", "d1"));
  expect(current().split).toMatchObject({ focused: 1 });
  expect(current().tabs.find((t) => t.id === "d1")?.pane).toBe(1);
  // The same content, still mounted, now in the right pane: the read goes on.
  expect(within(right()).getByText(S.reading)).toBe(reading);
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
  await act(async () => read.resolve(graph("public", 7)));
  await waitFor(() => expect(within(right()).getByRole("status", { name: "" })).toHaveTextContent(S.counts(7, 0)));
  expect(ipc.sqlSessionClose).toHaveBeenCalledTimes(1);
  // Back to one pane: the loaded graph is kept, nothing is read again.
  act(() => store().closeSplit("w1"));
  expect(screen.getByText(S.counts(7, 0))).toBeInTheDocument();
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  expect(ipc.schemaGraph).toHaveBeenCalledTimes(1);
});

test("the palette opens the diagram in the pane that holds the focus, and the focus stays in it", async () => {
  const user = userEvent.setup();
  setup(
    ws({
      tabs: [Q1, { ...T1, pane: 1 }],
      activeTabId: "q1",
      mru: ["q1", "t1"],
      split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "t1" },
    }),
  );
  // The focus goes into the right pane: it is the focused pane from then on.
  const opener = within(right()).getByRole("button", { name: "grid t1" });
  act(() => opener.focus());
  expect(right()).toContainElement(document.activeElement as HTMLElement);
  expect(current().split?.focused).toBe(1);
  await user.keyboard("{Control>}p{/Control}");
  const dialog = await screen.findByRole("dialog", { name: strings.palette.label });
  await user.type(within(dialog).getByRole("combobox"), ">");
  await user.click(await screen.findByText(strings.palette.action.openDiagram));
  // Through the store, like any tab: in the focused (right) pane, active there.
  const tab = current().tabs.find((t) => t.kind === "diagram");
  expect(tab).toMatchObject({ kind: "diagram", schema: "public", title: "Diagram: public", pane: 1 });
  expect(current().activeTabId).toBe(tab?.id);
  expect(current().split).toMatchObject({ focused: 1, otherActiveTabId: "q1" });
  await waitFor(() => expect(within(right()).getByRole("status", { name: "" })).toHaveTextContent(S.counts(7, 0)));
  expect(within(left()).queryByRole("status", { name: "" })).toBeNull();
  // The palette closed and its opener's tab was replaced: the focus is in the right pane,
  // never in the left one nor nowhere.
  await waitFor(() => expect(screen.queryByRole("dialog", { name: strings.palette.label })).toBeNull());
  await waitFor(() => expect(right()).toContainElement(document.activeElement as HTMLElement));
  expect(left()).not.toContainElement(document.activeElement as HTMLElement);
  expect(current().split?.focused).toBe(1);
  // Asked again, the open tab is shown: no second tab, no second read.
  await user.keyboard("{Control>}p{/Control}");
  await user.type(within(await screen.findByRole("dialog", { name: strings.palette.label })).getByRole("combobox"), ">");
  await user.click(await screen.findByText(strings.palette.action.openDiagram));
  expect(current().tabs.filter((t) => t.kind === "diagram")).toHaveLength(1);
  expect(reads("public")).toBe(1);
});

test("the palette offers the diagram only where the connection draws diagrams", async () => {
  const user = userEvent.setup();
  setup(ws({ tabs: [Q1], activeTabId: "q1", mru: ["q1"], capabilities: { ...DIAGRAMS, diagrams: false } }));
  await user.keyboard("{Control>}p{/Control}");
  const dialog = await screen.findByRole("dialog", { name: strings.palette.label });
  await user.type(within(dialog).getByRole("combobox"), ">");
  expect(await screen.findByText(strings.palette.action.newQuery)).toBeInTheDocument();
  expect(screen.queryByText(strings.palette.action.openDiagram)).toBeNull();
});

test("Reload reads the focused pane's diagram again, not the other pane's", async () => {
  setup(
    ws({
      tabs: [D1, { ...D2, pane: 1 }],
      activeTabId: "d1",
      mru: ["d1", "d2"],
      split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "d2" },
    }),
  );
  await waitFor(() => expect(within(left()).getByRole("status", { name: "" })).toHaveTextContent(S.counts(7, 0)));
  await waitFor(() => expect(within(right()).getByRole("status", { name: "" })).toHaveTextContent(S.counts(3, 0)));
  expect([reads("public"), reads("audit")]).toEqual([1, 1]);
  const reloadOf = (pane: HTMLElement) => within(pane).getByRole("button", { name: C.refresh });
  // Its key is shown where it acts.
  expect(reloadOf(left()).getAttribute(TIP_KEY_ATTR)).toBe("Ctrl+R");
  expect(reloadOf(right()).hasAttribute(TIP_KEY_ATTR)).toBe(false);
  ctrlR();
  await waitFor(() => expect(reads("public")).toBe(2));
  expect(reads("audit")).toBe(1);
  await waitFor(() => expect(within(left()).getByRole("status", { name: "" })).toHaveTextContent(S.counts(7, 0)));
  // The focus goes into the right pane: the toolbar's Reload follows it.
  act(() => reloadOf(right()).focus());
  expect(current().split?.focused).toBe(1);
  expect(reloadOf(right()).getAttribute(TIP_KEY_ATTR)).toBe("Ctrl+R");
  expect(reloadOf(left()).hasAttribute(TIP_KEY_ATTR)).toBe(false);
  fireEvent.click(within(screen.getByRole("banner")).getByRole("button", { name: strings.toolbar.reload }));
  await waitFor(() => expect(reads("audit")).toBe(2));
  expect(reads("public")).toBe(2);
  // A button of the pane that is not focused acts on its own tab.
  await waitFor(() => expect(within(left()).getByRole("button", { name: C.refresh })).toBeInTheDocument());
  fireEvent.click(reloadOf(left()));
  await waitFor(() => expect(reads("public")).toBe(3));
  expect(reads("audit")).toBe(2);
});

test("a double-click on a table in the other pane opens it there, and the focus stays in that pane", async () => {
  const env = installCanvasEnv();
  onTestFinished(() => env.restore());
  setup(
    ws({
      tabs: [Q1, { ...D1, pane: 1 }],
      activeTabId: "q1",
      mru: ["q1", "d1"],
      split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "d1" },
    }),
  );
  act(() => within(left()).getByRole("button", { name: "sql q1" }).focus());
  const area = await within(right()).findByRole("listbox", { name: /^Diagram of schema / });
  act(() => void env.flush());
  const { layout, viewport } = useDiagramViews.getState().getView("d1");
  const p = toScreen(viewport!, { x: layout!.positions.t3.x + 20, y: layout!.positions.t3.y + 10 });
  fireEvent.doubleClick(area, { clientX: p.x, clientY: p.y, button: 0 });
  // The diagram's pane took the focus first: the table opens there, pinned.
  const table = current().tabs.find((t) => t.kind === "table");
  expect(table).toMatchObject({ object: { schema: "public", name: "t3" }, preview: false, pane: 1 });
  expect(current().split?.focused).toBe(1);
  expect(await within(right()).findByRole("button", { name: `grid ${table?.id}` })).toBeInTheDocument();
  // The focus is in that pane (its new tab's content), never in the other one nor nowhere.
  await waitFor(() => expect(right()).toContainElement(document.activeElement as HTMLElement));
  expect(left()).not.toContainElement(document.activeElement as HTMLElement);
  // Back to the diagram: its layout and view are as they were (nothing laid out again).
  act(() => store().activateTab("w1", "d1"));
  expect(await within(right()).findByRole("listbox", { name: /^Diagram of schema / })).toBeInTheDocument();
  expect(useDiagramViews.getState().getView("d1").layout).toBe(layout);
  expect(useDiagramViews.getState().getView("d1").viewport).toBe(viewport);
});

test("closing the tab cancels its read, without asking (a diagram has no pending changes)", async () => {
  vi.mocked(ipc.schemaGraph).mockReturnValue(new Promise<SchemaGraph>(() => {}));
  setup(ws());
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledWith("s1", "public"));
  act(() => store().closeTab("w1", "d1"));
  expect(store().closeRequest).toBeNull();
  expect(current().tabs.map((t) => t.id)).toEqual(["q1"]);
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  await waitFor(() => expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1"));
  expect(screen.queryByText(S.reading)).toBeNull();
});

test("a tab switch keeps what the tab read: coming back shows the counts and reads nothing", async () => {
  setup(ws());
  await waitFor(() => expect(screen.getByRole("status", { name: "" })).toHaveTextContent(S.counts(7, 0)));
  expect(reads("public")).toBe(1);
  act(() => store().activateTab("w1", "q1"));
  // Only the active tab is mounted: the diagram's content is gone, its graph is kept.
  expect(screen.queryByText(S.counts(7, 0))).toBeNull();
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(useDiagramGraphs.getState().tabs.d1?.graph?.tables).toHaveLength(7);
  // Back through the history, like any tab.
  let went = false;
  act(() => {
    went = store().navigate("w1", -1);
  });
  expect(went).toBe(true);
  expect(current().activeTabId).toBe("d1");
  // Shown at once, from the store: no session, no read.
  expect(screen.getByRole("status", { name: "" })).toHaveTextContent(S.counts(7, 0));
  await act(async () => {});
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  expect(reads("public")).toBe(1);
  // Reload still reads again.
  ctrlR();
  await waitFor(() => expect(reads("public")).toBe(2));
  await waitFor(() => expect(screen.getByRole("status", { name: "" })).toHaveTextContent(S.counts(7, 0)));
  // The tab closed: nothing of it is kept.
  act(() => store().closeTab("w1", "d1"));
  expect(useDiagramGraphs.getState().tabs).toEqual({});
});

test("a tab switch during the first read cancels it; coming back reads again", async () => {
  vi.mocked(ipc.schemaGraph).mockReturnValueOnce(new Promise<SchemaGraph>(() => {}));
  setup(ws());
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(1));
  act(() => store().activateTab("w1", "q1"));
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  expect(useDiagramGraphs.getState().tabs).toEqual({});
  act(() => store().activateTab("w1", "d1"));
  await waitFor(() => expect(screen.getByRole("status", { name: "" })).toHaveTextContent(S.counts(7, 0)));
  expect(ipc.schemaGraph).toHaveBeenLastCalledWith("s2", "public");
});

test("the tab lists and the status pill name the diagram's schema, not the one the sidebar browses", () => {
  // The diagram of `audit` while the workspace browses `public`.
  const w = ws({ tabs: [Q1, D2], activeTabId: "d2", mru: ["d2", "q1"] });
  expect(tabSchema(D2)).toBe("audit");
  expect(tabSchema(Q1)).toBe("");
  expect(statusText(w, undefined)).toMatch(/ : audit$/);
  expect(statusText({ ...w, activeTabId: "q1" }, undefined)).toMatch(/ : public$/);
  // MySQL: the database is the schema, said once.
  const my = ws({ dialect: "mySql", database: "shop", tabs: [{ ...D1, schema: "shop" }], activeTabId: "d1" });
  expect(statusText(my, undefined).split(" : ").filter((x) => x === "shop")).toHaveLength(1);
});

test("a database switch closes the diagram tab and cancels its read", async () => {
  vi.mocked(ipc.schemaGraph).mockReturnValue(new Promise<SchemaGraph>(() => {}));
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue({
    workspaceId: "w1",
    security: { tls: "unknown" as const, sshTunnel: false },
    connectionId: "c1",
    dialect: "postgres",
    serverVersion: "16",
    target: "server-1",
    database: "other",
    capabilities: DIAGRAMS,
  });
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  setup(ws());
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledWith("s1", "public"));
  await act(async () => store().switchDatabase("w1", "other"));
  expect(current().tabs.map((t) => t.id)).toEqual(["q1"]);
  expect(current().database).toBe("other");
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  await waitFor(() => expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1"));
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
});

test("a disconnect cancels the read and shows the workspace's one Reconnect: no error, no loop", async () => {
  const read = deferred<SchemaGraph>();
  vi.mocked(ipc.schemaGraph).mockReturnValueOnce(read.promise);
  // The backend forgot the session with the connection.
  vi.mocked(ipc.sqlCancel).mockRejectedValue({ kind: "notFound", message: "unknown session" });
  vi.mocked(ipc.sqlSessionClose).mockRejectedValue({ kind: "notFound", message: "unknown session" });
  const errors = vi.spyOn(console, "error").mockImplementation(() => {});
  onTestFinished(() => errors.mockRestore());
  setup(ws({ tabs: [D1, { ...D2, pane: 1 }], mru: ["d1", "d2"], split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "d2" } }));
  await waitFor(() => expect(ipc.schemaGraph).toHaveBeenCalledTimes(2));
  const status = (s: Workspace["status"], id = "w1") =>
    act(() => useWorkspaces.setState((st) => ({ activeWorkspaceId: id, workspaces: st.workspaces.map((w) => ({ ...w, id, status: s })) })));
  status("disconnected");
  expect(screen.getAllByRole("button", { name: strings.session.reconnect })).toHaveLength(1);
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.queryByText(S.reading)).toBeNull();
  expect(ipc.sqlCancel).toHaveBeenCalledWith("s1");
  const opened = vi.mocked(ipc.sqlSessionOpen).mock.calls.length;
  // The read's late answer lands nowhere; nothing is asked with the lost workspace.
  await act(async () => read.resolve(graph("public", 7)));
  status("connecting");
  expect(screen.getByText(strings.session.connecting)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: strings.session.reconnect })).toBeNull();
  await act(async () => {});
  expect(vi.mocked(ipc.sqlSessionOpen).mock.calls.length).toBe(opened);
  expect(screen.queryByRole("alert")).toBeNull();
  expect(errors).not.toHaveBeenCalled();
  // Connected again (a new backend id): both tabs read their schema again, on that workspace.
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  status("connected", "w2");
  await waitFor(() => expect(within(left()).getByRole("status", { name: "" })).toHaveTextContent(S.counts(7, 0)));
  await waitFor(() => expect(within(right()).getByRole("status", { name: "" })).toHaveTextContent(S.counts(3, 0)));
  expect(vi.mocked(ipc.sqlSessionOpen).mock.calls.slice(opened)).toEqual([["w2"], ["w2"]]);
});

test("a restored diagram tab waits for the connection, then reads, or says diagrams are not available", async () => {
  // As the session restores it: a placeholder id, no capabilities yet.
  setup(ws({ id: "restored:1", status: "disconnected", capabilities: undefined, tabs: [D1], mru: ["d1"] }));
  expect(screen.getAllByRole("button", { name: strings.session.reconnect })).toHaveLength(1);
  await act(async () => {});
  expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
  const connect = (capabilities: Capabilities) =>
    act(() =>
      useWorkspaces.setState((st) => ({
        activeWorkspaceId: "w1",
        workspaces: st.workspaces.map((w) => ({ ...w, id: "w1", status: "connected" as const, capabilities })),
      })),
    );
  // The connection no longer draws diagrams (the flag was removed): said, nothing asked.
  connect({ ...DIAGRAMS, diagrams: false });
  expect(screen.getByText(S.unavailable)).toBeInTheDocument();
  expect(screen.queryByRole("button", { name: strings.session.reconnect })).toBeNull();
  ctrlR();
  await act(async () => {});
  expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
  expect(ipc.schemaGraph).not.toHaveBeenCalled();
  // With the capability, the tab reads its schema.
  connect(DIAGRAMS);
  await waitFor(() => expect(screen.getByRole("status", { name: "" })).toHaveTextContent(S.counts(7, 0)));
  expect(ipc.sqlSessionOpen).toHaveBeenCalledWith("w1");
});
