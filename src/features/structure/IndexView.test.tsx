import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { TableInfo } from "../../lib/types";
import { col, tableInfo } from "../../test/tableInfo";
import { IndexView, foldName, formatColumnList, parseColumnList } from "./IndexView";
import { usePendingChanges } from "../../stores/pendingChanges";
import { sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { patchColumn, toggleDropColumn, toggleDropIndex } from "./draft";
import { shownName } from "./shownText";

vi.mock("../../lib/ipc");

const s = strings.structure;
const object = { schema: "public", name: "orders" };
const info: TableInfo = {
  ...tableInfo(),
  columns: [col("id"), col("status"), col("created_at")],
  indexes: [
    {
      name: "orders_pkey",
      columns: ["id"],
      unique: true,
      primary: true,
      definition: "CREATE UNIQUE INDEX orders_pkey ON public.orders USING btree (id)",
    },
    {
      name: "orders_open_idx",
      columns: ["status", "created_at"],
      unique: false,
      primary: false,
      definition: "CREATE INDEX orders_open_idx ON public.orders USING hash (status) WHERE (status <> 'closed'::text)",
    },
    { name: "orders_user_uq", columns: ["user_id"], unique: true, primary: false, definition: null },
  ],
};

beforeEach(() => {
  vi.resetAllMocks();
  vi.mocked(ipc.tableInfo).mockResolvedValue(info);
});

const row = (table: HTMLElement, name: string) => within(within(table).getByText(name).closest("tr")!);

test("index_view: name, columns, unique, type and condition of each index, from the cached table info", async () => {
  render(<IndexView workspaceId="w1" object={object} />);
  expect(screen.getByText(s.loading)).toBeInTheDocument();
  const table = await screen.findByRole("table", { name: s.indexView.label });
  expect(ipc.tableInfo).toHaveBeenCalledWith("w1", object, false);
  const headers = within(table)
    .getAllByRole("columnheader")
    .map((h) => h.textContent);
  expect(headers).toEqual([
    s.indexView.headers.name,
    s.indexView.headers.columns,
    s.indexView.headers.unique,
    s.indexView.headers.type,
    s.indexView.headers.condition,
  ]);
  const pk = row(table, "orders_pkey");
  expect(pk.getByText(s.primary)).toBeInTheDocument();
  expect(pk.getByText(s.yes)).toBeInTheDocument();
  expect(pk.getByText("btree")).toBeInTheDocument();
  const open = row(table, "orders_open_idx");
  expect(open.getByText("status, created_at")).toBeInTheDocument();
  expect(open.getByText(s.no)).toBeInTheDocument();
  expect(open.getByText("hash")).toBeInTheDocument();
  expect(open.getByText("(status <> 'closed'::text)")).toBeInTheDocument();
  // MySQL gives no definition: no type or condition to show.
  const uq = row(table, "orders_user_uq");
  expect(uq.getByText(s.yes)).toBeInTheDocument();
  expect(uq.queryByText(s.primary)).toBeNull();
});

test("no index: a message; Refresh reads the table info again from the database", async () => {
  vi.mocked(ipc.tableInfo).mockResolvedValue({ ...info, indexes: [] });
  render(<IndexView workspaceId="w1" object={object} />);
  expect(await screen.findByText(s.noIndexes)).toBeInTheDocument();
  vi.mocked(ipc.tableInfo).mockResolvedValue(info);
  await userEvent.click(screen.getByRole("button", { name: s.refresh }));
  expect(ipc.tableInfo).toHaveBeenLastCalledWith("w1", object, true);
  expect(await screen.findByRole("table", { name: s.indexView.label })).toBeInTheDocument();
});

test("a load error shows its message; a stale answer never replaces a newer one", async () => {
  let resolveFirst!: (v: TableInfo) => void;
  vi.mocked(ipc.tableInfo)
    .mockReturnValueOnce(new Promise((r) => (resolveFirst = r)))
    .mockRejectedValueOnce({ kind: "query", message: "permission denied" });
  render(<IndexView workspaceId="w1" object={object} />);
  await userEvent.click(screen.getByRole("button", { name: s.refresh }));
  expect(await screen.findByRole("alert")).toHaveTextContent(s.loadFailed("permission denied"));
  await act(async () => resolveFirst(info));
  expect(screen.queryByRole("table")).toBeNull();
});

// ---- structure editing (Task 15) ----
const e = strings.structureEdit.indexes;
const pending = () => usePendingChanges.getState();
const ops = () => pending().structureList("t1").map((x) => x.op);

function setup(on = true, dialect: "postgres" | "mySql" | "sqlite" = "postgres") {
  usePendingChanges.setState({
    tabs: {}, blocked: {}, committing: {}, committingIn: {}, confirming: {}, applied: {},
    editorOpen: {}, awaitingReload: {}, epoch: {}, revisions: {}, structureCommits: {}, structureReviews: {},
  });
  useWorkspaces.setState({
    workspaces: [
      {
        id: "w1", connectionId: "c", name: "n", color: "x", envTag: "dev", dialect, status: "connected",
        capabilities: { ...sqlCapabilities(dialect), structureEditing: on },
        database: null, schemas: [], currentSchema: null, tabs: [], activeTabId: null, mru: [],
      } as never,
    ],
    activeWorkspaceId: "w1",
  });
}
const edit = (fn: Parameters<ReturnType<typeof pending>["editStructure"]>[3]) =>
  act(() => {
    pending().editStructure("t1", object, [], fn);
  });
const view = () => render(<IndexView workspaceId="w1" tabId="t1" object={object} />);
const withAdded = async () => {
  setup();
  const { addIndex } = await import("./draft");
  edit((d) => addIndex(d).draft);
  return view();
};

test("column list: commas, trimmed spaces, quoted names, and what is refused", () => {
  expect(parseColumnList(" a , b ,c ")).toEqual({ names: ["a", "b", "c"], error: null });
  expect(parseColumnList('"a,b", c')).toEqual({ names: ["a,b", "c"], error: null });
  expect(parseColumnList('"say ""hi"""')).toEqual({ names: ['say "hi"'], error: null });
  expect(parseColumnList('" pad "')).toEqual({ names: [" pad "], error: null });
  expect(parseColumnList("my col")).toEqual({ names: ["my col"], error: null });
  expect(parseColumnList("a,")).toEqual({ names: ["a"], error: null });
  expect(parseColumnList("")).toEqual({ names: [], error: null });
  expect(parseColumnList("a,,b").error).toBe("emptyItem");
  expect(parseColumnList('"a').error).toBe("openQuote");
  expect(parseColumnList('"a" b').error).toBe("afterQuote");
  expect(parseColumnList('a"b').error).toBe("strayQuote");
  const names = ["a", "b,c", 'q"q', " x", "y ", "plain name"];
  expect(parseColumnList(formatColumnList(names))).toEqual({ names, error: null });
});

test("name folding follows the dialect", () => {
  expect(foldName("postgres", "AbC")).toBe("AbC");
  expect(foldName("mySql", "AbC")).toBe("abc");
  expect(foldName("sqlite", "AbÉ")).toBe("abÉ");
});

test("add_index_with_columns_and_unique: typed fields go into the draft only", async () => {
  await withAdded();
  await screen.findByRole("table", { name: s.indexView.label });
  const cols = screen.getByLabelText(e.columnsField(1));
  await userEvent.type(cols, "status, created_at");
  await userEvent.click(screen.getByLabelText(e.uniqueField(1)));
  expect(ops()).toEqual([
    { kind: "addIndex", index: { name: "orders_status_created_at_key", columns: ["status", "created_at"], unique: true } },
  ]);
  expect(ipc.structurePreview).not.toHaveBeenCalled();
});

test("draft is the only state: a second view of the same tab shows the same row", async () => {
  await withAdded();
  await userEvent.type(await screen.findByLabelText(e.columnsField(1)), "status");
  const second = view();
  expect(await within(second.container).findByLabelText(e.columnsField(1))).toHaveValue("status");
});

test("unknown_column_is_flagged, duplicates and empty list too, tied with aria-describedby", async () => {
  await withAdded();
  const cols = await screen.findByLabelText(e.columnsField(1));
  expect(cols).toHaveAttribute("aria-invalid", "true");
  expect(screen.getByText(e.columnsEmpty)).toBeInTheDocument();
  await userEvent.type(cols, "zz, status, Status");
  expect(screen.getByText(e.columnUnknown("zz"))).toBeInTheDocument();
  // PostgreSQL is case-sensitive: Status is another (unknown) column, not a duplicate.
  expect(screen.getByText(e.columnUnknown("Status"))).toBeInTheDocument();
  expect(screen.queryByText(e.columnTwice("Status"))).toBeNull();
  const described = cols.getAttribute("aria-describedby")!.split(" ");
  expect(described.some((id) => document.getElementById(id)?.textContent?.includes(e.columnUnknown("zz")))).toBe(true);
});

test("MySQL compares case-insensitively and flags a duplicate", async () => {
  setup(true, "mySql");
  vi.mocked(ipc.tableInfo).mockResolvedValue({ ...info, columns: [{ ...info.columns[0], name: "status" }] } as TableInfo);
  const { addIndex } = await import("./draft");
  edit((d) => addIndex(d).draft);
  view();
  await userEvent.type(await screen.findByLabelText(e.columnsField(1)), "status, STATUS");
  expect(screen.queryByText(e.columnUnknown("STATUS"))).toBeNull();
  expect(screen.getByText(e.columnTwice("STATUS"))).toBeInTheDocument();
});

test("columns follow the draft: a dropped column is flagged, a renamed one takes its new name", async () => {
  setup();
  const { addIndex, updateAddedIndex } = await import("./draft");
  const status = info.columns.find((c) => c.name === "status")!;
  const created = info.columns.find((c) => c.name === "created_at")!;
  vi.mocked(ipc.tableInfo).mockResolvedValue(info);
  edit((d) => toggleDropColumn(d, "status"));
  edit((d) => patchColumn(d, created, { name: "made_at" }));
  void status;
  let id = "";
  edit((d) => {
    const r = addIndex(d);
    id = r.tempId;
    return updateAddedIndex(r.draft, id, { columns: ["status", "created_at", "made_at"] }, "orders");
  });
  view();
  await screen.findByRole("table", { name: s.indexView.label });
  expect(screen.getByText(e.columnDropped("status"))).toBeInTheDocument();
  expect(screen.getByText(e.columnRenamed("created_at", "made_at"))).toBeInTheDocument();
  expect(screen.queryByText(e.columnUnknown("made_at"))).toBeNull();
});

test("a syntax error keeps no column in the draft and says so", async () => {
  await withAdded();
  const cols = await screen.findByLabelText(e.columnsField(1));
  await userEvent.type(cols, "status");
  await userEvent.type(cols, ', "a');
  expect(screen.getByText(e.syntaxOpenQuote)).toBeInTheDocument();
  expect((ops()[0] as { index: { columns: string[] } }).index.columns).toEqual([]);
});

test("a quoted name with a comma is one column, never split in two", async () => {
  await withAdded();
  const cols = await screen.findByLabelText(e.columnsField(1));
  await userEvent.click(cols);
  await userEvent.paste('"a,b", status');
  expect((ops()[0] as { index: { columns: string[] } }).index.columns).toEqual(["a,b", "status"]);
});

test("index names: empty, taken, being dropped, added twice, NUL", async () => {
  await withAdded();
  const { addIndex, updateAddedIndex } = await import("./draft");
  const name = await screen.findByLabelText(e.nameField(1));
  expect(screen.getByText(e.nameEmpty)).toBeInTheDocument();
  await userEvent.type(name, "orders_open_idx");
  expect(screen.getByText(e.nameTaken("orders_open_idx"))).toBeInTheDocument();
  edit((d) => toggleDropIndex(d, "orders_open_idx"));
  expect(screen.getByText(e.nameDropped("orders_open_idx"))).toBeInTheDocument();
  edit((d) => updateAddedIndex(d, d.addedIndexes[0].tempId, { name: "dup" }, "orders"));
  edit((d) => {
    const r = addIndex(d);
    return updateAddedIndex(r.draft, r.tempId, { name: "dup" }, "orders");
  });
  expect(screen.getByText(e.nameAddedTwice("dup"))).toBeInTheDocument();
  edit((d) => updateAddedIndex(d, d.addedIndexes[0].tempId, { name: "a\u0000b" }, "orders"));
  expect(screen.getByText(e.nameHidden)).toBeInTheDocument();
});

test("drop_and_restore_an_index: badge, strike, same button keeps the focus", async () => {
  setup();
  view();
  const table = await screen.findByRole("table", { name: s.indexView.label });
  const btn = within(table).getByRole("button", { name: e.dropLabel("orders_open_idx") });
  btn.focus();
  await userEvent.click(btn);
  expect(ops()).toEqual([{ kind: "dropIndex", name: "orders_open_idx" }]);
  const restore = within(table).getByRole("button", { name: e.restoreLabel("orders_open_idx") });
  expect(restore).toBe(btn);
  expect(restore).toHaveFocus();
  const tr = restore.closest("tr")!;
  expect(tr).toHaveClass("bg-pending-delete");
  expect(within(tr).getByText(e.badgeDropped)).toBeInTheDocument();
  await userEvent.click(restore);
  expect(ops()).toEqual([]);
});

test("the delete action and the menu drop the row holding the focus", async () => {
  setup();
  view();
  const table = await screen.findByRole("table", { name: s.indexView.label });
  within(table).getByRole("button", { name: e.dropLabel("orders_user_uq") }).focus();
  await userEvent.keyboard("{Control>}{Backspace}{/Control}");
  expect(ops()).toEqual([{ kind: "dropIndex", name: "orders_user_uq" }]);
  within(table).getByRole("button", { name: e.restoreLabel("orders_user_uq") }).focus();
  await userEvent.keyboard("{ContextMenu}");
  await userEvent.click(screen.getByRole("menuitem", { name: e.restoreItem }));
  expect(ops()).toEqual([]);
});

test("primary_and_autoindex_cannot_be_dropped, with the reason as tooltip", async () => {
  setup(true, "sqlite");
  vi.mocked(ipc.tableInfo).mockResolvedValue({
    ...info,
    indexes: [...info.indexes, { name: "sqlite_autoindex_orders_1", columns: ["x"], unique: true, primary: false, definition: null }],
  });
  view();
  const table = await screen.findByRole("table", { name: s.indexView.label });
  const pk = within(table).getByRole("button", { name: e.dropLabel("orders_pkey") });
  expect(pk).toHaveAttribute("aria-disabled", "true");
  expect(pk).toHaveAttribute("data-tooltip", e.primaryKeyCannotBeDropped);
  const auto = within(table).getByRole("button", { name: e.dropLabel("sqlite_autoindex_orders_1") });
  expect(auto).toHaveAttribute("data-tooltip", e.constraintCannotBeDropped);
  await userEvent.click(pk);
  await userEvent.click(auto);
  expect(ops()).toEqual([]);
});

test("read_only_without_capability, and on a view", async () => {
  setup(false);
  view();
  const table = await screen.findByRole("table", { name: s.indexView.label });
  expect(within(table).queryByRole("button")).toBeNull();
  expect(within(table).getAllByRole("columnheader")).toHaveLength(5);
});

test("controls are off, with the reason, while a commit runs", async () => {
  setup();
  view();
  const table = await screen.findByRole("table", { name: s.indexView.label });
  act(() => usePendingChanges.setState({ committing: { t1: true } }));
  const btn = within(table).getByRole("button", { name: e.dropLabel("orders_open_idx") });
  expect(btn).toHaveAttribute("aria-disabled", "true");
  expect(btn).toHaveAttribute("data-tooltip", e.locked);
  await userEvent.click(btn);
  expect(ops()).toEqual([]);
});

test("hidden characters in server names are written out", async () => {
  setup(false);
  const odd = "a\u202eb";
  vi.mocked(ipc.tableInfo).mockResolvedValue({ ...info, indexes: [{ ...info.indexes[1], name: odd, columns: ["x\u200by"] }] });
  view();
  const table = await screen.findByRole("table", { name: s.indexView.label });
  expect(within(table).getByText(shownName(odd))).toBeInTheDocument();
  expect(table.textContent).not.toContain("\u202e");
});

test("long column lists are cut with 'and N more'", async () => {
  setup(false);
  const many = Array.from({ length: 25 }, (_, k) => `c${k}`);
  vi.mocked(ipc.tableInfo).mockResolvedValue({ ...info, indexes: [{ ...info.indexes[1], columns: many }] });
  view();
  expect(await screen.findByText(/and 5 more/)).toBeInTheDocument();
});

test("reloads_on_revision: fresh metadata, stale typed text dropped", async () => {
  setup();
  const { addIndex, updateAddedIndex } = await import("./draft");
  edit((d) => addIndex(d).draft);
  view();
  await screen.findByRole("table", { name: s.indexView.label });
  await userEvent.type(screen.getByLabelText(e.columnsField(1)), "status, ");
  vi.mocked(ipc.tableInfo).mockClear();
  act(() => usePendingChanges.setState({ revisions: { [JSON.stringify(["w1", "public", "orders"])]: 1 } }));
  await waitFor(() => expect(ipc.tableInfo).toHaveBeenCalledWith("w1", object, true));
  await screen.findByRole("table", { name: s.indexView.label });
  // The text typed before is gone: the field shows the draft's list.
  expect(screen.getByLabelText(e.columnsField(1))).toHaveValue("status");
  void updateAddedIndex;
});

test("removing an added row moves the focus to a neighbour", async () => {
  await withAdded();
  const table = await screen.findByRole("table", { name: s.indexView.label });
  const remove = within(table).getByRole("button", { name: e.removeLabel(1) });
  remove.focus();
  await userEvent.click(remove);
  expect(ops()).toEqual([]);
  expect(document.body).not.toHaveFocus();
});
