import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR, TIP_OVERFLOW_ATTR } from "../../lib/tooltip";
import type { ProcessInfo, ProcessList } from "../../lib/types";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import { expectModalFocus } from "../../test/modalFocus";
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
  background: false,
  ...over,
});

const listOf = (processes: ProcessInfo[], truncated = false): ProcessList => ({ processes, truncated });

const sample = [
  proc(11, { seconds: 40, query: "UPDATE orders SET paid = true", user: "billing" }),
  proc(12, { seconds: 900, idle: true, state: "idle", query: "COMMIT" }),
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
