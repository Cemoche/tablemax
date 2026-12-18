import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { CsvPick, CsvPreview, ImportRequest, ObjectRef, TableInfo, TransferEvent } from "../../lib/types";
import { useCatalog } from "../../stores/catalog";
import { useChrome } from "../../stores/chrome";
import { type ImportDialogRequest, __resetTransfersForTests, useTransfers } from "../../stores/transfers";
import { type Workspace, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { useRef } from "react";
import { useModalFocus } from "../../lib/useModalFocus";
import { ImportCsvDialog } from "./ImportCsvDialog";

/** The option value of a table of the list (schema and name). */
const key = (o: ObjectRef) => JSON.stringify([o.schema, o.name]);

function Above() {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref);
  return (
    <div ref={ref} role="dialog" aria-modal="true" aria-label="above">
      <button type="button">inside</button>
    </div>
  );
}

vi.mock("../../lib/ipc");

const S = strings.transfer.import;
const T = strings.transfer;
const orders = { schema: "public", name: "orders" };
const users = { schema: "public", name: "users" };

const preview = (over: Partial<CsvPreview> = {}): CsvPreview => ({
  options: { delimiter: ";", quote: '"', encoding: "windows1252", header: true },
  headers: ["ID", "NAME", "Total"],
  rows: [
    ["1", "Zoé", "9.50"],
    ["2", "Léa", "12.00"],
  ],
  lines: [2, 3],
  sizeBytes: 40,
  headerIssues: [],
  problem: null,
  truncated: false,
  inferred: ["integer", "text", "numeric"],
  ...over,
});

const pick = (over: Partial<CsvPick> = {}): CsvPick => ({
  importId: "imp1",
  fileName: "orders-2026.csv",
  encodingCertain: false,
  preview: preview(),
  ...over,
});

const info = (object: ObjectRef = orders): TableInfo =>
  ({
    object,
    kind: "table",
    columns: [
      { name: "id", generated: false },
      { name: "name", generated: false },
      { name: "total", generated: false },
      { name: "total_ttc", generated: true },
      { name: "note", generated: false },
    ],
    primaryKey: ["id"],
    indexes: [],
    foreignKeys: [],
    rowKey: ["id"],
    hasRowid: false,
  }) as unknown as TableInfo;

const workspace = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w",
  connectionId: "c1",
  name: "Shop",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  capabilities: sqlCapabilities("postgres"),
  status: "connected",
  database: "app",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [
    { id: "t1", kind: "table", object: orders, title: "orders", preview: false, database: "app" },
    { id: "t2", kind: "table", object: users, title: "users", preview: false, database: "app" },
  ],
  activeTabId: "t1",
  mru: ["t1", "t2"],
  ...over,
});

function dialog(req: ImportDialogRequest = { workspaceId: "w", object: orders }, onClose = vi.fn()) {
  const view = render(
    <>
      <button type="button">outside</button>
      <ImportCsvDialog request={req} onClose={onClose} />
    </>,
  );
  return { onClose, view };
}

/** The window after the pick, the table's columns read. */
async function opened(req?: ImportDialogRequest) {
  const d = dialog(req);
  await screen.findByRole("dialog", { name: S.title });
  await waitFor(() => expect(screen.getByLabelText(S.fieldTarget("ID"))).toHaveValue("id"));
  return d;
}

const sent = (i = 0) => vi.mocked(ipc.importCsvStart).mock.calls[i][2] as ImportRequest;

/** An import the backend started; `emit` sends the job's events. */
function started() {
  const h = { emit: (_e: TransferEvent) => {} };
  vi.mocked(ipc.importCsvStart).mockImplementation(async (_w, _i, _r, onEvent) => {
    h.emit = onEvent;
    return { jobId: "j1", fileName: "orders-2026.csv", path: "/home/demo/orders-2026.csv" };
  });
  return h;
}

beforeEach(() => {
  vi.resetAllMocks();
  __resetTransfersForTests();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w" });
  useChrome.setState({ reloads: {} });
  vi.mocked(ipc.importCsvPick).mockResolvedValue(pick());
  vi.mocked(ipc.objectsList).mockResolvedValue([
    { ...orders, kind: "table" },
    { schema: "public", name: "active_orders", kind: "view" },
    { ...users, kind: "table" },
  ]);
  vi.mocked(ipc.tableInfo).mockImplementation(async (_w, object) => info(object));
  vi.mocked(ipc.importCsvDiscard).mockResolvedValue(undefined);
  vi.mocked(ipc.transferCancel).mockResolvedValue(undefined);
});

test("cancelled_pick_opens_nothing", async () => {
  vi.mocked(ipc.importCsvPick).mockResolvedValue(null);
  const { onClose } = dialog();
  await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1));
  expect(ipc.importCsvPick).toHaveBeenCalledTimes(1);
  expect(ipc.importCsvPick).toHaveBeenCalledWith("w");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(ipc.importCsvDiscard).not.toHaveBeenCalled();
});

test("a refused pick is said in the window", async () => {
  vi.mocked(ipc.importCsvPick).mockRejectedValue({ kind: "invalid", message: "import is not supported" });
  const { onClose } = dialog();
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent("import is not supported");
  await userEvent.click(screen.getByRole("button", { name: S.cancel }));
  expect(onClose).toHaveBeenCalled();
  expect(ipc.importCsvDiscard).not.toHaveBeenCalled();
});

test("preview_and_detected_options", async () => {
  await opened();
  // The detected options, the uncertain encoding said.
  expect(screen.getByLabelText(S.delimiter)).toHaveValue(";");
  expect(screen.getByLabelText(S.quote)).toHaveValue('"');
  expect(screen.getByLabelText(S.encoding)).toHaveValue("windows1252");
  expect(screen.getByText(S.encodingUncertain)).toBeInTheDocument();
  expect(screen.getByLabelText(S.header)).toBeChecked();
  expect(screen.getByText("orders-2026.csv")).toBeInTheDocument();
  // The tables of the schema (no view), the one asked for preselected.
  const target = screen.getByLabelText(S.target);
  expect(target).toHaveValue(key(orders));
  expect(within(target).queryByRole("option", { name: "active_orders" })).toBeNull();
  expect(ipc.objectsList).toHaveBeenCalledWith("w", "public");
  // The preview: read-only text, the fields matched by name (generated columns never offered).
  const grid = screen.getByRole("table", { name: S.previewLabel(2) });
  expect(within(grid).getByText("Zoé")).toBeInTheDocument();
  expect(screen.getByLabelText(S.fieldTarget("NAME"))).toHaveValue("name");
  expect(screen.getByLabelText(S.fieldTarget("Total"))).toHaveValue("total");
  expect(
    within(screen.getByLabelText(S.fieldTarget("Total"))).queryByRole("option", { name: "total_ttc" }),
  ).toBeNull();
});

test("changing_options_rereads_preview", async () => {
  const user = userEvent.setup();
  await opened();
  vi.mocked(ipc.importCsvPreview).mockResolvedValue(
    preview({
      options: { delimiter: ",", quote: '"', encoding: "utf8", header: true },
      headers: ["id;name;total"],
      rows: [["1;Zoé;9.50"]],
      lines: [2],
    }),
  );
  await user.selectOptions(screen.getByLabelText(S.delimiter), S.delimiters.comma);
  expect(ipc.importCsvPreview).toHaveBeenCalledWith("w", "imp1", {
    delimiter: ",",
    quote: '"',
    encoding: "windows1252",
    header: true,
  });
  const grid = await screen.findByRole("table", { name: S.previewLabel(1) });
  expect(within(grid).getByText("1;Zoé;9.50")).toBeInTheDocument();
  // The new fields are matched again.
  expect(screen.getByLabelText(S.fieldTarget("id;name;total"))).toHaveValue("");
  // Once the user changed the encoding, the detection's doubt is no longer said.
  await user.selectOptions(screen.getByLabelText(S.encoding), S.encodings.utf8);
  expect(screen.queryByText(S.encodingUncertain)).toBeNull();
  // Another delimiter, typed.
  await user.selectOptions(screen.getByLabelText(S.delimiter), S.delimiters.other);
  await user.type(screen.getByLabelText(S.otherDelimiter), "#");
  await waitFor(() =>
    expect(ipc.importCsvPreview).toHaveBeenLastCalledWith("w", "imp1", expect.objectContaining({ delimiter: "#" })),
  );
});

test("mapping_reaches_the_request", async () => {
  const user = userEvent.setup();
  started();
  await opened();
  await user.type(screen.getByLabelText(S.nullText), "\\N");
  await user.click(screen.getByRole("button", { name: S.import }));
  expect(ipc.importCsvStart).toHaveBeenCalledWith("w", "imp1", expect.anything(), expect.any(Function), false);
  expect(sent()).toEqual({
    options: { delimiter: ";", quote: '"', encoding: "windows1252", header: true },
    nullText: "\\N",
    target: { kind: "existing", object: orders },
    mapping: [
      { column: "id", field: 0 },
      { column: "name", field: 1 },
      { column: "total", field: 2 },
    ],
  } satisfies ImportRequest);
});

test("match by position, another table", async () => {
  const user = userEvent.setup();
  started();
  await opened();
  await user.selectOptions(screen.getByLabelText(S.target), "users");
  await waitFor(() => expect(ipc.tableInfo).toHaveBeenLastCalledWith("w", users, false));
  await user.click(screen.getByRole("radio", { name: S.matchByPosition }));
  await user.click(screen.getByRole("button", { name: S.import }));
  expect(sent().target).toEqual({ kind: "existing", object: users });
  expect(sent().mapping).toEqual([
    { column: "id", field: 0 },
    { column: "name", field: 1 },
    { column: "total", field: 2 },
  ]);
});

test("do_not_import_drops_the_field", async () => {
  const user = userEvent.setup();
  started();
  await opened();
  await user.selectOptions(screen.getByLabelText(S.fieldTarget("NAME")), S.doNotImport);
  // A column chosen for a second field leaves the first one.
  await user.selectOptions(screen.getByLabelText(S.fieldTarget("Total")), "id");
  expect(screen.getByLabelText(S.fieldTarget("ID"))).toHaveValue("");
  expect(screen.getByText(S.fieldsMapped(1, 3))).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: S.import }));
  expect(sent().mapping).toEqual([{ column: "id", field: 2 }]);
});

test("nothing mapped: Import says why and sends nothing", async () => {
  const user = userEvent.setup();
  await opened();
  for (const h of ["ID", "NAME", "Total"]) {
    await user.selectOptions(screen.getByLabelText(S.fieldTarget(h)), S.doNotImport);
  }
  await user.click(screen.getByRole("button", { name: S.import }));
  expect(ipc.importCsvStart).not.toHaveBeenCalled();
  expect(screen.getByText(S.noColumns)).toBeInTheDocument();
});

test("confirmation_shows_sql_then_imports", async () => {
  const user = userEvent.setup();
  const h = started();
  vi.mocked(ipc.importCsvStart).mockRejectedValueOnce({ kind: "confirmationRequired", message: "0" });
  vi.mocked(ipc.importCsvSqlPreview).mockResolvedValue([
    "INSERT INTO public.orders (id, name, total) VALUES ('1', 'Zoé', '9.50');",
    "-- and the other rows of orders-2026.csv in the same transaction",
  ]);
  useWorkspaces.setState({ workspaces: [workspace({ envTag: "prod" })] });
  await opened();
  await user.click(screen.getByRole("button", { name: S.import }));
  const confirm = await screen.findByRole("dialog", { name: strings.safety.dialogTitle });
  expect(ipc.importCsvSqlPreview).toHaveBeenCalledWith("w", "imp1", sent(0));
  expect(confirm).toHaveTextContent("INSERT INTO public.orders");
  expect(confirm).toHaveTextContent("-- and the other rows of orders-2026.csv");
  expect(screen.queryByRole("alert")).toBeNull();
  await user.click(within(confirm).getByRole("button", { name: strings.safety.confirmRun }));
  expect(ipc.importCsvStart).toHaveBeenCalledTimes(2);
  expect(vi.mocked(ipc.importCsvStart).mock.calls[1][4]).toBe(true);
  expect(sent(1)).toEqual(sent(0));
  // The job runs: its progress in the window.
  await screen.findByRole("button", { name: T.runInBackground });
  act(() => h.emit({ event: "progress", data: { rows: 10, bytes: 20, totalBytes: 40 } }));
  expect(useTransfers.getState().transfers[0]).toMatchObject({ kind: "import", title: S.transferTitle("orders") });
});

test("a refused confirmation sends nothing more and keeps the window", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.importCsvStart).mockRejectedValueOnce({ kind: "confirmationRequired", message: "0" });
  vi.mocked(ipc.importCsvSqlPreview).mockResolvedValue(["INSERT …"]);
  const { onClose } = await opened();
  await user.click(screen.getByRole("button", { name: S.import }));
  const confirm = await screen.findByRole("dialog", { name: strings.safety.dialogTitle });
  await user.click(within(confirm).getByRole("button", { name: strings.safety.confirmCancel }));
  expect(ipc.importCsvStart).toHaveBeenCalledTimes(1);
  expect(onClose).not.toHaveBeenCalled();
  expect(screen.getByRole("dialog", { name: S.title })).toBeInTheDocument();
});

test("failure_shows_the_line", async () => {
  const user = userEvent.setup();
  const h = started();
  await opened();
  await user.click(screen.getByRole("button", { name: S.import }));
  await screen.findByRole("button", { name: T.runInBackground });
  act(() =>
    h.emit({
      event: "failed",
      data: {
        rows: 0,
        line: 7431,
        error: { kind: "invalid", message: "line 7431, column total: more decimals than the column keeps (2)" },
      },
    }),
  );
  // The form again, with the failure: the line, the column, nothing written; the file can be tried again.
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent(S.lastFailed);
  expect(alert).toHaveTextContent(T.line(7431));
  expect(alert).toHaveTextContent("line 7431, column total: more decimals than the column keeps (2)");
  expect(screen.getByRole("button", { name: S.import })).toBeInTheDocument();
});

test("a refusal before the job is said, the window stays", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.importCsvStart).mockRejectedValue({ kind: "invalid", message: "the column note is chosen twice" });
  await opened();
  await user.click(screen.getByRole("button", { name: S.import }));
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent(S.failed);
  expect(alert).toHaveTextContent("the column note is chosen twice");
});

test("success_reloads_open_tabs", async () => {
  const user = userEvent.setup();
  const h = started();
  const { onClose } = await opened();
  await user.click(screen.getByRole("button", { name: S.import }));
  // Run in Background: the window closes, the job goes on, the pick is the job's.
  await user.click(await screen.findByRole("button", { name: T.runInBackground }));
  expect(onClose).toHaveBeenCalled();
  act(() => h.emit({ event: "finished", data: { rows: 2, bytes: 40, notes: [] } }));
  // Only the tabs open on the imported table reload.
  expect(useChrome.getState().reloads.t1).toBe(1);
  expect(useChrome.getState().reloads.t2).toBeUndefined();
  expect(useTransfers.getState().transfers[0].status).toBe("finished");
});

test("close_discards_the_pick", async () => {
  const user = userEvent.setup();
  const { onClose, view } = await opened();
  await user.click(screen.getByRole("button", { name: S.cancel }));
  expect(onClose).toHaveBeenCalledTimes(1);
  view.unmount();
  expect(ipc.importCsvDiscard).toHaveBeenCalledTimes(1);
  expect(ipc.importCsvDiscard).toHaveBeenCalledWith("w", "imp1");
});

test("a running import is not discarded when its window closes", async () => {
  const user = userEvent.setup();
  started();
  const { view } = await opened();
  await user.click(screen.getByRole("button", { name: S.import }));
  await screen.findByRole("button", { name: T.runInBackground });
  view.unmount();
  expect(ipc.importCsvDiscard).not.toHaveBeenCalled();
});

test("double_click_import_starts_once", async () => {
  const user = userEvent.setup();
  let resolve: (v: { jobId: string; fileName: string; path: string }) => void = () => {};
  vi.mocked(ipc.importCsvStart).mockImplementation(() => new Promise((r) => (resolve = r)));
  await opened();
  const button = screen.getByRole("button", { name: S.import });
  await user.dblClick(button);
  await user.click(button);
  expect(ipc.importCsvStart).toHaveBeenCalledTimes(1);
  await act(async () => resolve({ jobId: "j1", fileName: "orders-2026.csv", path: "/home/demo/orders-2026.csv" }));
  expect(useTransfers.getState().transfers).toHaveLength(1);
});

test("escape_closes_and_discards", async () => {
  const user = userEvent.setup();
  const { onClose, view } = await opened();
  await user.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(1);
  view.unmount();
  expect(ipc.importCsvDiscard).toHaveBeenCalledWith("w", "imp1");
});

test("Escape answers the confirmation first", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.importCsvStart).mockRejectedValueOnce({ kind: "confirmationRequired", message: "0" });
  vi.mocked(ipc.importCsvSqlPreview).mockResolvedValue(["INSERT …"]);
  const { onClose } = await opened();
  await user.click(screen.getByRole("button", { name: S.import }));
  await screen.findByRole("dialog", { name: strings.safety.dialogTitle });
  await user.keyboard("{Escape}");
  expect(screen.queryByRole("dialog", { name: strings.safety.dialogTitle })).toBeNull();
  expect(onClose).not.toHaveBeenCalled();
});

test("without a preselected table the window asks for one", async () => {
  const user = userEvent.setup();
  started();
  dialog({ workspaceId: "w" });
  await screen.findByRole("dialog", { name: S.title });
  const target = await screen.findByLabelText(S.target);
  await waitFor(() => expect(within(target).getByRole("option", { name: "users" })).toBeInTheDocument());
  expect(target).toHaveValue("");
  await user.click(screen.getByRole("button", { name: S.import }));
  expect(ipc.importCsvStart).not.toHaveBeenCalled();
  expect(screen.getByText(S.noTarget)).toBeInTheDocument();
  await user.selectOptions(target, "users");
  await waitFor(() => expect(screen.getByLabelText(S.fieldTarget("ID"))).toHaveValue("id"));
  await user.click(screen.getByRole("button", { name: S.import }));
  expect(sent().target).toEqual({ kind: "existing", object: users });
});

const requiredInfo = (object: ObjectRef = orders): TableInfo => {
  const base = info(object) as unknown as { columns: Record<string, unknown>[] };
  const col = (name: string, over: Record<string, unknown>) => ({
    name,
    generated: false,
    nullable: true,
    default: null,
    autoIncrement: false,
    ...over,
  });
  return {
    ...base,
    columns: [
      col("id", { nullable: false, autoIncrement: true }),
      col("name", {}),
      col("total", {}),
      col("note", { nullable: false }),
      col("created", { nullable: false, default: "now()" }),
    ],
  } as unknown as TableInfo;
};

test("a required column left unmapped is said and Import is off", async () => {
  const user = userEvent.setup();
  started();
  vi.mocked(ipc.tableInfo).mockImplementation(async (_w, o) => requiredInfo(o));
  await opened();
  expect(screen.getByText(S.requiredUnmapped(["note"]))).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: S.import }));
  expect(ipc.importCsvStart).not.toHaveBeenCalled();
  // Mapping it clears the warning; auto-increment and defaulted columns never warned.
  await user.selectOptions(screen.getByLabelText(S.fieldTarget("Total")), "note");
  expect(screen.queryByText(S.requiredUnmapped(["note"]))).toBeNull();
  await user.click(screen.getByRole("button", { name: S.import }));
  expect(ipc.importCsvStart).toHaveBeenCalledTimes(1);
});

test("Escape closes only the top dialog", async () => {
  const user = userEvent.setup();
  const { onClose, view } = await opened();
  // Same tree as `dialog()` plus a dialog above it: the import window stays mounted (a
  // remount would open it again, on top).
  view.rerender(
    <>
      <button type="button">outside</button>
      <ImportCsvDialog request={{ workspaceId: "w", object: orders }} onClose={onClose} />
      <Above />
    </>,
  );
  await user.keyboard("{Escape}");
  expect(onClose).not.toHaveBeenCalled();
});

test("unchecking Header matches by position", async () => {
  const user = userEvent.setup();
  await opened();
  vi.mocked(ipc.importCsvPreview).mockResolvedValue(
    preview({
      options: { delimiter: ";", quote: '"', encoding: "windows1252", header: false },
      headers: ["column_1", "column_2", "column_3"],
    }),
  );
  await user.click(screen.getByLabelText(S.header));
  expect(screen.getByRole("radio", { name: S.matchByPosition })).toBeChecked();
  await waitFor(() => expect(screen.getByLabelText(S.fieldTarget("column_1"))).toHaveValue("id"));
  expect(screen.getByLabelText(S.fieldTarget("column_2"))).toHaveValue("name");
});

test("a tab on another schema lists and targets that schema", async () => {
  const user = userEvent.setup();
  started();
  const audit = { schema: "audit", name: "orders" };
  vi.mocked(ipc.objectsList).mockImplementation(async (_w, schema) => [
    { schema: schema ?? null, name: "orders", kind: "table" },
  ]);
  await opened({ workspaceId: "w", object: audit });
  expect(ipc.objectsList).toHaveBeenCalledWith("w", "audit");
  expect(ipc.tableInfo).toHaveBeenCalledWith("w", audit, false);
  expect(screen.getByLabelText(S.target)).toHaveValue(key(audit));
  await user.click(screen.getByRole("button", { name: S.import }));
  expect(sent().target).toEqual({ kind: "existing", object: audit });
});

test("the tabs reloaded are those of the database the import started on", async () => {
  const user = userEvent.setup();
  const h = started();
  await opened();
  await user.click(screen.getByRole("button", { name: S.import }));
  await screen.findByRole("button", { name: T.runInBackground });
  // The database is switched while the import runs in the background.
  useWorkspaces.setState({ workspaces: [workspace({ database: "other" })] });
  act(() => h.emit({ event: "finished", data: { rows: 2, bytes: 40, notes: [] } }));
  expect(useChrome.getState().reloads.t1).toBe(1);
});

// ---- Task 13: a new table ----

/** The window with "New table…" chosen. */
async function newTable() {
  const user = userEvent.setup();
  await opened();
  await user.selectOptions(screen.getByLabelText(S.target), S.newTable);
  return user;
}

test("new_table_columns_from_header_and_types", async () => {
  await newTable();
  // The file's name without its extension, the header's names, the detected types.
  expect(screen.getByLabelText(S.newTableName)).toHaveValue("orders-2026");
  expect(screen.getByLabelText(S.newColumnName("ID"))).toHaveValue("ID");
  expect(screen.getByLabelText(S.newColumnName("Total"))).toHaveValue("Total");
  expect(screen.getByLabelText(S.newColumnType("ID"))).toHaveValue("integer");
  expect(screen.getByLabelText(S.newColumnType("NAME"))).toHaveValue("text");
  expect(screen.getByLabelText(S.newColumnType("Total"))).toHaveValue("numeric");
  for (const h of ["ID", "NAME", "Total"]) expect(screen.getByLabelText(S.importField(h))).toBeChecked();
  // No existing column is read and no column mapping is offered.
  expect(screen.queryByLabelText(S.fieldTarget("ID"))).toBeNull();
  expect(screen.queryByRole("radio", { name: S.matchByName })).toBeNull();
  expect(screen.getByText(S.fieldsMapped(3, 3))).toBeInTheDocument();
});

test("all_text_toggle", async () => {
  const user = await newTable();
  expect(screen.getByRole("radio", { name: S.detectTypes })).toBeChecked();
  await user.click(screen.getByRole("radio", { name: S.allText }));
  for (const h of ["ID", "NAME", "Total"]) expect(screen.getByLabelText(S.newColumnType(h))).toHaveValue("text");
  await user.click(screen.getByRole("radio", { name: S.detectTypes }));
  expect(screen.getByLabelText(S.newColumnType("ID"))).toHaveValue("integer");
  // The text type is the dialect's.
  useWorkspaces.setState({ workspaces: [workspace({ dialect: "mySql", capabilities: sqlCapabilities("mySql") })] });
  await user.click(screen.getByRole("radio", { name: S.allText }));
  expect(screen.getByLabelText(S.newColumnType("ID"))).toHaveValue("LONGTEXT");
});

test("id_column_note", async () => {
  const user = await newTable();
  const box = screen.getByRole("checkbox", { name: S.idColumn });
  expect(box).not.toBeChecked();
  expect(screen.getByText(S.idColumnNote)).toBeInTheDocument();
  expect(box).toHaveAccessibleDescription(S.idColumnNote);
  await user.click(box);
  expect(screen.queryByText(S.idColumnNote)).toBeNull();
});

test("new_table_request_shape", async () => {
  const h = started();
  const refresh = vi.fn().mockResolvedValue(null);
  useCatalog.setState({ refreshCatalog: refresh });
  const user = await newTable();
  const name = screen.getByLabelText(S.newTableName);
  await user.clear(name);
  await user.type(name, "orders new");
  await user.click(screen.getByLabelText(S.importField("NAME")));
  await user.clear(screen.getByLabelText(S.newColumnName("Total")));
  await user.type(screen.getByLabelText(S.newColumnName("Total")), "amount");
  await user.clear(screen.getByLabelText(S.newColumnType("Total")));
  await user.type(screen.getByLabelText(S.newColumnType("Total")), "numeric(12,2)");
  await user.click(screen.getByRole("checkbox", { name: S.idColumn }));
  expect(screen.getByText(S.fieldsMapped(2, 3))).toBeInTheDocument();
  await user.click(screen.getByRole("button", { name: S.import }));
  expect(sent()).toEqual({
    options: { delimiter: ";", quote: '"', encoding: "windows1252", header: true },
    nullText: "",
    target: {
      kind: "new",
      object: { schema: "public", name: "orders new" },
      columns: [
        { name: "ID", typeSql: "integer" },
        { name: "amount", typeSql: "numeric(12,2)" },
      ],
      idColumn: true,
    },
    mapping: [
      { column: "ID", field: 0 },
      { column: "amount", field: 2 },
    ],
  } satisfies ImportRequest);
  // Done: the sidebar and the catalog show the new table; no tab of another table reloads.
  await screen.findByRole("button", { name: T.runInBackground });
  act(() => h.emit({ event: "finished", data: { rows: 2, bytes: 40, notes: [] } }));
  expect(refresh).toHaveBeenCalledWith("w", "public");
  expect(useChrome.getState().reloads.w).toBe(1);
  expect(useChrome.getState().reloads.t1).toBeUndefined();
});

test("a new table needs a name and a named column", async () => {
  const user = await newTable();
  await user.clear(screen.getByLabelText(S.newColumnName("ID")));
  await user.click(screen.getByRole("button", { name: S.import }));
  expect(screen.getByText(S.emptyColumnName)).toBeInTheDocument();
  await user.clear(screen.getByLabelText(S.newTableName));
  expect(screen.getByText(S.noTableName)).toBeInTheDocument();
  expect(ipc.importCsvStart).not.toHaveBeenCalled();
});

test("new table: the confirmation shows the CREATE TABLE, then imports", async () => {
  started();
  vi.mocked(ipc.importCsvStart).mockRejectedValueOnce({ kind: "confirmationRequired", message: "0" });
  vi.mocked(ipc.importCsvSqlPreview).mockResolvedValue([
    'CREATE TABLE "public"."orders-2026" (\n  "ID" integer\n)',
    'INSERT INTO "public"."orders-2026" ("ID") VALUES (\'1\');',
    "-- and the other rows of orders-2026.csv in the same transaction",
  ]);
  useWorkspaces.setState({ workspaces: [workspace({ envTag: "prod" })] });
  const user = await newTable();
  await user.click(screen.getByRole("button", { name: S.import }));
  const confirm = await screen.findByRole("dialog", { name: strings.safety.dialogTitle });
  expect(ipc.importCsvSqlPreview).toHaveBeenCalledWith("w", "imp1", sent(0));
  expect(sent(0).target.kind).toBe("new");
  expect(confirm).toHaveTextContent("CREATE TABLE");
  expect(confirm).toHaveTextContent("INSERT INTO");
  await user.click(within(confirm).getByRole("button", { name: strings.safety.confirmRun }));
  expect(vi.mocked(ipc.importCsvStart).mock.calls[1][4]).toBe(true);
  expect(sent(1)).toEqual(sent(0));
});

test("a name already taken is said by the backend, the window stays", async () => {
  vi.mocked(ipc.importCsvStart).mockRejectedValue({ kind: "invalid", message: "table orders-2026 already exists" });
  const user = await newTable();
  await user.click(screen.getByRole("button", { name: S.import }));
  expect(await screen.findByRole("alert")).toHaveTextContent("table orders-2026 already exists");
  expect(screen.getByLabelText(S.newTableName)).toBeInTheDocument();
});
