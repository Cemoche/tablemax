// The board a Metrics Board tab shows. Its state and its saves live in the `boardDocs` store,
// by tab id: this hook only says which board the tab shows and reads the store. What the
// boards store returns is read as untrusted data (`boardRead.ts`, re-exported here).
import { useCallback, useEffect } from "react";
import type { AppError, Board } from "../../lib/types";
import { useBoardDocs } from "../../stores/boardDocs";

export * from "./boardRead";

export interface BoardDocument {
  /** The board as shown: the last version read or saved, plus the changes being saved. */
  board: Board | null;
  loading: boolean;
  /**
   * Why there is no board (it could not be read; kind `notFound`: it was deleted), or why
   * the last change was not saved (the board is then back to its last saved version).
   */
  error: AppError | null;
  /** Something the user should know that is not an error (the board was reloaded). */
  notice: string | null;
  /** A change is being saved. */
  saving: boolean;
  /** Changes the board now and saves it: one save at a time, the latest change wins. */
  update: (fn: (board: Board) => Board) => void;
  /** Reads the board again (after an error, or when it was changed from the list). */
  reload: () => void;
}

/**
 * The board `boardId` of `connectionId` shown in the tab `tabId` (none for null). The tab's
 * document outlives this hook: mounted again for the same board, it shows it at once and
 * reads nothing, and a save in flight goes on (`useBoardDocs.drop(tabId)` forgets it with the
 * tab). A change made while a save is in flight is sent when that save ends, once, with the
 * latest state. The store answers `changed` when the board was saved elsewhere since it was
 * read (another workspace of the connection): the stored version replaces the local one and
 * `notice` says so. A failed save puts the last saved version back and sets `error`.
 */
export function useBoardDocument(tabId: string, connectionId: string, boardId: string | null): BoardDocument {
  const doc = useBoardDocs((s) => s.tabs[tabId]?.doc);
  useEffect(() => {
    useBoardDocs.getState().open(tabId, connectionId, boardId);
  }, [tabId, connectionId, boardId]);
  const update = useCallback((fn: (board: Board) => Board) => useBoardDocs.getState().update(tabId, fn), [tabId]);
  const reload = useCallback(() => useBoardDocs.getState().reload(tabId), [tabId]);
  // The render that brings another board shows nothing of the last one.
  const mine = doc && doc.connectionId === connectionId && doc.boardId === boardId ? doc : null;
  return {
    board: mine?.board ?? null,
    loading: mine ? mine.loading : boardId !== null,
    error: mine?.error ?? null,
    notice: mine?.notice ?? null,
    saving: mine?.saving ?? false,
    update,
    reload,
  };
}
