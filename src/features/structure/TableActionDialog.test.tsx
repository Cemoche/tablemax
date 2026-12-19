import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { Dialect, StructurePreview, TableAction } from "../../lib/types";
import { useCatalog } from "../../stores/catalog";
import { useChrome } from "../../stores/chrome";
import { usePendingChanges } from "../../stores/pendingChanges";
import { type Workspace, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { expectModalFocus } from "../../test/modalFocus";
import { tableInfo } from "../../test/tableInfo";
import { TableActionDialog, type TableActionKind } from "./TableActionDialog";

vi.mock("../../lib/ipc");

const S = strings.tableActions;
const users = { schema: "public", name: "users" };

const workspace: Workspace = {
  id: "w1",
  connectionId: "c1",
  name: "Shop DB",
  color: "swatch-1",
  envTag: "prod",
  safeMode: "confirmWrites",
  dialect: "postgres",
  capabilities: { ...sqlCapabilities("postgres"), structureEditing: true },
  status: "connected",
  database: "shop",
  target: "t-1",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [
    { id: "tab-users", kind: "table", object: users, title: "users", preview: false, database: "shop", target: "t-1" },
    { id: "tab-other", kind: "table", object: { schema: "public", name: "orders" }, title: "orders", preview: false },
  ],
  activeTabId: "tab-users",
  mru: [],
};

/** The SQL the fake backend plans for an action, as PostgreSQL would. */
const planned = (a: TableAction): StructurePreview => ({
  statements: [
    a.kind === "drop"
      ? `DROP TABLE "public"."users"${a.cascade ? " CASCADE" : ""}`
      : `TRUNCATE TABLE "public"."users"${a.restartIdentity ? " RESTART IDENTITY" : ""}${a.cascade ? " CASCADE" : ""}`,
  ],
  transactional: true,
  notes: [...(a.cascade ? [{ kind: "cascade" as const }] : []), ...(a.kind === "truncate" ? [{ kind: "deleteTriggersSkipped" as const }] : [])],
});

const realCount = usePendingChanges.getState().count;

beforeEach(() => {
  vi.resetAllMocks();
  useWorkspaces.setState({ workspaces: [workspace], activeWorkspaceId: "w1" });
  usePendingChanges.setState({ count: realCount });
  vi.mocked(ipc.tableInfo).mockResolvedValue({ ...tableInfo({ object: users }), identity: "oid:42" });
  vi.mocked(ipc.tableActionPreview).mockImplementation(async (_w, _d, _t, _o, a) => planned(a));
  vi.mocked(ipc.tableActionApply).mockResolvedValue({ applied: true, failedIndex: null, error: null, committed: 1 });
  vi.mocked(ipc.changesCancel).mockResolvedValue(undefined);
  vi.mocked(ipc.catalogGet).mockResolvedValue({ schema: "public", objects: [] } as never);
});

const open = (kind: TableActionKind, dialect: Dialect = "postgres", onClose = vi.fn()) => {
  render(<TableActionDialog workspaceId="w1" object={users} kind={kind} dialect={dialect} onClose={onClose} />);
  return onClose;
};
const runButton = (kind: TableActionKind) => screen.getByRole("button", { name: S.run[kind] });
const sqlShown = async (text: string) =>
  expect(await within(screen.getByRole("region", { name: S.sqlLabel })).findByText(text)).toBeInTheDocument();

test("options_follow_the_dialect", async () => {
  const boxes = () => screen.queryAllByRole("checkbox").map((b) => b.closest("label")?.textContent);
  for (const [dialect, kind, expected] of [
    ["postgres", "truncate", [S.options.cascade, S.options.restartIdentity]],
    ["postgres", "drop", [S.options.cascade]],
    ["sqlite", "truncate", [S.options.resetAutoincrement]],
    ["sqlite", "drop", []],
    ["mySql", "truncate", []],
    ["mySql", "drop", []],
  ] as const) {
    const view = render(<TableActionDialog workspaceId="w1" object={users} kind={kind} dialect={dialect} onClose={vi.fn()} />);
    expect(boxes()).toEqual(expected);
    await screen.findByText(/TABLE "public"."users"/);
    view.unmount();
  }
});

test("shows_the_exact_sql_and_updates_with_options, the table and the connection", async () => {
  open("truncate");
  const dialog = screen.getByRole("dialog", { name: S.title.truncate });
  expect(dialog).toHaveTextContent(S.intro.truncate("public.users"));
  expect(dialog).toHaveTextContent(S.connection("Shop DB", "PROD"));
  await sqlShown('TRUNCATE TABLE "public"."users"');
  expect(ipc.tableActionPreview).toHaveBeenLastCalledWith("w1", "shop", "t-1", users, { kind: "truncate" });
  expect(screen.getByRole("list", { name: S.notesLabel })).toHaveTextContent(S.notes.deleteTriggersSkipped);

  await userEvent.click(screen.getByRole("checkbox", { name: S.options.restartIdentity }));
  await sqlShown('TRUNCATE TABLE "public"."users" RESTART IDENTITY');
  await userEvent.click(screen.getByRole("checkbox", { name: S.options.cascade }));
  await sqlShown('TRUNCATE TABLE "public"."users" RESTART IDENTITY CASCADE');
  expect(ipc.tableActionPreview).toHaveBeenLastCalledWith("w1", "shop", "t-1", users, {
    kind: "truncate",
    cascade: true,
    restartIdentity: true,
  });
  // CASCADE is said in words for the action at hand.
  expect(screen.getByRole("list", { name: S.notesLabel })).toHaveTextContent(S.notes.cascadeTruncate);
});

test("hidden and reordering characters of a name are shown escaped in the SQL", async () => {
  vi.mocked(ipc.tableActionPreview).mockResolvedValue({
    statements: ['DROP TABLE "public"."users‮gnp.exe"'],
    transactional: true,
    notes: [],
  });
  open("drop");
  const region = screen.getByRole("region", { name: S.sqlLabel });
  await waitFor(() => expect(region.querySelector("[data-hidden-char]")).not.toBeNull());
  expect(region).toHaveTextContent(strings.safety.hiddenCharsShown);
});

test("run_is_confirmed_and_drop_closes_the_table_tabs: typed name gate, exact request", async () => {
  const onClose = open("drop");
  await sqlShown('DROP TABLE "public"."users"');
  // Off until the table's name is typed exactly.
  expect(runButton("drop")).toHaveAttribute("aria-disabled", "true");
  await userEvent.click(runButton("drop"));
  expect(ipc.tableActionApply).not.toHaveBeenCalled();
  await userEvent.type(screen.getByRole("textbox", { name: S.typeNameLabel }), "user");
  expect(runButton("drop")).toHaveAttribute("aria-disabled", "true");
  await userEvent.type(screen.getByRole("textbox", { name: S.typeNameLabel }), "s");
  await waitFor(() => expect(runButton("drop")).not.toHaveAttribute("aria-disabled"));

  const refreshCatalog = vi.spyOn(useCatalog.getState(), "refreshCatalog").mockResolvedValue(null);
  const reloadsBefore = useChrome.getState().reloads.w1 ?? 0;
  await userEvent.click(runButton("drop"));
  expect(ipc.tableActionApply).toHaveBeenCalledWith(
    "w1",
    "shop",
    "t-1",
    users,
    { kind: "drop" },
    false,
    "oid:42",
    planned({ kind: "drop" }),
  );
  await waitFor(() => expect(onClose).toHaveBeenCalled());
  const ws = useWorkspaces.getState().workspaces[0];
  expect(ws.tabs.map((t) => t.id)).toEqual(["tab-other"]);
  expect(useChrome.getState().reloads.w1).toBe(reloadsBefore + 1);
  expect(refreshCatalog).toHaveBeenCalledWith("w1", "public");
  refreshCatalog.mockRestore();
});

test("truncate_reloads_open_tabs and keeps them", async () => {
  const onClose = open("truncate");
  await sqlShown('TRUNCATE TABLE "public"."users"');
  const before = { ...useChrome.getState().reloads };
  await userEvent.click(runButton("truncate"));
  await waitFor(() => expect(onClose).toHaveBeenCalled());
  const after = useChrome.getState().reloads;
  expect(after["tab-users"]).toBe((before["tab-users"] ?? 0) + 1);
  expect(after["tab-other"]).toBe(before["tab-other"]);
  expect(useWorkspaces.getState().workspaces[0].tabs).toHaveLength(2);
});

test("safe mode: confirmationRequired asks again, the next Run is confirmed", async () => {
  vi.mocked(ipc.tableActionApply)
    .mockRejectedValueOnce({ kind: "confirmationRequired", message: "0" })
    .mockResolvedValueOnce({ applied: true, failedIndex: null, error: null, committed: 1 });
  const onClose = open("truncate");
  await sqlShown('TRUNCATE TABLE "public"."users"');
  await userEvent.click(runButton("truncate"));
  expect(await screen.findByText(S.safeModeQuestion("PROD", strings.safety.bannerModeConfirmWrites))).toBeInTheDocument();
  expect(onClose).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole("button", { name: S.runOn("PROD") }));
  await waitFor(() => expect(onClose).toHaveBeenCalled());
  expect(vi.mocked(ipc.tableActionApply).mock.calls.map((c) => c[5])).toEqual([false, true]);
});

test("refused_while_a_tab_of_the_table_has_changes", async () => {
  usePendingChanges.setState((s) => ({ ...s, count: (id: string) => (id === "tab-users" ? 2 : 0) }));
  open("truncate");
  await sqlShown('TRUNCATE TABLE "public"."users"');
  expect(screen.getByRole("alert")).toHaveTextContent(S.pendingChanges);
  expect(runButton("truncate")).toHaveAttribute("aria-disabled", "true");
  await userEvent.click(runButton("truncate"));
  expect(ipc.tableActionApply).not.toHaveBeenCalled();
});

test("cancel_while_running stops the statement", async () => {
  let reject: (e: unknown) => void = () => undefined;
  vi.mocked(ipc.tableActionApply).mockImplementation(() => new Promise((_, r) => (reject = r)));
  const onClose = open("truncate");
  await sqlShown('TRUNCATE TABLE "public"."users"');
  await userEvent.click(runButton("truncate"));
  // Escape does nothing while it runs; Stop cancels.
  await userEvent.keyboard("{Escape}");
  expect(onClose).not.toHaveBeenCalled();
  await userEvent.click(screen.getByRole("button", { name: S.stop }));
  expect(ipc.changesCancel).toHaveBeenCalledWith("w1");
  await act(async () => reject({ kind: "cancelled", message: "cancelled" }));
  expect(await screen.findByText(S.cancelled)).toBeInTheDocument();
  expect(onClose).not.toHaveBeenCalled();
});

test("error_keeps_the_dialog_and_the_tabs: each refusal in words", async () => {
  const cases: [unknown, string][] = [
    [{ kind: "invalid", message: "the table was dropped and created again, or changed, since this tab read it: nothing was written" }, S.tableReplaced],
    [
      {
        kind: "invalid",
        message:
          "the database's structure changed since this tab read the table (a table, index or view was created, changed or dropped): nothing was written",
      },
      S.databaseStructureChanged,
    ],
    [
      {
        kind: "invalid",
        message:
          "the connection reaches another server, or another database file, than the one this tab read the table on: nothing was written",
      },
      S.serverChanged,
    ],
    [
      { kind: "invalid", message: "this tab did not record which table it read: reload the table and make the changes again" },
      S.tableNotIdentified,
    ],
    [{ kind: "invalid", message: "the workspace switched to another database since this tab was opened" }, "the workspace switched to another database since this tab was opened"],
    [{ kind: "connectionLost", message: "the connection failed while the table was being truncated or dropped" }, S.outcomeUnknown("the connection failed while the table was being truncated or dropped")],
  ];
  for (const [err, text] of cases) {
    vi.mocked(ipc.tableActionApply).mockRejectedValueOnce(err);
    const onClose = vi.fn();
    const view = render(<TableActionDialog workspaceId="w1" object={users} kind="truncate" dialect="postgres" onClose={onClose} />);
    await sqlShown('TRUNCATE TABLE "public"."users"');
    await userEvent.click(runButton("truncate"));
    expect(await screen.findByText(text)).toBeInTheDocument();
    expect(onClose).not.toHaveBeenCalled();
    view.unmount();
  }
  // A statement that failed (resolved, not applied): its message, the tabs stay.
  vi.mocked(ipc.tableActionApply).mockResolvedValueOnce({
    applied: false,
    failedIndex: 0,
    error: { kind: "query", message: "cannot truncate a table referenced in a foreign key constraint" },
    committed: 0,
  });
  open("truncate");
  await sqlShown('TRUNCATE TABLE "public"."users"');
  await userEvent.click(runButton("truncate"));
  expect(await screen.findByText(S.failed("cannot truncate a table referenced in a foreign key constraint"))).toBeInTheDocument();
  expect(useWorkspaces.getState().workspaces[0].tabs).toHaveLength(2);
});

test("a preview that is no longer the plan: nothing ran, the new SQL is shown", async () => {
  vi.mocked(ipc.tableActionApply).mockRejectedValueOnce({
    kind: "invalid",
    message: "the table changed since this commit was reviewed: review the changes again",
  });
  open("truncate");
  await sqlShown('TRUNCATE TABLE "public"."users"');
  expect(ipc.tableActionPreview).toHaveBeenCalledTimes(1);
  await userEvent.click(runButton("truncate"));
  expect(await screen.findByText(S.tableChanged)).toBeInTheDocument();
  await waitFor(() => expect(ipc.tableActionPreview).toHaveBeenCalledTimes(2));
});

test("a preview refused by the backend keeps Run off and says why", async () => {
  vi.mocked(ipc.tableActionPreview).mockRejectedValue({ kind: "invalid", message: "a view cannot be truncated" });
  open("truncate");
  expect(await screen.findByText(S.previewFailed("a view cannot be truncated"))).toBeInTheDocument();
  expect(runButton("truncate")).toHaveAttribute("aria-disabled", "true");
});

test("escape_closes_and_focus_stays_inside", async () => {
  const onClose = open("truncate");
  await sqlShown('TRUNCATE TABLE "public"."users"');
  expect(screen.getByRole("button", { name: S.cancel })).toHaveFocus();
  await userEvent.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(1);
});

test("drop focuses the name field, and the dialog traps the focus", async () => {
  await expectModalFocus(
    <TableActionDialog workspaceId="w1" object={users} kind="drop" dialect="postgres" onClose={vi.fn()} />,
  );
});
