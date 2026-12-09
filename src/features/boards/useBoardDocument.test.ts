import { act, renderHook, waitFor } from "@testing-library/react";
import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { Board, BoardSaveOutcome, Widget } from "../../lib/types";
import { useBoardDocs } from "../../stores/boardDocs";
import { MAX_NAME_CHARS, MAX_SQL_BYTES, MAX_WIDGETS } from "./limits";
import {
  MAX_BOARDS_LISTED,
  isBoardProblem,
  listedRows,
  readBoard,
  readSummaries,
  refreshChoice,
  useBoardDocument,
} from "./useBoardDocument";

vi.mock("../../lib/ipc");

const widget = (id: string, over: Partial<Widget> = {}): Widget => ({
  id,
  title: `Widget ${id}`,
  kind: "value",
  sql: "select 1",
  refreshSecs: 60,
  layout: { x: 0, y: 0, w: 3, h: 2 },
  options: { labelColumn: null, valueColumns: [], xAxis: "column" },
  ...over,
});

const board = (over: Partial<Board> = {}): Board => ({
  id: "b1",
  connectionId: "c1",
  name: "Sales",
  version: 1,
  locked: false,
  widgets: [widget("w1")],
  updatedAt: 100,
  ...over,
});

/** A save whose answer the test gives when it wants. */
function pendingSave() {
  let resolve!: (outcome: BoardSaveOutcome) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<BoardSaveOutcome>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

beforeEach(() => {
  vi.resetAllMocks();
  useBoardDocs.setState({ tabs: {} });
  vi.mocked(ipc.boardGet).mockResolvedValue(board());
});

/** The hook as a board tab mounts it: the document is the tab's (`tabId`), not the hook's. */
async function loaded(boardId: string | null = "b1", tabId = "t1") {
  const hook = renderHook(({ id }: { id: string | null }) => useBoardDocument(tabId, "c1", id), {
    initialProps: { id: boardId },
  });
  await waitFor(() => expect(hook.result.current.loading).toBe(false));
  return hook;
}

test("reads the board by id, and nothing without one", async () => {
  const { result, rerender } = await loaded();
  expect(ipc.boardGet).toHaveBeenCalledWith("b1");
  expect(result.current).toMatchObject({ board: board(), error: null, notice: null });

  rerender({ id: null });
  expect(result.current).toMatchObject({ board: null, loading: false, error: null });
  expect(ipc.boardGet).toHaveBeenCalledTimes(1);
});

test("the render that names another board shows nothing of the last one", async () => {
  const { result, rerender } = await loaded();
  vi.mocked(ipc.boardGet).mockReturnValue(new Promise(() => {}));
  rerender({ id: "b2" });
  expect(result.current).toMatchObject({ board: null, loading: true, error: null });
});

test("saves_are_serialized_latest_wins", async () => {
  const { result } = await loaded();
  const first = pendingSave();
  const second = pendingSave();
  vi.mocked(ipc.boardSave).mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);

  act(() => result.current.update((b) => ({ ...b, locked: true })));
  // Shown at once, sent once.
  expect(result.current.board?.locked).toBe(true);
  expect(ipc.boardSave).toHaveBeenCalledTimes(1);
  expect(vi.mocked(ipc.boardSave).mock.calls[0][0]).toMatchObject({ locked: true, name: "Sales", updatedAt: 100 });

  // Two more changes while that save is in flight: nothing is sent yet.
  act(() => result.current.update((b) => ({ ...b, name: "Sales 2" })));
  act(() => result.current.update((b) => ({ ...b, name: "Sales 3" })));
  expect(result.current.board?.name).toBe("Sales 3");
  expect(ipc.boardSave).toHaveBeenCalledTimes(1);

  // The first save ends: one more save, with the latest state on the version just stored.
  await act(async () => first.resolve({ t: "saved", v: board({ locked: true, updatedAt: 200 }) }));
  expect(ipc.boardSave).toHaveBeenCalledTimes(2);
  expect(vi.mocked(ipc.boardSave).mock.calls[1][0]).toMatchObject({ locked: true, name: "Sales 3", updatedAt: 200 });
  expect(result.current.board?.name).toBe("Sales 3");

  await act(async () => second.resolve({ t: "saved", v: board({ locked: true, name: "Sales 3", updatedAt: 300 }) }));
  expect(ipc.boardSave).toHaveBeenCalledTimes(2);
  expect(result.current).toMatchObject({ board: { name: "Sales 3", locked: true, updatedAt: 300 }, error: null, notice: null });
});

test("changed_outcome_reloads_with_notice", async () => {
  const { result } = await loaded();
  const stored = board({ name: "Renamed elsewhere", widgets: [widget("w1"), widget("w2")], updatedAt: 500 });
  vi.mocked(ipc.boardSave).mockResolvedValue({ t: "changed", v: stored });
  await act(async () => result.current.update((b) => ({ ...b, locked: true })));
  // The stored version replaces the local change, and it is said (not swallowed).
  expect(result.current.board).toEqual(stored);
  expect(result.current.notice).toBe(strings.boards.changedElsewhere);
  expect(result.current.error).toBeNull();

  // The next change is made on that version, and takes the notice away.
  vi.mocked(ipc.boardSave).mockResolvedValue({ t: "saved", v: { ...stored, locked: true, updatedAt: 600 } });
  await act(async () => result.current.update((b) => ({ ...b, locked: true })));
  expect(vi.mocked(ipc.boardSave).mock.lastCall?.[0]).toMatchObject({ name: "Renamed elsewhere", updatedAt: 500, locked: true });
  expect(result.current.notice).toBeNull();
});

test("a change waiting behind a save that comes back changed is dropped with it", async () => {
  const { result } = await loaded();
  const first = pendingSave();
  vi.mocked(ipc.boardSave).mockReturnValueOnce(first.promise);
  act(() => result.current.update((b) => ({ ...b, locked: true })));
  act(() => result.current.update((b) => ({ ...b, name: "Mine" })));
  const stored = board({ name: "Theirs", updatedAt: 500 });
  await act(async () => first.resolve({ t: "changed", v: stored }));
  expect(ipc.boardSave).toHaveBeenCalledTimes(1);
  expect(result.current.board).toEqual(stored);
  expect(result.current.notice).toBe(strings.boards.changedElsewhere);
});

test("failed_save_reverts_and_alerts", async () => {
  const { result } = await loaded();
  vi.mocked(ipc.boardSave).mockRejectedValue({ kind: "invalid", message: "the board name is empty" });
  await act(async () => result.current.update((b) => ({ ...b, name: "" })));
  // Back to the last saved version, with the reason (BoardTab shows it in role="alert").
  expect(result.current.board).toEqual(board());
  expect(result.current.error).toEqual({ kind: "invalid", message: "the board name is empty" });

  // The next change starts from the saved version and clears the error.
  vi.mocked(ipc.boardSave).mockResolvedValue({ t: "saved", v: board({ locked: true, updatedAt: 200 }) });
  await act(async () => result.current.update((b) => ({ ...b, locked: true })));
  expect(vi.mocked(ipc.boardSave).mock.lastCall?.[0]).toMatchObject({ name: "Sales", locked: true, updatedAt: 100 });
  expect(result.current).toMatchObject({ board: { locked: true, updatedAt: 200 }, error: null });
});

test("a board that is gone, another connection's or unreadable gives an error and no board, without a retry", async () => {
  vi.mocked(ipc.boardGet).mockRejectedValue({ kind: "notFound", message: "board b1 not found" });
  const gone = await loaded();
  expect(gone.result.current).toMatchObject({ board: null, error: { kind: "notFound" } });
  expect(isBoardProblem(gone.result.current.error)).toBe(false);
  gone.unmount();

  // (Another tab each time: a tab that already failed to read a board does not try again.)
  vi.mocked(ipc.boardGet).mockResolvedValue(board({ connectionId: "c2" }));
  const foreign = await loaded("b1", "t2");
  expect(foreign.result.current).toMatchObject({ board: null, error: { kind: "invalid", message: strings.boards.foreign } });
  expect(isBoardProblem(foreign.result.current.error)).toBe(true);
  foreign.unmount();

  vi.mocked(ipc.boardGet).mockResolvedValue({ id: "b1", connectionId: "c1", widgets: "DROP TABLE" } as never);
  const unreadable = await loaded("b1", "t3");
  expect(unreadable.result.current).toMatchObject({ board: null, error: { message: strings.boards.unreadable } });
  // One read each: an error is never tried again by itself.
  expect(ipc.boardGet).toHaveBeenCalledTimes(3);
  // `update` without a board does nothing.
  act(() => unreadable.result.current.update((b) => ({ ...b, locked: true })));
  expect(ipc.boardSave).not.toHaveBeenCalled();

  // Asked again by the user.
  vi.mocked(ipc.boardGet).mockResolvedValue(board());
  act(() => unreadable.result.current.reload());
  await waitFor(() => expect(unreadable.result.current.board).toEqual(board()));
});

test("a save that ends after the hook shows another board changes nothing shown, and still sends what waited", async () => {
  const { result, rerender } = await loaded();
  const first = pendingSave();
  vi.mocked(ipc.boardSave).mockReturnValueOnce(first.promise).mockResolvedValue({ t: "saved", v: board({ updatedAt: 300 }) });
  act(() => result.current.update((b) => ({ ...b, locked: true })));
  act(() => result.current.update((b) => ({ ...b, name: "Kept" })));
  vi.mocked(ipc.boardGet).mockResolvedValue(board({ id: "b2", name: "Other" }));
  rerender({ id: "b2" });
  await waitFor(() => expect(result.current.board?.id).toBe("b2"));
  await act(async () => first.resolve({ t: "saved", v: board({ locked: true, updatedAt: 200 }) }));
  // The change made before leaving is not lost.
  expect(vi.mocked(ipc.boardSave).mock.calls[1][0]).toMatchObject({ id: "b1", name: "Kept", updatedAt: 200 });
  expect(result.current.board).toMatchObject({ id: "b2", name: "Other" });
});

test("a remount shows the tab's board at once and reads nothing, whatever it was doing", async () => {
  const first = await loaded();
  first.unmount();
  const renders: Array<{ board: Board | null; loading: boolean }> = [];
  const again = renderHook(() => {
    const doc = useBoardDocument("t1", "c1", "b1");
    renders.push({ board: doc.board, loading: doc.loading });
    return doc;
  });
  // The first render already has it: no empty tab while a read comes back.
  expect(renders[0]).toEqual({ board: board(), loading: false });
  expect(again.result.current).toMatchObject({ board: board(), loading: false, error: null });
  await act(async () => {});
  expect(ipc.boardGet).toHaveBeenCalledTimes(1);

  // A board that could not be read is not read again by a remount either (the user asks).
  vi.mocked(ipc.boardGet).mockRejectedValue({ kind: "io", message: "database is locked" });
  const failed = await loaded("b9", "t2");
  expect(failed.result.current.error).toMatchObject({ kind: "io" });
  failed.unmount();
  const failedAgain = renderHook(() => useBoardDocument("t2", "c1", "b9"));
  await act(async () => {});
  expect(failedAgain.result.current).toMatchObject({ board: null, loading: false, error: { kind: "io" } });
  expect(ipc.boardGet).toHaveBeenCalledTimes(2);
});

test("a save in flight survives a remount: nothing is read, and the next change is saved on the stored version", async () => {
  const first = await loaded();
  const save = pendingSave();
  vi.mocked(ipc.boardSave).mockReturnValueOnce(save.promise);
  act(() => first.result.current.update((b) => ({ ...b, locked: true })));
  expect(first.result.current.saving).toBe(true);
  // The tab is left and shown again while the save is on the wire.
  first.unmount();
  const again = renderHook(() => useBoardDocument("t1", "c1", "b1"));
  expect(again.result.current).toMatchObject({ board: { locked: true, updatedAt: 100 }, saving: true, loading: false });
  await act(async () => {});
  // The version from before the save is never read back.
  expect(ipc.boardGet).toHaveBeenCalledTimes(1);

  await act(async () => save.resolve({ t: "saved", v: board({ locked: true, updatedAt: 200 }) }));
  expect(again.result.current).toMatchObject({ board: { locked: true, updatedAt: 200 }, saving: false, notice: null });

  // The next change is sent with the stored version's time: saved, not answered "changed".
  vi.mocked(ipc.boardSave).mockResolvedValue({ t: "saved", v: board({ locked: true, name: "Next", updatedAt: 300 }) });
  await act(async () => again.result.current.update((b) => ({ ...b, name: "Next" })));
  expect(vi.mocked(ipc.boardSave).mock.lastCall?.[0]).toMatchObject({ name: "Next", locked: true, updatedAt: 200 });
  expect(again.result.current).toMatchObject({ board: { name: "Next", updatedAt: 300 }, notice: null, error: null });
});

test("a reload asked while a save is in flight reads after the save, never the version before it", async () => {
  const { result } = await loaded();
  const save = pendingSave();
  vi.mocked(ipc.boardSave).mockReturnValueOnce(save.promise);
  act(() => result.current.update((b) => ({ ...b, locked: true })));
  act(() => result.current.reload());
  await act(async () => {});
  // Still the one read of the start: the reload waits for the save's answer.
  expect(ipc.boardGet).toHaveBeenCalledTimes(1);
  // The board stays on screen meanwhile.
  expect(result.current.board).toMatchObject({ locked: true });

  vi.mocked(ipc.boardGet).mockResolvedValue(board({ locked: true, updatedAt: 200 }));
  await act(async () => save.resolve({ t: "saved", v: board({ locked: true, updatedAt: 200 }) }));
  await waitFor(() => expect(ipc.boardGet).toHaveBeenCalledTimes(2));
  await waitFor(() => expect(result.current).toMatchObject({ board: { locked: true, updatedAt: 200 }, loading: false }));
});

test("another tab that shows a board while it is being saved reads it after the save", async () => {
  const { result } = await loaded();
  const save = pendingSave();
  vi.mocked(ipc.boardSave).mockReturnValueOnce(save.promise);
  act(() => result.current.update((b) => ({ ...b, locked: true })));
  const other = renderHook(() => useBoardDocument("t2", "c1", "b1"));
  await act(async () => {});
  expect(ipc.boardGet).toHaveBeenCalledTimes(1);
  expect(other.result.current).toMatchObject({ board: null, loading: true });
  vi.mocked(ipc.boardGet).mockResolvedValue(board({ locked: true, updatedAt: 200 }));
  await act(async () => save.resolve({ t: "saved", v: board({ locked: true, updatedAt: 200 }) }));
  await waitFor(() => expect(other.result.current.board).toMatchObject({ locked: true, updatedAt: 200 }));
});

test("a closed tab's board is forgotten; its save in flight still ends and sends what waited", async () => {
  const { result } = await loaded();
  const save = pendingSave();
  vi.mocked(ipc.boardSave).mockReturnValueOnce(save.promise).mockResolvedValue({ t: "saved", v: board({ updatedAt: 300 }) });
  act(() => result.current.update((b) => ({ ...b, locked: true })));
  act(() => result.current.update((b) => ({ ...b, name: "Kept" })));
  act(() => useBoardDocs.getState().drop("t1"));
  expect(useBoardDocs.getState().tabs).toEqual({});
  await act(async () => save.resolve({ t: "saved", v: board({ locked: true, updatedAt: 200 }) }));
  expect(vi.mocked(ipc.boardSave).mock.calls[1][0]).toMatchObject({ id: "b1", name: "Kept", updatedAt: 200 });
  // Nothing of it comes back into the store.
  expect(useBoardDocs.getState().tabs).toEqual({});
});

test("readBoard takes nothing on trust from a stored board", () => {
  const raw = {
    ...board(),
    name: `  ${"n".repeat(MAX_NAME_CHARS + 40)}  `,
    locked: "yes",
    updatedAt: "soon",
    widgets: [
      widget("w1", { refreshSecs: 0.001, layout: { x: 40, y: -3, w: 900, h: 0 } }),
      widget("w1", { title: "same id" }),
      widget("w2", { refreshSecs: 7, title: 5 as never }),
      widget("w3", { refreshSecs: -1 }),
      widget("w4", { refreshSecs: 1e9, options: { labelColumn: 3, valueColumns: ["a", 2, "b", "c", "d", "e", "f", "g"], xAxis: "sideways" } as never }),
      { id: "w5", kind: "pie", sql: "select 1" },
      { id: "w6", kind: "value", sql: 12 },
      "not a widget",
      null,
    ],
  };
  const read = readBoard(raw, "c1", "b1");
  if (typeof read === "string") throw new Error(read);
  expect(read.name).toHaveLength(MAX_NAME_CHARS);
  expect(read.locked).toBe(false);
  expect(read.updatedAt).toBe(0);
  expect(read.widgets.map((w) => w.id)).toEqual(["w1", "w2", "w3", "w4"]);
  // Rates: never faster than the fastest offered, never one that is not offered.
  expect(read.widgets.map((w) => w.refreshSecs)).toEqual([1, 10, null, 1800]);
  expect(read.widgets[0].layout).toEqual({ x: 10, y: 0, w: 2, h: 2 });
  expect(read.widgets[1].title).toBe("");
  expect(read.widgets[3].options).toEqual({ labelColumn: null, valueColumns: ["a", "b", "c", "d", "e", "f"], xAxis: "column" });

  const many = readBoard({ ...board(), widgets: Array.from({ length: MAX_WIDGETS + 30 }, (_, i) => widget(`w${i}`)) }, "c1", "b1");
  expect(typeof many === "string" ? many : many.widgets.length).toBe(MAX_WIDGETS);

  expect(readBoard(board({ connectionId: "c2" }), "c1", "b1")).toBe("foreign");
  expect(readBoard(board({ id: "b2" }), "c1", "b1")).toBe("unreadable");
  expect(readBoard(board({ version: 2 }), "c1", "b1")).toBe("unreadable");
  for (const bad of [null, "board", 3, [], { id: "b1" }, { ...board(), widgets: {} }, { ...board(), connectionId: 4 }]) {
    expect(readBoard(bad, "c1", "b1"), JSON.stringify(bad)).toBe("unreadable");
  }
});

test("a stored query is measured in UTF-8 bytes, as the backend does", () => {
  // Two bytes per character: under the limit in characters, over it in bytes.
  const wide = "é".repeat(MAX_SQL_BYTES / 2 + 1);
  const fits = "é".repeat(MAX_SQL_BYTES / 2);
  const read = readBoard({ ...board(), widgets: [widget("w1", { sql: wide }), widget("w2", { sql: fits }), widget("w3", { sql: "x".repeat(MAX_SQL_BYTES + 1) })] }, "c1", "b1");
  expect(typeof read === "string" ? read : read.widgets.map((w) => w.id)).toEqual(["w2"]);
});

test("readSummaries cleans and sorts the list; only the rows drawn are cut, never the board shown", () => {
  const boards = readSummaries([
    { id: "b3", name: "board 10", widgetCount: 3, updatedAt: 3 },
    { id: "b1", name: "Board 2", widgetCount: -4, updatedAt: 1 },
    { id: "b2", name: 12, widgetCount: 1e12, updatedAt: -5 },
    { id: "b1", name: "same id again", widgetCount: 1, updatedAt: 1 },
    { id: "", name: "no id", widgetCount: 1, updatedAt: 1 },
    { id: "x".repeat(200), name: "long id", widgetCount: 1, updatedAt: 1 },
    { name: "no id at all" },
    { id: "b4", name: `  ${"z".repeat(MAX_NAME_CHARS * 3)}`, widgetCount: 2.9, updatedAt: 4.5 },
    null,
    "b9",
  ]);
  expect(boards).toEqual([
    { id: "b2", name: "", widgetCount: MAX_WIDGETS, updatedAt: 0 },
    { id: "b1", name: "Board 2", widgetCount: 0, updatedAt: 1 },
    { id: "b3", name: "board 10", widgetCount: 3, updatedAt: 3 },
    { id: "b4", name: "z".repeat(MAX_NAME_CHARS), widgetCount: 2, updatedAt: 0 },
  ]);
  expect(readSummaries({ not: "a list" })).toEqual([]);
  expect(readSummaries(null)).toEqual([]);
  expect(listedRows(boards, "b3")).toEqual({ rows: boards, cut: false });

  // Every board is kept (a board is looked up by id in the whole list)…
  const long = readSummaries(Array.from({ length: MAX_BOARDS_LISTED + 5 }, (_, i) => ({ id: `b${i}`, name: `Board ${i}`, widgetCount: 0, updatedAt: i })));
  expect(long).toHaveLength(MAX_BOARDS_LISTED + 5);
  // …the rows drawn are bounded, and the board shown is one of them wherever it sorts.
  expect(listedRows(long, null)).toMatchObject({ cut: true, rows: { length: MAX_BOARDS_LISTED } });
  expect(listedRows(long, "b3").rows).toHaveLength(MAX_BOARDS_LISTED);
  const past = long[MAX_BOARDS_LISTED + 2];
  const drawn = listedRows(long, past.id).rows;
  expect(drawn).toHaveLength(MAX_BOARDS_LISTED + 1);
  expect(drawn[MAX_BOARDS_LISTED]).toBe(past);
});

test("refreshChoice is one of the rates offered, or Off", () => {
  expect([null, undefined, "5", Number.NaN, 0, -3, 0.2, 5, 6, 1800, 99999].map(refreshChoice)).toEqual([
    null, null, null, null, null, null, 1, 5, 10, 1800, 1800,
  ]);
});
