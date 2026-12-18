import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { ExportRequest, TransferEvent } from "../../lib/types";
import { type ExportDialogRequest, __resetTransfersForTests, useTransfers } from "../../stores/transfers";
import { ExportDialog } from "./ExportDialog";
import { EXPORT_PREFS_KEY } from "./exportPrefs";

vi.mock("../../lib/ipc");

const S = strings.transfer.export;
const T = strings.transfer;
const orders = { schema: "public", name: "orders" };

const tableRequest = (over: Partial<ExportDialogRequest> = {}): ExportDialogRequest => ({
  workspaceId: "w",
  title: "orders",
  source: { kind: "table", object: orders, columns: [], filters: [], combine: "and", sort: null },
  columns: ["id", "total", "note"],
  checked: ["id", "total", "note"],
  tableSource: true,
  ...over,
});

function dialog(req = tableRequest(), onClose = vi.fn()) {
  const view = render(
    <>
      <button type="button">outside</button>
      <ExportDialog request={req} onClose={onClose} />
    </>,
  );
  return { onClose, view };
}

const sent = (i = 0) => vi.mocked(ipc.exportStart).mock.calls[i][1] as ExportRequest;

/** An export whose save dialog picked a file; `emit` sends the job's events. */
function started() {
  const h = { emit: (_e: TransferEvent) => {} };
  vi.mocked(ipc.exportStart).mockImplementation(async (_w, _r, onEvent) => {
    h.emit = onEvent;
    return { jobId: "j1", fileName: "orders.csv", path: "/home/demo/orders.csv" };
  });
  return h;
}

beforeEach(() => {
  vi.resetAllMocks();
  __resetTransfersForTests();
  localStorage.clear();
  vi.mocked(ipc.transferCancel).mockResolvedValue(undefined);
});
afterEach(() => localStorage.clear());

test("defaults_to_csv_with_checked_columns", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.exportStart).mockResolvedValue(null);
  dialog(tableRequest({ columns: ["id", "total", "note"], checked: ["id", "note"] }));
  expect(screen.getByRole("dialog", { name: S.title })).toBeInTheDocument();
  expect(screen.getByText(S.scopeTable("orders"))).toBeInTheDocument();
  expect(screen.getByLabelText(S.formats.csv)).toBeChecked();
  expect(screen.getByRole("checkbox", { name: "total" })).not.toBeChecked();
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(ipc.exportStart).toHaveBeenCalledWith("w", expect.anything(), expect.any(Function), false);
  expect(sent()).toEqual({
    source: { kind: "table", object: orders, columns: ["id", "note"], filters: [], combine: "and", sort: null },
    format: { kind: "csv", delimiter: ",", header: true, nullText: "", lineBreak: "lf", bom: false },
  } satisfies ExportRequest);
});

test("csv_options_reach_the_request", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.exportStart).mockResolvedValue(null);
  dialog();
  await user.selectOptions(screen.getByLabelText(S.delimiter), S.delimiters.semicolon);
  await user.click(screen.getByLabelText(S.header));
  await user.selectOptions(screen.getByLabelText(S.nullText), S.nullTexts.backslashN);
  await user.selectOptions(screen.getByLabelText(S.lineBreak), S.lineBreaks.crlf);
  await user.click(screen.getByLabelText(S.bom));
  // The file's column order: "note" moved first.
  screen.getByRole("checkbox", { name: "note" }).focus();
  await user.keyboard("{Alt>}{ArrowUp}{ArrowUp}{/Alt}");
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(sent().format).toEqual({ kind: "csv", delimiter: ";", header: false, nullText: "\\N", lineBreak: "crlf", bom: true });
  expect(sent().source.columns).toEqual(["note", "id", "total"]);

  // Tab: the tab character.
  await user.selectOptions(screen.getByLabelText(S.delimiter), S.delimiters.tab);
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(sent(1).format).toMatchObject({ kind: "csv", delimiter: "\t" });
});

test("remembers_last_options", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.exportStart).mockResolvedValue(null);
  const { view } = dialog();
  await user.click(screen.getByLabelText(S.formats.sql));
  const rows = screen.getByLabelText(S.rowsPerStatement);
  await user.clear(rows);
  await user.type(rows, "250");
  await user.click(screen.getByLabelText(S.createTable));
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(JSON.parse(localStorage.getItem(EXPORT_PREFS_KEY)!)).toMatchObject({
    format: "sql",
    sql: { rowsPerStatement: 250, createTable: true, dropTable: false },
  });
  view.unmount();

  // The next window starts from them (columns are the request's, not remembered).
  dialog(tableRequest({ title: "users" }));
  expect(screen.getByLabelText(S.formats.sql)).toBeChecked();
  expect(screen.getByLabelText(S.rowsPerStatement)).toHaveValue(250);
  expect(screen.getByLabelText(S.createTable)).toBeChecked();
});

test("sql_offers_drop_and_create_for_tables_only", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.exportStart).mockResolvedValue(null);
  const { view } = dialog();
  await user.click(screen.getByLabelText(S.formats.sql));
  // DROP only with CREATE.
  const drop = screen.getByLabelText(S.dropTable);
  expect(drop).toBeDisabled();
  await user.click(screen.getByLabelText(S.createTable));
  expect(drop).toBeEnabled();
  await user.click(drop);
  expect(screen.queryByLabelText(S.targetTable)).toBeNull();
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(sent().format).toEqual({ kind: "sql", table: null, rowsPerStatement: 100, dropTable: true, createTable: true });
  // Unchecking CREATE unchecks DROP.
  await user.click(screen.getByLabelText(S.createTable));
  expect(drop).not.toBeChecked();
  // A number out of range: nothing is sent, the reason is said.
  const rows = screen.getByLabelText(S.rowsPerStatement);
  await user.clear(rows);
  await user.type(rows, "1001");
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(ipc.exportStart).toHaveBeenCalledTimes(1);
  expect(screen.getByText(S.badRowsPerStatement)).toBeInTheDocument();
  view.unmount();

  // A view: no DROP / CREATE, the INSERTs need a table name (the view's schema).
  vi.mocked(ipc.exportStart).mockClear();
  localStorage.clear();
  dialog(tableRequest({ title: "active_orders", tableSource: false }));
  await user.click(screen.getByLabelText(S.formats.sql));
  expect(screen.queryByLabelText(S.createTable)).toBeNull();
  expect(screen.queryByLabelText(S.dropTable)).toBeNull();
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(ipc.exportStart).not.toHaveBeenCalled();
  expect(screen.getByText(S.needsTargetTable)).toBeInTheDocument();
  await user.type(screen.getByLabelText(S.targetTable), "orders_copy");
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(sent().format).toEqual({
    kind: "sql",
    table: { schema: "public", name: "orders_copy" },
    rowsPerStatement: 100,
    dropTable: false,
    createTable: false,
  });
});

test("cancelled_picker_keeps_the_dialog", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.exportStart).mockResolvedValue(null);
  const { onClose } = dialog();
  await user.click(screen.getByLabelText(S.formats.json));
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(sent().format).toEqual({ kind: "json" });
  // The save dialog was cancelled: the window and its choices stay, nothing started.
  expect(onClose).not.toHaveBeenCalled();
  expect(screen.getByLabelText(S.formats.json)).toBeChecked();
  expect(useTransfers.getState().transfers).toHaveLength(0);
  // No column: nothing is sent, and the reason is said.
  vi.mocked(ipc.exportStart).mockClear();
  await user.click(screen.getByRole("button", { name: S.selectNone }));
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(ipc.exportStart).not.toHaveBeenCalled();
  expect(screen.getByText(S.noColumns)).toBeInTheDocument();
});

test("progress_then_finished_shows_path_and_copy", async () => {
  const user = userEvent.setup();
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
  const job = started();
  dialog();
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(await screen.findByRole("progressbar")).toBeInTheDocument();
  expect(useTransfers.getState().transfers[0]).toMatchObject({
    jobId: "j1",
    workspaceId: "w",
    kind: "export",
    title: S.transferTitle("orders"),
  });
  act(() => job.emit({ event: "finished", data: { rows: 3, bytes: 42, notes: [] } }));
  await user.click(await screen.findByRole("button", { name: T.copyPath }));
  expect(writeText).toHaveBeenCalledWith("/home/demo/orders.csv");
});

test("run_in_background_closes_and_keeps_the_job", async () => {
  const user = userEvent.setup();
  started();
  const { onClose } = dialog();
  await user.click(screen.getByRole("button", { name: S.export }));
  await user.click(await screen.findByRole("button", { name: T.runInBackground }));
  expect(onClose).toHaveBeenCalled();
  expect(ipc.transferCancel).not.toHaveBeenCalled();
  expect(useTransfers.getState().transfers[0]).toMatchObject({ jobId: "j1", status: "running" });
});

test("cancel_calls_transfer_cancel", async () => {
  const user = userEvent.setup();
  const job = started();
  dialog();
  await user.click(screen.getByRole("button", { name: S.export }));
  await user.click(await screen.findByRole("button", { name: T.cancel }));
  expect(ipc.transferCancel).toHaveBeenCalledWith("j1");
  act(() => job.emit({ event: "cancelled", data: { rows: 10 } }));
  expect(await screen.findByText(T.noFileExport)).toBeInTheDocument();
});

test("refused_request_shows_the_error", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.exportStart).mockRejectedValue({ kind: "invalid", message: "column ghost does not exist" });
  dialog();
  await user.click(screen.getByRole("button", { name: S.export }));
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent(S.failed);
  expect(alert).toHaveTextContent("column ghost does not exist");
  // Still the options: the user can change them and try again.
  expect(screen.getByRole("button", { name: S.export })).toBeInTheDocument();
});

test("escape_and_focus_trap", async () => {
  const user = userEvent.setup();
  const { onClose } = dialog();
  const box = screen.getByRole("dialog");
  // The focus starts inside and Tab never leaves the window.
  expect(box).toContainElement(document.activeElement as HTMLElement);
  for (let i = 0; i < 30; i++) {
    await user.tab();
    expect(box).toContainElement(document.activeElement as HTMLElement);
  }
  await user.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(1);
});

test("escape is ignored while the save dialog is open", async () => {
  const user = userEvent.setup();
  let resolve: (v: null) => void = () => {};
  vi.mocked(ipc.exportStart).mockReturnValue(new Promise((r) => (resolve = r)));
  const { onClose } = dialog();
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(screen.getAllByRole("status").map((el) => el.textContent)).toContain(S.starting);
  await user.keyboard("{Escape}");
  expect(onClose).not.toHaveBeenCalled();
  await act(async () => resolve(null));
  await user.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(1);
});

test("a page and selected rows are summarised and keep their source", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.exportStart).mockResolvedValue(null);
  const page = { object: orders, limit: 300, offset: 600, sort: null, filters: [], combine: "and" as const };
  const { view } = dialog(tableRequest({ source: { kind: "page", request: page, columns: [] } }));
  // The page SIZE is not a row count: no number unless the request says how many rows it holds.
  expect(screen.getByText(S.scopePage(null))).toBeInTheDocument();
  expect(screen.queryByText(/300/)).toBeNull();
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(sent().source).toEqual({ kind: "page", request: page, columns: ["id", "total", "note"] });
  view.unmount();

  // The last page of a 612-row table at 300 per page holds 12 rows.
  const last = dialog(tableRequest({ source: { kind: "page", request: page, columns: [] }, rowCount: 12 }));
  expect(screen.getByText(S.scopePage(T.rows(12)))).toBeInTheDocument();
  last.view.unmount();

  const keys = [[{ text: "1" }], [{ text: "2" }]] as never;
  dialog(tableRequest({ source: { kind: "rows", object: orders, columns: [], keys } }));
  expect(screen.getByText(S.scopeRows(T.rows(2)))).toBeInTheDocument();
});

test("when the job starts, focus moves to the progress section's Run in Background button", async () => {
  const user = userEvent.setup();
  started();
  dialog();
  await user.click(screen.getByRole("button", { name: S.export }));
  const bg = await screen.findByRole("button", { name: T.runInBackground });
  await vi.waitFor(() => expect(bg).toHaveFocus());
});

test("a request's note is shown with the scope (a table tab's pending changes are not in the file)", () => {
  dialog(tableRequest({ note: strings.grid.exportPendingNote(2) }));
  expect(screen.getByText(strings.grid.exportPendingNote(2))).toBeInTheDocument();
});

// ---- The result of a SQL tab (Task 11) ----

const resultRequest = (over: Partial<ExportDialogRequest> = {}): ExportDialogRequest => ({
  workspaceId: "w",
  title: "the result of statement 2",
  source: { kind: "sqlResult", sessionId: "s1", sql: "select a.id, b.id, a.name from a join b using (k)", columns: [] },
  columns: ["id (1)", "id (2)", "name"],
  checked: ["id (1)", "id (2)", "name"],
  tableSource: false,
  ...over,
});

test("confirmation_then_export: safe mode asks with the statement, then the export is sent confirmed", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.exportStart)
    .mockRejectedValueOnce({ kind: "confirmationRequired", message: "0" })
    .mockResolvedValueOnce(null);
  dialog(resultRequest());
  expect(screen.getByText(S.scopeResult("the result of statement 2"))).toBeInTheDocument();
  // Columns go by position: the labels that tell a repeated name apart never reach the file.
  await user.click(screen.getByRole("checkbox", { name: "id (1)" }));
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(sent().source).toEqual({
    kind: "sqlResult",
    sessionId: "s1",
    sql: "select a.id, b.id, a.name from a join b using (k)",
    columns: [1, 2],
  });
  expect(vi.mocked(ipc.exportStart).mock.calls[0][3]).toBe(false);
  // The statement that runs again, in the safe-mode confirmation; no error said.
  const confirm = await screen.findByRole("dialog", { name: strings.safety.dialogTitle });
  expect(confirm).toHaveTextContent("select a.id, b.id, a.name from a join b using (k)");
  expect(screen.queryByRole("alert")).toBeNull();
  await user.click(within(confirm).getByRole("button", { name: strings.safety.confirmRun }));
  expect(ipc.exportStart).toHaveBeenCalledTimes(2);
  expect(vi.mocked(ipc.exportStart).mock.calls[1][3]).toBe(true);
  expect(sent(1).source).toEqual(sent(0).source);
  expect(screen.queryByRole("dialog", { name: strings.safety.dialogTitle })).toBeNull();
});

test("a refused confirmation sends nothing more and keeps the window", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.exportStart).mockRejectedValueOnce({ kind: "confirmationRequired", message: "0" });
  const { onClose } = dialog(resultRequest());
  await user.click(screen.getByRole("button", { name: S.export }));
  const confirm = await screen.findByRole("dialog", { name: strings.safety.dialogTitle });
  await user.click(within(confirm).getByRole("button", { name: strings.safety.confirmCancel }));
  expect(ipc.exportStart).toHaveBeenCalledTimes(1);
  expect(onClose).not.toHaveBeenCalled();
  expect(screen.getByRole("dialog", { name: S.title })).toBeInTheDocument();
});

test("sql_format_needs_a_table_name: a result has no table, no DROP / CREATE", async () => {
  const user = userEvent.setup();
  vi.mocked(ipc.exportStart).mockResolvedValue(null);
  dialog(resultRequest());
  await user.click(screen.getByLabelText(S.formats.sql));
  expect(screen.queryByLabelText(S.createTable)).toBeNull();
  expect(screen.queryByLabelText(S.dropTable)).toBeNull();
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(ipc.exportStart).not.toHaveBeenCalled();
  expect(screen.getByText(S.needsTargetTable)).toBeInTheDocument();
  await user.type(screen.getByLabelText(S.targetTable), "copy");
  await user.click(screen.getByRole("button", { name: S.export }));
  expect(sent().format).toEqual({
    kind: "sql",
    table: { schema: null, name: "copy" },
    rowsPerStatement: 100,
    dropTable: false,
    createTable: false,
  });
});
