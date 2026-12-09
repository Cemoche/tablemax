// The board a Metrics Board tab shows, and its saves, by tab id (like `boardRuns`): read with
// `board_get`, changed locally at once and saved with `board_save`, one save at a time (spec
// M13: optimistic `updatedAt`). Outside the components, so coming back to the tab shows the
// board without reading anything again, and a save in flight ends where it started whatever
// is mounted. Never part of the session snapshot (`session.ts` reads `useWorkspaces` only):
// a board lives in `app.db`.
import { create } from "zustand";
import { loadBoard, problemError, readBoard } from "../features/boards/boardRead";
import { toAppError } from "../lib/errors";
import * as ipc from "../lib/ipc";
import { strings } from "../lib/strings";
import type { AppError, Board, BoardSummary } from "../lib/types";

/** What a tab shows of its board. */
export interface BoardDocState {
  /** What this is the state of: a render for another board shows none of it. */
  connectionId: string;
  boardId: string | null;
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
  /** A change is being saved (or waits behind the save in flight). */
  saving: boolean;
}

/**
 * One board shown in a tab and its saves. Not for rendering (it is changed in place):
 * `live` is false once the tab shows another board or was closed; a save in flight then
 * still ends, and a change waiting behind it is still sent, but nothing of it is shown.
 */
interface DocSession {
  live: boolean;
  connectionId: string;
  boardId: string | null;
  /** The last version the store holds, as far as this tab knows. */
  saved: Board | null;
  /** The version shown: `saved` plus the changes not saved yet. */
  local: Board | null;
  saving: boolean;
  /** `local` changed since the save in flight was sent. */
  dirty: boolean;
  /** The read asked last: an older one that answers later changes nothing. */
  reads: number;
}

interface TabDocs {
  doc: BoardDocState;
  session: DocSession;
  /** The connection's boards as last read (null: not read, or the read failed). */
  list: { connectionId: string; boards: BoardSummary[] } | null;
}

interface BoardDocsState {
  /** By tab id (a tab keeps its id whichever pane shows it). */
  tabs: Record<string, TabDocs>;
  /**
   * The tab shows the board `boardId` of `connectionId` (none for null). Nothing happens
   * when that is already what it shows (loaded, loading or failed: a remount reads nothing);
   * otherwise the board is read.
   */
  open: (tabId: string, connectionId: string, boardId: string | null) => void;
  /** Changes the board now and saves it: one save at a time, the latest change wins. */
  update: (tabId: string, fn: (board: Board) => Board) => void;
  /**
   * Reads the tab's board again (after an error, or when it was changed from the list). A
   * save in flight is answered first: the read never brings back the version from before it.
   */
  reload: (tabId: string) => void;
  /** The connection's boards as the tab's list last read them (null: it could not be read). */
  setList: (tabId: string, connectionId: string, boards: BoardSummary[] | null) => void;
  /** The tab is closed: its board is forgotten. A save in flight still ends. */
  drop: (tabId: string) => void;
}

/**
 * The saves in flight, by board id, whichever tab sent them: a read of that board waits for
 * them, so it never returns the version from before a save that is about to land (the next
 * change would then be answered `changed` and dropped).
 */
const savesInFlight = new Map<string, Promise<void>>();

export const useBoardDocs = create<BoardDocsState>((set, get) => {
  /** Changes what the tab shows, while `session` is still what it shows. */
  const show = (tabId: string, session: DocSession, patch: Partial<BoardDocState>) =>
    set((s) => {
      const tab = s.tabs[tabId];
      if (!tab || tab.session !== session || !session.live) return s;
      return { tabs: { ...s.tabs, [tabId]: { ...tab, doc: { ...tab.doc, ...patch } } } };
    });

  const read = async (tabId: string, session: DocSession) => {
    const { connectionId, boardId } = session;
    if (boardId === null) return;
    const round = ++session.reads;
    try {
      const saving = savesInFlight.get(boardId);
      if (saving) await saving;
      const board = await loadBoard(connectionId, boardId);
      if (round !== session.reads) return;
      // A change was made meanwhile: its save tells the truth, not this read.
      if (session.saving) return show(tabId, session, { loading: false });
      session.saved = board;
      session.local = board;
      show(tabId, session, { board, loading: false, error: null });
    } catch (e) {
      if (round !== session.reads) return;
      if (session.saving) return show(tabId, session, { loading: false });
      session.saved = null;
      session.local = null;
      show(tabId, session, { board: null, loading: false, error: toAppError(e), notice: null });
    }
  };

  const save = async (tabId: string, session: DocSession) => {
    session.saving = true;
    try {
      do {
        session.dirty = false;
        const sent = session.local as Board;
        let outcome: Awaited<ReturnType<typeof ipc.boardSave>>;
        try {
          outcome = await ipc.boardSave(sent);
        } catch (e) {
          // Nothing of the change is stored: back to the last saved version.
          session.dirty = false;
          session.local = session.saved;
          show(tabId, session, { board: session.saved, error: toAppError(e) });
          return;
        }
        const stored = readBoard(outcome?.v, sent.connectionId, sent.id);
        if (typeof stored === "string") {
          session.dirty = false;
          session.local = session.saved;
          show(tabId, session, { board: session.saved, error: problemError(stored) });
          return;
        }
        session.saved = stored;
        if (outcome.t === "changed") {
          // Saved elsewhere since it was read: that version wins, and the user is told.
          session.dirty = false;
          session.local = stored;
          show(tabId, session, { board: stored, error: null, notice: strings.boards.changedElsewhere });
          return;
        }
        // Saved. A change made meanwhile goes next, on top of the version just stored.
        session.local = session.dirty ? { ...(session.local as Board), updatedAt: stored.updatedAt } : stored;
        show(tabId, session, { board: session.local });
      } while (session.dirty);
    } finally {
      session.saving = false;
      show(tabId, session, { saving: false });
    }
  };

  return {
    tabs: {},
    open: (tabId, connectionId, boardId) => {
      const tab = get().tabs[tabId];
      const shown = tab?.session;
      if (shown && shown.connectionId === connectionId && shown.boardId === boardId) return;
      if (shown) shown.live = false;
      const session: DocSession = {
        live: true,
        connectionId,
        boardId,
        saved: null,
        local: null,
        saving: false,
        dirty: false,
        reads: 0,
      };
      const doc: BoardDocState = {
        connectionId,
        boardId,
        board: null,
        loading: boardId !== null,
        error: null,
        notice: null,
        saving: false,
      };
      // The list is the connection's: another connection's is not kept.
      const list = tab?.list?.connectionId === connectionId ? tab.list : null;
      set((s) => ({ tabs: { ...s.tabs, [tabId]: { doc, session, list } } }));
      void read(tabId, session);
    },
    update: (tabId, fn) => {
      const session = get().tabs[tabId]?.session;
      if (!session || !session.live || session.local === null) return;
      session.local = fn(session.local);
      show(tabId, session, { board: session.local, error: null, notice: null, saving: true });
      if (session.saving) {
        session.dirty = true;
        return;
      }
      const boardId = session.local.id;
      const saving = save(tabId, session).finally(() => {
        if (savesInFlight.get(boardId) === saving) savesInFlight.delete(boardId);
      });
      savesInFlight.set(boardId, saving);
    },
    reload: (tabId) => {
      const session = get().tabs[tabId]?.session;
      if (!session || !session.live || session.boardId === null) return;
      // The board shown stays while it is read again (what was said about it too).
      show(tabId, session, { loading: true, error: null });
      void read(tabId, session);
    },
    setList: (tabId, connectionId, boards) => {
      // A list read before any board was shown: the tab's entry starts here.
      if (!get().tabs[tabId]) get().open(tabId, connectionId, null);
      set((s) => {
        const tab = s.tabs[tabId];
        if (!tab) return s;
        return { tabs: { ...s.tabs, [tabId]: { ...tab, list: boards === null ? null : { connectionId, boards } } } };
      });
    },
    drop: (tabId) => {
      const tab = get().tabs[tabId];
      if (!tab) return;
      tab.session.live = false;
      set((s) => {
        const tabs = { ...s.tabs };
        delete tabs[tabId];
        return { tabs };
      });
    },
  };
});
