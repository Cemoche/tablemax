import { vi } from "vitest";
import * as ipc from "../lib/ipc";
import type { Board, BoardSaveOutcome, BoardSummary, Widget } from "../lib/types";

export const testWidget = (id: string, over: Partial<Widget> = {}): Widget => ({
  id,
  title: `Widget ${id}`,
  kind: "value",
  sql: "select 1",
  refreshSecs: null,
  layout: { x: 0, y: 0, w: 3, h: 2 },
  options: { labelColumn: null, valueColumns: [], xAxis: "column" },
  ...over,
});

export const testBoard = (id: string, name: string, over: Partial<Board> = {}): Board => ({
  id,
  connectionId: "c1",
  name,
  version: 1,
  locked: false,
  widgets: [],
  updatedAt: 100,
  ...over,
});

/**
 * The boards store of the backend (boards.rs), in memory, behind the mocked IPC wrappers
 * (the test file calls `vi.mock` on `lib/ipc` itself): list by connection, get, save with
 * the optimistic `updatedAt` check and the unique name, delete. `boards` is the stored rows.
 */
export function fakeBoardStore(initial: Board[] = []) {
  const boards = new Map<string, Board>(initial.map((b) => [b.id, b]));
  let clock = 1000;
  let made = 0;
  vi.mocked(ipc.boardsList).mockImplementation(async (connectionId) =>
    [...boards.values()]
      .filter((b) => b.connectionId === connectionId)
      .map((b): BoardSummary => ({ id: b.id, name: b.name, widgetCount: b.widgets.length, updatedAt: b.updatedAt })),
  );
  vi.mocked(ipc.boardGet).mockImplementation(async (boardId) => {
    const board = boards.get(boardId);
    if (!board) throw { kind: "notFound", message: `board ${boardId} not found` };
    return board;
  });
  vi.mocked(ipc.boardSave).mockImplementation(async (board): Promise<BoardSaveOutcome> => {
    const name = board.name.trim();
    if (name === "") throw { kind: "invalid", message: "the board name is empty" };
    let id = board.id;
    if (id === "") {
      id = `new-${++made}`;
    } else {
      const stored = boards.get(id);
      if (!stored) throw { kind: "notFound", message: `board ${id} not found` };
      if (stored.updatedAt !== board.updatedAt) return { t: "changed", v: stored };
    }
    if ([...boards.values()].some((b) => b.connectionId === board.connectionId && b.name === name && b.id !== id)) {
      throw { kind: "invalid", message: `a board named "${name}" already exists` };
    }
    const saved = { ...board, id, name, updatedAt: ++clock };
    boards.set(id, saved);
    return { t: "saved", v: saved };
  });
  vi.mocked(ipc.boardDelete).mockImplementation(async (boardId) => {
    boards.delete(boardId);
  });
  return boards;
}
