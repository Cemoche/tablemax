import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR, TIP_OVERFLOW_ATTR } from "../../lib/tooltip";
import type { KillAction, KillOutcome, KillStatement, KillTarget, ProcessInfo, ProcessList } from "../../lib/types";
import { useConnections } from "../../stores/connections";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import { expectModalFocus } from "../../test/modalFocus";
import { zLayer } from "../../test/zLayer";
import { MAX_SHOWN_PROCESSES, ProcessListDialog } from "./ProcessListDialog";
import { forgetProcessListChoices } from "./useProcessList";

vi.mock("../../lib/ipc");

const S = strings.processes;

const workspace = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "Shop (staging)",
  color: "swatch-1",
  envTag: "staging",
  dialect: "postgres",
  status: "connected",
  database: null,
  schemas: [],
  currentSchema: null,
  tabs: [],
  activeTabId: null,
  mru: [],
  ...over,
});

const proc = (id: number, over: Partial<ProcessInfo> = {}): ProcessInfo => ({
  id,
  started: 1_765_200_000_000_000 + id,
  user: "app",
  host: "10.0.0.5:51000",
  database: "shop",
  application: "psql",
  state: "active",
  wait: null,
  seconds: id,
  transactionSeconds: null,
  query: `SELECT ${id}`,
  idle: false,
  running: true,
  background: false,
  ...over,
});

const listOf = (processes: ProcessInfo[], truncated = false): ProcessList => ({ processes, truncated });

const sample = [
  proc(11, { seconds: 40, query: "UPDATE orders SET paid = true", user: "billing" }),
  proc(12, { seconds: 900, idle: true, running: false, state: "idle", query: "COMMIT" }),
  proc(13, { seconds: null, background: true, user: null, host: null, database: null, state: null, query: null }),
  proc(14, { seconds: 5, database: "audit", user: "reporting", wait: "Lock: transactionid" }),
  proc(15, { seconds: 12 }),
];

function deferred<T>() {
  let resolve!: (v: T) => void;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

const grid = () => screen.getByRole("grid", { name: S.gridLabel });
/** The data rows (without the header row). */
const rows = () => within(grid()).getAllByRole("row").slice(1);
const cellsOf = (row: HTMLElement) => within(row).getAllByRole("gridcell").map((c) => c.textContent);
/** The ids shown, top to bottom. */
const shownIds = () => rows().map((r) => Number(within(r).getAllByRole("gridcell")[0].textContent));
const header = (label: string) => within(grid()).getByRole("columnheader", { name: label });
const selectedIds = () =>
  rows()
    .filter((r) => r.getAttribute("aria-selected") === "true")
    .map((r) => Number(within(r).getAllByRole("gridcell")[0].textContent));

async function open(ws: Workspace = workspace(), onClose = vi.fn()) {
  const view = render(<ProcessListDialog workspace={ws} onClose={onClose} />);
  await screen.findByText(/ of \d+ process/);
  return { ...view, onClose };
}

beforeEach(() => {
  vi.resetAllMocks();
  forgetProcessListChoices();
  useWorkspaces.setState({ workspaces: [workspace()], activeWorkspaceId: "w1" });
  useConnections.setState({ items: [] });
  vi.mocked(ipc.sqlSessionOpen).mockResolvedValue("s1");
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
  vi.mocked(ipc.sqlCancel).mockResolvedValue(undefined);
  vi.mocked(ipc.processesList).mockResolvedValue(listOf(sample));
});

afterEach(() => {
  vi.useRealTimers();
});

test("shows_rows_and_count", async () => {
  await open();
  const dialog = screen.getByRole("dialog", { name: S.title });
  expect(dialog).toHaveAttribute("aria-modal", "true");
  expect(dialog).toHaveAccessibleDescription("Shop (staging)");
  // Idle and background sessions are hidden by default, the longest-running first.
  expect(shownIds()).toEqual([11, 15, 14]);
  expect(cellsOf(rows()[0])).toEqual([
    "11",
    "billing",
    "10.0.0.5:51000",
    "shop",
    "psql",
    "active",
    "",
    "40 s",
    "",
    "UPDATE orders SET paid = true",
  ]);
  expect(screen.getByRole("status")).toHaveTextContent(S.count(3, 5));
  expect(screen.getByRole("checkbox", { name: S.hideIdle })).toBeChecked();
  expect(screen.getByRole("checkbox", { name: S.hideBackground })).toBeChecked();
  expect(screen.getByRole("combobox", { name: S.autoRefresh })).toHaveValue("0");
  // The filter field has the focus: typing filters at once.
  expect(screen.getByRole("textbox", { name: S.filter })).toHaveFocus();
  // Read on a session of the dialog's own, on the workspace it was given.
  expect(ipc.sqlSessionOpen).toHaveBeenCalledWith("w1");
  expect(ipc.processesList).toHaveBeenCalledWith("s1");
});

test("the columns follow the dialect: Application and Transaction on PostgreSQL only", async () => {
  const c = S.columns;
  const first = await open();
  expect(within(grid()).getAllByRole("columnheader").map((h) => h.textContent)).toEqual([
    c.id,
    c.user,
    c.host,
    c.database,
    c.application,
    c.state,
    c.wait,
    `${c.seconds}${S.sortDesc}`,
    c.transactionSeconds,
    c.query,
  ]);
  first.unmount();
  await open(workspace({ dialect: "mySql" }));
  const names = within(grid()).getAllByRole("columnheader").map((h) => h.textContent);
  expect(names).not.toContain(c.application);
  expect(names).not.toContain(c.transactionSeconds);
  expect(names).toHaveLength(8);
});

test("search_and_toggles_filter_rows", async () => {
  await open();
  const search = screen.getByRole("textbox", { name: S.filter });
  await userEvent.type(search, "ORDERS");
  expect(shownIds()).toEqual([11]);
  expect(screen.getByRole("status")).toHaveTextContent(S.count(1, 5));
  await userEvent.clear(search);

  await userEvent.click(screen.getByRole("checkbox", { name: S.hideIdle }));
  expect(shownIds()).toEqual([12, 11, 15, 14]);
  await userEvent.click(screen.getByRole("checkbox", { name: S.hideBackground }));
  // The background process has no time: last.
  expect(shownIds()).toEqual([12, 11, 15, 14, 13]);
  expect(screen.getByRole("status")).toHaveTextContent(S.count(5, 5));

  const database = screen.getByRole("combobox", { name: S.database });
  expect(within(database).getAllByRole("option").map((o) => o.textContent)).toEqual([S.allDatabases, "audit", "shop"]);
  await userEvent.selectOptions(database, "audit");
  expect(shownIds()).toEqual([14]);
  await userEvent.selectOptions(database, S.allDatabases);

  await userEvent.type(search, "no such thing");
  expect(rows()).toHaveLength(0);
  expect(screen.getByText(S.empty)).toBeInTheDocument();
  expect(screen.getByRole("status")).toHaveTextContent(S.count(0, 5));
});

test("header_click_sorts", async () => {
  await open();
  const c = S.columns;
  expect(header(c.seconds)).toHaveAttribute("aria-sort", "descending");
  expect(header(c.user)).toHaveAttribute("aria-sort", "none");

  await userEvent.click(within(header(c.user)).getByRole("button"));
  expect(header(c.user)).toHaveAttribute("aria-sort", "ascending");
  expect(header(c.seconds)).toHaveAttribute("aria-sort", "none");
  expect(shownIds()).toEqual([15, 11, 14]); // app, billing, reporting

  // The same header again turns the order; the keyboard does it too (a real button).
  const sortUser = within(header(c.user)).getByRole("button");
  sortUser.focus();
  await userEvent.keyboard("{Enter}");
  expect(header(c.user)).toHaveAttribute("aria-sort", "descending");
  expect(shownIds()).toEqual([14, 11, 15]);

  // A duration starts with the longest first.
  await userEvent.click(within(header(c.seconds)).getByRole("button"));
  expect(header(c.seconds)).toHaveAttribute("aria-sort", "descending");
  expect(shownIds()).toEqual([11, 15, 14]);
});

test("refresh_reloads", async () => {
  await open();
  expect(ipc.processesList).toHaveBeenCalledTimes(1);
  const next = deferred<ProcessList>();
  vi.mocked(ipc.processesList).mockReturnValue(next.promise);
  const refresh = screen.getByRole("button", { name: S.refresh });
  await userEvent.click(refresh);
  expect(ipc.processesList).toHaveBeenCalledTimes(2);
  // A refresh the user asked for is announced, and the list read before stays meanwhile.
  expect(screen.getByRole("status")).toHaveTextContent(S.loading);
  expect(refresh).toHaveAttribute("aria-busy", "true");
  expect(shownIds()).toEqual([11, 15, 14]);
  // A second press while it runs starts no second read.
  await userEvent.click(refresh);
  expect(ipc.processesList).toHaveBeenCalledTimes(2);

  await act(async () => next.resolve(listOf([proc(21, { seconds: 3 }), proc(22, { seconds: 8 })])));
  expect(shownIds()).toEqual([22, 21]);
  expect(screen.getByRole("status")).toHaveTextContent(S.count(2, 2));
  expect(refresh).toHaveAttribute("aria-busy", "false");
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
});

test("error_is_announced", async () => {
  vi.mocked(ipc.processesList).mockRejectedValue({ kind: "query", message: "permission denied for pg_stat_activity" });
  render(<ProcessListDialog workspace={workspace()} onClose={vi.fn()} />);
  const alert = await screen.findByRole("alert");
  expect(alert).toHaveTextContent(S.loadFailed("permission denied for pg_stat_activity"));
  expect(rows()).toHaveLength(0);

  // A refresh that works clears it.
  vi.mocked(ipc.processesList).mockResolvedValue(listOf(sample));
  await userEvent.click(screen.getByRole("button", { name: S.refresh }));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(shownIds()).toEqual([11, 15, 14]);
});

test("escape_closes", async () => {
  const { onClose, unmount } = await open();
  await userEvent.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(1);
  // Wherever the focus is, also on the page behind.
  act(() => (document.activeElement as HTMLElement).blur());
  await userEvent.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(2);
  await userEvent.click(screen.getByRole("button", { name: S.close }));
  expect(onClose).toHaveBeenCalledTimes(3);

  // A dialog opened over it takes Escape first.
  const over = document.createElement("div");
  over.setAttribute("aria-modal", "true");
  document.body.appendChild(over);
  await userEvent.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(3);
  over.remove();

  // Closing closes the dialog's session.
  unmount();
  await act(async () => {});
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
});

test("rights_note_is_shown", async () => {
  await open();
  expect(screen.getByText(S.rightsNote)).toBeInTheDocument();
  expect(S.rightsNote).toMatch(/PROCESS/);
  expect(S.rightsNote).toMatch(/pg_read_all_stats/);
  // Not cut, not capped: neither note.
  expect(screen.queryByText(S.truncated(5))).toBeNull();
});

test("a list cut by the server says so, and at most 500 rows are drawn", async () => {
  const many = Array.from({ length: MAX_SHOWN_PROCESSES + 20 }, (_, i) => proc(i + 1));
  vi.mocked(ipc.processesList).mockResolvedValue(listOf(many, true));
  const { container } = render(<ProcessListDialog workspace={workspace()} onClose={vi.fn()} />);
  await act(async () => {});
  // Read from the markup: 5 000 cells are slow to query by role or by text.
  const g = container.ownerDocument.querySelector('[role="grid"]')!;
  const drawn = g.querySelectorAll("tbody tr");
  expect(drawn).toHaveLength(MAX_SHOWN_PROCESSES);
  // Sorted before the cut: the longest-running are the ones drawn.
  expect(drawn[0].firstElementChild?.textContent).toBe(String(MAX_SHOWN_PROCESSES + 20));
  expect(g).toHaveAttribute("aria-rowcount", String(many.length + 1));
  const dialog = container.ownerDocument.querySelector('[role="dialog"]')!;
  expect(dialog.querySelector('[role="status"]')?.textContent).toBe(S.count(many.length, many.length));
  const notes = [...dialog.querySelectorAll("p")].map((p) => p.textContent);
  expect(notes).toContain(S.capped(MAX_SHOWN_PROCESSES, many.length));
  expect(notes).toContain(S.truncated(many.length));
});

test("server text is drawn as text only, on one line and cut, with the whole statement in its pane", async () => {
  const markup = '<img src=x onerror="window.__pwned = 1"><script>window.__pwned = 1</script>';
  const long = `SELECT '${"x".repeat(5000)}'\nFROM t`;
  vi.mocked(ipc.processesList).mockResolvedValue(
    listOf([
      proc(1, { seconds: 9, query: markup, application: "<b>bold</b>", user: "a\nb" }),
      proc(2, { seconds: 5, query: long }),
    ]),
  );
  await open();
  const dialog = screen.getByRole("dialog");
  expect(dialog.querySelector("img, script, b")).toBeNull();
  expect((window as unknown as { __pwned?: number }).__pwned).toBeUndefined();
  const first = within(rows()[0]).getAllByRole("gridcell");
  expect(first[9]).toHaveTextContent(markup, { normalizeWhitespace: false });
  expect(first[4].textContent).toBe("<b>bold</b>");
  expect(first[1].textContent).toBe("a b");
  // A short cell's tooltip shows only when the column cuts it.
  expect(first[9]).toHaveAttribute(TIP_ATTR, markup);
  expect(first[9]).toHaveAttribute(TIP_OVERFLOW_ATTR);

  // A long statement: 200 characters in the cell, 600 in its tooltip, never the 5000.
  const cut = within(rows()[1]).getAllByRole("gridcell")[9];
  expect(cut.textContent).toHaveLength(200 + S.ellipsis.length);
  expect(cut.textContent?.endsWith(S.ellipsis)).toBe(true);
  expect(cut.getAttribute(TIP_ATTR)).toHaveLength(600 + S.ellipsis.length);
  expect(cut).not.toHaveAttribute(TIP_OVERFLOW_ATTR);

  // The whole text, line breaks kept, is read in the pane of the active row.
  expect(screen.getByText(S.statementHint)).toBeInTheDocument();
  await userEvent.click(rows()[1]);
  const pane = screen.getByRole("region", { name: S.statement });
  expect(within(pane).getByText(S.statementOf(2))).toBeInTheDocument();
  expect(pane.querySelector("pre")?.textContent).toBe(long);
  await userEvent.click(rows()[0]);
  expect(pane.querySelector("pre")?.textContent).toBe(markup);
  expect(pane.querySelector("img, script")).toBeNull();
});

test("the grid is used from the keyboard: arrows, Shift, Ctrl, Space and Ctrl+A", async () => {
  await open();
  const g = grid();
  act(() => g.focus());
  expect(selectedIds()).toEqual([]);
  expect(g).not.toHaveAttribute("aria-activedescendant");

  await userEvent.keyboard("{ArrowDown}");
  expect(selectedIds()).toEqual([11]);
  expect(g.getAttribute("aria-activedescendant")).toBe(rows()[0].id);
  await userEvent.keyboard("{ArrowDown}");
  expect(selectedIds()).toEqual([15]);
  await userEvent.keyboard("{Shift>}{ArrowDown}{/Shift}");
  expect(selectedIds()).toEqual([15, 14]);
  await userEvent.keyboard("{Shift>}{ArrowUp}{ArrowUp}{/Shift}");
  expect(selectedIds()).toEqual([11, 15]);
  // Ctrl moves the active row without selecting; Space toggles it.
  await userEvent.keyboard("{End}");
  expect(selectedIds()).toEqual([14]);
  await userEvent.keyboard("{Control>}{Home}{/Control}");
  expect(selectedIds()).toEqual([14]);
  expect(g.getAttribute("aria-activedescendant")).toBe(rows()[0].id);
  await userEvent.keyboard(" ");
  expect(selectedIds()).toEqual([11, 14]);
  await userEvent.keyboard(" ");
  expect(selectedIds()).toEqual([14]);
  await userEvent.keyboard("{Control>}a{/Control}");
  expect(selectedIds()).toEqual([11, 15, 14]);
  expect(g).toHaveAttribute("aria-multiselectable", "true");
  // The focus never left the grid.
  expect(g).toHaveFocus();
});

test("a press selects a row, Ctrl+press toggles, Shift+press extends", async () => {
  await open();
  const user = userEvent.setup();
  await user.click(rows()[0]);
  expect(selectedIds()).toEqual([11]);
  await user.keyboard("{Control>}");
  await user.click(rows()[2]);
  await user.keyboard("{/Control}");
  expect(selectedIds()).toEqual([11, 14]);
  await user.click(rows()[0]);
  await user.keyboard("{Shift>}");
  await user.click(rows()[2]);
  await user.keyboard("{/Shift}");
  expect(selectedIds()).toEqual([11, 15, 14]);
});

test("a filter that hides a selected process unselects it", async () => {
  await open();
  const g = grid();
  act(() => g.focus());
  await userEvent.keyboard("{ArrowDown}{Shift>}{ArrowDown}{/Shift}");
  expect(selectedIds()).toEqual([11, 15]);
  const search = screen.getByRole("textbox", { name: S.filter });
  await userEvent.type(search, "orders");
  expect(selectedIds()).toEqual([11]);
  await userEvent.clear(search);
  // Hidden, then shown again: not selected behind the user's back.
  expect(selectedIds()).toEqual([11]);
});

test("an automatic refresh keeps the focus, the selection, the scroll position and stays silent", async () => {
  vi.useFakeTimers();
  render(<ProcessListDialog workspace={workspace()} onClose={vi.fn()} />);
  await act(async () => {});
  fireEvent.change(screen.getByRole("combobox", { name: S.autoRefresh }), { target: { value: "2" } });

  const g = grid();
  act(() => g.focus());
  fireEvent.keyDown(g, { key: "ArrowDown" });
  fireEvent.keyDown(g, { key: "ArrowDown", shiftKey: true });
  expect(selectedIds()).toEqual([11, 15]);
  g.scrollTop = 140;
  const row15 = rows()[1];
  const announced: string[] = [];
  const status = screen.getByRole("status");
  const observer = new MutationObserver(() => announced.push(status.textContent ?? ""));
  observer.observe(status, { childList: true, characterData: true, subtree: true });

  // The next read: 11 ended, 15 and 14 moved, 16 is new and now the longest.
  vi.mocked(ipc.processesList).mockResolvedValue(
    listOf([proc(14, { seconds: 60 }), proc(15, { seconds: 14 }), proc(16, { seconds: 300 }), proc(17, { seconds: 1 })]),
  );
  await act(async () => void (await vi.advanceTimersByTimeAsync(2000)));
  expect(ipc.processesList).toHaveBeenCalledTimes(2);
  expect(shownIds()).toEqual([16, 14, 15, 17]);

  // The same grid and the same row elements: nothing was rebuilt.
  expect(grid()).toBe(g);
  expect(g).toHaveFocus();
  expect(g.scrollTop).toBe(140);
  expect(rows()[2]).toBe(row15);
  // The selection follows the ids; the process that ended is not selected any more.
  expect(selectedIds()).toEqual([15]);
  expect(g.getAttribute("aria-activedescendant")).toBe(row15.id);
  // Read silently: only the new count was announced, never "Reading…".
  observer.disconnect();
  expect(announced).not.toContain(S.loading);
  expect(status).toHaveTextContent(S.count(4, 4));

  // Still one read at a time, every two seconds.
  await act(async () => void (await vi.advanceTimersByTimeAsync(2000)));
  expect(ipc.processesList).toHaveBeenCalledTimes(3);
  expect(g).toHaveFocus();
  expect(selectedIds()).toEqual([15]);
});

test("a workspace that disconnects stops the list and says why; the choices are kept for the app session", async () => {
  vi.useFakeTimers();
  const first = render(<ProcessListDialog workspace={workspace()} onClose={vi.fn()} />);
  await act(async () => {});
  fireEvent.change(screen.getByRole("combobox", { name: S.autoRefresh }), { target: { value: "2" } });
  fireEvent.click(screen.getByRole("checkbox", { name: S.hideIdle }));
  fireEvent.click(within(header(S.columns.user)).getByRole("button"));

  act(() => useWorkspaces.setState({ workspaces: [workspace({ status: "disconnected" })] }));
  await act(async () => {});
  expect(screen.getByRole("alert")).toHaveTextContent(S.loadFailed(S.disconnected));
  expect(ipc.sqlSessionClose).toHaveBeenCalledWith("s1");
  await act(async () => void (await vi.advanceTimersByTimeAsync(30_000)));
  expect(ipc.processesList).toHaveBeenCalledTimes(1);
  first.unmount();

  // Opened again on the same workspace: the same toggles, sort and interval.
  act(() => useWorkspaces.setState({ workspaces: [workspace()] }));
  render(<ProcessListDialog workspace={workspace()} onClose={vi.fn()} />);
  await act(async () => {});
  expect(screen.getByRole("checkbox", { name: S.hideIdle })).not.toBeChecked();
  expect(screen.getByRole("checkbox", { name: S.hideBackground })).toBeChecked();
  expect(screen.getByRole("combobox", { name: S.autoRefresh })).toHaveValue("2");
  expect(header(S.columns.user)).toHaveAttribute("aria-sort", "ascending");
});

test("the dialog lists the workspace it was given, whichever workspace or pane is active", async () => {
  useWorkspaces.setState({
    workspaces: [workspace(), workspace({ id: "w2", name: "Other" })],
    activeWorkspaceId: "w2",
  });
  await open();
  expect(ipc.sqlSessionOpen).toHaveBeenCalledTimes(1);
  expect(ipc.sqlSessionOpen).toHaveBeenCalledWith("w1");
});

test("modal focus: Tab stays inside and closing gives the focus back to the opener", async () => {
  await expectModalFocus(<ProcessListDialog workspace={workspace()} onClose={vi.fn()} />);
});

// ---- Stopping processes ----

const K = S.kill;
/** What the backend answers: marked, so a statement written by the interface would not match. */
const sql = (action: KillAction, id: number) =>
  `/* backend */ SELECT ${action === "query" ? "pg_cancel_backend" : "pg_terminate_backend"}(${id})`;
const stmt = (action: KillAction, id: number): KillStatement => ({ id, sql: sql(action, id), background: false });
const done = (action: KillAction, id: number, error: string | null = null): KillOutcome => ({
  id,
  sql: sql(action, id),
  kind: error === null ? "killed" : "failed",
  error,
});
/** The targets the backend is sent for `ids`: each with the start the list showed. */
const tg = (...ids: number[]): KillTarget[] => ids.map((id) => ({ id, started: 1_765_200_000_000_000 + id }));
/** The arguments of a confirmed kill of `ids`: their targets and the statements confirmed. */
const killCall = (action: KillAction, ...ids: number[]) =>
  ["s1", tg(...ids), action, true, ids.map((id) => sql(action, id))] as const;

/** A backend that previews and kills whatever it is asked. */
function killingBackend() {
  vi.mocked(ipc.processesKillSql).mockImplementation(async (_s, targets, action) =>
    targets.map((t) => stmt(action, t.id)),
  );
  vi.mocked(ipc.processesKill).mockImplementation(async (_s, targets, action) => targets.map((t) => done(action, t.id)));
}

const listDialog = () => screen.getByRole("dialog", { name: S.title });
const killButton = (action: KillAction) => within(listDialog()).getByRole("button", { name: K[action] });
const confirmation = (action: KillAction, n: number) => screen.getByRole("dialog", { name: K.title[action](n) });
const noConfirmation = () => expect(screen.getAllByRole("dialog")).toHaveLength(1);
const results = () => screen.getByRole("region", { name: K.results });
const linesOf = (el: HTMLElement) => within(el).queryAllByRole("listitem").map((li) => li.textContent);
const untickHideIdle = () => fireEvent.click(screen.getByRole("checkbox", { name: S.hideIdle }));
/** Selects the rows of `ids` with presses (the first alone, the others with Ctrl). */
function select(...ids: number[]) {
  ids.forEach((id, i) => fireEvent.click(rows()[shownIds().indexOf(id)], { ctrlKey: i > 0 }));
  expect(selectedIds().sort()).toEqual([...ids].sort());
}
/** The lists read and the kills sent, in the order they reached the backend. */
const serverCalls = () =>
  [
    ...vi.mocked(ipc.processesList).mock.invocationCallOrder.map((n) => [n, "list"] as const),
    ...vi.mocked(ipc.processesKill).mock.invocationCallOrder.map((n) => [n, "kill"] as const),
  ]
    .sort((a, b) => a[0] - b[0])
    .map(([, name]) => name);
/** The layer of an overlay: the number of its named `z-…` class, read from the scale. */
const layerOf = (el: HTMLElement) => zLayer(el);

test("kill_buttons_off_without_selection", async () => {
  killingBackend();
  await open();
  for (const action of ["query", "connection"] as const) {
    const button = killButton(action);
    expect(button).toHaveAttribute("aria-disabled", "true");
    expect(button).toHaveAttribute(TIP_ATTR, K.needSelection);
    await userEvent.click(button);
  }
  expect(ipc.processesKillSql).not.toHaveBeenCalled();
  noConfirmation();

  // With a selection each says what it does: two actions, never one "Kill".
  select(11);
  expect(killButton("query")).not.toHaveAttribute("aria-disabled");
  expect(killButton("query")).toHaveAttribute(TIP_ATTR, K.queryHint);
  expect(killButton("connection")).toHaveAttribute(TIP_ATTR, K.connectionHint);
  expect(K.queryHint).not.toBe(K.connectionHint);
});

test("confirm_shows_backend_statements", async () => {
  killingBackend();
  await open();
  select(11, 15);
  await userEvent.click(killButton("query"));
  // Asked from the backend for the ids selected, on the list's session: display only.
  expect(ipc.processesKillSql).toHaveBeenCalledTimes(1);
  expect(ipc.processesKillSql).toHaveBeenCalledWith("s1", tg(11, 15), "query");
  const box = confirmation("query", 2);
  expect(linesOf(box)).toEqual([
    expect.stringContaining(sql("query", 11)),
    expect.stringContaining(sql("query", 15)),
  ]);
  expect(box).toHaveTextContent(K.target(11, "billing", "10.0.0.5:51000", "shop"));
  expect(box).toHaveTextContent(K.on("Shop (staging)"));
  expect(box).toHaveAccessibleDescription(K.consequence.query(2));
  // Nothing is sent before the confirmation is answered.
  expect(ipc.processesKill).not.toHaveBeenCalled();
});

test("confirm_kills_with_confirmed_and_refreshes", async () => {
  killingBackend();
  await open();
  select(11, 15);
  await userEvent.click(killButton("connection"));
  expect(ipc.processesKillSql).toHaveBeenCalledWith("s1", tg(11, 15), "connection");
  // Read for the check: both are still there. Read after the kill: both are gone.
  vi.mocked(ipc.processesList)
    .mockResolvedValueOnce(listOf(sample))
    .mockResolvedValue(listOf([proc(14, { seconds: 5 }), proc(16, { seconds: 2 })]));
  await userEvent.click(within(confirmation("connection", 2)).getByRole("button", { name: K.confirm.connection(2) }));

  expect(ipc.processesKill).toHaveBeenCalledTimes(1);
  expect(ipc.processesKill).toHaveBeenCalledWith(...killCall("connection", 11, 15));
  // Checked right before, on the list's session, and refreshed once after.
  expect(serverCalls()).toEqual(["list", "list", "kill", "list"]);
  noConfirmation();
  // One outcome per process, announced politely with the count; no alert when all went well.
  const status = within(results()).getByRole("status");
  expect(status).toHaveTextContent(K.summary(2, 0));
  expect(linesOf(status)).toEqual([K.killedLine.connection(11), K.killedLine.connection(15)]);
  expect(within(results()).queryByRole("alert")).toBeNull();
  // The processes that ended are not selected any more.
  expect(shownIds()).toEqual([14, 16]);
  expect(selectedIds()).toEqual([]);
  expect(killButton("connection")).toHaveAttribute(TIP_ATTR, K.needSelection);
});

test("cancel_kills_nothing", async () => {
  killingBackend();
  const { onClose } = await open();
  select(11);
  for (const cancel of [
    () => userEvent.click(within(confirmation("connection", 1)).getByRole("button", { name: K.cancel })),
    () => userEvent.keyboard("{Escape}"),
    () => userEvent.keyboard("{Enter}"), // Cancel is the default button
  ]) {
    await userEvent.click(killButton("connection"));
    expect(confirmation("connection", 1)).toBeInTheDocument();
    await cancel();
    noConfirmation();
  }
  expect(ipc.processesKill).not.toHaveBeenCalled();
  expect(ipc.processesList).toHaveBeenCalledTimes(1);
  expect(screen.queryByRole("region", { name: K.results })).toBeNull();
  // The Process List stays open, with its selection.
  expect(onClose).not.toHaveBeenCalled();
  expect(selectedIds()).toEqual([11]);
});

test("per_process_errors_are_listed", async () => {
  killingBackend();
  vi.mocked(ipc.processesKill).mockResolvedValue([
    done("connection", 11),
    done("connection", 15, "no such process (it may have ended)"),
    done("connection", 14, "must be a member of the role whose process is being terminated"),
  ]);
  await open();
  select(11, 15, 14);
  await userEvent.click(killButton("connection"));
  await userEvent.click(within(confirmation("connection", 3)).getByRole("button", { name: K.confirm.connection(3) }));

  // Never one global success: the failures are an alert, each with its process and reason.
  const alert = within(results()).getByRole("alert");
  expect(alert).toHaveTextContent(K.summary(1, 2));
  expect(linesOf(alert)).toEqual([
    "15: no such process (it may have ended)",
    "14: must be a member of the role whose process is being terminated",
  ]);
  const status = within(results()).getByRole("status");
  expect(linesOf(status)).toEqual([K.killedLine.connection(11)]);
  expect(status).not.toHaveTextContent(K.summary(3, 0));

  // They stay through the reads that follow, until dismissed.
  await userEvent.click(screen.getByRole("button", { name: S.refresh }));
  expect(ipc.processesList).toHaveBeenCalledTimes(4);
  expect(within(results()).getByRole("alert")).toHaveTextContent(K.summary(1, 2));
  await userEvent.click(within(results()).getByRole("button", { name: K.dismiss }));
  expect(screen.queryByRole("region", { name: K.results })).toBeNull();
  expect(listDialog()).toContainElement(document.activeElement as HTMLElement);
});

test("selection_follows_ids_across_refresh", async () => {
  killingBackend();
  await open();
  select(15);
  // The rows move and 15 is now first: the selection is still process 15, not "row 2".
  vi.mocked(ipc.processesList).mockResolvedValue(
    listOf([proc(15, { seconds: 500 }), proc(11, { seconds: 40 }), proc(20, { seconds: 90 })]),
  );
  await userEvent.click(screen.getByRole("button", { name: S.refresh }));
  expect(shownIds()).toEqual([15, 20, 11]);
  expect(selectedIds()).toEqual([15]);
  await userEvent.click(killButton("query"));
  expect(ipc.processesKillSql).toHaveBeenCalledWith("s1", tg(15), "query");
  expect(linesOf(confirmation("query", 1))).toEqual([expect.stringContaining(sql("query", 15))]);
});

test("the targets are frozen while the confirmation is open: the list changing underneath changes nothing", async () => {
  vi.useFakeTimers();
  killingBackend();
  render(<ProcessListDialog workspace={workspace()} onClose={vi.fn()} />);
  await act(async () => {});
  fireEvent.change(screen.getByRole("combobox", { name: S.autoRefresh }), { target: { value: "2" } });
  select(11, 15);
  fireEvent.click(killButton("connection"));
  await act(async () => {});
  const box = confirmation("connection", 2);
  const shown = linesOf(box);

  // The automatic refresh goes on underneath: 11 is not in this read, 14 moved up, 16 is new.
  vi.mocked(ipc.processesList).mockResolvedValue(
    listOf([proc(15, { seconds: 14 }), proc(14, { seconds: 60 }), proc(16, { seconds: 300 })]),
  );
  await act(async () => void (await vi.advanceTimersByTimeAsync(2000)));
  expect(ipc.processesList).toHaveBeenCalledTimes(2);
  expect(shownIds()).toEqual([16, 14, 15]);
  // The list's own selection is pruned as before…
  expect(selectedIds()).toEqual([15]);
  // …but the confirmation still asks about what it asked: same dialog, same statements.
  expect(confirmation("connection", 2)).toBe(box);
  expect(linesOf(box)).toEqual(shown);
  expect(ipc.processesKillSql).toHaveBeenCalledTimes(1);

  // The read made for the check decides, not the selection: both are the sessions confirmed.
  vi.mocked(ipc.processesList).mockResolvedValue(listOf(sample));
  fireEvent.click(within(box).getByRole("button", { name: K.confirm.connection(2) }));
  await act(async () => {});
  expect(ipc.processesKill).toHaveBeenCalledTimes(1);
  expect(ipc.processesKill).toHaveBeenCalledWith(...killCall("connection", 11, 15));
  expect(linesOf(within(results()).getByRole("status"))).toEqual([
    K.killedLine.connection(11),
    K.killedLine.connection(15),
  ]);
});

test("a process that ended while the confirmation was open is not sent, and says so", async () => {
  killingBackend();
  await open();
  select(11, 15);
  await userEvent.click(killButton("connection"));
  vi.mocked(ipc.processesList).mockResolvedValue(listOf([proc(15, { seconds: 14 }), proc(14, { seconds: 60 })]));
  await userEvent.click(within(confirmation("connection", 2)).getByRole("button", { name: K.confirm.connection(2) }));
  expect(ipc.processesKill).toHaveBeenCalledTimes(1);
  expect(ipc.processesKill).toHaveBeenCalledWith(...killCall("connection", 15));
  const alert = within(results()).getByRole("alert");
  expect(alert).toHaveTextContent(K.summary(1, 1));
  expect(linesOf(alert)).toEqual([K.failedLine(11, K.gone)]);
  expect(linesOf(within(results()).getByRole("status"))).toEqual([K.killedLine.connection(15)]);
});

test("the targets are read again before the kill: a list minutes old is never trusted", async () => {
  vi.useFakeTimers();
  killingBackend();
  // Sessions over a local socket: no client address to tell them apart.
  const local = [
    proc(11, { seconds: 40, host: null, application: "TableMax" }),
    proc(15, { seconds: 12, host: null, application: "TableMax" }),
  ];
  vi.mocked(ipc.processesList).mockResolvedValue(listOf(local));
  render(<ProcessListDialog workspace={workspace()} onClose={vi.fn()} />);
  await act(async () => {});
  select(11, 15);
  fireEvent.click(killButton("connection"));
  await act(async () => {});
  const box = confirmation("connection", 2);

  // Auto refresh is off (the default): ten minutes pass and nothing is read. Meanwhile 15
  // ended and its id went to a new session of the same account, on the same socket, for
  // another database and application.
  await act(async () => void (await vi.advanceTimersByTimeAsync(600_000)));
  expect(ipc.processesList).toHaveBeenCalledTimes(1);
  vi.mocked(ipc.processesList).mockResolvedValue(
    listOf([local[0], proc(15, { seconds: 3, host: null, database: "payroll", application: "payroll-batch" })]),
  );
  fireEvent.click(within(box).getByRole("button", { name: K.confirm.connection(2) }));
  await act(async () => {});

  // A read between the confirmation and the kill, then only the session confirmed is sent.
  expect(serverCalls()).toEqual(["list", "list", "kill", "list"]);
  expect(ipc.processesKill).toHaveBeenCalledWith(...killCall("connection", 11));
  const alert = within(results()).getByRole("alert");
  expect(alert).toHaveTextContent(K.summary(1, 1));
  expect(linesOf(alert)).toEqual([K.failedLine(15, K.otherSession)]);
  // Never reported as killed.
  expect(linesOf(within(results()).getByRole("status"))).toEqual([K.killedLine.connection(11)]);
  expect(results()).not.toHaveTextContent(K.killedLine.connection(15));
});

test("when every target changed hands nothing is sent at all", async () => {
  killingBackend();
  await open();
  select(15);
  await userEvent.click(killButton("query"));
  vi.mocked(ipc.processesList).mockResolvedValue(listOf([proc(15, { seconds: 1, host: "10.0.0.77:40222" })]));
  await userEvent.click(within(confirmation("query", 1)).getByRole("button", { name: K.confirm.query(1) }));
  expect(ipc.processesKill).not.toHaveBeenCalled();
  expect(serverCalls()).toEqual(["list", "list"]);
  expect(linesOf(within(results()).getByRole("alert"))).toEqual([K.failedLine(15, K.otherSession)]);
});

test("Kill Query on a session that went idle, or runs another statement, sends nothing and claims nothing", async () => {
  killingBackend();
  await open();
  select(11, 15);
  await userEvent.click(killButton("query"));
  // Both statements ended meanwhile: 11 is idle, 15 runs something else.
  vi.mocked(ipc.processesList).mockResolvedValue(
    listOf([
      proc(11, { seconds: 2, user: "billing", query: "UPDATE orders SET paid = true", state: "idle", idle: true, running: false }),
      proc(15, { seconds: 1, query: "SELECT now()" }),
    ]),
  );
  await userEvent.click(within(confirmation("query", 2)).getByRole("button", { name: K.confirm.query(2) }));
  expect(ipc.processesKill).not.toHaveBeenCalled();
  const alert = within(results()).getByRole("alert");
  expect(alert).toHaveTextContent(K.summary(0, 2));
  expect(linesOf(alert)).toEqual([K.failedLine(11, K.idleNow), K.failedLine(15, K.otherQuery)]);
  expect(results()).not.toHaveTextContent(K.killedLine.query(11));

  // Kill Connection does not look at what a session runs: the same two sessions are sent.
  untickHideIdle();
  select(11, 15);
  await userEvent.click(killButton("connection"));
  await userEvent.click(within(confirmation("connection", 2)).getByRole("button", { name: K.confirm.connection(2) }));
  expect(ipc.processesKill).toHaveBeenCalledTimes(1);
  expect(ipc.processesKill).toHaveBeenCalledWith(...killCall("connection", 11, 15));
});

test("after the list reconnected, the ids frozen on the old session are not sent to the new one", async () => {
  killingBackend();
  await open();
  select(11, 15);
  await userEvent.click(killButton("connection"));
  const box = confirmation("connection", 2);

  // The list's session is lost and reopened under the confirmation (the server may have
  // restarted: its process ids mean nothing any more), with the very same rows.
  vi.mocked(ipc.sqlSessionOpen).mockResolvedValue("s2");
  vi.mocked(ipc.processesList).mockRejectedValueOnce({ kind: "connectionLost", message: "server closed the connection" });
  fireEvent.click(screen.getByRole("button", { name: S.refresh }));
  await act(async () => {});
  expect(ipc.processesList).toHaveBeenLastCalledWith("s2");
  expect(shownIds()).toEqual([11, 15, 14]);

  await userEvent.click(within(box).getByRole("button", { name: K.confirm.connection(2) }));
  expect(ipc.processesKill).not.toHaveBeenCalled();
  const alert = within(results()).getByRole("alert");
  expect(alert).toHaveTextContent(K.summary(0, 2));
  expect(linesOf(alert)).toEqual([K.failedLine(11, K.reconnected), K.failedLine(15, K.reconnected)]);
});

test("a check that cannot read the list sends nothing and says that nothing was sent", async () => {
  killingBackend();
  await open();
  select(11);
  await userEvent.click(killButton("connection"));
  vi.mocked(ipc.processesList).mockRejectedValueOnce({ kind: "query", message: "permission denied for pg_stat_activity" });
  await userEvent.click(within(confirmation("connection", 1)).getByRole("button", { name: K.confirm.connection(1) }));
  expect(ipc.processesKill).not.toHaveBeenCalled();
  expect(within(results()).getByRole("alert")).toHaveTextContent(
    K.notSent(K.checkFailed("permission denied for pg_stat_activity")),
  );
});

test("on a prod connection under safe mode the kill goes through the confirmation, with the environment", async () => {
  killingBackend();
  const prod = workspace({ name: "Shop (live)", envTag: "prod" });
  useWorkspaces.setState({ workspaces: [prod] });
  await open(prod);
  select(11);
  await userEvent.click(killButton("query"));
  // One press never kills: the statement, the connection, its tag and the mode are shown first.
  expect(ipc.processesKill).not.toHaveBeenCalled();
  const box = confirmation("query", 1);
  expect(box).toHaveTextContent(K.on("Shop (live)"));
  expect(within(box).getByText(strings.statusPill.tags.prod)).toBeInTheDocument();
  expect(within(box).getByText(strings.safety.bannerMode(strings.safety.bannerModeConfirmWrites))).toBeInTheDocument();
  expect(within(box).getByText(sql("query", 11))).toBeInTheDocument();
  expect(within(box).getByRole("button", { name: K.cancel })).toHaveFocus();

  await userEvent.click(within(box).getByRole("button", { name: K.confirm.query(1) }));
  // Confirmed by the user: the backend's guard lets it through.
  expect(ipc.processesKill).toHaveBeenCalledWith(...killCall("query", 11));
});

test("the mode shown is the one enforced now: a saved connection made stricter since the workspace opened", async () => {
  killingBackend();
  useConnections.setState({
    items: [{ id: "c1", name: "Shop", envTag: "prod", safeMode: "confirmAll" } as never],
  });
  await open();
  select(11);
  await userEvent.click(killButton("connection"));
  const box = confirmation("connection", 1);
  expect(within(box).getByText(strings.statusPill.tags.prod)).toBeInTheDocument();
  expect(within(box).getByText(strings.safety.bannerMode(strings.safety.bannerModeConfirmAll))).toBeInTheDocument();
});

test("the confirmation sits above the Process List, keeps the focus, and Escape closes only it", async () => {
  killingBackend();
  const { onClose } = await open();
  select(11);
  const opener = killButton("connection");
  act(() => opener.focus());
  await userEvent.keyboard("{Enter}");
  const box = confirmation("connection", 1);
  const list = listDialog();

  // Stacking: the list's overlay is a stacking context (fixed, with a layer) and the
  // confirmation's overlay is inside it, so nothing else of the app can come between the two.
  // Inside it, the confirmation is positioned with a layer and comes after the list's panel,
  // where nothing has a layer as high: it is painted over the whole list.
  const overlay = box.parentElement as HTMLElement;
  const listOverlay = list.parentElement as HTMLElement;
  for (const el of [overlay, listOverlay]) {
    expect(el.className).toMatch(/(?:^|\s)fixed inset-0(?:\s|$)/);
    expect(layerOf(el)).toBeGreaterThan(0);
  }
  expect(overlay.parentElement).toBe(listOverlay);
  expect(list.compareDocumentPosition(overlay) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  const layered = [...list.querySelectorAll<HTMLElement>("*")].filter((el) =>
    /(?:^|\s)z-/.test(el.getAttribute("class") ?? ""),
  );
  for (const el of layered) expect(layerOf(el)).toBeLessThan(layerOf(overlay));
  // Not inside the list's dialog (two modals, not one), and the last modal of the document:
  // the one Escape and Tab belong to.
  expect(list).not.toContainElement(box);
  const modals = [...document.querySelectorAll('[aria-modal="true"]')];
  expect(modals[modals.length - 1]).toBe(box);

  // Focus: on Cancel, and Tab never reaches the Process List behind.
  expect(within(box).getByRole("button", { name: K.cancel })).toHaveFocus();
  for (let i = 0; i < 6; i++) {
    await userEvent.tab({ shift: i % 2 === 1 });
    expect(box).toContainElement(document.activeElement as HTMLElement);
  }
  act(() => (document.activeElement as HTMLElement).blur());
  await userEvent.tab();
  expect(box).toContainElement(document.activeElement as HTMLElement);

  // Escape closes the confirmation only, and the focus is back on the button that opened it.
  await userEvent.keyboard("{Escape}");
  noConfirmation();
  expect(onClose).not.toHaveBeenCalled();
  expect(opener).toHaveFocus();
  expect(ipc.processesKill).not.toHaveBeenCalled();
  // The next Escape is the Process List's.
  await userEvent.keyboard("{Escape}");
  expect(onClose).toHaveBeenCalledTimes(1);
});

test("a kill in flight cannot be sent twice: the buttons are off, with the reason, until it ends", async () => {
  killingBackend();
  const sending = deferred<KillOutcome[]>();
  vi.mocked(ipc.processesKill).mockReturnValue(sending.promise);
  await open();
  select(11);
  const opener = killButton("query");
  await userEvent.click(opener);
  await userEvent.dblClick(within(confirmation("query", 1)).getByRole("button", { name: K.confirm.query(1) }));
  await act(async () => {});
  expect(ipc.processesKill).toHaveBeenCalledTimes(1);
  noConfirmation();
  expect(opener).toHaveFocus();

  // In flight: said in the live region, and both actions are off with the reason.
  expect(within(results()).getByRole("status")).toHaveTextContent(K.sending(1));
  for (const action of ["query", "connection"] as const) {
    expect(killButton(action)).toHaveAttribute("aria-disabled", "true");
    expect(killButton(action)).toHaveAttribute(TIP_ATTR, K.busy);
    await userEvent.click(killButton(action));
  }
  await userEvent.keyboard("{Enter}{Enter}");
  expect(ipc.processesKillSql).toHaveBeenCalledTimes(1);
  expect(ipc.processesKill).toHaveBeenCalledTimes(1);
  noConfirmation();

  await act(async () => sending.resolve([done("query", 11)]));
  expect(within(results()).getByRole("status")).toHaveTextContent(K.summary(1, 0));
  // Kill Query leaves the session: it is still listed and selected, and can be asked again.
  expect(selectedIds()).toEqual([11]);
  expect(killButton("query")).not.toHaveAttribute("aria-disabled");
  expect(serverCalls()).toEqual(["list", "list", "kill", "list"]);
});

test("a kill request that fails claims no success, says so in an alert, and the list is read again", async () => {
  killingBackend();
  vi.mocked(ipc.processesKill).mockRejectedValue({ kind: "connectionLost", message: "server closed the connection" });
  await open();
  select(11, 15);
  await userEvent.click(killButton("connection"));
  await userEvent.click(within(confirmation("connection", 2)).getByRole("button", { name: K.confirm.connection(2) }));
  const alert = within(results()).getByRole("alert");
  expect(alert).toHaveTextContent(K.requestFailed("server closed the connection"));
  expect(results()).not.toHaveTextContent(K.killedLine.connection(11));
  expect(results()).not.toHaveTextContent(K.summary(2, 0));
  expect(serverCalls()).toEqual(["list", "list", "kill", "list"]);
});

test("a preview that fails or does not match the selection opens no confirmation", async () => {
  killingBackend();
  await open();
  select(11, 15);
  vi.mocked(ipc.processesKillSql).mockRejectedValueOnce({ kind: "invalid", message: "process id out of range" });
  await userEvent.click(killButton("query"));
  noConfirmation();
  expect(within(results()).getByRole("alert")).toHaveTextContent(K.previewFailed("process id out of range"));

  // One statement for two processes: what would run cannot be shown, so nothing is asked.
  vi.mocked(ipc.processesKillSql).mockResolvedValueOnce([stmt("query", 11)]);
  await userEvent.click(killButton("query"));
  noConfirmation();
  expect(within(results()).getByRole("alert")).toHaveTextContent(K.previewFailed(K.previewMismatch));
  // Two statements, but for the wrong processes: the same.
  vi.mocked(ipc.processesKillSql).mockResolvedValueOnce([stmt("query", 15), stmt("query", 11)]);
  await userEvent.click(killButton("query"));
  noConfirmation();
  expect(within(results()).getByRole("alert")).toHaveTextContent(K.previewFailed(K.previewMismatch));
  expect(ipc.processesKill).not.toHaveBeenCalled();

  // The next one works, and the reason the earlier ones did not is gone.
  await userEvent.click(killButton("query"));
  expect(confirmation("query", 2)).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: K.results })).toBeNull();
});

test("without a session the kill buttons are off and say why", async () => {
  killingBackend();
  await open();
  select(11);
  act(() => useWorkspaces.setState({ workspaces: [workspace({ status: "disconnected" })] }));
  await act(async () => {});
  for (const action of ["query", "connection"] as const) {
    expect(killButton(action)).toHaveAttribute("aria-disabled", "true");
    expect(killButton(action)).toHaveAttribute(TIP_ATTR, K.noSession);
    await userEvent.click(killButton(action));
  }
  expect(ipc.processesKillSql).not.toHaveBeenCalled();
});

test("modal focus with a confirmation open: closing both gives the focus back to the page's opener", async () => {
  killingBackend();
  function Page({ shown }: { shown: boolean }) {
    return (
      <>
        <button type="button" className="outline-none focus-visible:focus-ring">
          page opener
        </button>
        {shown && <ProcessListDialog workspace={workspace()} onClose={vi.fn()} />}
      </>
    );
  }
  const view = render(<Page shown={false} />);
  const pageOpener = screen.getByRole("button", { name: "page opener" });
  act(() => pageOpener.focus());
  view.rerender(<Page shown />);
  await screen.findByText(/ of \d+ process/);
  select(11);
  await userEvent.click(killButton("query"));
  expect(confirmation("query", 1)).toBeInTheDocument();
  // The workspace closes the Process List under the confirmation (a disconnect, a tab change).
  view.rerender(<Page shown={false} />);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(pageOpener).toHaveFocus();
  expect(ipc.processesKill).not.toHaveBeenCalled();
});
