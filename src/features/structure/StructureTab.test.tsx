import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { TableInfo } from "../../lib/types";
import { tableKey, usePendingChanges } from "../../stores/pendingChanges";
import { DEFAULT_SETTINGS, useSettings } from "../../stores/settings";
import { type Workspace, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { buildEditorTheme } from "../editor/SqlEditor";
import { addColumn } from "./draft";
import { StructureTab } from "./StructureTab";

vi.mock("../../lib/ipc");
vi.mock("../editor/SqlEditor", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../editor/SqlEditor")>();
  return { ...actual, buildEditorTheme: vi.fn(actual.buildEditorTheme) };
});

const s = strings.structure;
const object = { schema: "public", name: "orders" };
const col = (name: string, over: Partial<TableInfo["columns"][number]> = {}) => ({
  name,
  typeName: "integer",
  baseType: "integer",
  nullable: false,
  default: null,
  autoIncrement: false,
  generated: false,
  binary: false,
  comment: null,
  ...over,
});
const info: TableInfo = {
  object,
  kind: "table",
  columns: [
    col("id", { autoIncrement: true }),
    col("user_id"),
    col("note", { typeName: "text", nullable: true, default: "'n/a'::text", comment: "free text" }),
  ],
  primaryKey: ["id"],
  indexes: [
    { name: "orders_pkey", columns: ["id"], unique: true, primary: true, definition: "CREATE UNIQUE INDEX orders_pkey ON orders (id)", owner: null },
    { name: "orders_user_uq", columns: ["user_id", "note"], unique: true, primary: false, definition: null, owner: null },
    { name: "orders_note_idx", columns: ["note"], unique: false, primary: false, definition: null, owner: null },
  ],
  foreignKeys: [
    {
      name: "orders_user_fk",
      columns: ["user_id"],
      refSchema: "auth",
      refTable: "users",
      refColumns: ["id"],
      onUpdate: "NO ACTION",
      onDelete: "CASCADE",
    },
  ],
  rowKey: ["id"],
  hasRowid: false,
};
const workspace: Workspace = {
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  status: "connected",
  database: null,
  schemas: ["public"],
  currentSchema: "public",
  tabs: [],
  activeTabId: null,
  mru: [],
};
const DDL = "CREATE TABLE orders (id integer PRIMARY KEY)";

const renderTab = () => render(<StructureTab workspaceId="w1" object={object} dialect="postgres" />);
const tab = (name: string) => screen.findByRole("tab", { name });

beforeEach(() => {
  vi.resetAllMocks();
  useWorkspaces.setState({ workspaces: [workspace], activeWorkspaceId: "w1" });
  vi.mocked(ipc.tableInfo).mockResolvedValue(info);
  vi.mocked(ipc.tableDdl).mockResolvedValue(DDL);
});

test("loads info with refresh=false and shows a loading state first", async () => {
  renderTab();
  expect(screen.getByText(s.loading)).toBeInTheDocument();
  expect(ipc.tableInfo).toHaveBeenCalledWith("w1", object, false);
  expect(ipc.tableDdl).toHaveBeenCalledWith("w1", object);
  await screen.findByRole("table", { name: s.tabs.columns });
  expect(screen.queryByText(s.loading)).toBeNull();
});

test("Columns marks primary and foreign key columns and shows the details", async () => {
  renderTab();
  const table = await screen.findByRole("table", { name: s.tabs.columns });
  const rows = within(table).getAllByRole("row");
  const id = within(rows[1]);
  expect(id.getByLabelText(s.primaryKeyLabel)).toBeInTheDocument();
  expect(id.getByText(s.autoIncrement)).toBeInTheDocument();
  const userId = within(rows[2]);
  expect(userId.getByLabelText(s.foreignKeyLabel)).toBeInTheDocument();
  expect(userId.queryByLabelText(s.primaryKeyLabel)).toBeNull();
  const note = within(rows[3]);
  expect(note.getByText("'n/a'::text")).toBeInTheDocument();
  expect(note.getByText("free text")).toBeInTheDocument();
  expect(note.getByText(s.yes)).toBeInTheDocument();
});

test("the indexes are not a section of the structure: they have their own view (#103)", async () => {
  renderTab();
  await screen.findByRole("table", { name: s.tabs.columns });
  expect(screen.getAllByRole("tab").map((t) => t.textContent)).toEqual([s.tabs.columns, s.tabs.foreignKeys, s.tabs.ddl]);
});

test("Foreign keys show actions and the link opens the referenced table", async () => {
  renderTab();
  await userEvent.click(await tab(s.tabs.foreignKeys));
  const table = screen.getByRole("table", { name: s.tabs.foreignKeys });
  expect(within(table).getByText("CASCADE")).toBeInTheDocument();
  expect(within(table).getByText("NO ACTION")).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: s.openReferenced("auth.users") }));
  const tabs = useWorkspaces.getState().workspaces[0].tabs;
  expect(tabs).toHaveLength(1);
  expect(tabs[0]).toMatchObject({ kind: "table", title: "users" });
});

test("empty foreign keys show a message", async () => {
  vi.mocked(ipc.tableInfo).mockResolvedValue({ ...info, indexes: [], foreignKeys: [] });
  renderTab();
  await userEvent.click(await tab(s.tabs.foreignKeys));
  expect(screen.getByText(s.noForeignKeys)).toBeInTheDocument();
});

test("DDL is shown read-only and Copy writes it to the clipboard", async () => {
  const user = userEvent.setup();
  const writeText = vi.spyOn(navigator.clipboard, "writeText");
  renderTab();
  await user.click(await tab(s.tabs.ddl));
  await waitFor(() => expect(screen.getByLabelText(s.ddlLabel)).toHaveTextContent(DDL));
  expect(screen.getByLabelText(s.ddlLabel).querySelector(".cm-content")).toHaveAttribute("contenteditable", "false");
  await user.click(screen.getByRole("button", { name: s.copy }));
  await waitFor(() => expect(writeText).toHaveBeenCalledWith(DDL));
  await screen.findByText(s.copied);
});

test("the DDL uses the editor font settings like the SQL editor", async () => {
  useSettings.setState({
    settings: { ...DEFAULT_SETTINGS, editorFontFamily: '"Fira Code", monospace', editorFontSize: 18 },
  });
  try {
    renderTab();
    await userEvent.click(await tab(s.tabs.ddl));
    await waitFor(() => expect(screen.getByLabelText(s.ddlLabel)).toHaveTextContent(DDL));
    const host = screen.getByLabelText(s.ddlLabel);
    expect(host.style.getPropertyValue("--editor-font-family")).toBe('"Fira Code", monospace');
    expect(host.style.getPropertyValue("--editor-font-size")).toBe("18px");
  } finally {
    useSettings.setState({ settings: DEFAULT_SETTINGS });
  }
});

test("the DDL follows a forced dark theme while the OS is light", async () => {
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  document.documentElement.dataset.theme = "dark";
  try {
    const user = userEvent.setup();
    renderTab();
    await user.click(await tab(s.tabs.ddl));
    await waitFor(() => expect(screen.getByLabelText(s.ddlLabel)).toHaveTextContent(DDL));
    expect(vi.mocked(buildEditorTheme)).toHaveBeenLastCalledWith(true);
  } finally {
    delete document.documentElement.dataset.theme;
    vi.unstubAllGlobals();
  }
});

test("Refresh re-fetches with refresh=true and reloads the DDL", async () => {
  renderTab();
  await screen.findByRole("table", { name: s.tabs.columns });
  await userEvent.click(screen.getByRole("button", { name: s.refresh }));
  await waitFor(() => expect(ipc.tableInfo).toHaveBeenLastCalledWith("w1", object, true));
  expect(ipc.tableDdl).toHaveBeenCalledTimes(2);
  await waitFor(() => expect(screen.getByRole("button", { name: s.refresh })).toBeEnabled());
});

test("an info error is shown with its message", async () => {
  vi.mocked(ipc.tableInfo).mockRejectedValue({ kind: "query", message: "relation gone" });
  renderTab();
  expect(await screen.findByRole("alert")).toHaveTextContent(s.loadFailed("relation gone"));
});

test("a DDL error does not hide the structure", async () => {
  vi.mocked(ipc.tableDdl).mockRejectedValue({ kind: "query", message: "no ddl" });
  renderTab();
  await screen.findByRole("table", { name: s.tabs.columns });
  await userEvent.click(screen.getByRole("tab", { name: s.tabs.ddl }));
  expect(await screen.findByRole("alert")).toHaveTextContent(s.ddlFailed("no ddl"));
  await userEvent.click(screen.getByRole("tab", { name: s.tabs.columns }));
  expect(screen.getByRole("table", { name: s.tabs.columns })).toBeInTheDocument();
});

test("a stale response never overwrites a newer load", async () => {
  let resolveOld!: (i: TableInfo) => void;
  const other = { schema: "public", name: "items" };
  const fresh = { ...info, object: other, columns: [col("fresh_col")] };
  vi.mocked(ipc.tableInfo)
    .mockReturnValueOnce(new Promise((r) => (resolveOld = r)))
    .mockResolvedValueOnce(fresh);
  const { rerender } = renderTab();
  rerender(<StructureTab workspaceId="w1" object={other} dialect="postgres" />);
  await screen.findByText("fresh_col");
  resolveOld({ ...info, columns: [col("stale_col")] });
  await new Promise((r) => setTimeout(r, 0));
  expect(screen.queryByText("stale_col")).toBeNull();
  expect(screen.getByText("fresh_col")).toBeInTheDocument();
});

test("a rejected clipboard write shows the copy failure", async () => {
  const user = userEvent.setup();
  vi.spyOn(navigator.clipboard, "writeText").mockRejectedValue(new Error("denied"));
  renderTab();
  await user.click(await tab(s.tabs.ddl));
  await waitFor(() => expect(screen.getByLabelText(s.ddlLabel)).toHaveTextContent(DDL));
  await user.click(screen.getByRole("button", { name: s.copy }));
  expect(await screen.findByText(s.copyFailed)).toBeInTheDocument();
});

// ---- Structure editing (plan 2026-12-08, Task 14). The capability is off on every driver
// until the activation: these tests turn it on through the workspace's capabilities.

const ce = strings.structureEdit.columns;
const pendingStore = () => usePendingChanges.getState();
const resetPending = () =>
  usePendingChanges.setState({
    tabs: {},
    blocked: {},
    committing: {},
    committingIn: {},
    confirming: {},
    applied: {},
    editorOpen: {},
    awaitingReload: {},
    epoch: {},
    revisions: {},
    structureCommits: {},
    structureReviews: {},
  });
const withEditing = (on = true, w: Workspace = workspace) =>
  useWorkspaces.setState({
    workspaces: [{ ...w, capabilities: { ...sqlCapabilities(w.dialect ?? "postgres"), structureEditing: on } }],
    activeWorkspaceId: "w1",
  });
const renderEditable = (dialect: "postgres" | "sqlite" = "postgres") =>
  render(<StructureTab workspaceId="w1" tabId="t1" object={object} dialect={dialect} />);
const columnsGrid = () => screen.findByRole("grid", { name: s.tabs.columns });

test("view_and_missing_capability_stay_read_only", async () => {
  resetPending();
  // The capability off (every driver today): the table as before, no field, no line.
  withEditing(false);
  const { unmount } = renderEditable();
  await screen.findByRole("table", { name: s.tabs.columns });
  expect(screen.queryByRole("grid")).toBeNull();
  expect(screen.queryByLabelText(ce.tableName)).toBeNull();
  expect(screen.queryByRole("note")).toBeNull();
  unmount();
  // On: a view stays read-only and says so.
  withEditing(true);
  vi.mocked(ipc.tableInfo).mockResolvedValue({ ...info, kind: "view" });
  const view = renderEditable();
  await screen.findByRole("table", { name: s.tabs.columns });
  expect(screen.getByRole("note")).toHaveTextContent(ce.readOnly.view);
  expect(screen.queryByRole("grid")).toBeNull();
  expect(screen.queryByLabelText(ce.tableName)).toBeNull();
  view.unmount();
  // A table without a usable key is altered like any other (spec §3).
  vi.mocked(ipc.tableInfo).mockResolvedValue({ ...info, rowKey: null, primaryKey: [] });
  const keyless = renderEditable();
  expect(await columnsGrid()).toBeInTheDocument();
  expect(screen.queryByRole("note")).toBeNull();
  keyless.unmount();
  // A system table: read-only, said.
  vi.mocked(ipc.tableInfo).mockResolvedValue({ ...info, object: { schema: "pg_catalog", name: "pg_class" } });
  render(<StructureTab workspaceId="w1" tabId="t1" object={{ schema: "pg_catalog", name: "pg_class" }} dialect="postgres" />);
  expect(await screen.findByRole("note")).toHaveTextContent(ce.readOnly.system);
  expect(screen.queryByRole("grid")).toBeNull();
});

test("without a tab (or a document workspace) the structure stays read-only", async () => {
  resetPending();
  withEditing(true);
  renderTab();
  await screen.findByRole("table", { name: s.tabs.columns });
  expect(screen.queryByRole("grid")).toBeNull();
});

test("an editable table shows the editor and the table name field", async () => {
  resetPending();
  withEditing(true);
  renderEditable();
  const grid = await columnsGrid();
  expect(within(grid).getAllByRole("row")).toHaveLength(info.columns.length + 1);
  expect(screen.getByLabelText(ce.tableName)).toHaveValue("orders");
});

test("added_column_opens_its_name", async () => {
  resetPending();
  withEditing(true);
  const user = userEvent.setup();
  renderEditable();
  await columnsGrid();
  // Elsewhere in the structure (the DDL section): + Column brings the columns back.
  await user.click(screen.getByRole("tab", { name: s.tabs.ddl }));
  act(() => {
    pendingStore().editStructure("t1", object, [], (d) => addColumn(d, "postgres", info.columns.map((x) => x.name)).draft);
  });
  const input = await screen.findByRole("textbox", { name: ce.editLabel.name("column_1") });
  expect(screen.getByRole("tab", { name: s.tabs.columns })).toHaveAttribute("aria-selected", "true");
  expect(input).toHaveFocus();
  expect(input).toHaveValue("column_1");
  await user.keyboard("note2{Enter}");
  expect(pendingStore().structureList("t1").map((e) => e.op)).toEqual([
    { kind: "addColumn", column: { name: "note2", typeName: "text", nullable: true, default: { t: "none" } } },
  ]);
});

test("table_name_field_records_a_rename", async () => {
  resetPending();
  withEditing(true);
  const user = userEvent.setup();
  useWorkspaces.setState((st) => ({
    workspaces: st.workspaces.map((w) => ({ ...w, tabs: [{ id: "t1", kind: "table", title: "orders", object } as never] })),
  }));
  renderEditable();
  const field = await screen.findByLabelText(ce.tableName);
  await user.clear(field);
  await user.type(field, "orders ");
  // Told in place before it is recorded.
  expect(field).toHaveAttribute("aria-invalid", "true");
  expect(field).toHaveAccessibleDescription(ce.problems.nameEdges);
  // Mod+S waits while a name is being typed.
  expect(pendingStore().editorOpen.t1).toBe(true);
  await user.keyboard("{Backspace}2{Enter}");
  expect(pendingStore().structureList("t1").map((e) => e.op)).toEqual([{ kind: "renameTable", name: "orders2" }]);
  expect(field).toHaveValue("orders2");
  expect(field).toHaveClass("bg-pending-edit");
  expect(screen.getByText(ce.tableRenamed("orders"))).toBeInTheDocument();
  // Nothing renamed before the commit: the tab keeps its title and its table.
  const tab = useWorkspaces.getState().workspaces[0].tabs[0] as unknown as { title: string; object: typeof object };
  expect(tab.title).toBe("orders");
  expect(tab.object).toEqual(object);
  // Escape puts the table's own name back (the rename goes).
  await user.click(field);
  await user.keyboard("{Escape}");
  expect(pendingStore().structureList("t1")).toEqual([]);
  expect(field).toHaveValue("orders");
  // Leaving the field records too.
  await user.clear(field);
  await user.type(field, "orders3");
  await user.tab();
  expect(pendingStore().structureList("t1").map((e) => e.op)).toEqual([{ kind: "renameTable", name: "orders3" }]);
  // The panel's Undo (the store) shows in the field at once.
  act(() => {
    pendingStore().revertChange("t1", "renameTable");
  });
  expect(field).toHaveValue("orders");
});

test("the table name field is off with the reason while row changes are pending", async () => {
  resetPending();
  withEditing(true);
  act(() => {
    pendingStore().toggleDelete("t1", object, [["id", { t: "int", v: 1 }]]);
  });
  const user = userEvent.setup();
  renderEditable();
  const field = await screen.findByLabelText(ce.tableName);
  expect(field).toHaveAttribute("aria-disabled", "true");
  expect(field).toHaveAttribute("readonly");
  expect(field).toHaveAttribute("data-tooltip", strings.structureEdit.store.rowChangesFirst);
  await user.type(field, "x{Enter}");
  expect(pendingStore().structureList("t1")).toEqual([]);
});

test("reloads_on_revision", async () => {
  resetPending();
  withEditing(true);
  const user = userEvent.setup();
  renderEditable();
  await columnsGrid();
  expect(ipc.tableInfo).toHaveBeenLastCalledWith("w1", object, false);
  // An editor open against the old structure.
  await user.dblClick(within(await columnsGrid()).getAllByRole("row")[3].querySelector('[data-cell="2:type"]')!);
  const cellEditor = { name: ce.editLabel.type("note") };
  expect(screen.getByRole("textbox", cellEditor)).toBeInTheDocument();
  const added = { ...info, columns: [...info.columns, col("fresh_col", { typeName: "text", nullable: true })] };
  vi.mocked(ipc.tableInfo).mockResolvedValue(added);
  vi.mocked(ipc.tableDdl).mockResolvedValue("CREATE TABLE orders (fresh_col text)");
  // A structure commit (any tab or pane): the revision of the table moves.
  act(() => usePendingChanges.setState({ revisions: { [tableKey("w1", object)]: 1 } }));
  // Read again, never from a cache; the view stays while it loads, then shows the new column.
  expect(ipc.tableInfo).toHaveBeenLastCalledWith("w1", object, true);
  expect(ipc.tableDdl).toHaveBeenCalledTimes(2);
  await screen.findByText("fresh_col");
  // What was being edited against the old structure is gone.
  expect(screen.queryByRole("textbox", cellEditor)).toBeNull();
  await user.click(screen.getByRole("tab", { name: s.tabs.ddl }));
  await waitFor(() => expect(screen.getByLabelText(s.ddlLabel)).toHaveTextContent("fresh_col"));
});
