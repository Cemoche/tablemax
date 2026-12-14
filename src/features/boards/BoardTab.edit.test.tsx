// Adding, editing, duplicating and deleting widgets on the live board (metrics boards étape 1,
// Task 12). The backend is mocked under its wire names; time is fake.
import { EditorView } from "@codemirror/view";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR } from "../../lib/tooltip";
import type { Board, Capabilities, StatementOutcome, Widget } from "../../lib/types";
import { useBoardDocs } from "../../stores/boardDocs";
import { useBoardRuns } from "../../stores/boardRuns";
import { useCatalog } from "../../stores/catalog";
import { type Workspace, paneActiveTabId, sqlCapabilities, useWorkspaces } from "../../stores/workspaces";
import { fakeBoardStore, testBoard, testWidget } from "../../test/boards";
import { BoardTab } from "./BoardTab";
import { MAX_WIDGETS } from "./limits";

vi.mock("../../lib/ipc");

// CodeMirror (the editor's query field) measures text ranges, which jsdom does not lay out.
if (!Range.prototype.getClientRects) {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
}

const S = strings.boards;
const E = S.edit;
const F = S.frame;
const W = strings.widgetEditor;
const SEC = 1000;
const HOUR = 3600 * SEC;
const BOARDS: Capabilities = { ...sqlCapabilities("postgres"), boards: true };
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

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

/** As the workspace view does: the board tab is mounted only while it is shown, on a connected workspace. */
function Shell() {
  const w = useWorkspaces((s) => s.workspaces[0]);
  if (!w) return <p>closed</p>;
  if (w.status !== "connected") return <p>not connected</p>;
  const tab = w.tabs.find((t) => t.kind === "board" && t.id === paneActiveTabId(w, 0));
  return tab?.kind === "board" ? <BoardTab key={tab.id} workspace={w} tab={tab} /> : <p>another tab</p>;
}

const rows = (...values: number[]): StatementOutcome => ({
  result: { columns: [{ name: "n", typeName: "int" }], rows: values.map((v) => [{ t: "int", v }]), truncated: false },
  rowsAffected: null,
  elapsedMs: 2,
});
const widget = (id: string, sql: string, refreshSecs: number | null, at: [number, number] = [0, 0], over: Partial<Widget> = {}) =>
  testWidget(id, { sql, refreshSecs, layout: { x: at[0], y: at[1], w: 3, h: 2 }, ...over });

const advance = (ms: number) =>
  act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
const settle = async () => {
  for (let i = 0; i < 8; i++) await advance(0);
};
const patch = (over: Partial<Workspace>) =>
  act(() => useWorkspaces.setState((s) => ({ workspaces: s.workspaces.map((w) => ({ ...w, ...over })) })));

const calls = () => vi.mocked(ipc.boardQuery).mock.calls;
const sent = () => calls().map((c) => c[1]);
const count = (sql: string) => sent().filter((x) => x === sql).length;
const callsOf = (sql: string) => calls().filter((c) => c[1] === sql);
const frame = (title: string) => screen.getByRole("region", { name: title });
const frames = () => screen.queryAllByRole("region").filter((el) => el.hasAttribute("data-widget-frame"));
const button = (name: string) => screen.getByRole("button", { name });
const runState = () => useBoardRuns.getState().tabs.bt;
const saved = () => stored.get("b1") as Board;
/** Changes the stored board as another workspace of the connection would (a newer version). */
function elsewhere(change: (b: Board) => Board) {
  const now = saved();
  stored.set("b1", { ...change(now), updatedAt: now.updatedAt + 1 });
}

/** Chooses `item` in the menu of the widget titled `title` (the menu gives the focus back to its button first). */
function menu(title: string, item: string) {
  fireEvent.click(within(frame(title)).getByRole("button", { name: F.actions }));
  fireEvent.click(screen.getByRole("menuitem", { name: item }));
}
const menuButton = (title: string) => within(frame(title)).getByRole("button", { name: F.actions });

// ---- The widget editor ----
const editor = () => document.querySelector<HTMLFormElement>('form[role="dialog"]');
const inEditor = () => within(editor() as HTMLFormElement);
const queryView = () => EditorView.findFromDOM(editor()?.querySelector(".cm-content") as HTMLElement) as EditorView;
const sqlText = () => queryView().state.doc.toString();
const setSql = (sql: string) =>
  act(() => {
    const v = queryView();
    v.dispatch({ changes: { from: 0, to: v.state.doc.length, insert: sql } });
  });
const titleField = () => inEditor().getByRole("textbox", { name: W.titleLabel }) as HTMLInputElement;
const setTitle = (title: string) => fireEvent.change(titleField(), { target: { value: title } });
async function pressSave() {
  fireEvent.click(inEditor().getByRole("button", { name: W.save }));
  await settle();
}
const pressRun = () =>
  fireEvent.click(
    inEditor()
      .getAllByRole("button")
      .find((b) => b.textContent === W.run) as HTMLElement,
  );
/** The confirmation over the editor or the board (a dialog that is not the editor's form). */
const confirmation = () => screen.getAllByRole("dialog").find((d) => d.tagName !== "FORM") as HTMLElement;

let answers: Record<string, (run: number) => StatementOutcome | Promise<StatementOutcome>>;
let stored: Map<string, Board>;

async function show(board: Board, over: Partial<Workspace> = {}) {
  stored = fakeBoardStore([board]);
  useWorkspaces.setState({ workspaces: [workspace(over)], activeWorkspaceId: "w1" });
  const view = render(<Shell />);
  await settle();
  return view;
}

/** Start, and Run in the confirmation that lists the queries (safe mode "confirm all queries"). */
async function startConfirmed() {
  fireEvent.click(button(S.start));
  fireEvent.click(within(confirmation()).getByRole("button", { name: strings.safety.confirmRun }));
  await settle();
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.resetAllMocks();
  useBoardRuns.setState({ tabs: {} });
  useBoardDocs.setState({ tabs: {} });
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, closeRequest: null });
  useCatalog.setState({ catalogs: {}, errors: {}, loading: {} });
  vi.mocked(ipc.catalogGet).mockResolvedValue({ schema: "public", tables: [] });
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
  useBoardRuns.setState({ tabs: {} });
  useBoardDocs.setState({ tabs: {} });
  vi.useRealTimers();
});

/**
 * a (0,0) every `rate` seconds (Off for null), b (3,0) and c (0,2) Off. A test that lets an
 * hour pass keeps nothing on a short rate (thousands of fake rounds).
 */
const THREE = (rate: number | null = 1) =>
  testBoard("b1", "Sales", {
    widgets: [widget("a", "select a", rate, [0, 0]), widget("b", "select b", null, [3, 0]), widget("c", "select c", null, [0, 2])],
  });

test("add_widget_places_it_in_the_first_free_spot", async () => {
  await show(THREE(null));
  const add = button(E.addWidget);
  add.focus();
  fireEvent.click(add);
  expect(inEditor().getByRole("heading", { name: E.addTitle })).toBeInTheDocument();
  // A title no widget has; nothing saved or run by opening the editor.
  expect(titleField().value).toBe("Widget 1");
  expect(sqlText()).toBe("");
  expect(ipc.boardSave).not.toHaveBeenCalled();

  fireEvent.click(inEditor().getByRole("radio", { name: W.kind.bar }));
  setSql("select d");
  await pressSave();
  expect(editor()).toBeNull();
  const made = saved().widgets[3];
  // A Bar: 6 × 4, at the first place that size fits on the board as shown.
  expect(made).toMatchObject({ title: "Widget 1", kind: "bar", sql: "select d", refreshSecs: null, layout: { x: 6, y: 0, w: 6, h: 4 } });
  expect(made.id).toMatch(UUID);
  expect(saved().widgets.slice(0, 3)).toEqual(THREE(null).widgets);
  // It runs at once, on the board's session, once (refresh Off), and the focus is back on Add Widget.
  expect(callsOf("select d")).toEqual([["s1", "select d", false]]);
  expect(frame("Widget 1")).toBeInTheDocument();
  expect(add).toHaveFocus();
  await advance(HOUR);
  expect(count("select d")).toBe(1);
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);
});

test("cancelled_editor_adds_nothing", async () => {
  await show(THREE(null));
  fireEvent.click(button(E.addWidget));
  setSql("select d");
  // The preview runs on the board's session (and nowhere else), then the editor is left.
  pressRun();
  await settle();
  expect(callsOf("select d")).toEqual([["s1", "select d", false]]);
  fireEvent.click(inEditor().getByRole("button", { name: W.cancel }));
  fireEvent.click(within(confirmation()).getByRole("button", { name: W.discardConfirm }));
  await settle();
  expect(editor()).toBeNull();
  expect(ipc.boardSave).not.toHaveBeenCalled();
  expect(frames()).toHaveLength(3);
  await advance(HOUR);
  expect(count("select d")).toBe(1);
  expect(ipc.sqlExecute).not.toHaveBeenCalled();
});

test("edit_widget_saves_and_reruns_it", async () => {
  await show(THREE());
  await advance(2 * SEC);
  const before = count("select a");
  expect(before).toBe(3);
  const timers = vi.getTimerCount();
  menu("Widget a", E.edit);
  expect(inEditor().getByRole("heading", { name: E.editTitle })).toBeInTheDocument();
  expect(titleField().value).toBe("Widget a");
  expect(sqlText()).toBe("select a");
  setTitle("Orders");
  setSql("select a2");
  await pressSave();
  expect(editor()).toBeNull();
  // Saved in place: same id, same place and size; the other widgets untouched.
  expect(saved().widgets).toEqual([{ ...THREE().widgets[0], title: "Orders", sql: "select a2" }, ...THREE().widgets.slice(1)]);
  // The edited query runs at once and then at its rate, on one timer; the old one never again.
  await advance(3 * SEC);
  expect(count("select a")).toBe(before);
  expect(count("select a2")).toBe(4);
  expect(within(frame("Orders")).getByText("4")).toBeInTheDocument();
  expect(vi.getTimerCount()).toBe(timers);
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);
  // The focus is back on the widget's menu button.
  expect(menuButton("Orders")).toHaveFocus();
});

test("editing a widget while its query runs cancels that query, and its late result is never shown", async () => {
  await show(THREE());
  let answer!: (o: StatementOutcome) => void;
  answers["select a"] = () => new Promise((resolve) => (answer = resolve));
  await advance(SEC);
  expect(runState().widgets.a.status).toBe("running");
  menu("Widget a", E.edit);
  setSql("select a2");
  await pressSave();
  expect(vi.mocked(ipc.sqlCancel).mock.calls).toEqual([["s1"]]);
  // The old query answers late: dropped; the edited one runs once the wire is free.
  await act(async () => answer(rows(999)));
  await settle();
  expect(within(frame("Widget a")).queryByText("999")).toBeNull();
  expect(callsOf("select a2")).toEqual([["s1", "select a2", false]]);
  expect(within(frame("Widget a")).getByText("1")).toBeInTheDocument();
});

test("duplicate_widget_copies_below", async () => {
  await show(THREE());
  const queries = count("select a");
  menu("Widget a", E.duplicate);
  await settle();
  // The copy right below its source; c pushed down; the others untouched.
  expect(saved().widgets.map((w) => [w.title, w.sql, w.refreshSecs, w.layout])).toEqual([
    ["Widget a", "select a", 1, { x: 0, y: 0, w: 3, h: 2 }],
    ["Widget b", "select b", null, { x: 3, y: 0, w: 3, h: 2 }],
    ["Widget c", "select c", null, { x: 0, y: 4, w: 3, h: 2 }],
    ["Widget a copy", "select a", 1, { x: 0, y: 2, w: 3, h: 2 }],
  ]);
  expect(saved().widgets[3].id).toMatch(UUID);
  expect(ipc.boardSave).toHaveBeenCalledTimes(1);
  // It runs its query on the board's session, and the focus stays on the source's menu.
  expect(count("select a")).toBe(queries + 1);
  expect(frame("Widget a copy")).toBeInTheDocument();
  expect(menuButton("Widget a")).toHaveFocus();
});

test("delete_widget_asks_first", async () => {
  await show(THREE());
  menu("Widget a", E.delete);
  const ask = confirmation();
  expect(ask).toHaveAccessibleName(E.deleteTitle);
  expect(within(ask).getByText(E.deleteBody("Widget a"))).toBeInTheDocument();
  // Cancel has the focus: Enter alone deletes nothing.
  expect(within(ask).getByRole("button", { name: E.cancel })).toHaveFocus();
  fireEvent.click(within(ask).getByRole("button", { name: E.cancel }));
  await settle();
  expect(ipc.boardSave).not.toHaveBeenCalled();
  expect(menuButton("Widget a")).toHaveFocus();

  menu("Widget a", E.delete);
  fireEvent.click(within(confirmation()).getByRole("button", { name: E.deleteConfirm }));
  await settle();
  // Gone, and the widget below floats up into its room.
  expect(saved().widgets.map((w) => [w.id, w.layout])).toEqual([
    ["b", { x: 3, y: 0, w: 3, h: 2 }],
    ["c", { x: 0, y: 0, w: 3, h: 2 }],
  ]);
  expect(screen.queryByRole("region", { name: "Widget a" })).toBeNull();
  // Its widget is gone: the focus is on Add Widget. Its timer is gone too.
  expect(button(E.addWidget)).toHaveFocus();
  const n = count("select a");
  await advance(HOUR);
  expect(count("select a")).toBe(n);
  expect(runState().widgets.a).toBeUndefined();
});

test("the delete question shows the title as inert text, cut", async () => {
  const title = `‮${"x".repeat(119)}`;
  await show(testBoard("b1", "Sales", { widgets: [widget("a", "select a", null, [0, 0], { title })] }));
  menu(title, E.delete);
  const shown = `${strings.diagram.scene.ellipsis}`;
  const message = within(confirmation()).getByText(E.deleteBody(`�${"x".repeat(79)}${shown}`));
  // A text node: nothing of the title is markup, and no native tooltip.
  expect(message.children).toHaveLength(0);
  expect(confirmation().querySelector("[title]")).toBeNull();
});

test("deleting a widget while its query runs cancels it: nothing is written for it, and it never runs again", async () => {
  await show(THREE());
  let answer!: (o: StatementOutcome) => void;
  answers["select a"] = () => new Promise((resolve) => (answer = resolve));
  await advance(SEC);
  expect(runState().widgets.a.status).toBe("running");
  menu("Widget a", E.delete);
  fireEvent.click(within(confirmation()).getByRole("button", { name: E.deleteConfirm }));
  await settle();
  expect(vi.mocked(ipc.sqlCancel).mock.calls).toEqual([["s1"]]);
  await act(async () => answer(rows(999)));
  await settle();
  expect(runState().widgets.a).toBeUndefined();
  expect(screen.queryByText("999")).toBeNull();
  const n = count("select a");
  await advance(HOUR);
  expect(count("select a")).toBe(n);
  // The others still run on the same session.
  fireEvent.click(button(S.refreshAll));
  await settle();
  expect(calls()[calls().length - 1][0]).toBe("s1");
});

test("deleting a widget that is no longer there (the board was read again) sends nothing and says nothing", async () => {
  await show(THREE());
  menu("Widget a", E.delete);
  elsewhere((b) => ({ ...b, widgets: b.widgets.filter((w) => w.id !== "a") }));
  act(() => useBoardDocs.getState().reload("bt"));
  await settle();
  expect(screen.queryByRole("region", { name: "Widget a" })).toBeNull();
  fireEvent.click(within(confirmation()).getByRole("button", { name: E.deleteConfirm }));
  await settle();
  expect(ipc.boardSave).not.toHaveBeenCalled();
  expect(screen.queryByRole("alert")).toBeNull();
  expect(button(E.addWidget)).toHaveFocus();
});

test("add_off_at_the_widget_limit", async () => {
  const widgets = Array.from({ length: MAX_WIDGETS }, (_, i) =>
    widget(`n${i}`, `select ${i}`, null, [(i % 4) * 3, Math.floor(i / 4) * 2]),
  );
  await show(testBoard("b1", "Sales", { widgets }));
  const add = button(E.addWidget);
  expect(add).toHaveAttribute("aria-disabled", "true");
  expect(add).toHaveAttribute(TIP_ATTR, E.full(MAX_WIDGETS));
  fireEvent.click(add);
  expect(editor()).toBeNull();
  // Duplicate too, in the menu with the reason; Delete is not.
  fireEvent.click(menuButton("Widget n0"));
  const duplicate = screen.getByRole("menuitem", { name: E.duplicate });
  expect(duplicate).toHaveAttribute("aria-disabled", "true");
  expect(duplicate).toHaveAttribute(TIP_ATTR, E.full(MAX_WIDGETS));
  expect(screen.getByRole("menuitem", { name: E.delete })).not.toHaveAttribute("aria-disabled");
  fireEvent.click(duplicate);
  await settle();
  expect(ipc.boardSave).not.toHaveBeenCalled();
  expect(frames()).toHaveLength(MAX_WIDGETS);

  // One fewer: Add Widget is on again.
  fireEvent.click(screen.getByRole("menuitem", { name: E.delete }));
  fireEvent.click(within(confirmation()).getByRole("button", { name: E.deleteConfirm }));
  await settle();
  expect(button(E.addWidget)).not.toHaveAttribute("aria-disabled");
});

test("a new widget is refused when another tab filled the board meanwhile: the editor stays open with the text", async () => {
  const widgets = Array.from({ length: MAX_WIDGETS - 1 }, (_, i) =>
    widget(`n${i}`, `select ${i}`, null, [(i % 4) * 3, Math.floor(i / 4) * 2]),
  );
  await show(testBoard("b1", "Sales", { widgets }));
  fireEvent.click(button(E.addWidget));
  setSql("select new");
  elsewhere((b) => ({ ...b, widgets: [...b.widgets, widget("other", "select other", null, [9, 30])] }));
  await pressSave();
  // Answered "changed": the add is made again on the stored board, which is full: refused here, not sent.
  expect(ipc.boardSave).toHaveBeenCalledTimes(1);
  expect(editor()).not.toBeNull();
  expect(inEditor().getByText(W.saveFailed(E.boardFull(MAX_WIDGETS)))).toBeInTheDocument();
  expect(sqlText()).toBe("select new");
  expect(saved().widgets).toHaveLength(MAX_WIDGETS);
  // The board shows (and runs) a change at once, before the store answers (#515): the new
  // query ran once on the board's read-only session. Not stored, it is gone and never sent again.
  expect(callsOf("select new")).toEqual([["s1", "select new", false]]);
  await advance(10 * SEC);
  expect(count("select new")).toBe(1);
  expect(frames()).toHaveLength(MAX_WIDGETS);
});

test("a board saved elsewhere meanwhile gets the edit once more, on its own version: nobody's change is lost", async () => {
  await show(THREE());
  menu("Widget a", E.edit);
  setSql("select a2");
  elsewhere((b) => ({ ...b, widgets: b.widgets.map((w) => (w.id === "b" ? { ...w, title: "Elsewhere" } : w)) }));
  await pressSave();
  expect(ipc.boardSave).toHaveBeenCalledTimes(2);
  expect(editor()).toBeNull();
  expect(saved().widgets.map((w) => [w.title, w.sql])).toEqual([
    ["Widget a", "select a2"],
    ["Elsewhere", "select b"],
    ["Widget c", "select c"],
  ]);
  expect(frame("Elsewhere")).toBeInTheDocument();
});

test("a widget edited in another tab meanwhile is never replaced without the user knowing; Save again replaces that version", async () => {
  await show(THREE());
  menu("Widget a", E.edit);
  setSql("select mine");
  elsewhere((b) => ({ ...b, widgets: b.widgets.map((w) => (w.id === "a" ? { ...w, sql: "select theirs" } : w)) }));
  await pressSave();
  // Answered "changed", and this very widget is not the one the edit began with: not re-applied.
  expect(ipc.boardSave).toHaveBeenCalledTimes(1);
  expect(inEditor().getByText(W.saveFailed(E.editedElsewhere))).toBeInTheDocument();
  expect(sqlText()).toBe("select mine");
  expect(saved().widgets[0].sql).toBe("select theirs");
  // Told, the user saves again: their version is replaced on purpose.
  await pressSave();
  expect(editor()).toBeNull();
  expect(saved().widgets[0].sql).toBe("select mine");
});

test("a board that changes elsewhere at each try keeps the editor open with the user's text; Save again lands", async () => {
  await show(THREE());
  menu("Widget a", E.edit);
  setTitle("Orders");
  setSql("select a2");
  const real = vi.mocked(ipc.boardSave).getMockImplementation() as typeof ipc.boardSave;
  vi.mocked(ipc.boardSave).mockImplementation(async (b) => {
    elsewhere((x) => x);
    return real(b);
  });
  await pressSave();
  // Tried twice (once more on the fresh version), never over another tab's change.
  expect(ipc.boardSave).toHaveBeenCalledTimes(2);
  expect(editor()).not.toBeNull();
  expect(inEditor().getByText(W.saveFailed(E.changedTwice))).toBeInTheDocument();
  expect(titleField().value).toBe("Orders");
  expect(sqlText()).toBe("select a2");
  expect(saved().widgets[0].sql).toBe("select a");

  vi.mocked(ipc.boardSave).mockImplementation(real);
  await pressSave();
  expect(editor()).toBeNull();
  expect(saved().widgets[0]).toMatchObject({ title: "Orders", sql: "select a2" });
});

test("editing a widget deleted in another tab keeps the editor open with the user's text; Save adds it back", async () => {
  await show(THREE());
  menu("Widget a", E.edit);
  setTitle("Orders");
  setSql("select a2");
  elsewhere((b) => ({ ...b, widgets: b.widgets.filter((w) => w.id !== "a") }));
  await pressSave();
  expect(ipc.boardSave).toHaveBeenCalledTimes(1);
  expect(inEditor().getByText(W.saveFailed(E.gone))).toBeInTheDocument();
  expect(titleField().value).toBe("Orders");
  expect(sqlText()).toBe("select a2");
  expect(screen.queryByRole("region", { name: "Widget a" })).toBeNull();

  await pressSave();
  expect(editor()).toBeNull();
  expect(saved().widgets.map((w) => [w.title, w.sql])).toEqual([
    ["Widget b", "select b"],
    ["Widget c", "select c"],
    ["Orders", "select a2"],
  ]);
  // Put back as a new widget: a new id, never the deleted one's.
  const back = saved().widgets[2];
  expect(back.id).not.toBe("a");
  expect(back.id).toMatch(UUID);
  // Its old menu button went with it: the focus is on the widget put back.
  expect(menuButton("Orders")).toHaveFocus();
});

test("an add whose first save timed out but landed late, saved again with another text, keeps the new text", async () => {
  await show(THREE(null));
  const real = vi.mocked(ipc.boardSave).getMockImplementation() as typeof ipc.boardSave;
  let land!: () => void;
  vi.mocked(ipc.boardSave).mockImplementationOnce((b) => new Promise((resolve) => (land = () => resolve(real(b)))));
  fireEvent.click(button(E.addWidget));
  setSql("select d");
  await pressSave();
  // No answer within the store's deadline: given up, the editor stays open.
  await advance(31 * SEC);
  expect(editor()).not.toBeNull();
  // The save lands after all: the widget is on the board.
  await act(async () => land());
  await settle();
  expect(saved().widgets.map((w) => w.sql)).toEqual(["select a", "select b", "select c", "select d"]);
  // Saved again with another text: the add replaces the widget already there, it is not
  // "saved" as a board that did not change.
  setSql("select d2");
  await pressSave();
  expect(editor()).toBeNull();
  expect(saved().widgets.map((w) => w.sql)).toEqual(["select a", "select b", "select c", "select d2"]);
  expect(frames()).toHaveLength(4);
});

test("a layout locked in another tab meanwhile: Save does not add the widget, says why, and the editor stays open", async () => {
  await show(THREE(null));
  fireEvent.click(button(E.addWidget));
  setSql("select d");
  elsewhere((b) => ({ ...b, locked: true }));
  await pressSave();
  // Answered "changed"; on the stored (locked) board the add is refused before anything is sent.
  expect(ipc.boardSave).toHaveBeenCalledTimes(1);
  expect(inEditor().getByText(W.saveFailed(E.locked))).toBeInTheDocument();
  expect(sqlText()).toBe("select d");
  expect(saved().widgets).toHaveLength(3);
  expect(saved().locked).toBe(true);
});

test("a deletion that meets a layout locked in another tab is refused with the lock's reason; nothing moves", async () => {
  await show(THREE(null));
  menu("Widget a", E.delete);
  elsewhere((b) => ({ ...b, locked: true }));
  fireEvent.click(within(confirmation()).getByRole("button", { name: E.deleteConfirm }));
  await settle();
  expect(ipc.boardSave).toHaveBeenCalledTimes(1);
  expect(saved().widgets.map((w) => w.id)).toEqual(["a", "b", "c"]);
  expect(screen.getByRole("alert")).toHaveTextContent(E.locked);
  expect(frame("Widget a")).toBeInTheDocument();
});

test("a duplicate that meets a layout locked in another tab is refused with the lock's reason", async () => {
  await show(THREE(null));
  elsewhere((b) => ({ ...b, locked: true }));
  menu("Widget a", E.duplicate);
  await settle();
  expect(ipc.boardSave).toHaveBeenCalledTimes(1);
  expect(saved().widgets.map((w) => w.id)).toEqual(["a", "b", "c"]);
  expect(screen.getByRole("alert")).toHaveTextContent(E.locked);
  expect(frames()).toHaveLength(3);
});

test("while the layout is locked, Add, Duplicate and Delete are off with the reason; Edit is on and the widgets keep refreshing", async () => {
  await show(THREE());
  fireEvent.click(button(S.lock));
  await settle();
  expect(button(E.addWidget)).toHaveAttribute(TIP_ATTR, E.locked);
  fireEvent.click(menuButton("Widget a"));
  expect(screen.getByRole("menuitem", { name: E.duplicate })).toHaveAttribute(TIP_ATTR, E.locked);
  expect(screen.getByRole("menuitem", { name: E.delete })).toHaveAttribute(TIP_ATTR, E.locked);
  fireEvent.click(screen.getByRole("menuitem", { name: E.edit }));
  setTitle("Orders");
  await pressSave();
  expect(saved()).toMatchObject({ locked: true });
  expect(saved().widgets[0]).toMatchObject({ title: "Orders", layout: { x: 0, y: 0, w: 3, h: 2 } });
  const n = count("select a");
  await advance(2 * SEC);
  expect(count("select a")).toBe(n + 2);
});

test("an edit while the board is paused sends nothing until Resume", async () => {
  await show(THREE());
  fireEvent.click(button(S.pause));
  menu("Widget a", E.edit);
  setSql("select a2");
  await pressSave();
  expect(saved().widgets[0].sql).toBe("select a2");
  await advance(HOUR);
  expect(count("select a2")).toBe(0);
  fireEvent.click(button(S.resume));
  await settle();
  expect(callsOf("select a2")).toEqual([["s1", "select a2", false]]);
});

test("an edit whose save lands while the workspace reconnects is kept, and nothing runs until it is connected again", async () => {
  await show(THREE());
  const real = vi.mocked(ipc.boardSave).getMockImplementation() as typeof ipc.boardSave;
  let land!: () => void;
  vi.mocked(ipc.boardSave).mockImplementationOnce((b) => new Promise((resolve) => (land = () => resolve(real(b)))));
  menu("Widget a", E.edit);
  setSql("select a2");
  await pressSave();
  // Waiting for the store; the board already shows (and runs) the change (#515).
  expect(editor()).not.toBeNull();
  expect(callsOf("select a2")).toEqual([["s1", "select a2", false]]);
  // A reconnect in place: the board (and its editor) is not shown meanwhile.
  patch({ status: "connecting" });
  await settle();
  expect(screen.getByText("not connected")).toBeInTheDocument();
  const before = sent().length;
  await act(async () => land());
  await settle();
  // Never a lost edit: the save went on without its dialog.
  expect(saved().widgets[0].sql).toBe("select a2");
  await advance(HOUR);
  expect(sent()).toHaveLength(before);

  patch({ status: "connected" });
  await settle();
  expect(callsOf("select a2")).toEqual([
    ["s1", "select a2", false],
    ["s2", "select a2", false],
  ]);
  const old = count("select a");
  await advance(2 * SEC);
  expect(count("select a")).toBe(old);
});

// ---- Safe mode "confirm all queries" (spec M5): a confirmation is for an exact text ----

/** a every second, b every second: both run once confirmed. */
const TWO_LIVE = () =>
  testBoard("b1", "Sales", { widgets: [widget("a", "select a", 1, [0, 0]), widget("b", "select b", 1, [3, 0])] });
const PROD = { safeMode: "confirmAll" as const, envTag: "prod" as const };

test("edited_sql_needs_confirmation_under_confirm_all", async () => {
  await show(TWO_LIVE(), PROD);
  await startConfirmed();
  expect(calls()).toEqual([
    ["s1", "select a", true],
    ["s1", "select b", true],
  ]);
  menu("Widget a", E.edit);
  setSql("select a2");
  // The preview asks first, like any query on this connection: nothing is sent before.
  pressRun();
  const ask = confirmation();
  expect(within(ask).getByText("select a2")).toBeInTheDocument();
  await advance(0);
  expect(count("select a2")).toBe(0);
  fireEvent.click(within(ask).getByRole("button", { name: strings.safety.confirmRun }));
  await settle();
  expect(callsOf("select a2")).toEqual([["s1", "select a2", true]]);

  await pressSave();
  expect(saved().widgets[0].sql).toBe("select a2");
  // The preview's confirmation was the preview's: the saved widget waits for its own.
  expect(within(frame("Widget a")).getByText(F.needsConfirm)).toBeInTheDocument();
  expect(button(S.start)).toBeInTheDocument();
  const b = count("select b");
  await advance(10 * SEC);
  expect(count("select a2")).toBe(1);
  // The widget whose text was confirmed keeps running, confirmed.
  expect(count("select b")).toBe(b + 10);
  expect(calls().every((c) => c[2] === true)).toBe(true);

  // Start lists the edited query only, with its widget and rate.
  fireEvent.click(button(S.start));
  expect(within(confirmation()).getByText("select a2")).toBeInTheDocument();
  expect(within(confirmation()).queryByText("select b")).toBeNull();
  expect(within(confirmation()).getByText(S.confirmWidget("Widget a", S.rateSeconds(1)))).toBeInTheDocument();
  fireEvent.click(within(confirmation()).getByRole("button", { name: strings.safety.confirmRun }));
  await settle();
  expect(calls()[calls().length - 1]).toEqual(["s1", "select a2", true]);
  expect(screen.queryByRole("button", { name: S.start })).toBeNull();
});

test("a new widget's query needs confirmation under confirm-all before it is ever sent", async () => {
  await show(TWO_LIVE(), PROD);
  await startConfirmed();
  fireEvent.click(button(E.addWidget));
  setSql("select d");
  await pressSave();
  expect(saved().widgets).toHaveLength(3);
  expect(within(frame("Widget 1")).getByText(F.needsConfirm)).toBeInTheDocument();
  await advance(10 * SEC);
  expect(count("select d")).toBe(0);
  await startConfirmed();
  expect(callsOf("select d")).toEqual([["s1", "select d", true]]);
});

test("a duplicate, a title change and a rate change keep the confirmation: it is for the exact text (spec M5)", async () => {
  await show(TWO_LIVE(), PROD);
  await startConfirmed();
  menu("Widget a", E.duplicate);
  await settle();
  // The copy runs the confirmed text at once, confirmed, without asking again.
  expect(frame("Widget a copy")).toBeInTheDocument();
  expect(within(frame("Widget a copy")).queryByText(F.needsConfirm)).toBeNull();
  menu("Widget a", E.edit);
  setTitle("Orders");
  await pressSave();
  menu("Widget b", E.edit);
  fireEvent.change(inEditor().getByRole("combobox", { name: W.refreshLabel }), { target: { value: "5" } });
  await pressSave();
  expect(saved().widgets.map((w) => [w.title, w.sql, w.refreshSecs])).toEqual([
    ["Orders", "select a", 1],
    ["Widget b", "select b", 5],
    ["Widget a copy", "select a", 1],
  ]);
  expect(screen.queryByRole("button", { name: S.start })).toBeNull();
  await advance(10 * SEC);
  expect(screen.queryByText(F.needsConfirm)).toBeNull();
  expect(calls().every((c) => c[2] === true)).toBe(true);
  // b now every 5 s; a and its copy every second.
  expect(callsOf("select b").length).toBeLessThan(callsOf("select a").length / 2);
});
