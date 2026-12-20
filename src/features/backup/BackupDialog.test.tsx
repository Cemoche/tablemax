import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { BackupPreview, BackupRequest, DumpTool, TransferEvent, TransferStart } from "../../lib/types";
import { useCatalog } from "../../stores/catalog";
import { useChrome } from "../../stores/chrome";
import { __resetTransfersForTests, useTransfers } from "../../stores/transfers";
import { type Workspace, sqlCapabilities } from "../../stores/workspaces";
import { BackupDialog, PREVIEW_DELAY_MS } from "./BackupDialog";
import { BACKUP_PREFS_KEY } from "./backupPrefs";

vi.mock("../../lib/ipc");

const S = strings.backup;
const T = strings.transfer;

const PG16: DumpTool = {
  id: "aaaaaaaaaaaaaaaa",
  kind: "pgDump",
  flavor: "postgres",
  version: "16.4",
  path: "/usr/lib/postgresql/16/bin/pg_dump",
  source: "folder",
};
const PG17: DumpTool = { ...PG16, id: "bbbbbbbbbbbbbbbb", version: "17.2", path: "/usr/lib/postgresql/17/bin/pg_dump" };
const MYSQLDUMP: DumpTool = {
  id: "cccccccccccccccc",
  kind: "mysqlDump",
  flavor: "mysql",
  version: "8.0.40",
  path: "/usr/bin/mysqldump",
  source: "path",
};

const pgPreview = (over: Partial<BackupPreview> = {}): BackupPreview => ({
  serverVersion: "PostgreSQL 16.4",
  flavor: "postgres",
  tool: PG16,
  alternatives: [PG17],
  warnings: [],
  command: "pg_dump --verbose --no-password --dbname='… passfile=<password file>' --file=<output file>",
  fileName: "app-20260105-070809.dump",
  missing: null,
  ...over,
});
const mysqlPreview = (flavor: "mysql" | "mariadb"): BackupPreview => ({
  serverVersion: flavor === "mysql" ? "8.0.36" : "11.4.2-MariaDB",
  flavor,
  tool: { ...MYSQLDUMP, flavor },
  alternatives: [],
  warnings: [],
  command: "mysqldump --defaults-file=<password file> --result-file=<output file> -- shop",
  fileName: "shop-20260105-070809.sql",
  missing: null,
});

const ws = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  capabilities: { ...sqlCapabilities("postgres"), backup: true },
  status: "connected",
  database: "app",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [],
  activeTabId: null,
  mru: [],
  ...over,
});
const MYSQL = ws({ dialect: "mySql", name: "My", database: null, currentSchema: "shop", schemas: ["shop"] });
const MARIA = ws({ dialect: "mySql", kind: "mariaDb", name: "Maria", database: null, currentSchema: "shop" });
const SQLITE = ws({ dialect: "sqlite", name: "notes.db", database: null, currentSchema: null, schemas: [] });

const START: TransferStart = { jobId: "job1", fileName: "app-20260105-070809.dump", path: "/home/demo/app-20260105-070809.dump" };

/** The events channel of the last `backupStart`. */
let emit: (e: TransferEvent) => void = () => {};

beforeEach(() => {
  vi.resetAllMocks();
  localStorage.clear();
  __resetTransfersForTests();
  useCatalog.setState({ catalogs: {}, errors: {}, loading: {} });
  vi.mocked(ipc.databasesList).mockResolvedValue(["app", "other"]);
  vi.mocked(ipc.backupPreview).mockResolvedValue(pgPreview());
  vi.mocked(ipc.catalogGet).mockResolvedValue({
    schema: "public",
    tables: [
      { name: "orders", kind: "table", columns: [] },
      { name: "users", kind: "table", columns: [] },
      { name: "active_users", kind: "view", columns: [] },
    ],
  });
  vi.mocked(ipc.backupStart).mockImplementation(async (_w, _r, onEvent) => {
    emit = onEvent;
    return START;
  });
  vi.mocked(ipc.transferCancel).mockResolvedValue(undefined);
});
afterEach(() => {
  vi.useRealTimers();
});

function open(workspace: Workspace = ws()) {
  const onClose = vi.fn();
  render(<BackupDialog workspace={workspace} onClose={onClose} />);
  return { onClose };
}
const dialog = () => screen.getByRole("dialog", { name: S.title });
const backUp = () => screen.getByRole("button", { name: S.backUp });
/** The preview answered and Back Up… is on. */
const ready = () => waitFor(() => expect(backUp()).not.toHaveAttribute("aria-disabled"));
const lastRequest = (): BackupRequest => vi.mocked(ipc.backupPreview).mock.calls.slice(-1)[0][1];

test("opens_on_current_database", async () => {
  open();
  const db = screen.getByRole("combobox", { name: S.database });
  expect(db).toHaveValue("app");
  await waitFor(() => expect(within(db).getAllByRole("option").map((o) => o.textContent)).toEqual(["app", "other"]));
  await ready();
  expect(lastRequest()).toMatchObject({ database: "app", format: "custom", content: "full", tables: [], toolId: null });
  expect(lastRequest().stamp).toMatch(/^\d{8}-\d{6}$/);
  // The tool, why, and the command, read only.
  expect(screen.getByText(S.toolLine("pg_dump", "16.4", PG16.path))).toBeInTheDocument();
  expect(screen.getByText(S.toolReason("PostgreSQL 16.4"))).toBeInTheDocument();
  const cmd = screen.getByRole("textbox", { name: S.command });
  expect(cmd).toHaveValue(pgPreview().command);
  expect(cmd).toHaveAttribute("readonly");
  // MySQL opens on the current schema.
  vi.mocked(ipc.databasesList).mockResolvedValue(["shop", "crm"]);
  vi.mocked(ipc.backupPreview).mockResolvedValue(mysqlPreview("mysql"));
  cleanup();
  open(MYSQL);
  expect(screen.getByRole("combobox", { name: S.database })).toHaveValue("shop");
});

test("options_per_engine", async () => {
  // PostgreSQL: Custom / Plain, its four options (DROP with Plain only), gzip with Plain only.
  open();
  await ready();
  const d = dialog();
  expect(within(d).getByRole("radio", { name: S.formats.custom })).toBeChecked();
  expect(within(d).queryByRole("checkbox", { name: S.gzip })).toBeNull();
  for (const k of ["noOwner", "noPrivileges", "create"] as const)
    expect(within(d).getByRole("checkbox", { name: S.pg[k] })).not.toBeChecked();
  expect(within(d).queryByRole("checkbox", { name: S.pg.clean })).toBeNull();
  await userEvent.click(within(d).getByRole("radio", { name: S.formats.plain }));
  expect(within(d).getByRole("checkbox", { name: S.gzip })).toBeInTheDocument();
  expect(within(d).getByRole("checkbox", { name: S.pg.clean })).toBeInTheDocument();
  expect(within(d).queryByRole("checkbox", { name: S.mysql.routines })).toBeNull();
  cleanup();

  // MySQL: SQL only, gzip offered, routines and snapshot on, GTID for a MySQL server.
  vi.mocked(ipc.backupPreview).mockResolvedValue(mysqlPreview("mysql"));
  open(MYSQL);
  await ready();
  expect(screen.queryByRole("radio", { name: S.formats.custom })).toBeNull();
  expect(screen.getByText(S.formatSql)).toBeInTheDocument();
  expect(screen.getByRole("checkbox", { name: S.gzip })).not.toBeChecked();
  expect(screen.getByRole("checkbox", { name: new RegExp(S.mysql.routines) })).toBeChecked();
  expect(screen.getByRole("checkbox", { name: new RegExp(S.mysql.singleTransaction) })).toBeChecked();
  expect(screen.getByRole("checkbox", { name: new RegExp(S.mysql.events) })).not.toBeChecked();
  expect(screen.getByRole("checkbox", { name: S.mysql.gtid })).toBeInTheDocument();
  expect(screen.queryByRole("checkbox", { name: S.pg.noOwner })).toBeNull();
  cleanup();

  // MariaDB: the same, without GTID.
  vi.mocked(ipc.backupPreview).mockResolvedValue(mysqlPreview("mariadb"));
  open(MARIA);
  await ready();
  expect(screen.getByRole("checkbox", { name: new RegExp(S.mysql.routines) })).toBeInTheDocument();
  expect(screen.queryByRole("checkbox", { name: S.mysql.gtid })).toBeNull();
  cleanup();

  // SQLite: the file, a SQLite copy, no tool, content, tables, gzip or command.
  vi.mocked(ipc.backupPreview).mockResolvedValue({
    serverVersion: "3.46.0",
    flavor: null,
    tool: null,
    alternatives: [],
    warnings: [],
    command: null,
    fileName: "notes-20260105-070809.sqlite",
    missing: null,
  });
  open(SQLITE);
  await ready();
  expect(screen.getByText("notes.db")).toBeInTheDocument();
  expect(screen.getByText(S.formats.sqliteFile)).toBeInTheDocument();
  expect(screen.queryByRole("combobox")).toBeNull();
  expect(screen.queryByRole("radio")).toBeNull();
  expect(screen.queryByRole("checkbox")).toBeNull();
  expect(screen.queryByRole("textbox", { name: S.command })).toBeNull();
  expect(ipc.databasesList).toHaveBeenCalledTimes(3); // PostgreSQL, MySQL, MariaDB: not SQLite
  expect(lastRequest()).toMatchObject({ database: null, format: "sqliteFile", gzip: false, tables: [] });
});

test("preview_refreshes_after_changes", async () => {
  vi.useFakeTimers();
  open();
  await act(async () => {
    await vi.advanceTimersByTimeAsync(PREVIEW_DELAY_MS);
  });
  expect(ipc.backupPreview).toHaveBeenCalledTimes(1);
  // A burst of changes: one call, PREVIEW_DELAY_MS after the last one.
  fireEvent.click(screen.getByRole("radio", { name: S.formats.plain }));
  fireEvent.click(screen.getByRole("checkbox", { name: S.gzip }));
  await act(async () => {
    await vi.advanceTimersByTimeAsync(PREVIEW_DELAY_MS - 50);
  });
  fireEvent.click(screen.getByRole("checkbox", { name: S.pg.noOwner }));
  await act(async () => {
    await vi.advanceTimersByTimeAsync(PREVIEW_DELAY_MS - 50);
  });
  expect(ipc.backupPreview).toHaveBeenCalledTimes(1);
  await act(async () => {
    await vi.advanceTimersByTimeAsync(50);
  });
  expect(ipc.backupPreview).toHaveBeenCalledTimes(2);
  expect(lastRequest()).toMatchObject({ format: "plain", gzip: true, pg: { noOwner: true } });
});

test("a tool chosen by hand goes to the backend by id", async () => {
  open();
  await ready();
  const tool = screen.getByRole("combobox", { name: S.tool });
  expect(within(tool).getAllByRole("option").map((o) => o.textContent)).toEqual([S.toolAuto, "pg_dump 16.4", "pg_dump 17.2"]);
  vi.mocked(ipc.backupPreview).mockResolvedValue(pgPreview({ tool: PG17, alternatives: [PG16] }));
  await userEvent.selectOptions(tool, PG17.id);
  await waitFor(() => expect(lastRequest().toolId).toBe(PG17.id));
  expect(await screen.findByText(S.toolChosen)).toBeInTheDocument();
});

test("missing_tool_shows_install_help_and_disables", async () => {
  vi.mocked(ipc.backupPreview).mockResolvedValue(
    pgPreview({
      tool: null,
      alternatives: [],
      command: null,
      missing: { kind: "pgDump", minVersion: "17", serverVersion: "17.2" },
    }),
  );
  open();
  const alert = await screen.findByText(S.missing("pg_dump", "17", "17.2"));
  expect(alert).toHaveAttribute("role", "alert");
  const help = screen.getByRole("list", { name: S.installLabel });
  expect(within(help).getAllByRole("listitem")).toHaveLength(S.install.length);
  expect(help.textContent).toContain("postgresql-client");
  expect(backUp()).toHaveAttribute("aria-disabled", "true");
  await userEvent.click(backUp());
  expect(ipc.backupStart).not.toHaveBeenCalled();
  // The settings, where a folder can be added.
  const before = useChrome.getState().settingsRequest;
  const { onClose } = { onClose: vi.fn() };
  cleanup();
  render(<BackupDialog workspace={ws()} onClose={onClose} />);
  await userEvent.click(await screen.findByRole("button", { name: S.openSettings }));
  expect(onClose).toHaveBeenCalled();
  expect(useChrome.getState().settingsRequest).toBe(before + 1);
  // On the Backup Tools section, not on General.
  expect(useChrome.getState().settingsSection).toBe("backupTools");
});

test("the install help is one set of lines shared with the Backup Tools settings", () => {
  expect(strings.backup.install).toBe(strings.backupTools.install);
  expect(strings.backup.installLabel).toBe(strings.backupTools.installLabel);
});

test("warnings_shown", async () => {
  vi.mocked(ipc.backupPreview).mockResolvedValue({
    ...mysqlPreview("mysql"),
    warnings: ["mysqldump 8.0 is older than the server (8.4)", "<b>text</b>"],
  });
  open(MYSQL);
  const list = await screen.findByRole("list", { name: S.warnings });
  expect(within(list).getAllByRole("listitem").map((l) => l.textContent)).toEqual([
    "mysqldump 8.0 is older than the server (8.4)",
    "<b>text</b>",
  ]);
  expect(list.querySelector("b")).toBeNull();
  await ready();
});

test("selected_tables_disabled_for_other_pg_database", async () => {
  open();
  await ready();
  const selected = screen.getByRole("radio", { name: S.tablesSelected });
  await userEvent.click(selected);
  const list = await screen.findByRole("list", { name: S.tablesList });
  expect(within(list).getAllByRole("checkbox").map((c) => c.closest("label")?.textContent)).toEqual([
    "orders",
    "users",
    "active_users",
  ]);
  expect(ipc.catalogGet).toHaveBeenCalledWith("w1", "public", false);
  // Nothing chosen yet: Back Up… says why.
  await waitFor(() => expect(backUp()).toHaveAttribute("data-tooltip", S.noTableChosen));
  await userEvent.click(within(list).getByRole("checkbox", { name: "orders" }));
  await waitFor(() => expect(lastRequest().tables).toEqual([{ schema: "public", name: "orders" }]));
  expect(screen.getByText(S.pgSelectionNote)).toBeInTheDocument();
  // Another database: its tables are not listed here; the selection is off, with the reason.
  await userEvent.selectOptions(screen.getByRole("combobox", { name: S.database }), "other");
  expect(screen.getByRole("radio", { name: S.tablesSelected })).toBeDisabled();
  expect(screen.getByRole("radio", { name: S.tablesAll })).toBeChecked();
  expect(screen.getByRole("radio", { name: S.tablesSelected })).toHaveAccessibleDescription(S.selectedOtherDatabase);
  expect(screen.queryByRole("list", { name: S.tablesList })).toBeNull();
  await waitFor(() => expect(lastRequest()).toMatchObject({ database: "other", tables: [] }));
});

test("create_database_disables_table_selection", async () => {
  vi.mocked(ipc.backupPreview).mockResolvedValue(mysqlPreview("mysql"));
  vi.mocked(ipc.databasesList).mockResolvedValue(["shop"]);
  open(MYSQL);
  await ready();
  const cdb = () => screen.getByRole("checkbox", { name: new RegExp(S.mysql.createDatabase) });
  await userEvent.click(cdb());
  expect(screen.getByRole("radio", { name: S.tablesSelected })).toBeDisabled();
  expect(screen.getByRole("radio", { name: S.tablesSelected })).toHaveAccessibleDescription(S.selectedWithCreateDatabase);
  await userEvent.click(cdb());
  await userEvent.click(screen.getByRole("radio", { name: S.tablesSelected }));
  expect(cdb()).toBeDisabled();
  expect(cdb()).toHaveAccessibleDescription(S.createDatabaseWithTables);
  // MySQL lists the tables of the chosen schema.
  await waitFor(() => expect(ipc.catalogGet).toHaveBeenCalledWith("w1", "shop", false));
});

test("prefs_remembered_per_connection", async () => {
  vi.mocked(ipc.backupStart).mockResolvedValue(null);
  open();
  await ready();
  await userEvent.click(screen.getByRole("radio", { name: S.formats.plain }));
  await userEvent.click(screen.getByRole("checkbox", { name: S.gzip }));
  await userEvent.click(screen.getByRole("radio", { name: S.contents.schemaOnly }));
  await userEvent.click(screen.getByRole("radio", { name: S.tablesSelected }));
  await userEvent.click(await screen.findByRole("checkbox", { name: "orders" }));
  await ready();
  await userEvent.click(backUp());
  await waitFor(() => expect(ipc.backupStart).toHaveBeenCalled());
  expect(localStorage.getItem(BACKUP_PREFS_KEY)).not.toContain("orders");
  cleanup();
  // The same connection: its choices come back, never the tables.
  open();
  expect(screen.getByRole("radio", { name: S.formats.plain })).toBeChecked();
  expect(screen.getByRole("checkbox", { name: S.gzip })).toBeChecked();
  expect(screen.getByRole("radio", { name: S.contents.schemaOnly })).toBeChecked();
  expect(screen.getByRole("radio", { name: S.tablesAll })).toBeChecked();
  cleanup();
  // Another connection: the defaults.
  open(ws({ connectionId: "c2" }));
  expect(screen.getByRole("radio", { name: S.formats.custom })).toBeChecked();
  await ready();
});

test("protected_connection_confirms_then_retries_confirmed", async () => {
  const refuse = () => Promise.reject({ kind: "confirmationRequired", message: "0" });
  vi.mocked(ipc.backupStart)
    .mockImplementationOnce(refuse)
    .mockImplementationOnce(refuse)
    .mockImplementationOnce(async (_w, _r, onEvent) => {
      emit = onEvent;
      return START;
    });
  open(ws({ envTag: "prod", name: "Billing" }));
  await ready();
  await userEvent.click(backUp());
  const question = await screen.findByRole("dialog", { name: S.confirmTitle });
  expect(vi.mocked(ipc.backupStart).mock.calls[0][3]).toBe(false);
  // Connection and tag, database, tool, the phrase of the spec, the command.
  const text = question.textContent ?? "";
  for (const part of ["Billing", "PROD", "app", "pg_dump 16.4", "holds a long transaction", "<password file>"])
    expect(text).toContain(part);
  // Cancel: nothing more is asked of the backend; the window stays.
  await userEvent.click(within(question).getByRole("button", { name: S.cancel }));
  expect(screen.queryByRole("dialog", { name: S.confirmTitle })).toBeNull();
  expect(ipc.backupStart).toHaveBeenCalledTimes(1);
  // Again, confirmed this time: the call is made again with `confirmed`.
  await userEvent.click(backUp());
  const again = await screen.findByRole("dialog", { name: S.confirmTitle });
  await userEvent.click(within(again).getByRole("button", { name: S.confirm }));
  await waitFor(() => expect(ipc.backupStart).toHaveBeenCalledTimes(3));
  expect(vi.mocked(ipc.backupStart).mock.calls[1][3]).toBe(false);
  expect(vi.mocked(ipc.backupStart).mock.calls[2][3]).toBe(true);
  expect(await screen.findByRole("progressbar")).toBeInTheDocument();
});

test("cancelled_save_dialog_keeps_window", async () => {
  vi.mocked(ipc.backupStart).mockResolvedValue(null);
  const { onClose } = open();
  await ready();
  await userEvent.click(screen.getByRole("radio", { name: S.formats.plain }));
  await ready();
  await userEvent.click(backUp());
  await waitFor(() => expect(ipc.backupStart).toHaveBeenCalledTimes(1));
  await ready();
  expect(onClose).not.toHaveBeenCalled();
  expect(screen.getByRole("radio", { name: S.formats.plain })).toBeChecked();
  expect(useTransfers.getState().transfers).toEqual([]);
  expect(screen.queryByRole("alert")).toBeNull();
});

test("progress_then_finished_shows_path_and_log", async () => {
  open();
  await ready();
  await userEvent.click(backUp());
  expect(await screen.findByRole("progressbar")).toBeInTheDocument();
  expect(useTransfers.getState().transfers[0]).toMatchObject({ kind: "backup", title: S.transferTitle("app") });
  act(() => emit({ event: "progress", data: { rows: 0, bytes: 1000, totalBytes: null, step: "dumping table orders" } }));
  expect(await screen.findByText("dumping table orders", {}, { timeout: 2000 })).toBeInTheDocument();
  expect(screen.queryByText(/rows/)).toBeNull();
  act(() =>
    emit({ event: "finished", data: { rows: 0, bytes: 5000, notes: ["mysqldump is older"], log: ["pg_dump: done"] } }),
  );
  expect(await screen.findByText(T.status.finished)).toBeInTheDocument();
  expect(dialog()).toHaveTextContent("demo/app-20260105-070809.dump");
  await userEvent.click(screen.getByRole("button", { name: T.showLog }));
  expect(screen.getByRole("region", { name: T.logLabel })).toHaveTextContent("pg_dump: done");
});

test("run_in_background_closes_and_keeps_the_job", async () => {
  const { onClose } = open();
  await ready();
  await userEvent.click(backUp());
  await userEvent.click(await screen.findByRole("button", { name: T.runInBackground }));
  expect(onClose).toHaveBeenCalled();
  expect(useTransfers.getState().transfers[0]).toMatchObject({ jobId: "job1", status: "running" });
  expect(ipc.transferCancel).not.toHaveBeenCalled();
});

test("cancel_calls_transfer_cancel", async () => {
  open();
  await ready();
  await userEvent.click(backUp());
  await userEvent.click(await screen.findByRole("button", { name: T.cancel }));
  expect(ipc.transferCancel).toHaveBeenCalledWith("job1");
});

test("failure_shows_cause_and_log", async () => {
  open();
  await ready();
  await userEvent.click(backUp());
  await screen.findByRole("progressbar");
  act(() =>
    emit({
      event: "failed",
      data: {
        rows: 0,
        line: null,
        error: { kind: "auth", message: "the server refused the password" },
        log: ["pg_dump: error: connection failed"],
      },
    }),
  );
  expect(await screen.findByText("the server refused the password")).toBeInTheDocument();
  expect(screen.getByText(T.noFileExport)).toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: T.showLog }));
  expect(screen.getByRole("region", { name: T.logLabel })).toHaveTextContent("pg_dump: error: connection failed");
  // A refusal before any job (not the confirmation) is shown in the window.
  cleanup();
  vi.mocked(ipc.backupStart).mockRejectedValue({ kind: "invalid", message: "not supported by this connection" });
  open();
  await ready();
  await userEvent.click(backUp());
  expect(await screen.findByRole("alert")).toHaveTextContent("not supported by this connection");
});

test("escape_and_focus_trap", async () => {
  const opener = document.createElement("button");
  document.body.appendChild(opener);
  opener.focus();
  const onClose = vi.fn();
  const { rerender } = render(<BackupDialog workspace={ws()} onClose={onClose} />);
  await ready();
  // The first control has the focus; Tab stays inside.
  expect(screen.getByRole("combobox", { name: S.database })).toHaveFocus();
  for (let i = 0; i < 30; i++) {
    await userEvent.tab();
    expect(dialog()).toContainElement(document.activeElement as HTMLElement);
  }
  await userEvent.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(1);
  // The opener gets the focus back when the window goes.
  rerender(<></>);
  expect(opener).toHaveFocus();
});
