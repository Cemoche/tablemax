import { configure, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR, TIP_OVERFLOW_ATTR } from "../../lib/tooltip";
import type { Board, Capabilities, StatementOutcome } from "../../lib/types";
import { useBoardDocs } from "../../stores/boardDocs";
import { useBoardRuns } from "../../stores/boardRuns";
import {
  type Workspace,
  documentCapabilities,
  keyValueCapabilities,
  sqlCapabilities,
  useWorkspaces,
} from "../../stores/workspaces";
import { fakeBoardStore, testBoard, testWidget } from "../../test/boards";
import { BoardTab } from "./BoardTab";
import { MAX_BOARDS_LISTED } from "./useBoardDocument";

vi.mock("../../lib/ipc");
// Each step waits on several reads in a row: the default second is short on a busy machine.
configure({ asyncUtilTimeout: 5000 });

const S = strings.boards;
const BOARDS: Capabilities = { ...sqlCapabilities("postgres"), boards: true };

const workspace = (boardId: string | null, over: Partial<Workspace> = {}): Workspace => ({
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
    { id: "bt", kind: "board", title: S.tabTitle, boardId },
  ],
  activeTabId: "bt",
  mru: ["bt", "q1"],
  ...over,
});

/** The board tab as the workspace view renders it: from the store, gone once closed. */
function Harness() {
  const w = useWorkspaces((s) => s.workspaces[0]);
  const tab = w.tabs.find((t) => t.id === "bt");
  return tab?.kind === "board" ? <BoardTab workspace={w} tab={tab} /> : <p>tab closed</p>;
}

function show(boardId: string | null, over: Partial<Workspace> = {}) {
  useWorkspaces.setState({ workspaces: [workspace(boardId, over)], activeWorkspaceId: "w1" });
  return render(<Harness />);
}

const tab = () => {
  const t = useWorkspaces.getState().workspaces[0].tabs.find((x) => x.id === "bt");
  if (t?.kind !== "board") throw new Error("no board tab");
  return t;
};
const heading = () => screen.findByRole("heading", { level: 2 });
/** The board's side of the tab (the list has the same counts). */
const pane = () => within(screen.getByRole("heading", { level: 2 }).parentElement as HTMLElement);
const option = (name: string) => screen.getByRole("option", { name: new RegExp(`^${name}`) });
const gets = () => vi.mocked(ipc.boardGet).mock.calls.map((c) => c[0]);
/** The notice of the board pane (the list has its own, read to assistive tech only). */
const notice = () => screen.getAllByRole("status").map((el) => el.textContent);

const THREE = (): Board[] => [
  testBoard("b1", "Alpha", { updatedAt: 100 }),
  testBoard("b2", "Beta", { widgets: [testWidget("w1"), testWidget("w2"), testWidget("w3")], updatedAt: 300 }),
  testBoard("b3", "Gamma", { widgets: [testWidget("w4")], updatedAt: 200 }),
  testBoard("x1", "Other connection's", { connectionId: "c2", updatedAt: 900 }),
];

const ONE: StatementOutcome = {
  result: { columns: [{ name: "n", typeName: "int" }], rows: [[{ t: "int", v: 1 }]], truncated: false },
  rowsAffected: null,
  elapsedMs: 1,
};

beforeEach(() => {
  vi.resetAllMocks();
  // The runs and the documents first: emptying the workspaces ends those of the last test's tab.
  useBoardRuns.setState({ tabs: {} });
  useBoardDocs.setState({ tabs: {} });
  useWorkspaces.setState({ workspaces: [], activeWorkspaceId: null, closeRequest: null });
  vi.mocked(ipc.boardSessionOpen).mockResolvedValue("s1");
  vi.mocked(ipc.boardQuery).mockResolvedValue(ONE);
  vi.mocked(ipc.sqlCancel).mockResolvedValue(undefined);
  vi.mocked(ipc.sqlSessionClose).mockResolvedValue(undefined);
});

/** No board is shown at all (no capability): no session, no query, no run state. */
function expectNothingRan() {
  expect(ipc.boardSessionOpen).not.toHaveBeenCalled();
  expect(ipc.boardQuery).not.toHaveBeenCalled();
  expect(ipc.sqlExecute).not.toHaveBeenCalled();
  expect(useBoardRuns.getState().tabs).toEqual({});
}

/** A board without widgets is shown: it opens no session and sends nothing. */
function expectNoSession() {
  expect(ipc.boardSessionOpen).not.toHaveBeenCalled();
  expect(ipc.boardQuery).not.toHaveBeenCalled();
  expect(ipc.sqlExecute).not.toHaveBeenCalled();
}

/** A board with widgets is shown: they run on the board's own session, never as a SQL tab does. */
async function expectBoardRunsOnly() {
  await waitFor(() => expect(ipc.boardQuery).toHaveBeenCalled());
  expect(ipc.boardSessionOpen).toHaveBeenCalledTimes(1);
  expect(ipc.boardSessionOpen).toHaveBeenCalledWith("w1");
  expect(ipc.sqlExecute).not.toHaveBeenCalled();
}

test("opens_the_most_recent_board", async () => {
  fakeBoardStore(THREE());
  show(null);
  // A tab that names no board shows the one saved last, of this connection.
  expect(await heading()).toHaveTextContent("Beta");
  expect(pane().getByText(S.widgetCount(3))).toBeInTheDocument();
  expect(tab()).toMatchObject({ boardId: "b2", title: "Beta" });
  expect(option("Beta")).toHaveAttribute("aria-selected", "true");
  expect(gets()).toEqual(["b2"]);
  await expectBoardRunsOnly();
});

test("a restored tab shows its board, and an empty board says so", async () => {
  fakeBoardStore(THREE());
  show("b1");
  expect(await heading()).toHaveTextContent("Alpha");
  expect(screen.getByText(S.noWidgets)).toBeInTheDocument();
  // The title follows the board's name (the session only keeps its id).
  expect(tab()).toMatchObject({ boardId: "b1", title: "Alpha" });
  expect(gets()).toEqual(["b1"]);
  expect(notice()).not.toContain(S.missing);
  expectNoSession();
});

test("missing_board_falls_back_to_the_first", async () => {
  fakeBoardStore(THREE());
  show("deleted-since");
  // The first of the list, and the user is told why it is not the board they left.
  expect(await heading()).toHaveTextContent("Alpha");
  expect(tab()).toMatchObject({ boardId: "b1", title: "Alpha" });
  expect(notice()).toContain(S.missing);
  // The board that is gone is never asked for: no error, no loop.
  expect(gets()).toEqual(["b1"]);
  expect(screen.queryByRole("alert")).toBeNull();
  expectNoSession();
});

test("a board of another connection is never read: the tab shows one of its own", async () => {
  fakeBoardStore(THREE());
  show("x1");
  expect(await heading()).toHaveTextContent("Alpha");
  expect(gets()).toEqual(["b1"]);
  expect(tab().boardId).toBe("b1");
  expect(notice()).toContain(S.missing);
  expectNoSession();
});

test("a board the list does not draw (past its cut) is still the tab's board, not a missing one", async () => {
  const many = Array.from({ length: MAX_BOARDS_LISTED + 20 }, (_, i) => testBoard(`b${i + 1}`, `Board ${i + 1}`));
  fakeBoardStore(many);
  const last = many[many.length - 1];
  show(last.id);
  expect(await heading()).toHaveTextContent(last.name);
  expect(tab()).toMatchObject({ boardId: last.id, title: last.name });
  expect(notice()).not.toContain(S.missing);
  expect(gets()).toEqual([last.id]);
  expect(option(last.name)).toHaveAttribute("aria-selected", "true");
});

test("no boards at all: an empty state with New Board, which makes and shows the first one", async () => {
  const user = userEvent.setup();
  fakeBoardStore([testBoard("x1", "Other connection's", { connectionId: "c2" })]);
  show("deleted-since");
  expect(await screen.findByText(S.empty)).toBeInTheDocument();
  expect(screen.getByText(S.emptyHint)).toBeInTheDocument();
  expect(tab()).toMatchObject({ boardId: null, title: S.tabTitle });
  expect(notice()).toContain(S.missing);
  expect(ipc.boardGet).not.toHaveBeenCalled();

  await user.click(screen.getByRole("button", { name: S.newBoard }));
  expect(await heading()).toHaveTextContent("Board 1");
  expect(tab()).toMatchObject({ boardId: "new-1", title: "Board 1" });
  expect(screen.getByText(S.noWidgets)).toBeInTheDocument();
  expect(notice()).not.toContain(S.missing);
  expectNoSession();
});

test("selecting_a_board_renames_the_tab", async () => {
  const user = userEvent.setup();
  fakeBoardStore(THREE());
  show("b1");
  expect(await heading()).toHaveTextContent("Alpha");
  await user.click(option("Gamma"));
  await waitFor(async () => expect(await heading()).toHaveTextContent("Gamma"));
  expect(tab()).toMatchObject({ boardId: "b3", title: "Gamma" });
  expect(pane().getByText(S.widgetCount(1))).toBeInTheDocument();
  expect(option("Gamma")).toHaveAttribute("aria-selected", "true");
  expect(gets()).toEqual(["b1", "b3"]);
  // From the keyboard too.
  option("Gamma").focus();
  await user.keyboard("{ArrowUp}{Enter}");
  await waitFor(() => expect(tab()).toMatchObject({ boardId: "b2", title: "Beta" }));
  await expectBoardRunsOnly();
});

test("renaming the board shown renames the tab and reads the board again", async () => {
  const user = userEvent.setup();
  fakeBoardStore(THREE());
  show("b2");
  expect(await heading()).toHaveTextContent("Beta");
  await user.click(screen.getByRole("button", { name: S.rename }));
  const field = screen.getByRole("textbox", { name: S.renameLabel });
  await user.clear(field);
  await user.type(field, "Revenue{Enter}");
  await waitFor(() => expect(tab()).toMatchObject({ boardId: "b2", title: "Revenue" }));
  await waitFor(async () => expect(await heading()).toHaveTextContent("Revenue"));
  // Read again once, for its new version (the next save would otherwise find it "changed").
  expect(gets().filter((id) => id === "b2").length).toBeLessThanOrEqual(3);
  const calls = vi.mocked(ipc.boardsList).mock.calls.length;
  await new Promise((resolve) => setTimeout(resolve, 20));
  expect(vi.mocked(ipc.boardsList).mock.calls.length).toBe(calls);
});

test("deleting the board shown shows the next one; deleting the last leaves the empty state", async () => {
  const user = userEvent.setup();
  fakeBoardStore([testBoard("b1", "Alpha"), testBoard("b2", "Beta")]);
  show("b1");
  expect(await heading()).toHaveTextContent("Alpha");
  const remove = async () => {
    await user.click(screen.getByRole("button", { name: S.delete }));
    await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: S.deleteConfirm }));
  };
  await remove();
  await waitFor(async () => expect(await heading()).toHaveTextContent("Beta"));
  expect(tab()).toMatchObject({ boardId: "b2", title: "Beta" });
  // Its own deletion is not "the board is gone".
  expect(notice()).not.toContain(S.missing);
  expect(gets()).toEqual(["b1", "b2"]);

  await remove();
  expect(await screen.findByText(S.empty)).toBeInTheDocument();
  expect(screen.queryByRole("heading", { level: 2 })).toBeNull();
  expect(tab()).toMatchObject({ boardId: null, title: S.tabTitle });
  expect(notice()).not.toContain(S.missing);
  expect(gets()).toEqual(["b1", "b2"]);
});

test("a board deleted between the list and its read: another one is shown, each board read once", async () => {
  const boards = fakeBoardStore(THREE());
  // The list still names b1 (read before another workspace deleted it).
  const list = vi.mocked(ipc.boardsList).getMockImplementation() as typeof ipc.boardsList;
  vi.mocked(ipc.boardsList).mockImplementationOnce(async (c) => {
    const rows = await list(c);
    boards.delete("b1");
    return rows;
  });
  show("b1");
  expect(await heading()).toHaveTextContent("Beta");
  expect(tab()).toMatchObject({ boardId: "b2", title: "Beta" });
  expect(notice()).toContain(S.missing);
  expect(screen.queryByRole("alert")).toBeNull();
  expect(gets()).toEqual(["b1", "b2"]);
  // The list was read again and no longer shows it.
  await waitFor(() => expect(screen.queryByRole("option", { name: /^Alpha/ })).toBeNull());
  await expectBoardRunsOnly();
});

test("a store that keeps listing a board it cannot find makes no loop", async () => {
  fakeBoardStore(THREE());
  const get = vi.mocked(ipc.boardGet).getMockImplementation() as typeof ipc.boardGet;
  vi.mocked(ipc.boardGet).mockImplementation(async (id) => {
    if (id === "b1") throw { kind: "notFound", message: "board b1 not found" };
    return get(id);
  });
  const user = userEvent.setup();
  show("b1");
  expect(await heading()).toHaveTextContent("Beta");
  await new Promise((resolve) => setTimeout(resolve, 30));
  expect(gets()).toEqual(["b1", "b2"]);
  expect(vi.mocked(ipc.boardsList).mock.calls.length).toBeLessThanOrEqual(3);
  // Picked again by the user: one more try, then the same fallback.
  await user.click(option("Alpha"));
  await waitFor(() => expect(gets().filter((id) => id === "b1")).toHaveLength(2));
  await waitFor(() => expect(tab().boardId).not.toBe("b1"));
  await new Promise((resolve) => setTimeout(resolve, 30));
  expect(gets().filter((id) => id === "b1")).toHaveLength(2);
});

test.each([
  ["another connection's (a hand-edited row)", { ...testBoard("b1", "Alpha"), connectionId: "c2" }, S.foreign],
  ["not a board", { id: "b1", connectionId: "c1", name: "Alpha", widgets: "none" }, S.unreadable],
  ["of a version this app does not know", { ...testBoard("b1", "Alpha"), version: 99 }, S.unreadable],
  ["another board than the one asked for", testBoard("b9", "Alpha"), S.unreadable],
])("a listed board that reads as %s shows why, with Try again, and is not retried by itself", async (_what, row, message) => {
  const user = userEvent.setup();
  fakeBoardStore(THREE());
  const get = vi.mocked(ipc.boardGet).getMockImplementation() as typeof ipc.boardGet;
  vi.mocked(ipc.boardGet).mockImplementation(async (id) => (id === "b1" ? (row as Board) : get(id)));
  show("b1");
  expect(await screen.findByRole("alert")).toHaveTextContent(message);
  expect(screen.queryByRole("heading", { level: 2 })).toBeNull();
  // The tab keeps naming it (it is there): nothing else is picked behind the user's back.
  expect(tab().boardId).toBe("b1");
  await new Promise((resolve) => setTimeout(resolve, 30));
  expect(gets()).toEqual(["b1"]);

  await user.click(screen.getByRole("button", { name: S.retry }));
  await waitFor(() => expect(gets()).toEqual(["b1", "b1"]));
  expect(await screen.findByRole("alert")).toHaveTextContent(message);
  // The list still works: another board can be shown.
  await user.click(option("Gamma"));
  expect(await heading()).toHaveTextContent("Gamma");
  expect(screen.queryByRole("alert")).toBeNull();
  await expectBoardRunsOnly();
});

test("a board that cannot be loaded says why; Try again loads it", async () => {
  const user = userEvent.setup();
  fakeBoardStore(THREE());
  vi.mocked(ipc.boardGet).mockRejectedValueOnce({ kind: "io", message: "boards: database is locked" });
  show("b3");
  expect(await screen.findByRole("alert")).toHaveTextContent(S.loadFailed("boards: database is locked"));
  await new Promise((resolve) => setTimeout(resolve, 30));
  expect(gets()).toEqual(["b3"]);
  await user.click(screen.getByRole("button", { name: S.retry }));
  expect(await heading()).toHaveTextContent("Gamma");
  expect(screen.queryByRole("alert")).toBeNull();
});

test("a list that cannot be read reads no board and keeps the tab's board for later", async () => {
  fakeBoardStore(THREE());
  vi.mocked(ipc.boardsList).mockRejectedValue({ kind: "io", message: "boards: database is locked" });
  show("b2");
  expect(await screen.findByRole("alert")).toHaveTextContent(S.listFailed("boards: database is locked"));
  expect(ipc.boardGet).not.toHaveBeenCalled();
  expect(tab().boardId).toBe("b2");
  expect(notice()).not.toContain(S.missing);
});

test("a stored name is text, cut with its tooltip, in the heading and as the tab's title", async () => {
  const markup = '<img src=x onerror="window.pwned=1">';
  fakeBoardStore([testBoard("b1", markup, { widgets: [testWidget("w1", { refreshSecs: 0.0001 })] })]);
  const { container } = show("b1");
  const h = await heading();
  expect(h).toHaveTextContent(markup);
  expect(container.querySelector("img")).toBeNull();
  expect(h).toHaveClass("truncate");
  expect(h).toHaveAttribute(TIP_ATTR, markup);
  expect(h).toHaveAttribute(TIP_OVERFLOW_ATTR);
  expect(tab().title).toBe(markup);
});

test.each([
  ["the capability is off (every driver until it ships)", { capabilities: sqlCapabilities("postgres") }],
  ["the workspace has not reported its capabilities", { capabilities: undefined }],
  ["MongoDB", { dialect: null, kind: "mongoDb" as const, capabilities: { ...documentCapabilities, boards: true } }],
  ["Redis", { dialect: null, kind: "redis" as const, capabilities: { ...keyValueCapabilities, boards: true } }],
])("a restored board tab says boards are not available when %s: nothing is read, Close tab closes it", async (_what, over) => {
  const user = userEvent.setup();
  fakeBoardStore(THREE());
  show("b2", over);
  expect(screen.getByText(S.unavailable)).toBeInTheDocument();
  expect(screen.queryByRole("listbox")).toBeNull();
  expect(screen.queryByRole("button", { name: S.newBoard })).toBeNull();
  // Nothing of the widget edits either (Task 13 turns the capability on).
  expect(screen.queryByRole("button", { name: S.edit.addWidget })).toBeNull();
  expect(screen.queryByRole("button", { name: S.frame.actions })).toBeNull();
  await new Promise((resolve) => setTimeout(resolve, 10));
  expect(ipc.boardsList).not.toHaveBeenCalled();
  expect(ipc.boardGet).not.toHaveBeenCalled();
  expectNothingRan();
  // The tab's board is kept for a version (or a connection) that can show it.
  expect(tab().boardId).toBe("b2");

  await user.click(screen.getByRole("button", { name: S.closeTab }));
  expect(screen.getByText("tab closed")).toBeInTheDocument();
  expect(useWorkspaces.getState().workspaces[0].tabs.map((t) => t.id)).toEqual(["q1"]);
});
