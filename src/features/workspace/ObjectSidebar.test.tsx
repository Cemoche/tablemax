import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, onTestFinished, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { Capabilities, CollectionInfo } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import { useFlags } from "../../stores/flags";
import { useSettings } from "../../stores/settings";
import { useSidebar } from "../../stores/sidebar";
import { useDiagramViews } from "../../stores/diagramViews";
import { __resetTransfersForTests, useTransfers } from "../../stores/transfers";
import { type Workspace, documentCapabilities, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { TOOLTIP_DELAY_MS } from "../chrome/TooltipLayer";
import { clearStatsTips } from "../documents/statsTip";
import { FUNCTIONS_GRACE_MS, ObjectSidebar } from "./ObjectSidebar";

vi.mock("../../lib/ipc");

const workspace: Workspace = {
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  status: "connected",
  database: null,
  schemas: ["public", "audit"],
  currentSchema: "public",
  tabs: [],
  activeTabId: null,
  mru: [],
};

beforeEach(() => {
  vi.resetAllMocks();
  useSidebar.setState({ match: "contains", showTables: true, showViews: true, focusSearch: false });
  useChrome.setState({ tableViews: {} });
  useWorkspaces.setState({ workspaces: [workspace], activeWorkspaceId: "w1" });
  vi.mocked(ipc.routinesList).mockResolvedValue([
    { schema: "public", name: "do_thing", kind: "function" },
    { schema: "public", name: "purge", kind: "procedure" },
  ]);
  vi.mocked(ipc.catalogGet).mockResolvedValue({ schema: "public", objects: [] } as never);
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  vi.mocked(ipc.objectsList).mockResolvedValue([
    { schema: "public", name: "Accounts", kind: "table" },
    { schema: "public", name: "users", kind: "table" },
    { schema: "public", name: "active_users", kind: "view" },
    { schema: "public", name: "orders", kind: "table" },
  ]);
});

test("sidebar filter is case-insensitive and keeps tables before views", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  await screen.findByRole("treeitem", { name: /Accounts/ });
  expect(ipc.objectsList).toHaveBeenCalledWith("w1", "public");
  await userEvent.type(screen.getByRole("searchbox"), "USER");
  const items = screen.getAllByRole("treeitem", { name: /users/i }).map((b) => b.textContent);
  expect(items[0]).toContain("users");
  expect(items[1]).toContain("active_users");
  expect(screen.queryByRole("treeitem", { name: /orders/ })).toBeNull();
});

test("clicking an object opens a table tab", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  await userEvent.click(await screen.findByRole("treeitem", { name: /orders/ }));
  await waitFor(() => expect(useWorkspaces.getState().workspaces[0].tabs).toHaveLength(1));
  expect(useWorkspaces.getState().workspaces[0].tabs[0]).toMatchObject({
    kind: "table",
    title: "orders",
  });
});

test("single click opens a preview tab, double click pins it", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  const orders = await screen.findByRole("treeitem", { name: /orders/ });
  await userEvent.click(orders);
  expect(useWorkspaces.getState().workspaces[0].tabs[0]).toMatchObject({ preview: true });
  await userEvent.dblClick(orders);
  const tabs = useWorkspaces.getState().workspaces[0].tabs;
  expect(tabs).toHaveLength(1);
  expect(tabs[0]).toMatchObject({ preview: false });
});

test("sections collapse and the filter applies to routines", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  await screen.findByRole("treeitem", { name: /do_thing/ });
  const routines = screen.getByRole("treeitem", { name: strings.sidebar.routines, expanded: true });
  await userEvent.type(screen.getByRole("searchbox"), "purge");
  expect(screen.queryByRole("treeitem", { name: /do_thing/ })).toBeNull();
  expect(screen.getByRole("treeitem", { name: /purge/ })).toBeTruthy();
  expect(screen.queryByRole("treeitem", { name: /orders/ })).toBeNull();
  await userEvent.click(routines);
  expect(routines.getAttribute("aria-expanded")).toBe("false");
  expect(screen.queryByRole("treeitem", { name: /purge/ })).toBeNull();
});

test("views section lists views apart from tables", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  await screen.findByRole("treeitem", { name: /orders/ });
  expect(screen.getByRole("treeitem", { name: strings.sidebar.tables })).toBeTruthy();
  expect(screen.getByRole("treeitem", { name: strings.sidebar.views })).toBeTruthy();
});

const openMenu = async (name: RegExp) => {
  fireEvent.contextMenu(await screen.findByRole("treeitem", { name }));
  return screen.findByRole("menu");
};
const M = strings.sidebar.menu;

test("object_context_menu_actions: the items, in order, and what each does", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  vi.mocked(ipc.tableDdl).mockResolvedValue("CREATE TABLE orders (id int);");
  render(<ObjectSidebar workspace={workspace} />);
  const menu = await openMenu(/orders/);
  expect(within(menu).getAllByRole("menuitem").map((i) => i.getAttribute("aria-label") ?? i.textContent)).toEqual([
    M.openNewTab,
    M.openStructure,
    M.export,
    M.importCsv,
    M.copyName,
    M.copyCreate,
    M.copySelectTop,
    // Structure editing is on for PostgreSQL (activation, #560).
    strings.tableActions.menu.truncate,
    strings.tableActions.menu.drop,
    M.refresh,
  ]);
  // The two scripts sit under a "Copy script as" heading.
  expect(within(menu).getByText(M.copyScriptAs)).toBeInTheDocument();

  await userEvent.click(within(menu).getByRole("menuitem", { name: M.openNewTab }));
  expect(screen.queryByRole("menu")).toBeNull();
  expect(useWorkspaces.getState().workspaces[0].tabs[0]).toMatchObject({ kind: "table", title: "orders", preview: false });

  await userEvent.click(within(await openMenu(/Accounts/)).getByRole("menuitem", { name: M.openStructure }));
  const accounts = useWorkspaces.getState().workspaces[0].tabs.find((t) => t.title === "Accounts")!;
  expect(accounts).toMatchObject({ kind: "table", preview: false });
  expect(useWorkspaces.getState().workspaces[0].activeTabId).toBe(accounts.id);
  expect(useChrome.getState().tableViews[accounts.id]).toBe("structure");

  await userEvent.click(within(await openMenu(/orders/)).getByRole("menuitem", { name: M.copyName }));
  expect(writeText).toHaveBeenLastCalledWith("orders");

  await userEvent.click(within(await openMenu(/orders/)).getByRole("menuitem", { name: M.copyCreate }));
  expect(ipc.tableDdl).toHaveBeenCalledWith("w1", { schema: "public", name: "orders" });
  await waitFor(() => expect(writeText).toHaveBeenLastCalledWith("CREATE TABLE orders (id int);"));

  await userEvent.click(within(await openMenu(/orders/)).getByRole("menuitem", { name: M.copySelectTop }));
  expect(writeText).toHaveBeenLastCalledWith('SELECT * FROM "public"."orders" LIMIT 100;');

  expect(ipc.objectsList).toHaveBeenCalledTimes(1);
  await userEvent.click(within(await openMenu(/orders/)).getByRole("menuitem", { name: M.refresh }));
  await waitFor(() => expect(ipc.objectsList).toHaveBeenCalledTimes(2));
  expect(ipc.catalogGet).toHaveBeenCalledWith("w1", "public", true);
});

test("a failed CREATE script is reported in the sidebar", async () => {
  Object.defineProperty(navigator, "clipboard", { value: { writeText: vi.fn() }, configurable: true });
  vi.mocked(ipc.tableDdl).mockRejectedValue({ kind: "query", message: "no rights" });
  render(<ObjectSidebar workspace={workspace} />);
  await userEvent.click(within(await openMenu(/orders/)).getByRole("menuitem", { name: M.copyCreate }));
  expect(await screen.findByText(strings.sidebar.copyFailed("no rights"))).toBeInTheDocument();
});

test("the menu: Escape closes it and gives the focus back to its row, arrows move through the items", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  const menu = await openMenu(/orders/);
  const items = within(menu).getAllByRole("menuitem");
  expect(items[0]).toHaveFocus();
  await userEvent.keyboard("{ArrowDown}");
  expect(items[1]).toHaveFocus();
  await userEvent.keyboard("{ArrowUp}{ArrowUp}");
  expect(items[items.length - 1]).toHaveFocus();
  await userEvent.keyboard("{Escape}");
  expect(screen.queryByRole("menu")).toBeNull();
  expect(screen.getByRole("treeitem", { name: "orders" })).toHaveFocus();
  // A press outside on nothing focusable closes it too, the focus goes back the same way.
  await openMenu(/Accounts/);
  fireEvent.mouseDown(document.body);
  expect(screen.queryByRole("menu")).toBeNull();
  await waitFor(() => expect(screen.getByRole("treeitem", { name: "Accounts" })).toHaveFocus());
});

/** Stands for the SQL editor or the grid: they focus themselves on mousedown (preventDefault). */
const SelfFocusing = () => (
  <input
    aria-label="editor stand-in"
    onMouseDown={(e) => {
      e.preventDefault();
      e.currentTarget.focus();
    }}
  />
);

test("a press outside on something that takes the focus leaves the focus there", async () => {
  render(
    <>
      <ObjectSidebar workspace={workspace} />
      <SelfFocusing />
    </>,
  );
  await openMenu(/orders/);
  const editor = screen.getByRole("textbox", { name: "editor stand-in" });
  fireEvent.mouseDown(editor);
  expect(screen.queryByRole("menu")).toBeNull();
  expect(editor).toHaveFocus();
  await act(() => new Promise((r) => setTimeout(r, 20)));
  expect(editor).toHaveFocus();
});

test("the focus goes back to the same object after the rows moved under the open menu", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  await openMenu(/active_users/);
  // The rows shift while the menu is open (Accounts and orders go away).
  fireEvent.change(screen.getByRole("searchbox", { name: S.searchLabel }), { target: { value: "user" } });
  expect(names()).toEqual(["users", "active_users"]);
  await userEvent.keyboard("{Escape}");
  expect(item("active_users")).toHaveFocus();
  expect(item("active_users").tabIndex).toBe(0);
});

test("Shift+F10 opens the menu of the focused row", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  const orders = await screen.findByRole("treeitem", { name: "orders" });
  orders.focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  expect(await screen.findByRole("menu")).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  expect(orders).toHaveFocus();
});

test("routine menu offers Copy name and Refresh", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  render(<ObjectSidebar workspace={workspace} />);
  const menu = await openMenu(/do_thing/);
  expect(within(menu).getAllByRole("menuitem").map((i) => i.textContent)).toEqual([M.copyName, M.refresh]);
  await userEvent.click(within(menu).getByRole("menuitem", { name: M.copyName }));
  expect(writeText).toHaveBeenCalledWith("do_thing");
});

test.each([
  ["postgres", "public", 'we"ird', 'SELECT * FROM "public"."we""ird" LIMIT 100;'],
  ["mySql", "shop", "we`ird", "SELECT * FROM `shop`.`we``ird` LIMIT 100;"],
  ["sqlite", "main", 'we"ird', 'SELECT * FROM "we""ird" LIMIT 100;'],
] as const)("SELECT top 100 for %s quotes the name", async (dialect, schema, name, sql) => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  vi.mocked(ipc.objectsList).mockResolvedValue([{ schema, name, kind: "table" }]);
  const ws = { ...workspace, dialect, currentSchema: schema };
  useWorkspaces.setState({ workspaces: [ws] });
  render(<ObjectSidebar workspace={ws} />);
  await userEvent.click(
    within(await openMenu(new RegExp(name.replace(/[`"]/g, ".")))).getByRole("menuitem", { name: M.copySelectTop }),
  );
  expect(writeText).toHaveBeenCalledWith(sql);
});

test("first_rows_uses_top_on_sql_server", async () => {
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  vi.mocked(ipc.objectsList).mockResolvedValue([{ schema: "dbo", name: "we]ird", kind: "table" }]);
  const ws = { ...workspace, dialect: "sqlServer" as const, schemas: ["dbo"], currentSchema: "dbo" };
  useWorkspaces.setState({ workspaces: [ws] });
  render(<ObjectSidebar workspace={ws} />);
  await userEvent.click(within(await openMenu(/we.ird/)).getByRole("menuitem", { name: M.copySelectTop }));
  // T-SQL has no LIMIT.
  expect(writeText).toHaveBeenCalledWith("SELECT TOP 100 * FROM [dbo].[we]]ird];");
});

test("Refresh reloads objects and routines and forces the catalog", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  await userEvent.click(within(await openMenu(/orders/)).getByRole("menuitem", { name: M.refresh }));
  await waitFor(() => expect(ipc.objectsList).toHaveBeenCalledTimes(2));
  expect(ipc.routinesList).toHaveBeenCalledTimes(2);
  expect(ipc.catalogGet).toHaveBeenCalledWith("w1", "public", true);
});

test("switching database reloads objects and routines even when the schema stays", async () => {
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue({
    workspaceId: "w1",
    dialect: "postgres",
    database: "other",
  } as never);
  useWorkspaces.setState({ workspaces: [{ ...workspace, database: "app" }] });
  const view = (ws: Workspace) => <ObjectSidebar workspace={ws} />;
  const { rerender } = render(view({ ...workspace, database: "app" }));
  await screen.findByRole("treeitem", { name: /orders/ });
  vi.mocked(ipc.objectsList).mockResolvedValue([{ schema: "public", name: "fresh", kind: "table" }]);
  // Ctrl+K (the palette) switches the database now; the sidebar follows the workspace.
  await act(() => useWorkspaces.getState().switchDatabase("w1", "other"));
  await waitFor(() => expect(useWorkspaces.getState().workspaces[0].database).toBe("other"));
  rerender(view(useWorkspaces.getState().workspaces[0]));
  expect(await screen.findByRole("treeitem", { name: /fresh/ })).toBeTruthy();
  expect(screen.queryByRole("treeitem", { name: /orders/ })).toBeNull();
});

/** A connection without SQL (e.g. a document database). */
const NO_SQL: Capabilities = { ...documentCapabilities };

test("without the capabilities: no routines, no CREATE and no SELECT script", async () => {
  render(<ObjectSidebar workspace={{ ...workspace, dialect: null, capabilities: NO_SQL }} />);
  await screen.findByRole("treeitem", { name: /orders/ });
  expect(screen.queryByRole("treeitem", { name: strings.sidebar.routines })).toBeNull();
  expect(ipc.routinesList).not.toHaveBeenCalled();
  fireEvent.contextMenu(screen.getByRole("treeitem", { name: /orders/ }));
  const menu = await screen.findByRole("menu");
  expect(within(menu).queryByRole("menuitem", { name: M.copySelectTop })).toBeNull();
  expect(within(menu).queryByRole("menuitem", { name: M.copyCreate })).toBeNull();
  expect(within(menu).queryByText(M.copyScriptAs)).toBeNull();
  expect(within(menu).getByRole("menuitem", { name: M.openNewTab })).toBeTruthy();
});

test("no_export_entry_on_documents", async () => {
  render(<ObjectSidebar workspace={{ ...workspace, dialect: null, capabilities: NO_SQL }} />);
  const menu = await openMenu(/orders/);
  expect(within(menu).queryByRole("menuitem", { name: M.export })).toBeNull();
});

test("export_entry_only_where_the_backend_exports", async () => {
  for (const dialect of ["postgres", "mySql", "sqlite"] as const) {
    const view = render(<ObjectSidebar workspace={{ ...workspace, dialect }} />);
    const menu = await openMenu(/orders/);
    expect(within(menu).getByRole("menuitem", { name: M.export })).toBeTruthy();
    view.unmount();
  }
  for (const dialect of ["sqlServer", "clickHouse"] as const) {
    const view = render(<ObjectSidebar workspace={{ ...workspace, dialect, capabilities: sqlCapabilities(dialect) }} />);
    const menu = await openMenu(/orders/);
    expect(within(menu).queryByRole("menuitem", { name: M.export })).toBeNull();
    view.unmount();
  }
});

test("a late table_info reply of an older Export does not open its window", async () => {
  __resetTransfersForTests();
  const answers: Record<string, (v: never) => void> = {};
  vi.mocked(ipc.tableInfo).mockImplementation(
    (_w, object) => new Promise((r) => (answers[object.name] = r as never)) as never,
  );
  render(<ObjectSidebar workspace={workspace} />);
  await userEvent.click(within(await openMenu(/orders/)).getByRole("menuitem", { name: M.export }));
  await userEvent.click(within(await openMenu(/active_users/)).getByRole("menuitem", { name: M.export }));
  const reply = (name: string) => ({ object: { schema: "public", name }, kind: "table", columns: [{ name: "id" }] }) as never;
  await act(async () => answers.active_users(reply("active_users")));
  await act(async () => answers.orders(reply("orders")));
  expect(useTransfers.getState().dialog).toMatchObject({ title: "active_users" });
});

test("export_entry_for_tables_and_views", async () => {
  __resetTransfersForTests();
  const columns = (names: string[]) => names.map((name) => ({ name }));
  vi.mocked(ipc.tableInfo).mockImplementation(async (_w, object) =>
    ({ object, kind: object.name === "active_users" ? "view" : "table", columns: columns(["id", "total"]) }) as never,
  );
  render(<ObjectSidebar workspace={workspace} />);
  await userEvent.click(within(await openMenu(/orders/)).getByRole("menuitem", { name: M.export }));
  const orders = { schema: "public", name: "orders" };
  // All the rows, all the columns of table_info, in definition order.
  await waitFor(() => expect(useTransfers.getState().dialog).not.toBeNull());
  expect(ipc.tableInfo).toHaveBeenCalledWith("w1", orders, false);
  expect(useTransfers.getState().dialog).toEqual({
    workspaceId: "w1",
    title: "orders",
    source: { kind: "table", object: orders, columns: [], filters: [], combine: "and", sort: null },
    columns: ["id", "total"],
    checked: ["id", "total"],
    tableSource: true,
  });
  useTransfers.getState().closeDialog();

  // A view: no DROP / CREATE.
  await userEvent.click(within(await openMenu(/active_users/)).getByRole("menuitem", { name: M.export }));
  await waitFor(() => expect(useTransfers.getState().dialog).toMatchObject({ title: "active_users", tableSource: false }));
  useTransfers.getState().closeDialog();

  // The table's columns could not be read: said, no window.
  vi.mocked(ipc.tableInfo).mockRejectedValue({ kind: "query", message: "no rights" });
  await userEvent.click(within(await openMenu(/orders/)).getByRole("menuitem", { name: M.export }));
  expect(await screen.findByText(S.exportFailed("no rights"))).toBeInTheDocument();
  expect(useTransfers.getState().dialog).toBeNull();
});

test("menu_offers_truncate_and_drop_for_tables_with_the_capability", async () => {
  const T = strings.tableActions.menu;
  // A connection without the capability (an engine that does not edit structure): neither entry.
  const readOnly = { ...workspace, capabilities: { ...sqlCapabilities("postgres"), structureEditing: false } };
  useWorkspaces.setState({ workspaces: [readOnly] });
  let view = render(<ObjectSidebar workspace={readOnly} />);
  let menu = await openMenu(/orders/);
  expect(within(menu).queryByRole("menuitem", { name: T.truncate })).toBeNull();
  expect(within(menu).queryByRole("menuitem", { name: T.drop })).toBeNull();
  view.unmount();

  const editing = { ...workspace, capabilities: { ...sqlCapabilities("postgres"), structureEditing: true } };
  useWorkspaces.setState({ workspaces: [editing] });
  vi.mocked(ipc.tableInfo).mockResolvedValue({ identity: "oid:1" } as never);
  vi.mocked(ipc.tableActionPreview).mockResolvedValue({ statements: ['DROP TABLE "public"."orders"'], transactional: true, notes: [] });
  view = render(<ObjectSidebar workspace={editing} />);
  // A view or a function gets neither.
  menu = await openMenu(/active_users/);
  expect(within(menu).queryByRole("menuitem", { name: T.drop })).toBeNull();
  fireEvent.keyDown(menu, { key: "Escape" });
  menu = await openMenu(/orders/);
  const labels = within(menu).getAllByRole("menuitem").map((i) => i.getAttribute("aria-label") ?? i.textContent);
  expect(labels.slice(-3)).toEqual([T.truncate, T.drop, M.refresh]);
  await userEvent.click(within(menu).getByRole("menuitem", { name: T.drop }));
  const dialog = await screen.findByRole("dialog", { name: strings.tableActions.title.drop });
  expect(await within(dialog).findByText('DROP TABLE "public"."orders"')).toBeInTheDocument();
  expect(ipc.tableActionPreview).toHaveBeenCalledWith("w1", null, null, { schema: "public", name: "orders" }, { kind: "drop" });
  await userEvent.click(within(dialog).getByRole("button", { name: strings.tableActions.cancel }));
  expect(screen.queryByRole("dialog")).toBeNull();
  view.unmount();
});

test("import_entry_for_editable_tables_only", async () => {
  __resetTransfersForTests();
  // A table of a connection that imports: the CSV import window, the table preselected.
  let view = render(<ObjectSidebar workspace={workspace} />);
  await userEvent.click(within(await openMenu(/orders/)).getByRole("menuitem", { name: M.importCsv }));
  expect(useTransfers.getState().importDialog).toEqual({
    workspaceId: "w1",
    object: { schema: "public", name: "orders" },
  });
  useTransfers.getState().closeDialog();
  // A view takes no rows.
  expect(within(await openMenu(/active_users/)).queryByRole("menuitem", { name: M.importCsv })).toBeNull();
  view.unmount();
  // No grid editing, documents, engines the backend does not import: no entry.
  for (const w of [
    { ...workspace, capabilities: { ...sqlCapabilities("postgres"), gridEditing: false } },
    { ...workspace, dialect: null, capabilities: NO_SQL },
    { ...workspace, dialect: "sqlServer" as const, capabilities: sqlCapabilities("sqlServer") },
    { ...workspace, dialect: "clickHouse" as const, capabilities: sqlCapabilities("clickHouse") },
  ]) {
    view = render(<ObjectSidebar workspace={w} />);
    expect(within(await openMenu(/orders/)).queryByRole("menuitem", { name: M.importCsv })).toBeNull();
    view.unmount();
  }
});

test("the toolbar's Reload reloads the objects", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  await screen.findByRole("treeitem", { name: /Accounts/ });
  expect(ipc.objectsList).toHaveBeenCalledTimes(1);
  act(() => useChrome.getState().requestReload("w1"));
  await waitFor(() => expect(ipc.objectsList).toHaveBeenCalledTimes(2));
  // Another workspace's reload is not ours.
  act(() => useChrome.getState().requestReload("w2"));
  expect(ipc.objectsList).toHaveBeenCalledTimes(2);
});

const S = strings.sidebar;
const names = () =>
  screen
    .queryAllByRole("treeitem")
    .filter((b) => b.dataset.objectRow !== undefined)
    .map((b) => b.dataset.objectRow);

test("search_options_filter_tree: contains / starts with / ends with, tables and views", async () => {
  render(<ObjectSidebar workspace={{ ...workspace, capabilities: { ...NO_SQL, sqlEditor: true } }} />);
  await screen.findByRole("treeitem", { name: /Accounts/ });
  const search = screen.getByRole("searchbox", { name: S.searchLabel });
  expect(search).toHaveAttribute("placeholder", S.search);
  await userEvent.type(search, "users");
  expect(names()).toEqual(["users", "active_users"]);

  const options = screen.getByRole("button", { name: S.searchOptions });
  await userEvent.click(options);
  await userEvent.click(screen.getByRole("menuitemradio", { name: S.match.startsWith }));
  expect(useSidebar.getState().match).toBe("startsWith");
  expect(names()).toEqual(["users"]);

  await userEvent.click(options);
  expect(screen.getByRole("menuitemradio", { name: S.match.startsWith })).toHaveAttribute("aria-checked", "true");
  await userEvent.click(screen.getByRole("menuitemradio", { name: S.match.endsWith }));
  await userEvent.clear(search);
  await userEvent.type(search, "RS");
  expect(names()).toEqual(["users", "orders", "active_users"]);

  // Tables off: only the views are left.
  await userEvent.click(options);
  await userEvent.click(screen.getByRole("menuitemcheckbox", { name: S.showTables }));
  expect(names()).toEqual(["active_users"]);
  await userEvent.click(options);
  expect(screen.getByRole("menuitemcheckbox", { name: S.showTables })).toHaveAttribute("aria-checked", "false");
  await userEvent.click(screen.getByRole("menuitemcheckbox", { name: S.showViews }));
  expect(names()).toEqual([]);
  expect(screen.getByText(S.noMatch)).toBeInTheDocument();
});

test("tree_icons_by_kind: each row has the icon of its kind", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  const orders = await screen.findByRole("treeitem", { name: /orders/ });
  expect(within(orders).getByRole("img", { name: S.kinds.table })).toBeInTheDocument();
  const view = screen.getByRole("treeitem", { name: /active_users/ });
  expect(within(view).getByRole("img", { name: S.kinds.view })).toBeInTheDocument();
  const fn = await screen.findByRole("treeitem", { name: /do_thing/ });
  expect(within(fn).getByRole("img", { name: S.kinds.function })).toBeInTheDocument();
  const proc = screen.getByRole("treeitem", { name: /purge/ });
  expect(within(proc).getByRole("img", { name: S.kinds.procedure })).toBeInTheDocument();
});

test("long_names_truncate: one line with an ellipsis, the full name in the tooltip", async () => {
  const long = "a_really_long_table_name_that_does_not_fit_in_the_sidebar_at_all";
  vi.mocked(ipc.objectsList).mockResolvedValue([{ schema: "public", name: long, kind: "table" }]);
  render(<ObjectSidebar workspace={workspace} />);
  const row = await screen.findByRole("treeitem", { name: new RegExp(long) });
  expect(row).toHaveAttribute("data-tooltip", long);
  // Shown only while the name is cut (review #109).
  expect(row).toHaveAttribute("data-tooltip-overflow");
  expect(row).toHaveClass("whitespace-nowrap");
  expect(within(row).getByText(long)).toHaveClass("truncate");
});

test("the tree is monospace at the data font size, with 24 px rows", async () => {
  useSettings.setState((s) => ({ settings: { ...s.settings, dataFontSize: 15 } }));
  render(<ObjectSidebar workspace={workspace} />);
  const row = await screen.findByRole("treeitem", { name: /orders/ });
  const tree = row.closest("[data-tree]") as HTMLElement;
  expect(tree).toHaveClass("font-mono");
  expect(tree.style.fontSize).toBe("15px");
  expect(row.style.height).toBe("24px");
  useSettings.setState((s) => ({ settings: { ...s.settings, dataFontSize: 13 } }));
});

test("thousands of objects: only the rows in view are rendered, scrolling shows the others", async () => {
  vi.mocked(ipc.objectsList).mockResolvedValue(
    Array.from({ length: 5000 }, (_, i) => ({ schema: "public", name: `t${String(i).padStart(4, "0")}`, kind: "table" as const })),
  );
  vi.mocked(ipc.routinesList).mockResolvedValue([]);
  render(<ObjectSidebar workspace={workspace} />);
  await screen.findByRole("treeitem", { name: /t0000/ });
  expect(names().length).toBeLessThan(100);
  expect(screen.queryByRole("treeitem", { name: /t4999/ })).toBeNull();
  const scroller = screen.getByRole("treeitem", { name: /t0000/ }).closest("[data-tree]") as HTMLElement;
  scroller.scrollTop = 4990 * 24;
  fireEvent.scroll(scroller);
  expect(await screen.findByRole("treeitem", { name: /t4999/ })).toBeInTheDocument();
  expect(names().length).toBeLessThan(100);
});

const T = () => screen.getByRole("tree", { name: S.treeLabel });
const item = (name: string) => screen.getByRole("treeitem", { name });

test("the tree has tree semantics: levels, expanded sections, set sizes and positions", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  await screen.findByRole("treeitem", { name: "orders" });
  expect(T()).toBeInTheDocument();
  const tables = item(S.tables);
  expect(tables).toHaveAttribute("aria-level", "1");
  expect(tables).toHaveAttribute("aria-expanded", "true");
  expect(tables).toHaveAttribute("aria-setsize", "3");
  // Functions, Tables, Views (#154).
  expect(item(S.routines)).toHaveAttribute("aria-posinset", "1");
  expect(tables).toHaveAttribute("aria-posinset", "2");
  expect(item(S.views)).toHaveAttribute("aria-posinset", "3");
  const orders = item("orders");
  expect(orders).toHaveAttribute("aria-level", "2");
  // Tables and views expand to their columns (#104), closed at first.
  expect(orders).toHaveAttribute("aria-expanded", "false");
  // Accounts, users, orders: the third of three tables.
  expect(orders).toHaveAttribute("aria-setsize", "3");
  expect(orders).toHaveAttribute("aria-posinset", "3");
  expect(orders).toHaveAttribute("aria-selected", "false");
});

test("the tree is a single Tab stop (roving tabindex)", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  await screen.findByRole("treeitem", { name: "orders" });
  const stops = within(T())
    .getAllByRole("treeitem")
    .filter((r) => r.tabIndex === 0);
  expect(stops).toHaveLength(1);
  screen.getByRole("searchbox").focus();
  await userEvent.tab(); // search options
  await userEvent.tab();
  // The first row: the Functions header (#154).
  expect(item(S.routines)).toHaveFocus();
  // Functions, do_thing, purge, Tables, Accounts, users.
  await userEvent.keyboard("{ArrowDown}{ArrowDown}{ArrowDown}{ArrowDown}{ArrowDown}");
  expect(item("users")).toHaveFocus();
  expect(item("users").tabIndex).toBe(0);
  expect(item(S.routines).tabIndex).toBe(-1);
  // Tab leaves the tree; Shift+Tab comes back to the row that had the focus.
  await userEvent.tab();
  expect(T()).not.toContainElement(document.activeElement as HTMLElement);
  await userEvent.tab({ shift: true });
  expect(item("users")).toHaveFocus();
});

test("the Tab stop stays rendered once, at its place, when it is scrolled out of view", async () => {
  vi.mocked(ipc.objectsList).mockResolvedValue(
    Array.from({ length: 5000 }, (_, i) => ({ schema: "public", name: `t${String(i).padStart(4, "0")}`, kind: "table" as const })),
  );
  vi.mocked(ipc.routinesList).mockResolvedValue([]);
  render(<ObjectSidebar workspace={workspace} />);
  const first = await screen.findByRole("treeitem", { name: "t0000" });
  first.focus();
  const scroller = T();
  scroller.scrollTop = 5001 * 24;
  fireEvent.scroll(scroller);
  expect(await screen.findByRole("treeitem", { name: "t4999" })).toBeInTheDocument();
  const copies = within(scroller).getAllByRole("treeitem", { name: "t0000" });
  expect(copies).toHaveLength(1);
  expect(copies[0].tabIndex).toBe(0);
  // t0000 is the second row (after the Tables header).
  expect(copies[0].style.top).toBe("24px");
  expect(names().length).toBeLessThan(100);
});

test("arrow keys, Home and End move between the rows", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  const accounts = await screen.findByRole("treeitem", { name: "Accounts" });
  accounts.focus();
  await userEvent.keyboard("{ArrowDown}");
  expect(item("users")).toHaveFocus();
  await userEvent.keyboard("{ArrowUp}");
  expect(accounts).toHaveFocus();
  await screen.findByRole("treeitem", { name: "purge" });
  // Functions, Tables, Views (#154): the last row is the last view, the first the Functions header.
  await userEvent.keyboard("{End}");
  expect(item("active_users")).toHaveFocus();
  await userEvent.keyboard("{Home}");
  expect(item(S.routines)).toHaveFocus();
});

test("Left / Right collapse and expand a section, and move between a row and its section", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  const orders = await screen.findByRole("treeitem", { name: "orders" });
  orders.focus();
  // Left on an object: its section.
  await userEvent.keyboard("{ArrowLeft}");
  expect(item(S.tables)).toHaveFocus();
  // Left on an open section: collapse it (the focus stays).
  await userEvent.keyboard("{ArrowLeft}");
  expect(item(S.tables)).toHaveAttribute("aria-expanded", "false");
  expect(screen.queryByRole("treeitem", { name: "orders" })).toBeNull();
  expect(item(S.tables)).toHaveFocus();
  // Right on a closed section: expand it; Right again: its first child.
  await userEvent.keyboard("{ArrowRight}");
  expect(item(S.tables)).toHaveAttribute("aria-expanded", "true");
  expect(item(S.tables)).toHaveFocus();
  await userEvent.keyboard("{ArrowRight}");
  expect(item("Accounts")).toHaveFocus();
});

test("Enter opens the focused object in a tab, Enter on a section toggles it", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  const orders = await screen.findByRole("treeitem", { name: "orders" });
  orders.focus();
  await userEvent.keyboard("{Enter}");
  expect(useWorkspaces.getState().workspaces[0].tabs).toEqual([
    expect.objectContaining({ kind: "table", title: "orders", preview: false }),
  ]);
  item(S.views).focus();
  await userEvent.keyboard("{Enter}");
  expect(item(S.views)).toHaveAttribute("aria-expanded", "false");
});

test("the selection follows the active tab once another tab is shown", async () => {
  const Live = () => <ObjectSidebar workspace={useWorkspaces((s) => s.workspaces[0])} />;
  render(<Live />);
  await userEvent.click(await screen.findByRole("treeitem", { name: "orders" }));
  expect(item("orders")).toHaveAttribute("aria-selected", "true");
  // A routine click selects it; then another tab is shown: the selection follows it.
  await userEvent.click(await screen.findByRole("treeitem", { name: "do_thing" }));
  expect(item("do_thing")).toHaveAttribute("aria-selected", "true");
  act(() => useWorkspaces.getState().openTableTab("w1", { schema: "public", name: "Accounts" }));
  expect(item("do_thing")).toHaveAttribute("aria-selected", "false");
  expect(item("Accounts")).toHaveAttribute("aria-selected", "true");
  // A SQL tab: nothing is selected.
  act(() => useWorkspaces.getState().openQueryTab("w1"));
  expect(within(T()).queryAllByRole("treeitem", { selected: true })).toEqual([]);
});

test("Copy name without a clipboard reports the failure", async () => {
  Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
  render(<ObjectSidebar workspace={workspace} />);
  await userEvent.click(within(await openMenu(/orders/)).getByRole("menuitem", { name: M.copyName }));
  expect(await screen.findByRole("alert")).toHaveTextContent(S.copyFailed(S.clipboardUnavailable));
});

// ---- #104: expandable tables and views, plain section headers, colored icons ----

const col = (name: string, typeName: string) => ({
  name,
  typeName,
  baseType: typeName,
  nullable: true,
  default: null,
  autoIncrement: false,
  generated: false,
});
const info = (name: string, columns: ReturnType<typeof col>[]) =>
  ({ object: { schema: "public", name }, kind: "table", columns, primaryKey: [], indexes: [], foreignKeys: [], rowKey: null, hasRowid: false }) as never;
const chevronOf = (row: HTMLElement) => row.querySelector("[data-chevron]") as HTMLElement;

test("tree_expand_lazy_load: a table expands to its columns, loaded once and cached (#104)", async () => {
  vi.mocked(ipc.tableInfo).mockResolvedValue(info("orders", [col("id", "integer"), col("total", "numeric(10,2)")]));
  render(<ObjectSidebar workspace={workspace} />);
  const orders = await screen.findByRole("treeitem", { name: "orders" });
  // Nothing is loaded before the row is opened.
  expect(ipc.tableInfo).not.toHaveBeenCalled();
  await userEvent.click(chevronOf(orders));
  expect(item("orders")).toHaveAttribute("aria-expanded", "true");
  const id = await screen.findByRole("treeitem", { name: "id" });
  expect(id).toHaveAttribute("aria-level", "3");
  expect(id).toHaveAttribute("aria-setsize", "2");
  expect(id).toHaveTextContent("integer");
  expect(item("total")).toHaveAttribute("aria-posinset", "2");
  expect(ipc.tableInfo).toHaveBeenCalledWith("w1", { schema: "public", name: "orders" }, false);
  // The chevron toggles the row; it does not open a tab.
  expect(useWorkspaces.getState().workspaces[0].tabs).toHaveLength(0);
  // Closed and opened again: from the cache.
  await userEvent.click(chevronOf(item("orders")));
  expect(screen.queryByRole("treeitem", { name: "id" })).toBeNull();
  await userEvent.click(chevronOf(item("orders")));
  expect(await screen.findByRole("treeitem", { name: "id" })).toBeInTheDocument();
  expect(ipc.tableInfo).toHaveBeenCalledTimes(1);
});

test("a view expands too; loading and errors show as rows under it (#104)", async () => {
  let fail: (e: unknown) => void = () => {};
  vi.mocked(ipc.tableInfo).mockReturnValue(new Promise((_, reject) => (fail = reject)));
  render(<ObjectSidebar workspace={workspace} />);
  const view = await screen.findByRole("treeitem", { name: "active_users" });
  await userEvent.click(chevronOf(view));
  expect(await screen.findByRole("treeitem", { name: S.columnsLoading })).toHaveAttribute("aria-level", "3");
  await act(async () => fail({ kind: "query", message: "permission denied" }));
  expect(await screen.findByRole("treeitem", { name: S.columnsFailed("permission denied") })).toBeInTheDocument();
  expect(screen.queryByRole("treeitem", { name: S.columnsLoading })).toBeNull();
});

test("tree_keyboard: Right opens a table then enters its columns, Left goes back and closes (#104)", async () => {
  vi.mocked(ipc.tableInfo).mockResolvedValue(info("orders", [col("id", "integer")]));
  render(<ObjectSidebar workspace={workspace} />);
  const orders = await screen.findByRole("treeitem", { name: "orders" });
  orders.focus();
  await userEvent.keyboard("{ArrowRight}");
  expect(item("orders")).toHaveAttribute("aria-expanded", "true");
  expect(item("orders")).toHaveFocus();
  await screen.findByRole("treeitem", { name: "id" });
  await userEvent.keyboard("{ArrowRight}");
  expect(item("id")).toHaveFocus();
  // Left on a column: its table; Left on an open table: close it; Left again: the section.
  await userEvent.keyboard("{ArrowLeft}");
  expect(item("orders")).toHaveFocus();
  await userEvent.keyboard("{ArrowLeft}");
  expect(item("orders")).toHaveAttribute("aria-expanded", "false");
  expect(item("orders")).toHaveFocus();
  await userEvent.keyboard("{ArrowLeft}");
  expect(item(S.tables)).toHaveFocus();
  // Enter on a table still opens it.
  item("orders").focus();
  await userEvent.keyboard("{Enter}");
  expect(useWorkspaces.getState().workspaces[0].tabs).toEqual([expect.objectContaining({ title: "orders" })]);
});

test("refresh_keeps_columns: a reload keeps the open columns shown, reloads them from the database, and later loads stay cached (#104)", async () => {
  vi.mocked(ipc.tableInfo).mockImplementation(async (_w, o) => info(o.name, [col("id", "integer")]));
  render(<ObjectSidebar workspace={workspace} />);
  await userEvent.click(chevronOf(await screen.findByRole("treeitem", { name: "orders" })));
  const id = await screen.findByRole("treeitem", { name: "id" });
  id.focus();
  // The reload's answer for orders waits: its old columns stay on screen meanwhile.
  let answer: (v: never) => void = () => {};
  vi.mocked(ipc.tableInfo).mockImplementationOnce(() => new Promise((r) => (answer = r)));
  act(() => useChrome.getState().requestReload("w1"));
  await waitFor(() => expect(ipc.objectsList).toHaveBeenCalledTimes(2));
  await waitFor(() => expect(ipc.tableInfo).toHaveBeenLastCalledWith("w1", { schema: "public", name: "orders" }, true));
  expect(screen.queryByRole("treeitem", { name: S.columnsLoading })).toBeNull();
  expect(item("id")).toBe(id);
  expect(id).toHaveFocus();
  await act(async () => answer(info("orders", [col("id", "integer"), col("added", "text")])));
  expect(await screen.findByRole("treeitem", { name: "added" })).toBeInTheDocument();
  // Another table opened after the reload: from the backend's cache (refresh=false).
  await userEvent.click(chevronOf(item("users")));
  await waitFor(() => expect(ipc.tableInfo).toHaveBeenLastCalledWith("w1", { schema: "public", name: "users" }, false));
});

test("a table gone after a reload is closed, not loaded again (#104)", async () => {
  vi.mocked(ipc.tableInfo).mockImplementation(async (_w, o) => info(o.name, [col("id", "integer")]));
  render(<ObjectSidebar workspace={workspace} />);
  await userEvent.click(chevronOf(await screen.findByRole("treeitem", { name: "orders" })));
  await screen.findByRole("treeitem", { name: "id" });
  vi.mocked(ipc.objectsList).mockResolvedValue([{ schema: "public", name: "users", kind: "table" }]);
  act(() => useChrome.getState().requestReload("w1"));
  await waitFor(() => expect(screen.queryByRole("treeitem", { name: "orders" })).toBeNull());
  expect(ipc.tableInfo).toHaveBeenCalledTimes(1);
});

test("a failed column load is tried again on the next open (#104)", async () => {
  vi.mocked(ipc.tableInfo).mockRejectedValueOnce({ kind: "query", message: "boom" });
  render(<ObjectSidebar workspace={workspace} />);
  await userEvent.click(chevronOf(await screen.findByRole("treeitem", { name: "orders" })));
  expect(await screen.findByRole("treeitem", { name: S.columnsFailed("boom") })).toBeInTheDocument();
  vi.mocked(ipc.tableInfo).mockResolvedValue(info("orders", [col("id", "integer")]));
  await userEvent.click(chevronOf(item("orders")));
  await userEvent.click(chevronOf(item("orders")));
  expect(await screen.findByRole("treeitem", { name: "id" })).toBeInTheDocument();
  expect(ipc.tableInfo).toHaveBeenCalledTimes(2);
});

test("tree_section_headers: plain rows with a chevron, no bold small caps, no counts (#104)", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  await screen.findByRole("treeitem", { name: "orders" });
  for (const name of [S.tables, S.views, S.routines]) {
    const header = item(name);
    expect(header.textContent).toBe(name);
    expect(header.className).not.toMatch(/font-semibold|font-bold|text-xs|uppercase|small-caps/);
    expect(header.querySelector("svg")).not.toBeNull();
  }
  expect(S.routines).toBe("Functions");
});

test("Functions shows only when the engine returns functions (#104)", async () => {
  vi.mocked(ipc.routinesList).mockResolvedValue([]);
  render(<ObjectSidebar workspace={workspace} />);
  await screen.findByRole("treeitem", { name: "orders" });
  await waitFor(() => expect(ipc.routinesList).toHaveBeenCalled());
  expect(screen.queryByRole("treeitem", { name: S.routines })).toBeNull();
});

test("tree_icons_colors: tables blue, views purple (#104)", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  const orders = await screen.findByRole("treeitem", { name: "orders" });
  expect(within(orders).getByRole("img", { name: S.kinds.table })).toHaveClass("text-icon-table");
  const view = item("active_users");
  expect(within(view).getByRole("img", { name: S.kinds.view })).toHaveClass("text-icon-view");
});

// ---- #154: section order like TablePlus, column list retry ----

/** The section headers, top to bottom. */
const sections = () =>
  within(T())
    .getAllByRole("treeitem")
    .filter((r) => r.getAttribute("aria-level") === "1")
    .map((r) => r.getAttribute("aria-label"));

test("section_order: Functions, then Tables, then Views, as TablePlus (#154)", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  await screen.findByRole("treeitem", { name: "purge" });
  expect(sections()).toEqual([S.routines, S.tables, S.views]);
  const rows = within(T())
    .getAllByRole("treeitem")
    .map((r) => r.getAttribute("aria-label"));
  expect(rows).toEqual([S.routines, "do_thing", "purge", S.tables, "Accounts", "users", "orders", S.views, "active_users"]);
});

/** Fake timers for one test: the grace the tables give the functions (#154). */
function fakeTimers() {
  vi.useFakeTimers();
  onTestFinished(() => {
    vi.useRealTimers();
  });
}
const advance = (ms: number) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
type Routines = Awaited<ReturnType<typeof ipc.routinesList>>;

test("functions that answer within the grace land with the tables: nothing moves (#154)", async () => {
  fakeTimers();
  vi.mocked(ipc.routinesList).mockReturnValue(
    new Promise<Routines>((r) => setTimeout(() => r([{ schema: "public", name: "do_thing", kind: "function" }]), 100)),
  );
  render(<ObjectSidebar workspace={workspace} />);
  await advance(50);
  // The tables are back, the functions not yet: the tree waits for them a moment.
  expect(screen.queryByRole("treeitem", { name: "orders" })).toBeNull();
  await advance(60);
  expect(screen.getByRole("treeitem", { name: "orders" })).toBeInTheDocument();
  expect(sections()).toEqual([S.routines, S.tables, S.views]);
});

test("a function list that never answers does not hold the tables back (#154)", async () => {
  fakeTimers();
  vi.mocked(ipc.routinesList).mockReturnValue(new Promise<Routines>(() => {}));
  render(<ObjectSidebar workspace={workspace} />);
  await advance(FUNCTIONS_GRACE_MS + 10);
  expect(screen.getByRole("treeitem", { name: "orders" })).toBeInTheDocument();
  expect(screen.queryByText(S.loading)).toBeNull();
  expect(sections()).toEqual([S.tables, S.views]);
});

test("functions that answer after the grace go above the tables when they land (#154)", async () => {
  fakeTimers();
  let give: (v: Routines) => void = () => {};
  vi.mocked(ipc.routinesList).mockReturnValue(new Promise<Routines>((r) => (give = r)));
  render(<ObjectSidebar workspace={workspace} />);
  await advance(FUNCTIONS_GRACE_MS + 10);
  expect(screen.getByRole("treeitem", { name: "orders" })).toBeInTheDocument();
  expect(sections()).toEqual([S.tables, S.views]);
  await act(async () => give([{ schema: "public", name: "do_thing", kind: "function" }]));
  expect(sections()).toEqual([S.routines, S.tables, S.views]);
  expect(screen.getByRole("treeitem", { name: "do_thing" })).toBeInTheDocument();
});

test("a Refresh with a stuck function list shows the new tables, the old functions kept (#154)", async () => {
  fakeTimers();
  render(<ObjectSidebar workspace={workspace} />);
  await advance(0);
  expect(sections()).toEqual([S.routines, S.tables, S.views]);
  vi.mocked(ipc.routinesList).mockReturnValue(new Promise<Routines>(() => {}));
  vi.mocked(ipc.objectsList).mockResolvedValue([{ schema: "public", name: "invoices", kind: "table" }]);
  act(() => useChrome.getState().requestReload("w1"));
  await advance(FUNCTIONS_GRACE_MS + 10);
  expect(screen.getByRole("treeitem", { name: "invoices" })).toBeInTheDocument();
  expect(screen.queryByRole("treeitem", { name: "orders" })).toBeNull();
  expect(screen.queryByText(S.loading)).toBeNull();
  expect(sections()).toEqual([S.routines, S.tables, S.views]);
  expect(screen.getByRole("treeitem", { name: "purge" })).toBeInTheDocument();
});

test("a failed function list still shows the tables, without Functions (#154)", async () => {
  vi.mocked(ipc.routinesList).mockRejectedValue({ kind: "query", message: "nope" });
  render(<ObjectSidebar workspace={workspace} />);
  expect(await screen.findByRole("treeitem", { name: "orders" })).toBeInTheDocument();
  expect(sections()).toEqual([S.tables, S.views]);
});

test("column_list_retry: a column list closed while loading, then failed, loads again on the next open (#154)", async () => {
  let fail: (e: unknown) => void = () => {};
  vi.mocked(ipc.tableInfo).mockReturnValueOnce(new Promise((_, reject) => (fail = reject)));
  render(<ObjectSidebar workspace={workspace} />);
  await userEvent.click(chevronOf(await screen.findByRole("treeitem", { name: "orders" })));
  expect(await screen.findByRole("treeitem", { name: S.columnsLoading })).toBeInTheDocument();
  // Closed while its columns load; the load then fails.
  await userEvent.click(chevronOf(item("orders")));
  await act(async () => fail({ kind: "query", message: "boom" }));
  vi.mocked(ipc.tableInfo).mockResolvedValue(info("orders", [col("id", "integer")]));
  await userEvent.click(chevronOf(item("orders")));
  expect(await screen.findByRole("treeitem", { name: "id" })).toBeInTheDocument();
  expect(screen.queryByRole("treeitem", { name: S.columnsFailed("boom") })).toBeNull();
  expect(ipc.tableInfo).toHaveBeenCalledTimes(2);
});

test("a routine click selects it without opening its menu; Enter, a double click and Shift+F10 open it (#40)", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  const fn = await screen.findByRole("treeitem", { name: "do_thing" });
  await userEvent.click(fn);
  expect(fn).toHaveAttribute("aria-selected", "true");
  expect(screen.queryByRole("menu")).toBeNull();
  // Space, like a click on a table, only selects.
  fn.focus();
  await userEvent.keyboard(" ");
  expect(screen.queryByRole("menu")).toBeNull();
  await userEvent.keyboard("{Enter}");
  expect(screen.getByRole("menu")).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  expect(fn).toHaveFocus();
  await userEvent.dblClick(fn);
  expect(screen.getByRole("menu")).toBeInTheDocument();
  await userEvent.keyboard("{Escape}");
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  expect(screen.getByRole("menu")).toBeInTheDocument();
});

test("an open menu closes on Reload and on another schema, the focus back on the tree (#40)", async () => {
  const Live = () => <ObjectSidebar workspace={useWorkspaces((s) => s.workspaces[0])} />;
  render(<Live />);
  const orders = await screen.findByRole("treeitem", { name: "orders" });
  orders.focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  expect(screen.getByRole("menu")).toBeInTheDocument();
  // The toolbar's Reload (Mod+R), pressed while the menu has the focus.
  act(() => useChrome.getState().requestReload("w1"));
  expect(screen.queryByRole("menu")).toBeNull();
  await waitFor(() => expect(item("orders")).toHaveFocus());

  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  expect(screen.getByRole("menu")).toBeInTheDocument();
  act(() => useWorkspaces.getState().setSchema("w1", "audit"));
  expect(screen.queryByRole("menu")).toBeNull();
});

test("Ctrl+Tab moves the highlight with the active tab, also after a row was clicked (#40)", async () => {
  const Live = () => <ObjectSidebar workspace={useWorkspaces((s) => s.workspaces[0])} />;
  render(<Live />);
  const s = useWorkspaces.getState();
  act(() => {
    s.openTableTab("w1", { schema: "public", name: "orders" });
    s.openTableTab("w1", { schema: "public", name: "Accounts" });
  });
  const [orders, accounts] = useWorkspaces.getState().workspaces[0].tabs;
  expect(await screen.findByRole("treeitem", { name: "Accounts" })).toHaveAttribute("aria-selected", "true");
  await userEvent.click(item("do_thing"));
  // The tab switcher (Ctrl+Tab) activates the tab it lands on.
  act(() => useWorkspaces.getState().activateTab("w1", orders.id));
  expect(item("orders")).toHaveAttribute("aria-selected", "true");
  expect(item("do_thing")).toHaveAttribute("aria-selected", "false");
  act(() => useWorkspaces.getState().activateTab("w1", accounts.id));
  expect(item("Accounts")).toHaveAttribute("aria-selected", "true");
  expect(item("orders")).toHaveAttribute("aria-selected", "false");
});

test("a database switch lists the new database once, never with the old schema (#40)", async () => {
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue({ workspaceId: "w1", dialect: "postgres", database: "other" } as never);
  useWorkspaces.setState({ workspaces: [{ ...workspace, database: "app", currentSchema: "audit" }] });
  const Live = () => <ObjectSidebar workspace={useWorkspaces((s) => s.workspaces[0])} />;
  render(<Live />);
  await screen.findByRole("treeitem", { name: "orders" });
  expect(ipc.objectsList).toHaveBeenCalledTimes(1);
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  await act(() => useWorkspaces.getState().switchDatabase("w1", "other"));
  await waitFor(() => expect(ipc.objectsList).toHaveBeenCalledTimes(2));
  expect(vi.mocked(ipc.objectsList).mock.calls).toEqual([
    ["w1", "audit"],
    ["w1", "public"],
  ]);
  expect(vi.mocked(ipc.routinesList).mock.calls).toEqual([
    ["w1", "audit"],
    ["w1", "public"],
  ]);
});

// ---- Statistics tooltips of a document workspace (MongoDB) ----

const TIP = strings.collectionStructure.tip;

function collectionInfo(over: Partial<CollectionInfo> = {}): CollectionInfo {
  return {
    kind: "table",
    stats: {
      count: 1234,
      size: 120_000,
      avgObjSize: 97,
      storageSize: 40_960,
      nindexes: 3,
      totalIndexSize: 12_288,
      capped: false,
    },
    indexes: [],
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
    unavailable: [],
    ...over,
  };
}

/** A MongoDB workspace with the flag on. */
function mongoWorkspace(): Workspace {
  clearStatsTips();
  vi.mocked(ipc.documentsCancel).mockResolvedValue(undefined);
  const mongo: Workspace = { ...workspace, dialect: null, capabilities: NO_SQL };
  useWorkspaces.setState({ workspaces: [mongo], activeWorkspaceId: "w1" });
  return mongo;
}

test("sidebar_tooltip_shows_stats", async () => {
  const mongo = mongoWorkspace();
  vi.mocked(ipc.collectionInfo).mockResolvedValue(collectionInfo());
  render(<ObjectSidebar workspace={mongo} />);
  const row = await screen.findByRole("treeitem", { name: /^orders$/ });
  expect(ipc.collectionInfo).not.toHaveBeenCalled();
  await userEvent.hover(row);
  expect(row).toHaveAttribute("data-tooltip", `orders\n${TIP.loading}`);
  // Always shown (not only when the name is cut).
  expect(row).not.toHaveAttribute("data-tooltip-overflow");
  await waitFor(() =>
    expect(row).toHaveAttribute(
      "data-tooltip",
      ["orders", TIP.documents("1,234", "120 KB"), TIP.storage("97 B", "41 KB"), TIP.indexes("3", "12 KB")].join("\n"),
    ),
  );
  expect(ipc.collectionInfo).toHaveBeenCalledExactlyOnceWith("w1", { schema: "public", name: "orders" });
  // Kept briefly: hovering again shows it at once, with no new read.
  await userEvent.unhover(row);
  expect(ipc.documentsCancel).not.toHaveBeenCalled();
  await userEvent.hover(row);
  expect(row.getAttribute("data-tooltip")).toContain(TIP.documents("1,234", "120 KB"));
  expect(ipc.collectionInfo).toHaveBeenCalledTimes(1);
});

test("a statistics tooltip reads only when the pointer rests, and leaving cancels the read", async () => {
  const mongo = mongoWorkspace();
  vi.mocked(ipc.collectionInfo).mockReturnValue(new Promise(() => {}));
  render(<ObjectSidebar workspace={mongo} />);
  const users = await screen.findByRole("treeitem", { name: /^users$/ });
  const orders = screen.getByRole("treeitem", { name: /^orders$/ });
  vi.useFakeTimers();
  onTestFinished(() => {
    vi.useRealTimers();
  });
  // Pointer events alone (userEvent waits on timers of its own).
  const hover = (el: HTMLElement) => fireEvent.pointerEnter(el);
  const unhover = (el: HTMLElement) => fireEvent.pointerLeave(el);
  // Passing over rows reads nothing, however long after.
  hover(users);
  unhover(users);
  hover(orders);
  unhover(orders);
  act(() => vi.advanceTimersByTime(10 * TOOLTIP_DELAY_MS));
  expect(ipc.collectionInfo).not.toHaveBeenCalled();
  // Resting reads once, after the tooltip's delay; leaving stops that read on the server.
  hover(users);
  act(() => vi.advanceTimersByTime(TOOLTIP_DELAY_MS - 1));
  expect(ipc.collectionInfo).not.toHaveBeenCalled();
  act(() => vi.advanceTimersByTime(1));
  expect(ipc.collectionInfo).toHaveBeenCalledTimes(1);
  unhover(users);
  expect(ipc.documentsCancel).toHaveBeenCalledExactlyOnceWith("w1", { schema: "public", name: "users" });
  // A collection open in a tab: its tab's reads are not cancelled with the tooltip's.
  act(() => useWorkspaces.getState().openTableTab("w1", { schema: "public", name: "orders" }));
  hover(orders);
  act(() => vi.advanceTimersByTime(TOOLTIP_DELAY_MS));
  expect(ipc.collectionInfo).toHaveBeenCalledTimes(2);
  unhover(orders);
  expect(ipc.documentsCancel).toHaveBeenCalledTimes(1);
});

test("a tooltip answer with a failed part is shown, not kept; a refusal is kept", async () => {
  const mongo = mongoWorkspace();
  const failed = collectionInfo({
    stats: null,
    unavailable: [{ part: "stats", refused: false, message: "the server did not answer within 65 s" }],
  });
  vi.mocked(ipc.collectionInfo).mockResolvedValue(failed);
  render(<ObjectSidebar workspace={mongo} />);
  const row = await screen.findByRole("treeitem", { name: /^orders$/ });
  await userEvent.hover(row);
  await waitFor(() => expect(row).toHaveAttribute("data-tooltip", `orders\n${TIP.failed("the server did not answer within 65 s")}`));
  await userEvent.unhover(row);
  await userEvent.hover(row);
  await waitFor(() => expect(ipc.collectionInfo).toHaveBeenCalledTimes(2));
  // Refused to the account: the same answer next time, without a read.
  vi.mocked(ipc.collectionInfo).mockResolvedValue(
    collectionInfo({ stats: null, unavailable: [{ part: "stats", refused: true, message: "no" }] }),
  );
  await userEvent.unhover(row);
  await userEvent.hover(row);
  await waitFor(() => expect(row).toHaveAttribute("data-tooltip", `orders\n${TIP.refused}`));
  await userEvent.unhover(row);
  await userEvent.hover(row);
  expect(row).toHaveAttribute("data-tooltip", `orders\n${TIP.refused}`);
  expect(ipc.collectionInfo).toHaveBeenCalledTimes(3);
});

test("a tooltip read cancelled by the tab is asked again once, then shows no statistics", async () => {
  const mongo = mongoWorkspace();
  const cancelled = { kind: "cancelled", message: "query cancelled" };
  vi.mocked(ipc.collectionInfo).mockRejectedValueOnce(cancelled).mockResolvedValueOnce(collectionInfo());
  render(<ObjectSidebar workspace={mongo} />);
  const row = await screen.findByRole("treeitem", { name: /^orders$/ });
  await userEvent.hover(row);
  await waitFor(() => expect(row.getAttribute("data-tooltip")).toContain(TIP.documents("1,234", "120 KB")));
  expect(ipc.collectionInfo).toHaveBeenCalledTimes(2);
  // Cancelled twice: the name alone, no endless "Loading statistics…".
  clearStatsTips();
  vi.mocked(ipc.collectionInfo).mockRejectedValue(cancelled);
  const users = screen.getByRole("treeitem", { name: /^users$/ });
  await userEvent.hover(users);
  await waitFor(() => expect(users).toHaveAttribute("data-tooltip", "users"));
  expect(ipc.collectionInfo).toHaveBeenCalledTimes(4);
  expect(ipc.documentsCancel).not.toHaveBeenCalled();
});

test("a refused or failed tooltip read says so; a view says what it reads", async () => {
  const mongo = mongoWorkspace();
  vi.mocked(ipc.objectsList).mockResolvedValue([
    { schema: "public", name: "secret", kind: "table" },
    { schema: "public", name: "broken", kind: "table" },
    { schema: "public", name: "paid", kind: "view" },
  ]);
  vi.mocked(ipc.collectionInfo).mockImplementation(async (_ws, o) => {
    if (o.name === "broken") throw { kind: "query", message: "boom" };
    if (o.name === "paid") return collectionInfo({ kind: "view", stats: null, viewOn: "orders" });
    return collectionInfo({ stats: null, unavailable: [{ part: "stats", refused: true, message: "no" }] });
  });
  render(<ObjectSidebar workspace={mongo} />);
  for (const [name, text] of [
    ["secret", TIP.refused],
    ["broken", TIP.failed("boom")],
    ["paid", TIP.view("orders")],
  ]) {
    const row = await screen.findByRole("treeitem", { name: new RegExp(`^${name}$`) });
    await userEvent.hover(row);
    await waitFor(() => expect(row).toHaveAttribute("data-tooltip", `${name}\n${text}`));
    await userEvent.unhover(row);
  }
  expect(screen.queryByText(/\b0 documents/)).toBeNull();
});

test("the statistics tooltip needs no flag: MongoDB is in every build (#76)", async () => {
  useFlags.setState({ sqlserver: false, redis: false, clickhouse: false });
  vi.mocked(ipc.collectionInfo).mockResolvedValue(collectionInfo());
  const mongo: Workspace = { ...workspace, dialect: null, capabilities: NO_SQL };
  render(<ObjectSidebar workspace={mongo} />);
  const row = await screen.findByRole("treeitem", { name: /^orders$/ });
  await userEvent.hover(row);
  await waitFor(() => expect(ipc.collectionInfo).toHaveBeenCalled());
});

// ---- ER diagrams (plan 2026-12-08, Task 11) ----

test("show_in_diagram_opens_the_diagram_on_the_table", async () => {
  useDiagramViews.setState({ views: new Map() });
  const ws: Workspace = { ...workspace, capabilities: { ...sqlCapabilities("postgres"), diagrams: true } };
  useWorkspaces.setState({ workspaces: [ws], activeWorkspaceId: "w1" });
  render(<ObjectSidebar workspace={ws} />);
  const menu = await openMenu(/orders/);
  // Right after the structure, before the copies.
  const names = within(menu).getAllByRole("menuitem").map((i) => i.getAttribute("aria-label") ?? i.textContent);
  expect(names.slice(0, 3)).toEqual([M.openNewTab, M.openStructure, M.showInDiagram]);
  await userEvent.click(within(menu).getByRole("menuitem", { name: M.showInDiagram }));
  // The diagram of the table's schema, active, on that table and its neighbours.
  const now = useWorkspaces.getState().workspaces[0];
  const tab = now.tabs.find((t) => t.kind === "diagram")!;
  expect(tab).toMatchObject({ kind: "diagram", schema: "public" });
  expect(now.activeTabId).toBe(tab.id);
  expect(useDiagramViews.getState().getView(tab.id)).toMatchObject({ mode: "neighbours", focus: "orders", selected: "orders" });
});

test("no_show_in_diagram_without_the_capability", async () => {
  render(<ObjectSidebar workspace={{ ...workspace, capabilities: sqlCapabilities("postgres") }} />);
  const menu = await openMenu(/orders/);
  expect(within(menu).queryByRole("menuitem", { name: M.showInDiagram })).toBeNull();
});

test("status_loading_then_empty_messages_share_one_status_region", async () => {
  let resolve: (v: never[]) => void = () => {};
  vi.mocked(ipc.objectsList).mockReturnValue(new Promise((r) => (resolve = r)));
  vi.mocked(ipc.routinesList).mockResolvedValue([]);
  render(<ObjectSidebar workspace={workspace} />);
  const loading = await screen.findByText(strings.sidebar.loading);
  expect(loading).toHaveAttribute("role", "status");
  await act(async () => resolve([]));
  expect(await screen.findByText(strings.sidebar.empty)).toBe(loading);
});

test("status_no_match_message_is_a_status_region", async () => {
  render(<ObjectSidebar workspace={workspace} />);
  await screen.findByRole("treeitem", { name: /Accounts/ });
  await userEvent.type(screen.getByRole("searchbox"), "zzzz-nothing");
  expect(await screen.findByText(strings.sidebar.noMatch)).toHaveAttribute("role", "status");
});
