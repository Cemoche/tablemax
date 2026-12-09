import { configure, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import { TIP_ATTR, TIP_OVERFLOW_ATTR } from "../../lib/tooltip";
import type { Board, BoardSummary } from "../../lib/types";
import { fakeBoardStore, testBoard, testWidget } from "../../test/boards";
import { BoardList } from "./BoardList";
import { MAX_NAME_CHARS, MAX_WIDGETS } from "./limits";
import { MAX_BOARDS_LISTED } from "./useBoardDocument";

vi.mock("../../lib/ipc");
// Each step waits on several reads in a row: the default second is short on a busy machine.
configure({ asyncUtilTimeout: 5000 });

const S = strings.boards;

/** The list as its tab uses it: the board picked is the one selected. */
function Harness({ initial = null, onSelect }: { initial?: string | null; onSelect?: (b: BoardSummary | null) => void }) {
  const [selected, setSelected] = useState<string | null>(initial);
  return (
    <BoardList
      connectionId="c1"
      selectedId={selected}
      onSelect={(b) => {
        setSelected(b?.id ?? null);
        onSelect?.(b);
      }}
    />
  );
}

const THREE = (): Board[] => [
  testBoard("b2", "Sales", { widgets: [testWidget("w1"), testWidget("w2")], updatedAt: 300 }),
  testBoard("b1", "Board 2", { updatedAt: 200 }),
  testBoard("b3", "board 10", { widgets: [testWidget("w3")], updatedAt: 100 }),
  testBoard("x1", "Elsewhere", { connectionId: "c2" }),
];

const options = () => screen.getAllByRole("option");
const names = () => options().map((o) => o.firstElementChild?.textContent);
const option = (name: string) => screen.getByRole("option", { name: new RegExp(`^${name}`) });
const ready = () => screen.findByRole("listbox", { name: S.listboxLabel });

beforeEach(() => {
  vi.resetAllMocks();
});

test("lists_boards_by_name", async () => {
  fakeBoardStore(THREE());
  render(<Harness initial="b2" />);
  await ready();
  expect(ipc.boardsList).toHaveBeenCalledWith("c1");
  // By name, numbers by value, whatever order the store gives; another connection's is not there.
  expect(names()).toEqual(["Board 2", "board 10", "Sales"]);
  expect(option("Sales")).toHaveAttribute("aria-selected", "true");
  expect(option("Board 2")).toHaveAttribute("aria-selected", "false");
  expect(within(option("Sales")).getByText(S.widgetCount(2))).toBeInTheDocument();
  expect(within(option("board 10")).getByText(S.widgetCount(1))).toBeInTheDocument();
  // Read as two parts ("Board 2, 0 widgets"), not run together.
  expect(option("Board 2")).toHaveAccessibleName(S.rowLabel("Board 2", S.widgetCount(0)));
  // The section and its listbox have their own names.
  expect(screen.getByRole("region", { name: S.listLabel })).toContainElement(screen.getByRole("listbox", { name: S.listboxLabel }));
  expect(S.listboxLabel).not.toBe(S.listLabel);
  // The count is in --text-2 on the list's background only: in --text on the selected row,
  // and on a hovered one (4.5:1, tokens.test.ts).
  const count = (name: string) => option(name).lastElementChild as HTMLElement;
  expect(count("Sales")).toHaveClass("text-text");
  expect(count("Sales")).not.toHaveClass("text-text-2");
  expect(count("Board 2")).toHaveClass("text-text-2", "group-hover:text-text");
  expect(option("Board 2")).toHaveClass("group", "hover:bg-seg-sel");
  expect(option("Sales")).toHaveClass("bg-sel");
  // Listing reads no board and runs nothing.
  expect(ipc.boardGet).not.toHaveBeenCalled();
  expect(ipc.boardSessionOpen).not.toHaveBeenCalled();
  expect(ipc.boardQuery).not.toHaveBeenCalled();
});

test("the list is one Tab stop; arrows, Home and End move the focus, Enter or Space shows the board", async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  fakeBoardStore(THREE());
  render(<Harness initial="b3" onSelect={onSelect} />);
  await ready();
  // One stop: the board shown.
  expect(options().filter((o) => o.tabIndex === 0)).toEqual([option("board 10")]);
  option("board 10").focus();
  await user.keyboard("{ArrowDown}");
  expect(option("Sales")).toHaveFocus();
  // Moving the focus shows nothing yet.
  expect(onSelect).not.toHaveBeenCalled();
  await user.keyboard("{ArrowDown}");
  expect(option("Board 2")).toHaveFocus();
  await user.keyboard("{End}");
  expect(option("Sales")).toHaveFocus();
  await user.keyboard("{Home}");
  expect(option("Board 2")).toHaveFocus();
  await user.keyboard("{ArrowUp}");
  expect(option("Sales")).toHaveFocus();
  // The focused row is now the list's stop.
  expect(options().filter((o) => o.tabIndex === 0)).toEqual([option("Sales")]);

  await user.keyboard("{Enter}");
  expect(onSelect).toHaveBeenLastCalledWith(expect.objectContaining({ id: "b2", name: "Sales" }));
  expect(option("Sales")).toHaveAttribute("aria-selected", "true");
  await user.keyboard("{Home}{ }");
  expect(onSelect).toHaveBeenLastCalledWith(expect.objectContaining({ id: "b1" }));
  await user.click(option("board 10"));
  expect(onSelect).toHaveBeenLastCalledWith(expect.objectContaining({ id: "b3" }));
});

test("an empty list says so, with New Board; Rename, Duplicate and Delete are off with their reason", async () => {
  const user = userEvent.setup();
  fakeBoardStore([]);
  render(<Harness />);
  expect(await screen.findByText(S.empty)).toBeInTheDocument();
  expect(screen.queryByRole("listbox")).toBeNull();
  for (const label of [S.rename, S.duplicate, S.delete]) {
    const button = screen.getByRole("button", { name: label });
    expect(button).toHaveAttribute("aria-disabled", "true");
    expect(button).toHaveAttribute(TIP_ATTR, S.selectFirst);
    await user.click(button);
  }
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(ipc.boardSave).not.toHaveBeenCalled();
  expect(screen.getByRole("button", { name: S.newBoard })).not.toHaveAttribute("aria-disabled");
});

test("a list that cannot be read says why and is read again only when asked", async () => {
  const user = userEvent.setup();
  const boards = fakeBoardStore(THREE());
  vi.mocked(ipc.boardsList).mockRejectedValueOnce({ kind: "io", message: "boards: database is locked" });
  const onBoards = vi.fn();
  render(<BoardList connectionId="c1" selectedId={null} onSelect={vi.fn()} onBoards={onBoards} />);
  expect(await screen.findByRole("alert")).toHaveTextContent(S.listFailed("boards: database is locked"));
  expect(onBoards).toHaveBeenLastCalledWith(null);
  expect(ipc.boardsList).toHaveBeenCalledTimes(1);
  // New Board creates nothing on a list it could not read.
  vi.mocked(ipc.boardsList).mockRejectedValueOnce({ kind: "io", message: "boards: database is locked" });
  await user.click(screen.getByRole("button", { name: S.newBoard }));
  await waitFor(() => expect(ipc.boardsList).toHaveBeenCalledTimes(2));
  expect(ipc.boardSave).not.toHaveBeenCalled();

  await user.click(screen.getByRole("button", { name: S.retry }));
  await ready();
  expect(names()).toEqual(["Board 2", "board 10", "Sales"]);
  expect(onBoards).toHaveBeenLastCalledWith(expect.arrayContaining([expect.objectContaining({ id: "b1" })]));
  expect(boards.size).toBe(4);
});

test("new_board_gets_a_unique_name", async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  const boards = fakeBoardStore([testBoard("b1", "Board 1"), testBoard("b2", "Board 3"), testBoard("x", "Board 2", { connectionId: "c2" })]);
  render(<Harness onSelect={onSelect} />);
  await ready();
  await user.click(screen.getByRole("button", { name: S.newBoard }));
  // "Board 2" is free on this connection (another connection's boards do not count).
  await waitFor(() => expect(names()).toEqual(["Board 1", "Board 2", "Board 3"]));
  expect(vi.mocked(ipc.boardSave).mock.calls[0][0]).toEqual({
    id: "",
    connectionId: "c1",
    name: "Board 2",
    version: 1,
    locked: false,
    widgets: [],
    updatedAt: 0,
  });
  // Shown at once, and announced.
  expect(onSelect).toHaveBeenLastCalledWith(expect.objectContaining({ id: "new-1", name: "Board 2" }));
  expect(option("Board 2")).toHaveAttribute("aria-selected", "true");
  expect(screen.getByRole("status")).toHaveTextContent(S.created("Board 2"));

  await user.click(screen.getByRole("button", { name: S.newBoard }));
  await waitFor(() => expect(names()).toEqual(["Board 1", "Board 2", "Board 3", "Board 4"]));
  expect(boards.get("new-2")?.name).toBe("Board 4");
});

test("a board made elsewhere meanwhile is seen before the new name is chosen", async () => {
  const user = userEvent.setup();
  const boards = fakeBoardStore([testBoard("b1", "Board 1")]);
  render(<Harness />);
  await ready();
  // Another workspace of the connection adds "Board 2".
  boards.set("b2", testBoard("b2", "Board 2"));
  await user.click(screen.getByRole("button", { name: S.newBoard }));
  await waitFor(() => expect(names()).toEqual(["Board 1", "Board 2", "Board 3"]));
});

test("rename_validates_and_saves", async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  const boards = fakeBoardStore(THREE());
  render(<Harness initial="b2" onSelect={onSelect} />);
  await ready();
  await user.click(screen.getByRole("button", { name: S.rename }));
  const field = screen.getByRole("textbox", { name: S.renameLabel });
  expect(field).toHaveFocus();
  expect(field).toHaveValue("Sales");
  expect(field).toHaveAttribute("maxlength", String(MAX_NAME_CHARS));

  // Empty: refused, with a message, and the field stays.
  await user.clear(field);
  await user.keyboard("{Enter}");
  expect(screen.getByRole("alert")).toHaveTextContent(S.nameEmpty);
  expect(field).toHaveAttribute("aria-invalid", "true");
  expect(field).toHaveAccessibleDescription(S.nameEmpty);
  // Another board's name: refused too.
  await user.type(field, "  Board 2 ");
  expect(screen.queryByRole("alert")).toBeNull();
  await user.keyboard("{Enter}");
  expect(screen.getByRole("alert")).toHaveTextContent(S.nameTaken("Board 2"));
  expect(ipc.boardSave).not.toHaveBeenCalled();

  await user.clear(field);
  await user.type(field, " Revenue {Enter}");
  await waitFor(() => expect(names()).toEqual(["Board 2", "board 10", "Revenue"]));
  // The whole board is saved under its new name (trimmed), on the version just read.
  expect(ipc.boardGet).toHaveBeenCalledWith("b2");
  expect(vi.mocked(ipc.boardSave).mock.calls[0][0]).toMatchObject({ id: "b2", name: "Revenue", updatedAt: 300 });
  expect(vi.mocked(ipc.boardSave).mock.calls[0][0].widgets).toHaveLength(2);
  expect(boards.get("b2")?.name).toBe("Revenue");
  expect(screen.getByRole("status")).toHaveTextContent(S.renamed("Revenue"));
  // The board shown was renamed: its tab is told (new name, new version).
  expect(onSelect).toHaveBeenLastCalledWith(expect.objectContaining({ id: "b2", name: "Revenue" }));
  // The keyboard gets the row back.
  await waitFor(() => expect(option("Revenue")).toHaveFocus());
});

test("F2 renames the focused row in place; Escape and an unchanged name save nothing", async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  fakeBoardStore(THREE());
  render(<Harness initial="b2" onSelect={onSelect} />);
  await ready();
  option("Board 2").focus();
  await user.keyboard("{F2}");
  const field = screen.getByRole("textbox", { name: S.renameLabel });
  expect(field).toHaveValue("Board 2");
  await user.type(field, " again{Escape}");
  expect(screen.queryByRole("textbox")).toBeNull();
  await waitFor(() => expect(option("Board 2")).toHaveFocus());

  await user.keyboard("{F2}{Enter}");
  expect(screen.queryByRole("textbox")).toBeNull();
  expect(ipc.boardSave).not.toHaveBeenCalled();
  // Not the board shown: its rename tells the tab nothing.
  await user.keyboard("{F2}");
  await user.clear(screen.getByRole("textbox", { name: S.renameLabel }));
  await user.keyboard("Costs{Enter}");
  await waitFor(() => expect(names()).toEqual(["board 10", "Costs", "Sales"]));
  expect(onSelect).not.toHaveBeenCalled();
});

test("a rename the store refuses, or that finds the board changed elsewhere, is said, not swallowed", async () => {
  const user = userEvent.setup();
  const boards = fakeBoardStore(THREE());
  render(<Harness initial="b2" />);
  await ready();
  // Refused by the backend (a control character, a name taken meanwhile…).
  vi.mocked(ipc.boardSave).mockRejectedValueOnce({ kind: "invalid", message: "the board name holds a control character" });
  await user.click(screen.getByRole("button", { name: S.rename }));
  await user.type(screen.getByRole("textbox", { name: S.renameLabel }), "!{Enter}");
  expect(await screen.findByRole("alert")).toHaveTextContent(S.actionFailed("the board name holds a control character"));
  expect(names()).toEqual(["Board 2", "board 10", "Sales"]);

  // Saved elsewhere between the read and the save: `changed`, the stored board stays.
  const stored = { ...(boards.get("b2") as Board), name: "Sales EU", updatedAt: 999 };
  vi.mocked(ipc.boardSave).mockImplementationOnce(async () => {
    boards.set("b2", stored);
    return { t: "changed", v: stored };
  });
  await user.click(screen.getByRole("button", { name: S.rename }));
  await user.type(screen.getByRole("textbox", { name: S.renameLabel }), " 2{Enter}");
  await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(S.changedElsewhere));
  expect(names()).toEqual(["Board 2", "board 10", "Sales EU"]);
  expect(screen.queryByRole("alert")).toBeNull();
});

test("duplicate_copies_widgets_with_new_ids", async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  const boards = fakeBoardStore([
    testBoard("b1", "Sales", { locked: true, widgets: [testWidget("w1", { sql: "select 1" }), testWidget("w2", { sql: "select 2", refreshSecs: 60 })] }),
    testBoard("b2", "Sales copy"),
  ]);
  render(<Harness initial="b1" onSelect={onSelect} />);
  await ready();
  await user.click(screen.getByRole("button", { name: S.duplicate }));
  // "Sales copy" is taken: the next free name.
  await waitFor(() => expect(names()).toEqual(["Sales", "Sales copy", "Sales copy 2"]));
  const copy = boards.get("new-1") as Board;
  expect(copy).toMatchObject({ name: "Sales copy 2", connectionId: "c1", locked: true });
  expect(copy.widgets.map((w) => [w.sql, w.refreshSecs])).toEqual([["select 1", null], ["select 2", 60]]);
  const ids = copy.widgets.map((w) => w.id);
  expect(new Set([...ids, "w1", "w2"]).size).toBe(4);
  // The source is untouched; the copy is shown and announced.
  expect(boards.get("b1")?.widgets.map((w) => w.id)).toEqual(["w1", "w2"]);
  expect(onSelect).toHaveBeenLastCalledWith(expect.objectContaining({ id: "new-1" }));
  expect(screen.getByRole("status")).toHaveTextContent(S.duplicated("Sales copy 2"));
});

test("the copy of a board with the longest name still fits a board name", async () => {
  const user = userEvent.setup();
  const long = "n".repeat(MAX_NAME_CHARS);
  const boards = fakeBoardStore([testBoard("b1", long)]);
  render(<Harness initial="b1" />);
  await ready();
  await user.click(screen.getByRole("button", { name: S.duplicate }));
  await waitFor(() => expect(options()).toHaveLength(2));
  const name = boards.get("new-1")?.name as string;
  expect(name).toHaveLength(MAX_NAME_CHARS);
  expect(name.endsWith(S.copyName("", 1))).toBe(true);
});

test("delete_asks_then_removes", async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  const boards = fakeBoardStore(THREE());
  render(<Harness initial="b3" onSelect={onSelect} />);
  await ready();
  await user.click(screen.getByRole("button", { name: S.delete }));
  const dialog = screen.getByRole("dialog", { name: S.deleteTitle });
  expect(dialog).toHaveTextContent(S.deleteBody("board 10", 1));
  // Cancel has the focus and deletes nothing; the focus goes back to the button.
  expect(within(dialog).getByRole("button", { name: S.cancel })).toHaveFocus();
  await user.keyboard("{Enter}");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(ipc.boardDelete).not.toHaveBeenCalled();
  expect(screen.getByRole("button", { name: S.delete })).toHaveFocus();

  await user.click(screen.getByRole("button", { name: S.delete }));
  await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: S.deleteConfirm }));
  await waitFor(() => expect(names()).toEqual(["Board 2", "Sales"]));
  expect(ipc.boardDelete).toHaveBeenCalledWith("b3");
  expect(boards.has("b3")).toBe(false);
  // The board after it is shown, and the deletion announced.
  expect(onSelect).toHaveBeenLastCalledWith(expect.objectContaining({ id: "b2", name: "Sales" }));
  expect(screen.getByRole("status")).toHaveTextContent(S.deleted("board 10"));
});

test("Delete on a row asks for that row; the last board leaves the empty state and no board shown", async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  fakeBoardStore([testBoard("b1", "Alpha"), testBoard("b2", "Beta")]);
  render(<Harness initial="b1" onSelect={onSelect} />);
  await ready();
  // Not the board shown: deleting it changes nothing of what the tab shows.
  option("Beta").focus();
  await user.keyboard("{Delete}");
  await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: S.deleteConfirm }));
  await waitFor(() => expect(names()).toEqual(["Alpha"]));
  expect(onSelect).not.toHaveBeenCalled();
  // The focus does not fall to the page: the neighbour takes it.
  await waitFor(() => expect(option("Alpha")).toHaveFocus());

  await user.keyboard("{Delete}");
  await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: S.deleteConfirm }));
  expect(await screen.findByText(S.empty)).toBeInTheDocument();
  expect(onSelect).toHaveBeenLastCalledWith(null);
});

test("a delete that fails is said and the list read again", async () => {
  const user = userEvent.setup();
  fakeBoardStore(THREE());
  vi.mocked(ipc.boardDelete).mockRejectedValueOnce({ kind: "io", message: "boards: disk full" });
  render(<Harness initial="b2" />);
  await ready();
  await user.click(screen.getByRole("button", { name: S.delete }));
  await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: S.deleteConfirm }));
  expect(await screen.findByRole("alert")).toHaveTextContent(S.actionFailed("boards: disk full"));
  expect(names()).toEqual(["Board 2", "board 10", "Sales"]);
  expect(option("Sales")).toHaveAttribute("aria-selected", "true");
});

test("one change at a time: a second New Board while the first is saved is dropped", async () => {
  const user = userEvent.setup();
  const boards = fakeBoardStore([]);
  const save = vi.mocked(ipc.boardSave).getMockImplementation() as typeof ipc.boardSave;
  let release!: () => void;
  vi.mocked(ipc.boardSave).mockImplementationOnce(async (b) => {
    await new Promise<void>((resolve) => (release = resolve));
    return save(b);
  });
  render(<Harness />);
  await screen.findByText(S.empty);
  const button = screen.getByRole("button", { name: S.newBoard });
  await user.click(button);
  await waitFor(() => expect(ipc.boardSave).toHaveBeenCalledTimes(1));
  expect(button).toHaveAttribute("aria-disabled", "true");
  await user.click(button);
  release();
  await waitFor(() => expect(names()).toEqual(["Board 1"]));
  expect(ipc.boardSave).toHaveBeenCalledTimes(1);
  expect(boards.size).toBe(1);
});

test("stored names and counts are not trusted: text only, cut with a tooltip, counts bounded", async () => {
  const markup = '<img src=x onerror="window.pwned=1"><b>bold</b>';
  const long = "L".repeat(MAX_NAME_CHARS * 4);
  vi.mocked(ipc.boardsList).mockResolvedValue([
    { id: "b1", name: markup, widgetCount: 1e9, updatedAt: 1 },
    { id: "b2", name: long, widgetCount: -7, updatedAt: 2 },
    { id: "b3", name: "", widgetCount: Number.NaN, updatedAt: 3 },
    { id: "b4", name: { toString: () => "object" }, widgetCount: "12", updatedAt: 4 },
    { id: "b1", name: "same id", widgetCount: 1, updatedAt: 5 },
    "junk",
  ] as never);
  const { container } = render(<Harness />);
  await ready();
  expect(options()).toHaveLength(4);
  // Markup in a name is text, never elements.
  expect(container.querySelector("img, b")).toBeNull();
  const hostile = screen.getByText(markup);
  expect(hostile).toHaveClass("truncate");
  expect(hostile).toHaveAttribute(TIP_ATTR, markup);
  expect(hostile).toHaveAttribute(TIP_OVERFLOW_ATTR);
  expect(within(hostile.closest("li") as HTMLElement).getByText(S.widgetCount(MAX_WIDGETS))).toBeInTheDocument();
  // A name longer than a board name can be is cut; one that is empty or not text has a stand-in.
  expect(screen.getByText("L".repeat(MAX_NAME_CHARS))).toBeInTheDocument();
  expect(screen.getAllByText(S.unnamed)).toHaveLength(2);
  expect(screen.getAllByText(S.widgetCount(0))).toHaveLength(3);
});

test("the list is read again when its tab says the board shown was saved", async () => {
  const boards = fakeBoardStore(THREE());
  const { rerender } = render(<BoardList connectionId="c1" selectedId="b2" onSelect={vi.fn()} reloadKey={0} />);
  await ready();
  boards.set("b2", { ...(boards.get("b2") as Board), name: "Sales 2027" });
  rerender(<BoardList connectionId="c1" selectedId="b2" onSelect={vi.fn()} reloadKey={1} />);
  await waitFor(() => expect(names()).toEqual(["Board 2", "board 10", "Sales 2027"]));
});

/** The next `boards_list` answers when the test says so. */
function holdNextList() {
  const list = vi.mocked(ipc.boardsList).getMockImplementation() as typeof ipc.boardsList;
  let release!: () => void;
  const held = new Promise<void>((resolve) => (release = resolve));
  vi.mocked(ipc.boardsList).mockImplementationOnce(async (c) => {
    await held;
    return list(c);
  });
  return () => release();
}

test("New Board whose list read is overtaken by a newer read still shows the board: overtaken is not failed", async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  fakeBoardStore(THREE());
  const view = (key: number) => <BoardList connectionId="c1" selectedId="b2" onSelect={onSelect} reloadKey={key} />;
  const { rerender } = render(view(0));
  await ready();
  // New Board reads the list (to choose the name), saves, then reads it again: that read is held.
  const list = vi.mocked(ipc.boardsList).getMockImplementation() as typeof ipc.boardsList;
  let release!: () => void;
  const held = new Promise<void>((resolve) => (release = resolve));
  vi.mocked(ipc.boardsList)
    .mockImplementationOnce(list)
    .mockImplementationOnce(async (c) => {
      await held;
      return list(c);
    });
  await user.click(screen.getByRole("button", { name: S.newBoard }));
  await waitFor(() => expect(ipc.boardSave).toHaveBeenCalledTimes(1));
  await waitFor(() => expect(ipc.boardsList).toHaveBeenCalledTimes(3));
  // The tab asks for another read meanwhile (the board shown was saved): it overtakes the held one.
  rerender(view(1));
  await waitFor(() => expect(ipc.boardsList).toHaveBeenCalledTimes(4));
  release();
  await waitFor(() => expect(onSelect).toHaveBeenCalledWith(expect.objectContaining({ id: "new-1", name: "Board 1" })));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.getByRole("status")).toHaveTextContent(S.created("Board 1"));
  expect(names()).toEqual(["Board 1", "Board 2", "board 10", "Sales"]);
});

test("a rename whose list read is overtaken still tells the tab to read its board again", async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  fakeBoardStore(THREE());
  const view = (key: number) => <BoardList connectionId="c1" selectedId="b2" onSelect={onSelect} reloadKey={key} />;
  const { rerender } = render(view(0));
  await ready();
  const release = holdNextList();
  await user.click(screen.getByRole("button", { name: S.rename }));
  const field = screen.getByRole("textbox", { name: S.renameLabel });
  await user.clear(field);
  await user.type(field, "Revenue{Enter}");
  await waitFor(() => expect(ipc.boardSave).toHaveBeenCalledTimes(1));
  await waitFor(() => expect(ipc.boardsList).toHaveBeenCalledTimes(2));
  rerender(view(1));
  await waitFor(() => expect(ipc.boardsList).toHaveBeenCalledTimes(3));
  release();
  await waitFor(() => expect(onSelect).toHaveBeenCalledWith(expect.objectContaining({ id: "b2", name: "Revenue" })));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.getByRole("status")).toHaveTextContent(S.renamed("Revenue"));
});

test("a rename saved while the list cannot be read again still tells the tab, and the list says why it is not there", async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  fakeBoardStore(THREE());
  render(<BoardList connectionId="c1" selectedId="b2" onSelect={onSelect} />);
  await ready();
  vi.mocked(ipc.boardsList).mockRejectedValueOnce({ kind: "io", message: "boards: database is locked" });
  await user.click(screen.getByRole("button", { name: S.rename }));
  const field = screen.getByRole("textbox", { name: S.renameLabel });
  await user.clear(field);
  await user.type(field, "Revenue{Enter}");
  await waitFor(() => expect(onSelect).toHaveBeenCalledWith(expect.objectContaining({ id: "b2", name: "Revenue" })));
  expect(screen.getByRole("alert")).toHaveTextContent(S.listFailed("boards: database is locked"));
});

test("more boards than the list draws: the rows are cut and say so, names stay unique over all of them, a new board past the cut is shown", async () => {
  const user = userEvent.setup();
  const onSelect = vi.fn();
  // "Board 1" … "Board 502": New Board must not reuse a name it does not draw.
  const boards = fakeBoardStore(Array.from({ length: MAX_BOARDS_LISTED + 2 }, (_, i) => testBoard(`b${i + 1}`, `Board ${i + 1}`)));
  render(<Harness initial="b1" onSelect={onSelect} />);
  await ready();
  expect(options()).toHaveLength(MAX_BOARDS_LISTED);
  expect(screen.getByText(S.listCut(MAX_BOARDS_LISTED))).toBeInTheDocument();

  await user.click(screen.getByRole("button", { name: S.newBoard }));
  const name = `Board ${MAX_BOARDS_LISTED + 3}`;
  await waitFor(() => expect(onSelect).toHaveBeenLastCalledWith(expect.objectContaining({ id: "new-1", name })));
  expect(boards.get("new-1")?.name).toBe(name);
  expect(screen.queryByRole("alert")).toBeNull();
  // It sorts past the cut: its row is drawn all the same, selected.
  expect(options()).toHaveLength(MAX_BOARDS_LISTED + 1);
  expect(option(name)).toHaveAttribute("aria-selected", "true");
});
