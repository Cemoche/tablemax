// Store path (review of PR #551): a SQL workspace built exactly as the store builds it from a
// backend WorkspaceInfo stays editable end to end, across reconnect, switch_database and a
// reconnect after a lost connection.
import { act, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { Capabilities, CellValue, ConnectionConfig, Dialect, DriverKind, ResultSet, WorkspaceInfo } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { useGridViews } from "../../stores/gridViews";
import { usePendingChanges } from "../../stores/pendingChanges";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { gridEditingOf, useWorkspaces } from "../../stores/workspaces";
import { tableInfo } from "../../test/tableInfo";
import { AppToolbar } from "../chrome/AppToolbar";
import { WorkspaceView } from "../workspace/WorkspaceView";
import type { DataGridProps } from "./DataGrid";

vi.mock("../../lib/ipc");
vi.mock("../../lib/windowResize", () => ({ onWindowResized: vi.fn(async () => () => {}) }));
vi.mock("../workspace/ObjectSidebar", () => ({ ObjectSidebar: () => <div /> }));
vi.mock("../editor/QueryTab", () => ({ QueryTab: () => <div /> }));
let grid: DataGridProps | null = null;
vi.mock("./DataGrid", () => ({
  DataGrid: (p: DataGridProps) => {
    grid = p;
    return <div data-testid="grid" />;
  },
}));

/** src-tauri/src/driver/mod.rs `capabilities(kind)` + manager.rs `workspace_capabilities`, by hand (not sqlCapabilities). */
const rustCaps = (kind: DriverKind): Capabilities => ({
  keyValue: false,
  sqlEditor: true,
  gridEditing: true,
  routines: true,
  ddl: true,
  foreignKeys: true,
  documents: false,
  databaseSwitch: kind === "postgres",
  throughput: kind !== "sqlite",
  structureEditing: false,
  boards: false,
  diagrams: false,
  users: false,
  processes: false,
  backup: false,
});
const dialectOf: Record<string, Dialect> = { postgres: "postgres", mySql: "mySql", mariaDb: "mySql", sqlite: "sqlite" };
const cfg = (kind: DriverKind): ConnectionConfig => ({
  id: "c1",
  name: "Conn",
  color: "swatch-1",
  envTag: "dev",
  kind,
  host: "localhost",
  port: 5432,
  user: "u",
  database: null,
  sqlitePath: null,
  passwordMode: "keyring",
  group: null,
  ssl: { mode: "prefer", caFile: null, certFile: null, keyFile: null },
  ssh: null,
});
const info = (kind: DriverKind, id: string, database: string | null = "app"): WorkspaceInfo => ({
  workspaceId: id,
  security: { tls: "unknown" as const, sshTunnel: false },
  connectionId: "c1",
  dialect: dialectOf[kind],
  capabilities: rustCaps(kind),
  serverVersion: "1",
  database,
  target: "server-1",
});
const obj = { schema: "public", name: "order_lines" };
const int = (v: number): CellValue => ({ t: "int", v });
const names = ["id", "order_id", "line", "note", "total", "data"];
const lines = (n: number): ResultSet => ({
  columns: names.map((name) => ({ name, typeName: "x" })),
  rows: Array.from({ length: n }, (_, i) => [int(100 + i), int(42), int(i), { t: "text", v: `note ${i}` }, { t: "decimal", v: "1.50" }, { t: "null" }]),
  truncated: false,
});
const pending = () => usePendingChanges.getState();
const ws = () => useWorkspaces.getState().workspaces[0];
const App = () => {
  const w = useWorkspaces((s) => s.workspaces[0]);
  return w ? (
    <>
      <AppToolbar workspace={w} onEditConnection={() => {}} />
      <WorkspaceView workspace={w} />
    </>
  ) : null;
};
const commitButton = () => within(screen.getByRole("banner")).getByRole("button", { name: strings.toolbar.commit });
const discardButton = () => within(screen.getByRole("banner")).getByRole("button", { name: strings.toolbar.discard });

beforeEach(() => {
  vi.resetAllMocks();
  grid = null;
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, connectRequest: null, closeRequest: null, reconnectAsk: null });
  useGridViews.setState({ views: {}, trails: {}, layouts: {} });
  usePendingChanges.setState({
    tabs: {}, blocked: {}, committing: {}, committingIn: {}, confirming: {}, applied: {}, editorOpen: {},
    awaitingReload: {}, epoch: {}, revisions: {}, structureCommits: {}, structureReviews: {},
  });
  useSettings.setState({ settings: DEFAULT_SETTINGS });
  useChrome.setState({ rowDetailsOpen: false, reloads: {}, previews: {}, paletteRequest: null, tableViews: {} });
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  vi.mocked(ipc.workspaceClose).mockResolvedValue(undefined);
  vi.mocked(ipc.tableInfo).mockResolvedValue(tableInfo());
  vi.mocked(ipc.tablePage).mockResolvedValue(lines(3));
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "exact", v: 3 });
  vi.mocked(ipc.changesPreview).mockResolvedValue([]);
});

const editAndExpectCommittable = async (tabId: string) => {
  await waitFor(() => expect(grid?.editing?.model.cell(1, 3).editable).toBe(true));
  expect(screen.queryByText(strings.grid.readOnlyEngine)).toBeNull();
  act(() => grid!.editing!.onEdit(1, 3, `edited ${pending().count(tabId)}`));
  await waitFor(() => expect(pending().count(tabId)).toBeGreaterThan(0));
  await waitFor(() => expect(commitButton()).not.toHaveAttribute("aria-disabled", "true"));
  expect(discardButton()).not.toHaveAttribute("aria-disabled", "true");
};

for (const kind of ["postgres", "mySql", "mariaDb", "sqlite"] as DriverKind[]) {
  test(`(a)+(b) ${kind}: open → edit → Commit on; reconnect in place keeps it; lost connection → connect in place keeps the edit and Commit`, async () => {
    useConnections.setState({ items: [cfg(kind)] });
    vi.mocked(ipc.workspaceOpen).mockResolvedValue(info(kind, "w1"));
    await act(() => useWorkspaces.getState().openWorkspace("c1"));
    expect(gridEditingOf(ws())).toBe(true);
    act(() => useWorkspaces.getState().openTableTab("w1", obj));
    const tabId = ws().activeTabId!;
    render(<App />);
    await editAndExpectCommittable(tabId);

    // (b) reconnect in place (#368): editor closed, no commit → allowed.
    vi.mocked(ipc.workspaceReconnect).mockResolvedValue(info(kind, "w1"));
    await act(() => useWorkspaces.getState().reconnectWorkspace("w1"));
    expect(ws().status).toBe("connected");
    expect(gridEditingOf(ws())).toBe(true);
    expect(pending().count(tabId)).toBeGreaterThan(0);
    await editAndExpectCommittable(tabId);

    // A failed reconnect (lost connection): disconnected, capabilities kept, pending kept.
    vi.mocked(ipc.workspaceReconnect).mockRejectedValue({ kind: "connectionLost", message: "gone" });
    await act(() => useWorkspaces.getState().reconnectWorkspace("w1").catch(() => {}));
    expect(ws().status).toBe("disconnected");
    const kept = pending().count(tabId);
    expect(kept).toBeGreaterThan(0);
    // Then connect in place under a new backend id.
    vi.mocked(ipc.workspaceOpen).mockResolvedValue(info(kind, "w2"));
    await act(() => useWorkspaces.getState().openWorkspace("c1"));
    expect(ws().id).toBe("w2");
    expect(gridEditingOf(ws())).toBe(true);
    expect(pending().count(tabId)).toBe(kept);
    await waitFor(() => expect(commitButton()).not.toHaveAttribute("aria-disabled", "true"));
    await editAndExpectCommittable(tabId);
  });
}

test("(b) PostgreSQL switch_database keeps capabilities; a new table tab is editable", async () => {
  useConnections.setState({ items: [cfg("postgres")] });
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info("postgres", "w1"));
  await act(() => useWorkspaces.getState().openWorkspace("c1"));
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info("postgres", "w1", "other"));
  await act(() => useWorkspaces.getState().switchDatabase("w1", "other"));
  expect(ws().database).toBe("other");
  expect(gridEditingOf(ws())).toBe(true);
  act(() => useWorkspaces.getState().openTableTab("w1", obj));
  render(<App />);
  await editAndExpectCommittable(ws().activeTabId!);
});

test("(c) restored workspace connects in place, its database switched back: editable", async () => {
  useConnections.setState({ items: [cfg("postgres")] });
  useWorkspaces.getState().restoreWorkspaces(
    [
      {
        id: "restored:x",
        connectionId: "c1",
        name: "Conn",
        color: "swatch-1",
        envTag: "dev",
        dialect: "postgres",
        kind: "postgres",
        status: "disconnected",
        database: "other",
        schemas: ["public"],
        currentSchema: "public",
        tabs: [{ id: "t1", kind: "table", object: obj, title: obj.name, preview: false }],
        activeTabId: "t1",
        mru: ["t1"],
      },
    ],
    "restored:x",
  );
  expect(ws().capabilities).toBeUndefined();
  vi.mocked(ipc.workspaceOpen).mockResolvedValue(info("postgres", "w9", "app"));
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(info("postgres", "w9", "other"));
  render(<App />);
  await act(() => useWorkspaces.getState().openWorkspace("c1"));
  expect(ws().id).toBe("w9");
  expect(gridEditingOf(ws())).toBe(true);
  await editAndExpectCommittable("t1");
});

test("(d) a restored PostgreSQL workspace (no capabilities) never shows the engine banner: Disconnected / Connecting stand in", async () => {
  useConnections.setState({ items: [cfg("postgres")] });
  useWorkspaces.getState().restoreWorkspaces(
    [
      {
        id: "restored:y", connectionId: "c1", name: "Conn", color: "swatch-1", envTag: "dev", dialect: "postgres",
        kind: "postgres", status: "disconnected", database: null, schemas: ["public"], currentSchema: "public",
        tabs: [{ id: "t1", kind: "table", object: obj, title: obj.name, preview: false }], activeTabId: "t1", mru: ["t1"],
      },
    ],
    "restored:y",
  );
  render(<App />);
  expect(screen.getByText(strings.session.disconnected)).toBeInTheDocument();
  expect(screen.queryByText(strings.grid.readOnlyEngine)).toBeNull();
  expect(commitButton()).not.toHaveAttribute("data-tooltip", strings.grid.readOnlyEngine);
  let resolve!: (i: WorkspaceInfo) => void;
  vi.mocked(ipc.workspaceOpen).mockImplementation(() => new Promise((r) => (resolve = r)));
  let p!: Promise<void>;
  act(() => {
    p = useWorkspaces.getState().openWorkspace("c1");
  });
  expect(await screen.findByText(strings.session.connecting)).toBeInTheDocument();
  expect(screen.queryByText(strings.grid.readOnlyEngine)).toBeNull();
  await act(async () => {
    resolve(info("postgres", "w5", null));
    await p;
  });
  await editAndExpectCommittable("t1");
});
