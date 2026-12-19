// The live board (metrics boards étape 1, Task 10): the board tab with its runner mounted.
// The backend is mocked under its wire names (`boardSessionOpen`, `boardQuery`); time is fake.
import { EditorView } from "@codemirror/view";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import limits from "../../lib/board-limits.json";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR } from "../../lib/tooltip";
import type { AppError, Board, Capabilities, StatementOutcome, Widget } from "../../lib/types";
import { useBoardDocs } from "../../stores/boardDocs";
import { useBoardRuns } from "../../stores/boardRuns";
import { type Workspace, paneActiveTabId, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { fakeBoardStore, testBoard, testWidget } from "../../test/boards";
import { ROW_PX } from "./BoardGrid";
import { BoardTab } from "./BoardTab";
import { MAX_WIDGETS } from "./limits";
import { RESUME_STAGGER_MS } from "./scheduler";

vi.mock("../../lib/ipc");

// CodeMirror (the widget editor's query field) measures text ranges, which jsdom does not lay out.
if (!Range.prototype.getClientRects) {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
}

const S = strings.boards;
const F = S.frame;
const SEC = 1000;
const HOUR = 3600 * SEC;
const BOARDS: Capabilities = { ...sqlCapabilities("postgres"), boards: true };

const workspace = (over: Partial<Workspace> = {}): Workspace => ({
  id: "w1",
  connectionId: "c1",
  name: "PG",
  color: "swatch-1",
  envTag: "local",
  dialect: "postgres",
  kind: "postgres",
  capabilities: BOARDS,
  status: "connected",
  database: "app",
  schemas: ["public"],
  currentSchema: "public",
  tabs: [
    { id: "q1", kind: "query", title: "Query 1", sql: "", sqlSessionId: null },
    { id: "bt", kind: "board", title: S.tabTitle, boardId: "b1" },
  ],
  activeTabId: "bt",
  mru: ["bt", "q1"],
  ...over,
});

/**
 * As the workspace view does: the board tab is mounted only while it is the active tab of a
 * pane of a connected workspace (it stays mounted when it changes pane).
 */
function Shell() {
  const w = useWorkspaces((s) => s.workspaces[0]);
  if (!w) return <p>closed</p>;
  if (w.status !== "connected") return <p>not connected</p>;
  const active = w.split ? [paneActiveTabId(w, 0), paneActiveTabId(w, 1)] : [paneActiveTabId(w, 0)];
  const tab = w.tabs.find((t) => t.kind === "board" && active.includes(t.id));
  return tab?.kind === "board" ? <BoardTab key={tab.id} workspace={w} tab={tab} /> : <p>another tab</p>;
}

const rows = (...values: number[]): StatementOutcome => ({
  result: { columns: [{ name: "n", typeName: "int" }], rows: values.map((v) => [{ t: "int", v }]), truncated: false },
  rowsAffected: null,
  elapsedMs: 2,
});
const widget = (id: string, sql: string, refreshSecs: number | null, at: [number, number] = [0, 0]): Widget =>
  testWidget(id, { sql, refreshSecs, layout: { x: at[0], y: at[1], w: 3, h: 2 } });

const advance = (ms: number) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
/** Lets every promise chain settle (a list read, a board read, a session, a query…). */
const settle = async () => {
  for (let i = 0; i < 8; i++) await advance(0);
};
const patch = (over: Partial<Workspace>) =>
  act(() => useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, ...over })) })));
function setVisibility(state: "visible" | "hidden") {
  Object.defineProperty(document, "visibilityState", { configurable: true, get: () => state });
  act(() => {
    document.dispatchEvent(new Event("visibilitychange"));
  });
}

const sent = () => vi.mocked(ipc.boardQuery).mock.calls.map((c) => c[1]);
const count = (sql: string) => sent().filter((x) => x === sql).length;
const frame = (id: string) => screen.getByRole("region", { name: `Widget ${id}` });
const button = (name: string) => screen.getByRole("button", { name });
const runState = () => useBoardRuns.getState().tabs.bt;
/** A frame's failure: plain labelled text, not a live region. */
const failure = (id: string) => frame(id).querySelector<HTMLElement>("[data-widget-error]");
/** What the board says once, politely, about its failing widgets. */
const problems = () => document.querySelector("[data-board-problems]") as HTMLElement;
/** The names of the backend commands called so far. */
const called = () =>
  Object.entries(ipc)
    .filter(([, f]) => vi.isMockFunction(f) && f.mock.calls.length > 0)
    .map(([name]) => name)
    .sort();

/** What each query answers: a number that goes up at each run, unless the test says otherwise. */
let answers: Record<string, (run: number) => StatementOutcome | Promise<StatementOutcome>>;
let stored: Map<string, Board>;

async function show(board: Board, over: Partial<Workspace> = {}) {
  stored = fakeBoardStore([board]);
  useWorkspaces.setState({ workspaces: [workspace(over)], activeWorkspaceId: "w1" });
  const view = render(<Shell />);
  await settle();
  return view;
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.resetAllMocks();
  useBoardRuns.setState({ tabs: {} });
  useBoardDocs.setState({ tabs: {} });
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, closeRequest: null });
  answers = {};
  const runsOf: Record<string, number> = {};
  let sessions = 0;
  vi.mocked(ipc.boardSessionOpen).mockImplementation(async () => `s${++sessions}`);
  vi.mocked(ipc.boardQuery).mockImplementation(async (_session, sql) => {
    const n = (runsOf[sql] = (runsOf[sql] ?? 0) + 1);
    return answers[sql] ? answers[sql](n) : rows(n);
  });
  vi.mocked(ipc.sqlCancel).mockResolvedValue(undefined);
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
});

afterEach(() => {
  setVisibility("visible");
  useBoardRuns.setState({ tabs: {} });
  vi.useRealTimers();
});

const TWO = () =>
  testBoard("b1", "Sales", { widgets: [widget("a", "select a", 1, [0, 0]), widget("b", "select b", null, [3, 0])] });

test("widgets_render_with_their_data", async () => {
  answers["select a"] = () => rows(42);
  answers["select b"] = () => rows(7);
  await show(TWO());
  expect(screen.getByRole("heading", { level: 2, name: "Sales" })).toBeInTheDocument();
  expect(within(frame("a")).getByText("42")).toBeInTheDocument();
  expect(within(frame("b")).getByText("7")).toBeInTheDocument();
  expect(within(frame("a")).getByText(F.updatedNow)).toBeInTheDocument();
  // One session for the tab, on its workspace; nothing confirmed, nothing asked.
  expect(vi.mocked(ipc.boardSessionOpen).mock.calls).toEqual([["w1"]]);
  expect(vi.mocked(ipc.boardQuery).mock.calls).toEqual([
    ["s1", "select a", false],
    ["s1", "select b", false],
  ]);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(screen.queryByRole("alert")).toBeNull();
});

test("an empty board says so, opens no session, and Refresh All is off with the reason", async () => {
  await show(testBoard("b1", "Sales"));
  expect(screen.getByText(S.noWidgets)).toBeInTheDocument();
  expect(button(S.refreshAll)).toHaveAttribute("aria-disabled", "true");
  expect(button(S.refreshAll)).toHaveAttribute(TIP_ATTR, S.off.noWidgets);
  await advance(HOUR);
  expect(ipc.boardSessionOpen).not.toHaveBeenCalled();
  expect(ipc.boardQuery).not.toHaveBeenCalled();
});

test("refresh_all_runs_every_widget_once", async () => {
  const board = testBoard("b1", "Sales", {
    widgets: [widget("a", "select a", null, [0, 0]), widget("b", "select b", null, [3, 0]), widget("c", "select c", null, [6, 0])],
  });
  await show(board);
  expect(sent()).toEqual(["select a", "select b", "select c"]);
  // Off widgets: nothing more by themselves.
  await advance(HOUR);
  expect(sent()).toHaveLength(3);

  // Pressed three times in a row: each widget once.
  fireEvent.click(button(S.refreshAll));
  fireEvent.click(button(S.refreshAll));
  fireEvent.click(button(S.refreshAll));
  await settle();
  expect(sent().slice(3)).toEqual(["select a", "select b", "select c"]);
  expect(within(frame("c")).getByText("2")).toBeInTheDocument();

  // One widget, from its menu.
  fireEvent.click(within(frame("b")).getByRole("button", { name: F.actions }));
  fireEvent.click(screen.getByRole("menuitem", { name: F.refresh }));
  await settle();
  expect(sent().slice(6)).toEqual(["select b"]);
});

test("pause_stops_auto_refresh", async () => {
  await show(TWO());
  await advance(3 * SEC);
  expect(count("select a")).toBe(4);
  expect(screen.queryByText(S.paused)).toBeNull();

  fireEvent.click(button(S.pause));
  expect(screen.getByText(S.paused)).toBeInTheDocument();
  await advance(HOUR);
  expect(count("select a")).toBe(4);
  // The value stays, with its age: paused is not emptied.
  expect(within(frame("a")).getByText("4")).toBeInTheDocument();
  expect(within(frame("a")).getByText(F.updatedHours(1))).toBeInTheDocument();
  // A refresh asked now would wait and look dead: off, with the reason.
  expect(button(S.refreshAll)).toHaveAttribute("aria-disabled", "true");
  expect(button(S.refreshAll)).toHaveAttribute(TIP_ATTR, S.off.paused);
  fireEvent.click(button(S.refreshAll));
  await settle();
  expect(sent()).toHaveLength(5);

  fireEvent.click(button(S.resume));
  await settle();
  expect(screen.queryByText(S.paused)).toBeNull();
  // The late widget once, then its rate again.
  expect(count("select a")).toBe(5);
  await advance(2 * SEC);
  expect(count("select a")).toBe(7);
  expect(count("select b")).toBe(1);
});

test("lock_hides_handles_and_is_saved", async () => {
  await show(TWO());
  const move = strings.boardLayout.move("Widget a");
  const resize = strings.boardLayout.resize("Widget a");
  expect(button(move)).toBeInTheDocument();
  expect(button(resize)).toBeInTheDocument();

  fireEvent.click(button(S.lock));
  // At once, and saved with the board.
  expect(screen.queryByRole("button", { name: move })).toBeNull();
  expect(screen.queryByRole("button", { name: resize })).toBeNull();
  expect(button(S.unlock)).toBeInTheDocument();
  await settle();
  expect(vi.mocked(ipc.boardSave).mock.calls.map((c) => c[0].locked)).toEqual([true]);
  expect(stored.get("b1")?.locked).toBe(true);
  // The lock is the layout's: the widgets keep refreshing.
  const before = count("select a");
  await advance(2 * SEC);
  expect(count("select a")).toBe(before + 2);

  fireEvent.click(button(S.unlock));
  await settle();
  expect(stored.get("b1")?.locked).toBe(false);
  expect(button(move)).toBeInTheDocument();
  // Saved on the version just stored: never answered "changed".
  expect(screen.queryByText(S.changedElsewhere)).toBeNull();
});

test("layout_change_is_saved", async () => {
  await show(TWO());
  const queries = sent().length;
  // One step to the right from the keyboard: a takes b's first column, b goes under it.
  const move = button(strings.boardLayout.move("Widget a"));
  move.focus();
  fireEvent.keyDown(move, { key: "ArrowRight" });
  await settle();
  const saved = stored.get("b1") as Board;
  expect(saved.widgets.map((w) => [w.id, w.layout])).toEqual([
    ["a", { x: 1, y: 0, w: 3, h: 2 }],
    ["b", { x: 3, y: 2, w: 3, h: 2 }],
  ]);
  expect(ipc.boardSave).toHaveBeenCalledTimes(1);
  // Moving a widget restarts nothing: the same session, the values stay, no extra query.
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);
  expect(sent()).toHaveLength(queries);
  expect(within(frame("a")).getByText("1")).toBeInTheDocument();
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
});

test("confirm_all_board_starts_after_confirmation", async () => {
  await show(TWO(), { safeMode: "confirmAll", envTag: "prod" });
  // Shown, and nothing sent: not even a session.
  await advance(HOUR);
  expect(ipc.boardSessionOpen).not.toHaveBeenCalled();
  expect(ipc.boardQuery).not.toHaveBeenCalled();
  expect(screen.getByText(new RegExp(S.confirmAll.replace(".", "\\.")))).toBeInTheDocument();
  expect(within(frame("a")).getByText(F.needsConfirm)).toBeInTheDocument();
  expect(button(S.refreshAll)).toHaveAttribute(TIP_ATTR, S.off.confirm);

  // Start shows every query; Cancel leaves the board as it was.
  fireEvent.click(button(S.start));
  const ask = screen.getByRole("dialog");
  expect(within(ask).getByText("select a")).toBeInTheDocument();
  expect(within(ask).getByText("select b")).toBeInTheDocument();
  expect(ask.querySelectorAll("[data-flagged='true']")).toHaveLength(2);
  // Each query with the widget that runs it and how often (spec M5).
  expect(within(ask).getByText(S.confirmWidget("Widget a", S.rateSeconds(1)))).toBeInTheDocument();
  expect(within(ask).getByText(S.confirmWidget("Widget b", S.rateOff))).toBeInTheDocument();
  expect(within(ask).getByText(/PG · PROD/)).toBeInTheDocument();
  fireEvent.click(within(ask).getByRole("button", { name: strings.safety.confirmCancel }));
  await advance(HOUR);
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(ipc.boardQuery).not.toHaveBeenCalled();
  expect(button(S.start)).toBeInTheDocument();

  fireEvent.click(button(S.start));
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: strings.safety.confirmRun }));
  await settle();
  expect(vi.mocked(ipc.boardQuery).mock.calls).toEqual([
    ["s1", "select a", true],
    ["s1", "select b", true],
  ]);
  expect(screen.queryByRole("button", { name: S.start })).toBeNull();
  expect(within(frame("a")).getByText("1")).toBeInTheDocument();
  // Confirmed for as long as the tab is open: the next rounds do not ask again.
  await advance(2 * SEC);
  expect(vi.mocked(ipc.boardQuery).mock.calls.every((c) => c[2] === true)).toBe(true);
  expect(count("select a")).toBe(3);
  expect(screen.queryByRole("dialog")).toBeNull();
});

test("connection_lost_banner_retries", async () => {
  const lost: AppError = { kind: "connectionLost", message: "connection closed" };
  let down = true;
  answers["select a"] = (n) => (down ? Promise.reject(lost) : rows(n));
  answers["select b"] = (n) => (down ? Promise.reject(lost) : rows(n));
  await show(TWO());
  // Reopened once, then the board waits for the user.
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(2);
  const banner = screen.getByText(S.connectionLost);
  expect(banner).toHaveAttribute("role", "alert");
  expect(button(S.refreshAll)).toHaveAttribute(TIP_ATTR, S.off.connectionLost);
  expect(button(S.pause)).toHaveAttribute("aria-disabled", "true");
  const queries = sent().length;
  await advance(HOUR);
  expect(sent()).toHaveLength(queries);
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(2);

  down = false;
  fireEvent.click(button(S.retryConnection));
  await settle();
  expect(screen.queryByText(S.connectionLost)).toBeNull();
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(3);
  expect(failure("a")).toBeNull();
  expect(within(frame("b")).getByText(/^\d+$/)).toBeInTheDocument();
});

test("a refused query is shown as refused on its frame, with the backend's reason; the others keep running and it is not sent again until it is edited", async () => {
  const reason = "pg_terminate_backend is not allowed in a widget: it is not a pure read";
  const refusal: AppError = { kind: "invalid", message: reason };
  const kill = "select pg_terminate_backend(pid) from pg_stat_activity";
  answers[kill] = () => Promise.reject(refusal);
  const board = testBoard("b1", "Sales", {
    widgets: [widget("bad", kill, 1, [0, 0]), widget("good", "select good", 1, [3, 0]), widget("lock", "select get_lock('x', 1)", 5, [6, 0])],
  });
  answers["select get_lock('x', 1)"] = () => Promise.reject({ kind: "invalid", message: "GET_LOCK is not allowed in a widget" });
  await show(board);
  await advance(10 * SEC);

  const alert = failure("bad") as HTMLElement;
  expect(alert).toHaveTextContent(`${F.refused} ${reason}`);
  expect(alert).toHaveTextContent(F.refusedHint);
  expect(failure("lock")).toHaveTextContent("GET_LOCK is not allowed in a widget");
  // Said once for the board, in a polite region; no frame is an alert of its own.
  expect(problems()).toHaveAttribute("role", "status");
  expect(problems()).toHaveTextContent(S.problems(0, 2));
  expect(screen.queryByRole("alert")).toBeNull();
  // Sent once each, whatever their rate; the board is neither paused nor blocked.
  expect(count(kill)).toBe(1);
  expect(count("select get_lock('x', 1)")).toBe(1);
  expect(count("select good")).toBe(11);
  expect(within(frame("good")).getByText("11")).toBeInTheDocument();
  expect(failure("good")).toBeNull();
  expect(screen.queryByText(S.paused)).toBeNull();
  expect(screen.queryByText(S.connectionLost)).toBeNull();

  // No way to send the same text again: no Retry, no Refresh, and Refresh All leaves it out.
  expect(within(frame("bad")).queryByRole("button", { name: F.retryWidget("Widget bad") })).toBeNull();
  fireEvent.click(within(frame("bad")).getByRole("button", { name: F.actions }));
  const off = screen.getByRole("menuitem", { name: F.refresh });
  expect(off).toHaveAttribute("aria-disabled", "true");
  expect(off).toHaveAttribute(TIP_ATTR, S.off.refused);
  fireEvent.click(off);
  fireEvent.keyDown(off, { key: "Escape" });
  fireEvent.click(button(S.refreshAll));
  await advance(30 * SEC);
  expect(count(kill)).toBe(1);
  expect(count("select get_lock('x', 1)")).toBe(1);

  // Edited (as the widget editor will): the new text runs at once.
  act(() =>
    useBoardDocs.getState().update("bt", (b) => ({
      ...b,
      widgets: b.widgets.map((w) => (w.id === "bad" ? { ...w, sql: "select count(*) from pg_stat_activity" } : w)),
    })),
  );
  await settle();
  expect(count("select count(*) from pg_stat_activity")).toBe(1);
  expect(failure("bad")).toBeNull();
  expect(within(frame("bad")).getByText("1")).toBeInTheDocument();
  expect(problems()).toHaveTextContent(S.problems(0, 1));
  expect(count(kill)).toBe(1);
});

test("a failed query shows its error and is retried after its backoff; its last value stays, stale", async () => {
  let broken = false;
  answers["select a"] = (n) => (broken ? Promise.reject({ kind: "query", message: "deadlock detected" }) : rows(n));
  await show(TWO());
  await advance(2 * SEC);
  expect(within(frame("a")).getByText("3")).toBeInTheDocument();
  broken = true;
  await advance(SEC);
  expect(failure("a")).toHaveTextContent(`${F.failed} deadlock detected`);
  expect(frame("a")).toHaveAccessibleDescription(`${F.failed} deadlock detected`);
  expect(problems()).toHaveTextContent(S.problems(1, 0));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(within(frame("a")).getByText("3")).toBeInTheDocument();
  expect(within(frame("a")).getByText(new RegExp(`^${F.stale}`))).toBeInTheDocument();
  // Not every second any more: the backoff (5 s first).
  const tries = count("select a");
  await advance(4 * SEC);
  expect(count("select a")).toBe(tries);
  broken = false;
  fireEvent.click(within(frame("a")).getByRole("button", { name: F.retryWidget("Widget a") }));
  await settle();
  expect(failure("a")).toBeNull();
  expect(within(frame("a")).queryByText(new RegExp(`^${F.stale}`))).toBeNull();
  expect(problems()).toHaveTextContent("");
});

test("the widgets only ever use the board commands: an inventory of the backend calls over a whole board lifecycle", async () => {
  const other = {
    workspaceId: "w1",
    security: { tls: "unknown" as const, sshTunnel: false },
    connectionId: "c1",
    dialect: "postgres" as const,
    serverVersion: "16",
    target: "server-1",
    database: "other",
    capabilities: BOARDS,
  };
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue(other);
  vi.mocked(ipc.workspaceReconnect).mockResolvedValue(other);
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  vi.mocked(ipc.workspaceClose).mockResolvedValue(undefined);
  const refused = "select nextval('s')";
  answers[refused] = () => Promise.reject({ kind: "invalid", message: "nextval is not allowed in a widget" });
  const board = testBoard("b1", "Sales", {
    widgets: [widget("a", "select a", 1, [0, 0]), widget("b", "select b", null, [3, 0]), widget("n", refused, 2, [6, 0])],
  });
  await show(board);
  await advance(3 * SEC);
  fireEvent.click(button(S.refreshAll));
  await settle();
  fireEvent.click(button(S.pause));
  await advance(5 * SEC);
  fireEvent.click(button(S.resume));
  await settle();
  fireEvent.click(button(S.lock));
  await settle();
  fireEvent.click(button(S.unlock));
  await settle();
  fireEvent.keyDown(button(strings.boardLayout.resize("Widget a")), { key: "ArrowDown" });
  await settle();
  // Widgets added (after a preview), edited, duplicated and deleted (Task 12). Editing or
  // deleting a widget whose query is on the wire cancels that query; its late answer is
  // written nowhere.
  vi.mocked(ipc.catalogGet).mockResolvedValue({ schema: "public", tables: [] });
  const E = S.edit;
  const form = () => document.querySelector<HTMLFormElement>('form[role="dialog"]') as HTMLFormElement;
  const setSql = (text: string) =>
    act(() => {
      const v = EditorView.findFromDOM(form().querySelector(".cm-content") as HTMLElement) as EditorView;
      v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: text } });
    });
  const save = async () => {
    fireEvent.click(within(form()).getByRole("button", { name: strings.widgetEditor.save }));
    await settle();
  };
  const choose = (title: string, item: string) => {
    fireEvent.click(within(screen.getByRole("region", { name: title })).getByRole("button", { name: F.actions }));
    fireEvent.click(screen.getByRole("menuitem", { name: item }));
  };
  fireEvent.click(button(E.addWidget));
  setSql("select c");
  fireEvent.click(
    within(form())
      .getAllByRole("button")
      .find((b) => b.textContent === strings.widgetEditor.run) as HTMLElement,
  );
  await settle();
  await save();
  expect(frame("1")).toBeInTheDocument();
  let late!: (outcome: StatementOutcome) => void;
  answers["select b"] = () => new Promise((resolve) => (late = resolve));
  choose("Widget b", F.refresh);
  await settle();
  expect(runState().widgets.b.status).toBe("running");
  const cancelCount = () => vi.mocked(ipc.sqlCancel).mock.calls.length;
  let cancelsBefore = cancelCount();
  choose("Widget b", E.edit);
  setSql("select b2");
  await save();
  expect(cancelCount()).toBe(cancelsBefore + 1);
  await act(async () => late(rows(999)));
  await settle();
  delete answers["select b"];
  answers["select c"] = () => new Promise((resolve) => (late = resolve));
  choose("Widget 1", E.duplicate);
  await settle();
  cancelsBefore = cancelCount();
  choose("Widget 1 copy", E.delete);
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: E.deleteConfirm }));
  await settle();
  expect(cancelCount()).toBe(cancelsBefore + 1);
  await act(async () => late(rows(999)));
  await settle();
  delete answers["select c"];
  expect(screen.queryByText("999")).toBeNull();
  expect(Object.keys(runState().widgets).sort()).toEqual(["a", "b", "n", stored.get("b1")?.widgets[3].id].sort());
  expect(count("select b2")).toBe(1);
  // Another tab, and back; hidden, and shown.
  patch({ activeTabId: "q1" });
  await advance(10 * SEC);
  patch({ activeTabId: "bt" });
  await settle();
  setVisibility("hidden");
  await advance(10 * SEC);
  setVisibility("visible");
  await advance(2 * SEC);
  // Another database.
  await act(() => useWorkspaces.getState().switchDatabase("w1", "other"));
  await advance(2 * SEC);
  // A reconnect in place while a query is in flight: the backend ends it with its session.
  let ended!: (error: AppError) => void;
  answers["select a"] = () => new Promise((_, reject) => (ended = reject));
  await advance(SEC);
  expect(runState().widgets.a.status).toBe("running");
  let reconnected!: Promise<void>;
  act(() => {
    reconnected = useWorkspaces.getState().reconnectWorkspace("w1");
  });
  expect(screen.getByText("not connected")).toBeInTheDocument();
  await act(async () => ended({ kind: "connectionLost", message: "connection closed" }));
  await act(async () => {
    await reconnected;
  });
  delete answers["select a"];
  await advance(2 * SEC);
  expect(runState().sessionId).toBe("s3");
  // To the other pane and back to one pane: nothing restarts.
  act(() => useWorkspaces.getState().moveTabToOtherPane("w1", "bt"));
  await advance(SEC);
  act(() => useWorkspaces.getState().closeSplit("w1"));
  await advance(SEC);
  expect(runState().sessionId).toBe("s3");
  // The tab is closed while a query is in flight.
  answers["select a"] = () => new Promise(() => {});
  await advance(SEC);
  act(() => useWorkspaces.getState().closeTab("w1", "bt"));
  await settle();
  expect(useBoardRuns.getState().tabs.bt).toBeUndefined();
  expect(useBoardDocs.getState().tabs.bt).toBeUndefined();
  // Opened again (a new tab, its own session), then the workspace is closed, again while
  // a query is in flight.
  delete answers["select a"];
  act(() => useWorkspaces.getState().openBoardTab("w1"));
  await settle();
  await advance(SEC);
  answers["select a"] = () => new Promise(() => {});
  await advance(SEC);
  await act(() => useWorkspaces.getState().closeWorkspace("w1"));
  expect(screen.getByText("closed")).toBeInTheDocument();
  await advance(HOUR);

  const widgetCommands = ["boardQuery", "boardSessionOpen", "sqlCancel", "sqlSessionClose"];
  const documentCommands = ["boardGet", "boardSave", "boardsList"];
  // The workspace's own: the database switch, the reconnect, the close; and the widget
  // editor's completion, which reads the schema's catalog as the SQL tabs do (no query).
  const others = ["catalogGet", "schemasList", "workspaceClose", "workspaceReconnect", "workspaceSwitchDatabase"];
  expect(called()).toEqual([...widgetCommands, ...documentCommands, ...others].sort());
  // Named, because it is the promise: never the SQL tabs' run path, never a write path.
  expect(ipc.sqlExecute).not.toHaveBeenCalled();
  expect(ipc.sqlSessionOpen).not.toHaveBeenCalled();
  expect(ipc.changesApply).not.toHaveBeenCalled();
  // Every widget query went through `boardQuery`, on a board session: the first one, the
  // new database's, the reconnected workspace's, the second tab's.
  expect([...new Set(vi.mocked(ipc.boardQuery).mock.calls.map((c) => c[0]))]).toEqual(["s1", "s2", "s3", "s4"]);
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(4);
  // The refused text: once per tab and database, never again by itself.
  expect(count(refused)).toBe(3);
  // Sessions the backend still had were cancelled, then closed, in that order; the one a
  // reconnect closes itself was only cancelled.
  const cancels = vi.mocked(ipc.sqlCancel).mock;
  const closes = vi.mocked(ipc.sqlSessionClose).mock;
  expect(closes.calls).toEqual([["s1"], ["s3"], ["s4"]]);
  expect(cancels.calls).toContainEqual(["s2"]);
  for (const [n, [session]] of closes.calls.entries()) {
    const cancelled = cancels.calls.findIndex((c) => c[0] === session);
    expect(cancelled, `${session} cancelled`).toBeGreaterThanOrEqual(0);
    expect(cancels.invocationCallOrder[cancelled], `${session} cancelled first`).toBeLessThan(closes.invocationCallOrder[n]);
  }
  expect(useBoardRuns.getState().tabs).toEqual({});
  expect(useBoardDocs.getState().tabs).toEqual({});
  // Nothing is left armed: no board timer, no deadline, no clock.
  expect(vi.getTimerCount()).toBe(0);
}, 90_000);

test("coming back to the tab shows the board and its values at once, reads the board no second time, and keeps its session", async () => {
  await show(TWO());
  await advance(2 * SEC);
  expect(within(frame("a")).getByText("3")).toBeInTheDocument();
  const reads = () => [vi.mocked(ipc.boardsList).mock.calls.length, vi.mocked(ipc.boardGet).mock.calls.length];
  const before = reads();
  expect(before).toEqual([1, 1]);

  patch({ activeTabId: "q1" });
  expect(screen.getByText("another tab")).toBeInTheDocument();
  // Not the active tab of its pane: nothing is sent, however long.
  await advance(HOUR);
  expect(count("select a")).toBe(3);

  patch({ activeTabId: "bt" });
  // In the same render: the board, its widgets and their last values (stale ones, not a blank).
  expect(screen.getByRole("heading", { level: 2, name: "Sales" })).toBeInTheDocument();
  expect(screen.getByRole("option", { name: /^Sales/ })).toHaveAttribute("aria-selected", "true");
  expect(within(frame("a")).getByText("3")).toBeInTheDocument();
  expect(within(frame("b")).getByText("1")).toBeInTheDocument();
  expect(screen.queryByText(S.loading)).toBeNull();
  await settle();
  // The board is not read again; its list is, behind what is shown (boards may have
  // changed from another workspace of the connection).
  expect(reads()).toEqual([2, 1]);
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);
  // The late widget once (not 3,600 times), the Off one not again.
  expect(count("select a")).toBe(4);
  expect(count("select b")).toBe(1);
  expect(ipc.sqlCancel).not.toHaveBeenCalled();
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
});

test("on return the list is read again behind the board: a board added elsewhere appears, a list that cannot be read leaves the board shown", async () => {
  await show(TWO());
  patch({ activeTabId: "q1" });
  // Another workspace of the connection adds a board meanwhile.
  stored.set("b2", testBoard("b2", "Costs"));
  patch({ activeTabId: "bt" });
  // At once: the list as it was, and the board.
  expect(screen.getByRole("option", { name: /^Sales/ })).toBeInTheDocument();
  expect(screen.queryByRole("option", { name: /^Costs/ })).toBeNull();
  expect(within(frame("a")).getByText(/^\d+$/)).toBeInTheDocument();
  await settle();
  expect(screen.getByRole("option", { name: /^Costs/ })).toBeInTheDocument();
  expect(screen.getByRole("option", { name: /^Sales/ })).toHaveAttribute("aria-selected", "true");

  // The next time the store cannot be read: the list says so, the board stays and keeps running.
  patch({ activeTabId: "q1" });
  vi.mocked(ipc.boardsList).mockRejectedValueOnce({ kind: "io", message: "database is locked" });
  patch({ activeTabId: "bt" });
  await settle();
  expect(screen.getByText(S.listFailed("database is locked"))).toBeInTheDocument();
  expect(screen.getByRole("heading", { level: 2, name: "Sales" })).toBeInTheDocument();
  const before = count("select a");
  await advance(2 * SEC);
  expect(count("select a")).toBe(before + 2);
  expect(ipc.boardGet).toHaveBeenCalledTimes(1);
});

test("a board deleted elsewhere while the tab was in the background is noticed on return", async () => {
  await show(TWO());
  stored.set("b2", testBoard("b2", "Costs"));
  patch({ activeTabId: "q1" });
  stored.delete("b1");
  patch({ activeTabId: "bt" });
  await settle();
  // The list read behind no longer has it: the tab shows another board and says why.
  expect(screen.getByRole("heading", { level: 2, name: "Costs" })).toBeInTheDocument();
  expect(screen.getByText(S.missing)).toBeInTheDocument();
  expect(screen.queryByRole("region", { name: "Widget a" })).toBeNull();
  // The gone board's widgets are not run any more.
  const queries = sent().length;
  await advance(10 * SEC);
  expect(sent()).toHaveLength(queries);
});

test("a database switch asks for the confirmation again: a text confirmed on one database is not confirmed on another", async () => {
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue({
    workspaceId: "w1",
    security: { tls: "unknown" as const, sshTunnel: false },
    connectionId: "c1",
    dialect: "postgres",
    serverVersion: "16",
    target: "server-1",
    database: "other",
    capabilities: BOARDS,
  });
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  await show(TWO(), { safeMode: "confirmAll" });
  fireEvent.click(button(S.start));
  fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: strings.safety.confirmRun }));
  await advance(2 * SEC);
  expect(vi.mocked(ipc.boardQuery).mock.calls.every((c) => c[0] === "s1" && c[2] === true)).toBe(true);
  const queries = sent().length;

  await act(() => useWorkspaces.getState().switchDatabase("w1", "other"));
  await settle();
  // Nothing is sent to the new database on the strength of the old confirmation.
  expect(runState().confirmedSql).toEqual([]);
  expect(button(S.start)).toBeInTheDocument();
  expect(within(frame("a")).getByText(F.needsConfirm)).toBeInTheDocument();
  await advance(HOUR);
  expect(sent()).toHaveLength(queries);
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);

  fireEvent.click(button(S.start));
  const ask = screen.getByRole("dialog");
  expect(within(ask).getByText("select a")).toBeInTheDocument();
  expect(within(ask).getByText("select b")).toBeInTheDocument();
  fireEvent.click(within(ask).getByRole("button", { name: strings.safety.confirmRun }));
  await settle();
  expect(vi.mocked(ipc.boardQuery).mock.calls.slice(queries)).toEqual([
    ["s2", "select a", true],
    ["s2", "select b", true],
  ]);
});

test("a save in flight survives leaving the tab and coming back: no read, and the next change is not answered 'changed'", async () => {
  await show(TWO());
  const save = vi.mocked(ipc.boardSave).getMockImplementation() as typeof ipc.boardSave;
  let release!: () => void;
  const held = new Promise<void>((resolve) => (release = resolve));
  vi.mocked(ipc.boardSave).mockImplementationOnce(async (b) => {
    await held;
    return save(b);
  });
  fireEvent.click(button(S.lock));
  await settle();
  expect(stored.get("b1")?.locked).toBe(false);

  patch({ activeTabId: "q1" });
  patch({ activeTabId: "bt" });
  await settle();
  // The change is still shown, and the version from before the save was not read back.
  expect(button(S.unlock)).toBeInTheDocument();
  expect(ipc.boardGet).toHaveBeenCalledTimes(1);

  await act(async () => release());
  await settle();
  expect(stored.get("b1")?.locked).toBe(true);
  fireEvent.click(button(S.unlock));
  await settle();
  expect(stored.get("b1")?.locked).toBe(false);
  expect(screen.queryByText(S.changedElsewhere)).toBeNull();
  expect(button(S.lock)).toBeInTheDocument();
});

test("a database switch while the board tab is in the background closes its session at once: cancel, then close", async () => {
  vi.mocked(ipc.workspaceSwitchDatabase).mockResolvedValue({
    workspaceId: "w1",
    security: { tls: "unknown" as const, sshTunnel: false },
    connectionId: "c1",
    dialect: "postgres",
    serverVersion: "16",
    target: "server-1",
    database: "other",
    capabilities: BOARDS,
  });
  vi.mocked(ipc.schemasList).mockResolvedValue(["public"]);
  await show(TWO());
  expect(runState()).toMatchObject({ sessionId: "s1", sessionDatabase: "app" });
  patch({ activeTabId: "q1" });
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();

  await act(() => useWorkspaces.getState().switchDatabase("w1", "other"));
  await settle();
  // Now, not when the tab is shown again.
  expect(screen.getByText("another tab")).toBeInTheDocument();
  expect(vi.mocked(ipc.sqlCancel).mock.calls).toEqual([["s1"]]);
  expect(vi.mocked(ipc.sqlSessionClose).mock.calls).toEqual([["s1"]]);
  expect(vi.mocked(ipc.sqlCancel).mock.invocationCallOrder[0]).toBeLessThan(
    vi.mocked(ipc.sqlSessionClose).mock.invocationCallOrder[0],
  );
  expect(runState()).toMatchObject({ sessionId: null, sessionDatabase: null, started: true });
  // And no session is opened for a tab nobody looks at.
  await advance(HOUR);
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);

  // Shown again: a new session on the new database, every widget read again (the old
  // database's values are not shown as this one's).
  const queries = sent().length;
  patch({ activeTabId: "bt" });
  expect(within(frame("a")).queryByText(/^\d+$/)).toBeNull();
  await settle();
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(2);
  expect(vi.mocked(ipc.boardQuery).mock.calls.slice(queries).map((c) => c[0])).toEqual(["s2", "s2"]);
  expect(runState()).toMatchObject({ sessionId: "s2", sessionDatabase: "other" });
});

test("a workspace that reconnects stops the board: the query in flight is cancelled, the session forgotten, a new one opened once connected", async () => {
  await show(TWO());
  let closed!: (error: AppError) => void;
  answers["select a"] = () => new Promise((_, reject) => (closed = reject));
  await advance(SEC);
  expect(runState().widgets.a.status).toBe("running");
  // A reconnect in place: the backend closes every session of the workspace.
  patch({ status: "connecting" });
  await settle();
  expect(screen.getByText("not connected")).toBeInTheDocument();
  expect(vi.mocked(ipc.sqlCancel).mock.calls).toEqual([["s1"]]);
  expect(ipc.sqlSessionClose).not.toHaveBeenCalled();
  expect(runState()).toMatchObject({ sessionId: null });
  expect(runState().widgets.a.status).not.toBe("running");
  // The query ends with its session: its late answer is nobody's, and is not an error shown.
  await act(async () => closed({ kind: "connectionLost", message: "connection closed" }));
  expect(runState().widgets.a).toMatchObject({ error: null, failures: 0 });
  const queries = sent().length;
  await advance(HOUR);
  expect(sent()).toHaveLength(queries);
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);

  delete answers["select a"];
  patch({ status: "connected" });
  await settle();
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(2);
  expect(vi.mocked(ipc.boardQuery).mock.lastCall?.[0]).toBe("s2");
  expect(screen.queryByText(S.connectionLost)).toBeNull();
  // What was on screen before is still the last value known.
  expect(within(frame("a")).getByText(/^\d+$/)).toBeInTheDocument();
});

test("a hidden window sends nothing; shown again, the late widgets start one after the other, not in a burst", async () => {
  const board = testBoard("b1", "Sales", {
    widgets: ["a", "b", "c", "d"].map((id, i) => widget(id, `select ${id}`, 1, [i * 3, 0])),
  });
  await show(board);
  await advance(SEC);
  expect(sent()).toHaveLength(8);

  setVisibility("hidden");
  await advance(HOUR);
  expect(sent()).toHaveLength(8);

  setVisibility("visible");
  await settle();
  // One at once, the others RESUME_STAGGER_MS apart: each once, never a round per second missed.
  expect(sent()).toHaveLength(9);
  await advance(RESUME_STAGGER_MS);
  expect(sent()).toHaveLength(10);
  await advance(2 * RESUME_STAGGER_MS);
  expect(sent()).toHaveLength(12);
  expect(new Set(sent().slice(8))).toEqual(new Set(["select a", "select b", "select c", "select d"]));
});

test("a slow widget skips its ticks instead of queueing them, and a stored rate under the minimum runs at the minimum", async () => {
  const fastest = Math.min(...limits.refreshChoices) * SEC;
  let finish: Array<() => void> = [];
  answers["select slow"] = (n) => new Promise((resolve) => finish.push(() => resolve(rows(n))));
  const board = testBoard("b1", "Sales", {
    // Hand-edited rows: a rate no choice offers.
    widgets: [widget("slow", "select slow", 0.01, [0, 0]), widget("fast", "select fast", 0.0001, [3, 0])],
  });
  await show(board);
  // The slow query holds the board's one session: 10 s later it is still its first run, and
  // nothing waits in a queue behind it for the same widget.
  await advance(10 * SEC);
  expect(count("select slow")).toBe(1);
  expect(count("select fast")).toBe(0);
  finish.splice(0).forEach((f) => f());
  await settle();
  expect(count("select fast")).toBe(1);
  // Its next run is counted from its end: one, not the ten it "missed".
  await advance(fastest - 1);
  expect(count("select slow")).toBe(1);
  await advance(1);
  expect(count("select slow")).toBe(2);
  finish.splice(0).forEach((f) => f());
  await settle();
  // And never faster than the fastest rate offered.
  delete answers["select slow"];
  const before = count("select fast");
  await advance(10 * fastest);
  expect(count("select fast") - before).toBeLessThanOrEqual(10);
  expect(count("select fast") - before).toBeGreaterThanOrEqual(9);
  finish = [];
});

test("a board at the widget cap runs on one session, one query at a time, and draws only the frames near the viewport", async () => {
  let inFlight = 0;
  let most = 0;
  const widgets = Array.from({ length: MAX_WIDGETS }, (_, i) => widget(`n${i}`, `select ${i}`, null, [(i % 4) * 3, Math.floor(i / 4) * 2]));
  for (const w of widgets) {
    answers[w.sql] = async () => {
      inFlight += 1;
      most = Math.max(most, inFlight);
      await new Promise((resolve) => setTimeout(resolve, 20));
      inFlight -= 1;
      return rows(5);
    };
  }
  await show(testBoard("b1", "Sales", { widgets }));
  await advance(MAX_WIDGETS * 20 + SEC);
  expect(sent()).toHaveLength(MAX_WIDGETS);
  expect(new Set(sent()).size).toBe(MAX_WIDGETS);
  expect(most).toBe(1);
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);

  // Every widget is there by name; only those near the visible rows draw their result.
  const frames = screen.getAllByRole("region").filter((el) => el.hasAttribute("data-widget-frame"));
  expect(frames).toHaveLength(MAX_WIDGETS);
  const drawn = () => frames.filter((el) => within(el).queryByText("5") !== null).length;
  const first = drawn();
  expect(first).toBeGreaterThan(0);
  expect(first).toBeLessThan(MAX_WIDGETS);
  expect(within(frame("n0")).getByText("5")).toBeInTheDocument();
  expect(within(frame(`n${MAX_WIDGETS - 1}`)).queryByText("5")).toBeNull();
  // Not drawn is not "not run": its value is in the store, ready for the scroll.
  expect(useBoardRuns.getState().tabs.bt.widgets[`n${MAX_WIDGETS - 1}`].status).toBe("ok");

  // Scrolled to the end: the last rows are drawn, the first ones are not any more.
  const scroller = screen.getByRole("group", { name: S.widgetsLabel });
  const bottom = Math.ceil(MAX_WIDGETS / 4) * 2 * ROW_PX;
  fireEvent.scroll(scroller, { target: { scrollTop: bottom - 200 } });
  expect(within(frame(`n${MAX_WIDGETS - 1}`)).getByText("5")).toBeInTheDocument();
  expect(within(frame("n0")).queryByText("5")).toBeNull();
  expect(drawn()).toBeLessThan(MAX_WIDGETS);
});

test("refreshes are not announced: the frames' live regions say the same thing tick after tick", async () => {
  await show(TWO());
  const live = () =>
    [...document.querySelectorAll("[role='status'], [role='alert'], [aria-live]")].map((el) => el.textContent).join("|");
  const before = live();
  const values = new Set<string>();
  for (let i = 0; i < 5; i++) {
    await advance(SEC);
    values.add(within(frame("a")).getByText(/^\d+$/).textContent ?? "");
    expect(live()).toBe(before);
  }
  // The value did change five times on screen.
  expect(values.size).toBe(5);
  // Each frame is a region named by its title.
  expect(frame("a")).toHaveAccessibleName("Widget a");
  expect(frame("b")).toHaveAccessibleName("Widget b");
});

test("the frames are text on --content, and no state is said by a colour alone", async () => {
  answers["select b"] = () => Promise.reject({ kind: "query", message: "boom" });
  await show(TWO());
  // The background the chart colours and every text of a frame are checked against.
  expect(frame("a")).toHaveClass("bg-content");
  expect(frame("a").closest(".bg-content:not([data-widget-frame])")).not.toBeNull();
  // A failure: words (the label, the message, Retry), not only the danger colour.
  expect(failure("b")).toHaveTextContent(F.failed);
  expect(within(frame("b")).getByRole("button", { name: F.retryWidget("Widget b") })).toHaveTextContent(F.retry);
  // --warning marks (an icon, an edge), never colours a text here.
  for (const el of document.querySelectorAll("[class*='text-warning']")) expect(el.tagName.toLowerCase()).toBe("svg");
  fireEvent.click(button(S.pause));
  expect(screen.getByText(S.paused)).toBeInTheDocument();
});
