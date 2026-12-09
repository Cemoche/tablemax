// The board a Metrics Board tab shows, and its saves, by tab id (like `boardRuns`): read with
// `board_get`, changed locally at once and saved with `board_save`, one save at a time (spec
// M13: optimistic `updatedAt`). Outside the components, so coming back to the tab shows the
// board without reading anything again, and a save in flight ends where it started whatever
// is mounted. Never part of the session snapshot (`session.ts` reads `useWorkspaces` only):
// a board lives in `app.db`.
import { create } from "zustand";
import { isBoardProblem, loadBoard, problemError, readBoard } from "../features/boards/boardRead";
import { toAppError } from "../lib/errors";
import * as ipc from "../lib/ipc";
import { strings } from "../lib/strings";
import type { AppError, Board, BoardSaveOutcome, BoardSummary } from "../lib/types";

/**
 * How one change of a board ended (`save`). It always comes: a save that gets no answer
 * within `SAVE_DEADLINE_MS` is `failed`, and so is one whose tab was closed meanwhile.
 * - `saved`: stored; `board` is the stored version (its new `updatedAt`).
 * - `refused`: the backend refused the board (`kind: "invalid"`: a query that is not a read,
 *   a name already taken…); `error.message` is its reason, whole (it names the widget in
 *   words; there is no widget id on the wire). Nothing was stored; the board shown is back
 *   to its last saved version.
 * - `changed`: the board was saved elsewhere since it was read; nothing was stored and
 *   `board` is the stored version, now shown (with the notice).
 * - `failed`: anything else (`error`); nothing of the change is shown any more. Kind
 *   `cancelled`: nobody waits for the answer any more (tab closed, or the caller unmounted);
 *   the save itself may still land.
 */
export type BoardSaveResult =
  | { t: "saved"; board: Board }
  | { t: "refused"; error: AppError }
  | { t: "changed"; board: Board }
  | { t: "failed"; error: AppError };

/** How long one `board_save` may take before its change is given up as `failed`. */
export const SAVE_DEADLINE_MS = 30_000;

/** The save was given up by this side: the tab was closed, or nobody waits any more. */
export const saveCancelled = (): BoardSaveResult => ({
  t: "failed",
  error: { kind: "cancelled", message: strings.boards.saveCancelled },
});

type Waiter = (result: BoardSaveResult) => void;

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
  /** Who waits for the outcome of changes not sent yet (they go with the next save). */
  waiting: Waiter[];
  /** Who waits for the outcome of the save in flight. */
  flying: Waiter[];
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
  /**
   * Changes the board now and saves it: one save at a time, the latest change wins. A
   * failed save puts the last saved version back and sets `error` (for callers that do not
   * wait; those that do use `save`).
   */
  update: (tabId: string, fn: (board: Board) => Board) => void;
  /**
   * `update`, with the outcome of that change: the promise settles when the save that
   * carried it was answered (a change made while a save is in flight goes with the next
   * one). It always settles, and never rejects (a `fn` that throws is `failed`, and changes
   * nothing). A save that fails takes with it the changes that waited behind it: they get
   * the same outcome. `fn` must be pure: it is given the board as it is then.
   */
  save: (tabId: string, fn: (board: Board) => Board) => Promise<BoardSaveResult>;
  /**
   * Reads the tab's board again (after an error, or when it was changed from the list). A
   * save in flight is answered first: the read never brings back the version from before it.
   */
  reload: (tabId: string) => void;
  /** The connection's boards as the tab's list last read them (null: it could not be read). */
  setList: (tabId: string, connectionId: string, boards: BoardSummary[] | null) => void;
  /**
   * The tab is closed: its board is forgotten. A save in flight still ends (and a change
   * waiting behind it is still sent); whoever waited for an outcome gets `failed`, `cancelled`.
   */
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

  /** Tells everybody who waits on `session` (the save in flight and the changes behind it). */
  const settle = (session: DocSession, result: BoardSaveResult) => {
    const waiters = [...session.flying, ...session.waiting];
    session.flying = [];
    session.waiting = [];
    for (const tell of waiters) tell(result);
  };

  /**
   * One `board_save`, `SAVE_DEADLINE_MS` at most: a call that never answers would hold every
   * later change of the board (and whoever waits for this one). An answer that comes after
   * the deadline goes to `late`.
   */
  const send = (board: Board, late: (outcome: BoardSaveOutcome) => void): Promise<BoardSaveOutcome> =>
    new Promise((resolve, reject) => {
      let waiting = true;
      const deadline = setTimeout(() => {
        waiting = false;
        reject({ kind: "io", message: strings.boards.saveNoAnswer(SAVE_DEADLINE_MS / 1000) } satisfies AppError);
      }, SAVE_DEADLINE_MS);
      let call: Promise<BoardSaveOutcome>;
      try {
        call = Promise.resolve(ipc.boardSave(board));
      } catch (e) {
        call = Promise.reject(e);
      }
      call.then(
        (outcome) => {
          if (waiting) resolve(outcome);
          else late(outcome);
          waiting = false;
          clearTimeout(deadline);
        },
        (e) => {
          if (waiting) reject(e);
          waiting = false;
          clearTimeout(deadline);
        },
      );
    });

  const save = async (tabId: string, session: DocSession) => {
    session.saving = true;
    /** The save failed: nothing of the changes is stored, back to the last saved version. */
    const revert = (error: AppError) => {
      session.dirty = false;
      session.local = session.saved;
      show(tabId, session, { board: session.saved, error });
      // Refused is the backend's word; an answer this side could not read is a failure.
      const refused = error.kind === "invalid" && !isBoardProblem(error);
      settle(session, refused ? { t: "refused", error } : { t: "failed", error });
    };
    try {
      do {
        session.dirty = false;
        // Whoever waited for a change not sent yet waits for this save.
        session.flying = session.waiting;
        session.waiting = [];
        const sent = session.local as Board;
        let outcome: BoardSaveOutcome;
        try {
          outcome = await send(sent, (late) => {
            // Stored after all, once nobody waited: the version to save on next is that one.
            const stored = readBoard(late?.v, sent.connectionId, sent.id);
            if (typeof stored === "string" || !session.live || session.saving) return;
            session.saved = stored;
            session.local = stored;
            show(tabId, session, { board: stored });
          });
        } catch (e) {
          revert(toAppError(e));
          return;
        }
        const stored = readBoard(outcome?.v, sent.connectionId, sent.id);
        if (typeof stored === "string") {
          revert(problemError(stored));
          return;
        }
        session.saved = stored;
        if (outcome.t === "changed") {
          // Saved elsewhere since it was read: that version wins, and the user is told.
          session.dirty = false;
          session.local = stored;
          show(tabId, session, { board: stored, error: null, notice: strings.boards.changedElsewhere });
          settle(session, { t: "changed", board: stored });
          return;
        }
        // Saved. A change made meanwhile goes next, on top of the version just stored.
        session.local = session.dirty ? { ...(session.local as Board), updatedAt: stored.updatedAt } : stored;
        show(tabId, session, { board: session.local });
        const told = session.flying;
        session.flying = [];
        for (const tell of told) tell({ t: "saved", board: stored });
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
        waiting: [],
        flying: [],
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
      void get().save(tabId, fn);
    },
    save: (tabId, fn) => {
      const session = get().tabs[tabId]?.session;
      // No board to change (closed tab, board not read): nothing is sent.
      if (!session || !session.live || session.local === null) return Promise.resolve(saveCancelled());
      let next: Board;
      try {
        next = fn(session.local);
      } catch (e) {
        // A change that cannot even be made: nothing changes, nothing is sent, and whoever
        // waits is told (never a rejection: the widget editor waits on this promise).
        return Promise.resolve({ t: "failed", error: toAppError(e) });
      }
      session.local = next;
      show(tabId, session, { board: session.local, error: null, notice: null, saving: true });
      const outcome = new Promise<BoardSaveResult>((resolve) => session.waiting.push(resolve));
      if (session.saving) {
        session.dirty = true;
        return outcome;
      }
      const boardId = session.local.id;
      const saving = save(tabId, session).finally(() => {
        if (savesInFlight.get(boardId) === saving) savesInFlight.delete(boardId);
      });
      savesInFlight.set(boardId, saving);
      return outcome;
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
      // Nobody is left to hear how its saves end (the one in flight still ends).
      settle(tab.session, saveCancelled());
    },
  };
});
