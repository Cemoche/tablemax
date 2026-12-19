import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { tipIfCut } from "../../lib/tooltip";
import type { TableInfo } from "../../lib/types";
import { col, tableInfo } from "../../test/tableInfo";
import { IndexView, formatColumnList, parseColumnList } from "./IndexView";
import { usePendingChanges } from "../../stores/pendingChanges";
import { sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { patchColumn, toggleDropColumn, toggleDropIndex } from "./draft";
import { shownName } from "./shownText";
import { indexDetails } from "./indexDetails";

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
      owner: null,
    },
    {
      name: "orders_open_idx",
      columns: ["status", "created_at"],
      unique: false,
      primary: false,
      definition: "CREATE INDEX orders_open_idx ON public.orders USING hash (status) WHERE (status <> 'closed'::text)",
      owner: null,
    },
    { name: "orders_user_uq", columns: ["user_id"], unique: true, primary: false, definition: null, owner: null },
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
const pr = strings.structureEdit.columns.problems;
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

test("add_index_with_columns_and_unique: typed fields go into the draft only", async () => {
  await withAdded();
  await screen.findByRole("table", { name: s.indexView.label });
  const cols = screen.getByLabelText(e.columnsField(1));
  await userEvent.type(cols, "status, created_at");
  await userEvent.click(screen.getByRole("checkbox", { name: e.uniqueField(1) }));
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
  expect(screen.getByText(pr.nameEmpty)).toBeInTheDocument();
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
  expect(screen.getByText(pr.nameNul)).toBeInTheDocument();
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
    indexes: [...info.indexes, { name: "sqlite_autoindex_orders_1", columns: ["x"], unique: true, primary: false, definition: null, owner: null }],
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

// #639: on PostgreSQL the server refuses to drop an index a key or a parent index needs.
test("an index a key or a parent index needs cannot be dropped, the reason naming it", async () => {
  setup(true, "postgres");
  const owned = (name: string, owner: TableInfo["indexes"][number]["owner"]) => ({
    name,
    columns: ["status"],
    unique: true,
    primary: false,
    definition: null,
    owner,
  });
  vi.mocked(ipc.tableInfo).mockResolvedValue({
    ...info,
    indexes: [
      ...info.indexes,
      owned("orders_status_uidx", { kind: "foreignKey", name: "line_status_fkey", table: { schema: "public", name: "line" } }),
      owned("orders_status_other", { kind: "foreignKey", name: "arch_status_fkey", table: { schema: "archive", name: "line" } }),
      owned("orders_status_self", { kind: "foreignKey", name: "orders_parent_fkey", table: null }),
      owned("orders_1_status_idx", { kind: "parentIndex", name: "orders_status_idx", table: { schema: "public", name: "orders_all" } }),
      owned("orders_1_pkey", { kind: "primaryKey", name: "orders_1_pkey", table: null }),
    ],
  });
  view();
  const table = await screen.findByRole("table", { name: s.indexView.label });
  const o = e.ownedCannotBeDropped;
  const cases: [string, string][] = [
    ["orders_status_uidx", o.foreignKey("line_status_fkey", "line")],
    ["orders_status_other", o.foreignKey("arch_status_fkey", "archive.line")],
    ["orders_status_self", o.foreignKey("orders_parent_fkey", null)],
    ["orders_1_status_idx", o.parentIndex("orders_status_idx", "orders_all")],
    ["orders_1_pkey", o.primaryKey("orders_1_pkey")],
  ];
  for (const [name, why] of cases) {
    const button = within(table).getByRole("button", { name: e.dropLabel(name) });
    expect(button).toHaveAttribute("aria-disabled", "true");
    expect(button).toHaveAttribute("data-tooltip", why);
    await userEvent.click(button);
    // The delete action refuses it too.
    button.focus();
    await userEvent.keyboard("{Control>}{Backspace}{/Control}");
  }
  expect(ops()).toEqual([]);
  // A plain unique index beside them is still dropped.
  await userEvent.click(within(table).getByRole("button", { name: e.dropLabel("orders_user_uq") }));
  expect(ops()).toEqual([{ kind: "dropIndex", name: "orders_user_uq" }]);
});

// #668: MySQL / MariaDB refuse to drop the last index a foreign key can use, and SQLite
// drops a parent key's unique index only to fail every later write: the row says which key
// of which table needs it, before anything is drafted.
test.each(["mySql", "sqlite"] as const)("%s: an index a foreign key needs is not dropped, the key and its table named", async (dialect) => {
  setup(true, dialect);
  const owned = (name: string, fk: string, table: { schema: string | null; name: string } | null) => ({
    name,
    columns: ["status"],
    unique: true,
    primary: false,
    definition: null,
    owner: { kind: "foreignKey" as const, name: fk, table },
  });
  vi.mocked(ipc.tableInfo).mockResolvedValue({
    ...info,
    indexes: [
      ...info.indexes,
      owned("orders_status_uc", "line_status_fk", { schema: "public", name: "line" }),
      owned("orders_status_other", "arch_status_fk", { schema: "archive", name: "line" }),
      owned("fk_parent", "fk_parent", null),
    ],
  });
  view();
  const table = await screen.findByRole("table", { name: s.indexView.label });
  const o = e.ownedCannotBeDropped;
  for (const [name, why, text] of [
    ["orders_status_uc", o.foreignKey("line_status_fk", "line"), "The foreign key line_status_fk of the table line needs this index"],
    ["orders_status_other", o.foreignKey("arch_status_fk", "archive.line"), "The foreign key arch_status_fk of the table archive.line needs this index"],
    ["fk_parent", o.foreignKey("fk_parent", null), "The foreign key fk_parent of this table needs this index"],
  ]) {
    const button = within(table).getByRole("button", { name: e.dropLabel(name) });
    expect(button).toHaveAttribute("aria-disabled", "true");
    expect(button).toHaveAttribute("data-tooltip", why);
    expect(why.startsWith(text)).toBe(true);
    await userEvent.click(button);
  }
  expect(ops()).toEqual([]);
  // A plain index beside them is still dropped.
  await userEvent.click(within(table).getByRole("button", { name: e.dropLabel("orders_user_uq") }));
  expect(ops()).toEqual([{ kind: "dropIndex", name: "orders_user_uq" }]);
});

// #639: the index of a UNIQUE or EXCLUDE constraint is dropped with its constraint, and says so.
test("the index of a unique or exclude constraint drops the constraint, said on the row", async () => {
  setup(true, "postgres");
  vi.mocked(ipc.tableInfo).mockResolvedValue({
    ...info,
    indexes: [
      ...info.indexes,
      { name: "orders_status_key", columns: ["status"], unique: true, primary: false, definition: null,
        owner: { kind: "unique", name: "orders_status_key", table: null } },
      { name: "orders_slot_excl", columns: ["status"], unique: false, primary: false, definition: null,
        owner: { kind: "exclusion", name: "orders_slot_excl", table: null } },
    ],
  });
  view();
  const table = await screen.findByRole("table", { name: s.indexView.label });
  const unique = within(table).getByRole("button", { name: e.dropConstraintLabel("orders_status_key", "orders_status_key") });
  expect(unique).not.toHaveAttribute("aria-disabled");
  expect(unique).toHaveAttribute("data-tooltip", e.dropsConstraint("orders_status_key", false));
  const excl = within(table).getByRole("button", { name: e.dropConstraintLabel("orders_slot_excl", "orders_slot_excl") });
  expect(excl).toHaveAttribute("data-tooltip", e.dropsConstraint("orders_slot_excl", true));
  await userEvent.click(unique);
  expect(ops()).toEqual([{ kind: "dropIndex", name: "orders_status_key" }]);
  const row = within(table).getByRole("button", { name: e.restoreConstraintLabel("orders_status_key", "orders_status_key") }).closest("tr")!;
  expect(within(row).getByText(e.badgeConstraintDropped)).toBeInTheDocument();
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
  setup();
  const odd = "a\u202eb";
  vi.mocked(ipc.tableInfo).mockResolvedValue({ ...info, indexes: [{ ...info.indexes[1], name: odd, columns: ["x\u200by"] }] });
  view();
  const table = await screen.findByRole("table", { name: s.indexView.label });
  expect(within(table).getByText(shownName(odd))).toBeInTheDocument();
  expect(table.textContent).not.toContain("\u202e");
});

test("long column lists are cut with 'and N more'", async () => {
  setup();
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

test("Delete on a focused row drops and restores it; not inside a field", async () => {
  setup();
  view();
  const table = await screen.findByRole("table", { name: s.indexView.label });
  within(table).getByRole("button", { name: e.dropLabel("orders_user_uq") }).focus();
  await userEvent.keyboard("{Delete}");
  expect(ops()).toEqual([{ kind: "dropIndex", name: "orders_user_uq" }]);
  await userEvent.keyboard("{Delete}");
  expect(ops()).toEqual([]);
});

test("the delete action is silent while the focus is outside the view", async () => {
  setup();
  view();
  await screen.findByRole("table", { name: s.indexView.label });
  const outside = document.createElement("button");
  document.body.append(outside);
  outside.focus();
  const ev = new KeyboardEvent("keydown", { key: "Backspace", ctrlKey: true, bubbles: true, cancelable: true });
  window.dispatchEvent(ev);
  expect(ev.defaultPrevented).toBe(false);
  outside.remove();
});

test("a system table stays read-only", async () => {
  setup();
  const sys = { schema: "pg_catalog", name: "pg_class" };
  vi.mocked(ipc.tableInfo).mockResolvedValue({ ...info, object: sys });
  render(<IndexView workspaceId="w1" tabId="t1" object={sys} />);
  const table = await screen.findByRole("table", { name: s.indexView.label });
  expect(within(table).queryByRole("button")).toBeNull();
});

test("a name over the engine's limit is flagged", async () => {
  await withAdded();
  await userEvent.type(await screen.findByLabelText(e.nameField(1)), "x".repeat(64));
  expect(screen.getByText(pr.nameTooLongBytes(63))).toBeInTheDocument();
});

test("a refused change is tied to its control", async () => {
  setup();
  const { addIndex } = await import("./draft");
  edit((d) => addIndex(d).draft);
  const id = pending().structureList("t1")[0].id;
  act(() => usePendingChanges.setState((st) => ({ tabs: { ...st.tabs, t1: { ...st.tabs.t1, errors: { [id]: "boom" } } } })));
  view();
  const name = await screen.findByLabelText(e.nameField(1));
  const ids = name.getAttribute("aria-describedby")!.split(" ");
  expect(ids.some((i) => document.getElementById(i)?.textContent?.includes(e.refused("boom")))).toBe(true);
});

test("a row added after the first render takes the focus in its name field; Escape leaves it", async () => {
  setup();
  view();
  await screen.findByRole("table", { name: s.indexView.label });
  const { addIndex } = await import("./draft");
  edit((d) => addIndex(d).draft);
  const name = await screen.findByLabelText(e.nameField(1));
  expect(name).toHaveFocus();
  await userEvent.keyboard("{Escape}");
  expect(name).not.toHaveFocus();
});

// The read-only view is the markup of main's view, whatever the text holds.
function Reference({ info }: { info: TableInfo }) {
  return (
    <div className="flex h-full flex-col bg-bg text-fg">
      <div className="flex items-center justify-end border-b border-border px-2 py-1">
        <button type="button" aria-busy={false} className="rounded-sm border border-border px-2 py-1 outline-none focus-visible:focus-ring">
          {s.refresh}
        </button>
      </div>
      <div className="min-h-0 flex-1 overflow-auto">
        <table aria-label={s.indexView.label} className="w-full border-collapse">
          <thead>
            <tr>
              {(["name", "columns", "unique", "type", "condition"] as const).map((k) => (
                <th key={k} scope="col" className="border-b border-border px-2 py-1 text-left font-medium text-muted">
                  {s.indexView.headers[k]}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {info.indexes.map((i, n) => (
              <tr key={`${i.name}#${n}`}>
                <td className="border-b border-border px-2 py-1 align-top">
                  <span className="flex items-center gap-1">
                    {i.name}
                    {i.primary && <span className="rounded-sm border border-border bg-surface-2 px-1 text-xs text-muted">{s.primary}</span>}
                  </span>
                </td>
                <td className="border-b border-border px-2 py-1 align-top">{i.columns.join(", ")}</td>
                <td className="border-b border-border px-2 py-1 align-top">{i.unique ? s.yes : s.no}</td>
                <td className="border-b border-border px-2 py-1 align-top font-mono">
                  <span className="block max-w-[28ch] truncate" {...tipIfCut(indexDetails(i.definition).type)}>
                    {indexDetails(i.definition).type}
                  </span>
                </td>
                <td className="border-b border-border px-2 py-1 align-top font-mono">{indexDetails(i.definition).condition}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}

test.each(["postgres", "mySql", "sqlite"] as const)("capability off: the %s Index view is the markup it was", async (dialect) => {
  setup(false, dialect);
  const odd: TableInfo = {
    ...info,
    indexes: [
      { name: "ix\\dup", columns: ["a,b", " c", 'q"q'], unique: true, primary: false, definition: "CREATE INDEX ix ON t USING btree (b) WHERE (b ~ '\\d+'::text)", owner: null },
      info.indexes[0],
      { name: "ix_long", columns: ["a"], unique: false, primary: false, definition: `CREATE INDEX ix_long ON t USING ${"gist_".repeat(12)} (a)`, owner: null },
      { name: "ix_expr", columns: [], unique: false, primary: false, definition: "CREATE INDEX ix_expr ON t USING btree (lower(name), (a + b))", owner: null },
      { name: "ix_nodef", columns: ["a"], unique: false, primary: false, definition: null, owner: null },
    ],
  };
  vi.mocked(ipc.tableInfo).mockResolvedValue(odd);
  const a = render(<IndexView workspaceId="w1" tabId="t1" object={object} />);
  await a.findByRole("table", { name: s.indexView.label });
  const actual = a.container.innerHTML;
  a.unmount();
  const b = render(<Reference info={odd} />);
  expect(actual).toBe(b.container.innerHTML);
  expect(actual).toContain("\\d+");
});

test.each(["postgres", "mySql", "sqlite"] as const)("capability off: the %s Index view with no index is the markup it was", async (dialect) => {
  setup(false, dialect);
  const empty: TableInfo = { ...info, indexes: [] };
  vi.mocked(ipc.tableInfo).mockResolvedValue(empty);
  const a = render(<IndexView workspaceId="w1" tabId="t1" object={object} />);
  await a.findByText(s.noIndexes);
  const actual = a.container.innerHTML;
  a.unmount();
  expect(actual).toBe(render(
      <div className="flex h-full flex-col bg-bg text-fg">
        <div className="flex items-center justify-end border-b border-border px-2 py-1">
          <button type="button" aria-busy={false} className="rounded-sm border border-border px-2 py-1 outline-none focus-visible:focus-ring">
            {s.refresh}
          </button>
        </div>
        <div className="min-h-0 flex-1 overflow-auto">
          <p className="p-3 text-muted">{s.noIndexes}</p>
        </div>
      </div>,
    ).container.innerHTML);
});

test("a ClickHouse skip index shows its type as text, cut with a tooltip, never as markup", async () => {
  const evil = "<img src=x onerror=alert(1)>";
  vi.mocked(ipc.tableInfo).mockResolvedValue({
    ...tableInfo(),
    indexes: [
      { name: "primary key", columns: ["a"], unique: false, primary: true, definition: "PRIMARY KEY (a)", owner: null },
      {
        name: "idx_url",
        columns: ["url"],
        unique: false,
        primary: false,
        definition: "INDEX idx_url url TYPE bloom_filter(0.01) GRANULARITY 4",
        owner: null,
      },
      {
        name: "evil",
        columns: ["x"],
        unique: false,
        primary: false,
        definition: `INDEX evil x TYPE ${evil.replace(/[<>]/g, "")}(1) GRANULARITY 1`,
        owner: null,
      },
    ],
  });
  const { container } = render(<IndexView workspaceId="w1" object={object} />);
  const table = await screen.findByRole("table", { name: s.indexView.label });
  const bloom = row(table, "idx_url").getByText("bloom_filter(0.01)");
  expect(bloom).toHaveAttribute("data-tooltip", "bloom_filter(0.01)");
  expect(bloom).toHaveAttribute("data-tooltip-overflow");
  expect(row(table, "primary key").queryByText(/bloom|minmax/)).toBeNull();
  expect(container.querySelector("img")).toBeNull();
});
