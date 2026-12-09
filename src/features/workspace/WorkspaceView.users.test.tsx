import { EditorView } from "@codemirror/view";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { Catalog, CellValue, ResultSet } from "../../lib/types";
import { useCatalog } from "../../stores/catalog";
import { useChrome } from "../../stores/chrome";
import { useConnections } from "../../stores/connections";
import { useQueryRuns } from "../../stores/queryRuns";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { type Tab, type Workspace, documentCapabilities, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { tableInfo } from "../../test/tableInfo";
import type { DataGridProps } from "../grid/DataGrid";
import { CommandPalette } from "../palette/CommandPalette";
import { WorkspaceView } from "./WorkspaceView";

// Users and Privileges (user management plan, Task 5) in the workspace view: the palette's
// request opens the workspace's dialog, only where it can run, and closing it gives the focus
// back to the pane that had it. The real table and SQL tabs in two panes, the canvas grid
// stubbed, the backend mocked (the `users_*` commands come with Task 4).
vi.mock("../../lib/ipc");
vi.mock("../grid/DataGrid", () => ({
  DataGrid: (p: DataGridProps) => <div data-testid="grid" data-ready={p.editing ? "yes" : "no"} />,
}));
vi.mock("../sidebar/Sidebar", () => ({ Sidebar: () => null, useSidebarShortcuts: () => {} }));
vi.mock("../../lib/windowResize", () => ({ onWindowResized: vi.fn(async () => () => {}) }));
// CodeMirror measures text ranges, which jsdom does not lay out.
if (!Range.prototype.getClientRects) {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
}

const S = strings.users;
const WITH_USERS = { ...sqlCapabilities("postgres"), users: true };
const WITHOUT_USERS = { ...sqlCapabilities("postgres"), users: false };

const int = (v: number): CellValue => ({ t: "int", v });
const page: ResultSet = { columns: [{ name: "id", typeName: "int" }], rows: [[int(1)]], truncated: false };
const T1: Tab = { id: "t1", kind: "table", object: { schema: "public", name: "users" }, title: "users", preview: false };
const Q1: Tab = { id: "q1", kind: "query", title: "Query 1", sql: "select 1", sqlSessionId: null };

const ws = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  capabilities: WITH_USERS,
  status: "connected",
  database: null,
  schemas: ["public"],
  currentSchema: "public",
  tabs: [Q1],
  activeTabId: "q1",
  mru: ["q1"],
  ...over,
});
/** Split: the table on the left, the SQL tab on the right, focused. */
const splitWs = (over: Partial<Workspace> = {}) =>
  ws({
    tabs: [T1, { ...Q1, pane: 1 }],
    activeTabId: "q1",
    mru: ["q1", "t1"],
    split: { direction: "right", ratio: 0.5, focused: 1, otherActiveTabId: "t1" },
    ...over,
  });

function Live() {
  const w = useWorkspaces((s) => s.workspaces.find((x) => x.id === s.activeWorkspaceId));
  return w ? <WorkspaceView key={w.id} workspace={w} /> : null;
}

const current = () => useWorkspaces.getState().workspaces[0];
const usersDialog = () => screen.queryByRole("dialog", { name: S.title });
const left = () => screen.getByRole("group", { name: strings.workspace.paneNames.right[0] });
const right = () => screen.getByRole("group", { name: strings.workspace.paneNames.right[1] });
const host = () => useChrome.getState().usersHost;
const request = (workspaceId = "w1") => act(() => useChrome.getState().requestUsers(workspaceId));

/** The SQL editor on screen, once mounted. */
async function editor(): Promise<EditorView> {
  let view: EditorView | null = null;
  await waitFor(() => {
    const content = document.querySelector(".cm-content");
    view = content ? EditorView.findFromDOM(content as HTMLElement) : null;
    expect(view).not.toBeNull();
  });
  return view as unknown as EditorView;
}

function setup(w: Workspace = ws()) {
  cleanup();
  useWorkspaces.setState({ workspaces: [w], activeWorkspaceId: "w1", closeRequest: null });
  return render(<Live />);
}

beforeEach(() => {
  vi.resetAllMocks();
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  useSettings.setState({ settings: DEFAULT_SETTINGS });
  useChrome.setState(useChrome.getInitialState());
  useQueryRuns.setState({ runs: {} });
  useCatalog.setState({ catalogs: {}, errors: {}, loading: {} });
  useConnections.setState({ items: [] });
  vi.mocked(ipc.tableInfo).mockResolvedValue(tableInfo());
  vi.mocked(ipc.tablePage).mockResolvedValue(page);
  vi.mocked(ipc.tableCount).mockResolvedValue({ t: "exact", v: 1 });
  vi.mocked(ipc.changesPreview).mockResolvedValue([]);
  vi.mocked(ipc.tableDdl).mockResolvedValue("");
  vi.mocked(ipc.catalogGet).mockResolvedValue({ schema: "public", tables: [] } as Catalog);
  vi.mocked(ipc.usersList).mockResolvedValue({
    accounts: [{ account: { name: "alice", host: null }, kind: "user", system: false, locked: false }],
    limitations: [],
  });
  vi.mocked(ipc.userDetail).mockImplementation(async (_ws, account) => ({
    account,
    kind: "user",
    attributes: [],
    memberOf: [],
    members: [],
    privileges: [],
    truncated: false,
    database: null,
    limitations: [],
  }));
});

test("palette_request_opens_users_dialog: a request for this workspace shows its dialog, read for this workspace", async () => {
  setup();
  expect(usersDialog()).toBeNull();
  expect(ipc.usersList).not.toHaveBeenCalled();
  request();
  const dialog = await screen.findByRole("dialog", { name: S.title });
  expect(dialog).toHaveAttribute("aria-modal", "true");
  // The workspace's own connection, named in the dialog.
  expect(dialog).toHaveAccessibleDescription("PG");
  await waitFor(() => expect(ipc.usersList).toHaveBeenCalledWith("w1"));
  expect(await within(dialog).findByRole("option")).toHaveAccessibleName(S.rowLabel(["alice", S.kind.user]));
  // A second request while it is open changes nothing: one dialog, one read.
  request();
  expect(screen.getAllByRole("dialog")).toHaveLength(1);
  expect(ipc.usersList).toHaveBeenCalledTimes(1);
  await userEvent.click(within(dialog).getByRole("button", { name: S.close }));
  expect(usersDialog()).toBeNull();
  // Asked again, it opens again and reads again.
  request();
  expect(await screen.findByRole("dialog", { name: S.title })).toBeInTheDocument();
  await waitFor(() => expect(ipc.usersList).toHaveBeenCalledTimes(2));
});

test("a request made before the view mounted, or for another workspace, opens nothing", async () => {
  request();
  setup();
  expect(usersDialog()).toBeNull();
  request("w2");
  expect(usersDialog()).toBeNull();
  expect(ipc.usersList).not.toHaveBeenCalled();
  // This workspace's own request still works afterwards.
  request("w1");
  expect(await screen.findByRole("dialog", { name: S.title })).toBeInTheDocument();
});

test("a request is ignored without the capability or while not connected: no dialog, nothing reaches the backend", () => {
  for (const over of [
    { capabilities: WITHOUT_USERS },
    { capabilities: undefined },
    { dialect: "sqlite" as const, capabilities: sqlCapabilities("sqlite") },
    { dialect: null, capabilities: documentCapabilities, tabs: [], activeTabId: null, mru: [] },
    { status: "disconnected" as const },
    { status: "connecting" as const },
  ]) {
    setup(ws(over));
    request();
    expect(usersDialog(), JSON.stringify(over)).toBeNull();
    expect(host(), JSON.stringify(over)).toBeNull();
  }
  expect(ipc.usersList).not.toHaveBeenCalled();
  expect(ipc.userDetail).not.toHaveBeenCalled();
});

test("the view offers Users and Privileges to the palette only while it can show it (usersHost)", () => {
  setup();
  expect(host()).toBe("w1");
  // The workspace disconnects: the offer goes; it comes back with the connection.
  act(() => useWorkspaces.setState({ workspaces: [{ ...current(), status: "disconnected" }] }));
  expect(host()).toBeNull();
  act(() => useWorkspaces.setState({ workspaces: [{ ...current(), status: "connected" }] }));
  expect(host()).toBe("w1");
  // The connection list replaces the view (it unmounts): nobody would answer a request.
  cleanup();
  expect(host()).toBeNull();
  // A view that withdraws does not drop another workspace's offer.
  act(() => useChrome.getState().setUsersHost("w2", true));
  act(() => useChrome.getState().setUsersHost("w1", false));
  expect(host()).toBe("w2");
});

test("the dialog goes with the connection: a workspace that disconnects closes it, and reconnecting does not bring it back", async () => {
  setup();
  request();
  await screen.findByRole("dialog", { name: S.title });
  act(() => useWorkspaces.setState({ workspaces: [{ ...current(), status: "disconnected" }] }));
  expect(usersDialog()).toBeNull();
  act(() => useWorkspaces.setState({ workspaces: [{ ...current(), status: "connected" }] }));
  expect(usersDialog()).toBeNull();
  expect(ipc.usersList).toHaveBeenCalledTimes(1);
});

// ---- Through the palette, in a split workspace ----

/** The workspace with the palette; `pick` opens it, lists the actions and picks one by its title. */
function withPalette(w: Workspace) {
  useWorkspaces.setState({ workspaces: [w], activeWorkspaceId: "w1", closeRequest: null });
  render(
    <>
      <Live />
      <CommandPalette onOpenConnection={vi.fn()} onNewConnection={vi.fn()} onShowConnections={vi.fn()} onOpenSqliteFile={vi.fn()} onShowWorkspace={vi.fn()} />
    </>,
  );
  const user = userEvent.setup();
  const actionRow = () => screen.queryAllByRole("option").find((o) => o.getAttribute("data-value") === "action:users.open");
  const openActions = async (typed: string) => {
    await user.keyboard("{Control>}p{/Control}");
    await user.type(await screen.findByRole("combobox"), `>${typed}`);
  };
  return { user, actionRow, openActions };
}

test("palette_lists_users_only_where_it_can_run: no row without the capability or while disconnected, never a disabled one", async () => {
  for (const w of [ws({ capabilities: WITHOUT_USERS }), ws({ status: "disconnected" }), ws({ dialect: "sqlite", capabilities: sqlCapabilities("sqlite") })]) {
    cleanup();
    const { user, actionRow, openActions } = withPalette(w);
    await openActions("");
    // The palette's actions are listed, this one is not among them.
    expect(await screen.findByText(strings.palette.action.newConnection)).toBeInTheDocument();
    expect(actionRow()).toBeUndefined();
    expect(screen.queryByText(strings.palette.action.users)).toBeNull();
    await user.keyboard("{Escape}");
  }
});

test("users_dialog_from_the_palette_belongs_to_the_workspace: one dialog outside the panes, and the focus goes back to the pane that had it", async () => {
  const { user, actionRow, openActions } = withPalette(splitWs());
  await waitFor(() => expect(screen.getAllByTestId("grid").filter((g) => g.dataset.ready === "yes")).toHaveLength(1));
  const view = await editor();
  act(() => view.focus());
  expect(current().split?.focused).toBe(1);

  await openActions("users");
  const option = await waitFor(() => {
    const o = actionRow();
    expect(o).toBeDefined();
    return o as HTMLElement;
  });
  // No shortcut is shown: the action has none.
  expect(option).toHaveTextContent(strings.palette.action.users);
  expect(option.querySelector("kbd")).toBeNull();
  await user.click(option);
  const dialog = await screen.findByRole("dialog", { name: S.title });
  expect(screen.queryByRole("dialog", { name: strings.palette.label })).toBeNull();
  // One dialog for the workspace, in neither pane.
  expect(screen.getAllByRole("dialog")).toHaveLength(1);
  expect(left()).not.toContainElement(dialog);
  expect(right()).not.toContainElement(dialog);
  await waitFor(() => expect(ipc.usersList).toHaveBeenCalledWith("w1"));
  // The palette's own give-back runs after a tick: the dialog keeps the focus.
  await act(() => new Promise((r) => setTimeout(r, 10)));
  expect(dialog).toContainElement(document.activeElement as HTMLElement);
  expect(within(dialog).getByRole("textbox", { name: S.filter })).toHaveFocus();

  await user.keyboard("{Escape}");
  expect(usersDialog()).toBeNull();
  // Back in the pane that had the focus when the palette opened: its SQL editor, not the body, not the left pane.
  expect(view.hasFocus).toBe(true);
  expect(current().split?.focused).toBe(1);
  expect(current().activeTabId).toBe("q1");
  expect(left()).not.toContainElement(document.activeElement as HTMLElement);
});

test("users_dialog_restores_focus_under_the_split_rule: never into the pane that is no longer the focused one", async () => {
  setup(splitWs({ split: { direction: "right", ratio: 0.5, focused: 0, otherActiveTabId: "q1" }, activeTabId: "t1", mru: ["t1", "q1"] }));
  await waitFor(() => expect(screen.getAllByTestId("grid").filter((g) => g.dataset.ready === "yes")).toHaveLength(1));
  // Opened from the left pane (its tab has the focus).
  const opener = within(left()).getByRole("tab", { name: "users" });
  act(() => opener.focus());
  expect(current().split?.focused).toBe(0);
  request();
  const dialog = await screen.findByRole("dialog", { name: S.title });
  await userEvent.click(within(dialog).getByRole("button", { name: S.close }));
  expect(usersDialog()).toBeNull();
  expect(opener).toHaveFocus();
  expect(current().split?.focused).toBe(0);

  // The store focuses the other pane while the dialog is open: the focus given back follows
  // it there (guardFocusRestore), it never lands in the pane that is not the focused one.
  request();
  await screen.findByRole("dialog", { name: S.title });
  act(() => useWorkspaces.getState().focusPane("w1", 1));
  await userEvent.keyboard("{Escape}");
  expect(usersDialog()).toBeNull();
  expect(current().split?.focused).toBe(1);
  expect(right()).toContainElement(document.activeElement as HTMLElement);
  expect(left()).not.toContainElement(document.activeElement as HTMLElement);
});
