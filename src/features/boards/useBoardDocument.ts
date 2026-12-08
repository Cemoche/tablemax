// The board a Metrics Board tab shows: read with `board_get`, changed locally at once and
// saved with `board_save`, one save at a time (spec M13: optimistic `updatedAt`). What the
// store returns is a row of `app.db`, which anybody can edit: it is read as untrusted data
// (`readBoard`, `readSummaries`) before anything shows or runs it.
import { useCallback, useEffect, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { AppError, Board, BoardSummary, Widget, WidgetKind, WidgetLayout, WidgetOptions } from "../../lib/types";
import {
  BOARD_VERSION,
  GRID_COLUMNS,
  MAX_H,
  MAX_NAME_CHARS,
  MAX_SQL_BYTES,
  MAX_VALUE_COLUMNS,
  MAX_WIDGETS,
  MAX_Y,
  MIN_H,
  MIN_W,
} from "./limits";
import { refreshIntervalMs } from "./scheduler";

/** An id (board, widget), in characters (mirror of `MAX_ID_CHARS`, boards.rs). */
export const MAX_ID_CHARS = 64;
/** A label or value column name, in characters (mirror of `MAX_COLUMN_CHARS`, boards.rs). */
const MAX_COLUMN_CHARS = 256;
/** Rows the board list draws (interface only): a longer list is cut there, and says so. */
export const MAX_BOARDS_LISTED = 500;

const S = strings.boards;
const WIDGET_KINDS: readonly WidgetKind[] = ["value", "table", "bar", "line"];

type Obj = Record<string, unknown>;
const isObj = (v: unknown): v is Obj => typeof v === "object" && v !== null && !Array.isArray(v);

/** A usable id: a non-empty string of `MAX_ID_CHARS` at most. */
export const isBoardId = (v: unknown): v is string => typeof v === "string" && v !== "" && v.length <= MAX_ID_CHARS;

/** `text` cut to `max` characters (never in the middle of one). */
function cut(text: string, max: number): string {
  return text.length <= max ? text : [...text].slice(0, max).join("");
}

/** A stored name as it is shown: trimmed, `MAX_NAME_CHARS` at most; "" when it is not text. */
export function boardName(v: unknown): string {
  return typeof v === "string" ? cut(v.trim(), MAX_NAME_CHARS) : "";
}

/** A whole number brought within `min…max`; `min` for anything else. */
function clampInt(v: unknown, min: number, max: number): number {
  if (typeof v !== "number" || !Number.isFinite(v)) return min;
  return Math.min(max, Math.max(min, Math.trunc(v)));
}

/** A time in ms since the Unix epoch, or 0 when it is not one. */
const timestamp = (v: unknown): number => (typeof v === "number" && Number.isSafeInteger(v) && v >= 0 ? v : 0);

/**
 * A stored refresh rate as one of the rates offered, in seconds (the scheduler's rule,
 * `refreshIntervalMs`: never faster than asked, nor than the fastest rate); Off (null) for
 * null and for anything that is not a positive number.
 */
export function refreshChoice(v: unknown): number | null {
  const ms = refreshIntervalMs(v);
  return ms === null ? null : ms / 1000;
}

function readLayout(v: unknown): WidgetLayout {
  const l = isObj(v) ? v : {};
  const x = clampInt(l.x, 0, GRID_COLUMNS - MIN_W);
  return {
    x,
    y: clampInt(l.y, 0, MAX_Y),
    w: clampInt(l.w, MIN_W, GRID_COLUMNS - x),
    h: clampInt(l.h, MIN_H, MAX_H),
  };
}

function readOptions(v: unknown): WidgetOptions {
  const o = isObj(v) ? v : {};
  const column = (c: unknown): c is string => typeof c === "string" && c.length <= MAX_COLUMN_CHARS;
  return {
    labelColumn: column(o.labelColumn) ? o.labelColumn : null,
    valueColumns: Array.isArray(o.valueColumns) ? o.valueColumns.filter(column).slice(0, MAX_VALUE_COLUMNS) : [],
    xAxis: o.xAxis === "refreshTime" ? "refreshTime" : "column",
  };
}

/** The UTF-8 size of `text`, as the backend counts a query (not its UTF-16 length). */
function utf8Bytes(text: string): number {
  // A string longer than the limit in UTF-16 units is longer in bytes too: not encoded.
  return text.length > MAX_SQL_BYTES ? text.length : new TextEncoder().encode(text).length;
}

/** A stored widget, or null when it has no usable id, kind or query (it is left out). */
function readWidget(v: unknown): Widget | null {
  if (!isObj(v) || !isBoardId(v.id) || typeof v.sql !== "string") return null;
  const kind = WIDGET_KINDS.find((k) => k === v.kind);
  if (!kind || utf8Bytes(v.sql) > MAX_SQL_BYTES) return null;
  return {
    id: v.id,
    title: boardName(v.title),
    kind,
    sql: v.sql,
    refreshSecs: refreshChoice(v.refreshSecs),
    layout: readLayout(v.layout),
    options: readOptions(v.options),
  };
}

export type BoardProblem = "foreign" | "unreadable";

/**
 * What `board_get` returned for `boardId` of `connectionId`, as a board that can be shown:
 * its name cut, at most `MAX_WIDGETS` widgets with distinct ids, each with a rate that is
 * offered and cells inside the grid. `foreign`: it is another connection's. `unreadable`:
 * not a board, not the one asked for, or a version this app does not know.
 */
export function readBoard(raw: unknown, connectionId: string, boardId: string): Board | BoardProblem {
  if (!isObj(raw) || raw.id !== boardId || !Array.isArray(raw.widgets)) return "unreadable";
  if (typeof raw.connectionId !== "string") return "unreadable";
  if (raw.connectionId !== connectionId) return "foreign";
  if (raw.version !== BOARD_VERSION) return "unreadable";
  const widgets: Widget[] = [];
  const seen = new Set<string>();
  for (const w of raw.widgets) {
    if (widgets.length >= MAX_WIDGETS) break;
    const widget = readWidget(w);
    if (!widget || seen.has(widget.id)) continue;
    seen.add(widget.id);
    widgets.push(widget);
  }
  return {
    id: boardId,
    connectionId,
    name: boardName(raw.name),
    version: BOARD_VERSION,
    locked: raw.locked === true,
    widgets,
    updatedAt: timestamp(raw.updatedAt),
  };
}

/** Boards in list order: by name, numbers by value ("Board 2" before "Board 10"), then by id. */
export function byName(a: BoardSummary, b: BoardSummary): number {
  return (
    a.name.localeCompare(b.name, "en", { sensitivity: "base", numeric: true }) ||
    (a.name < b.name ? -1 : a.name > b.name ? 1 : 0) ||
    (a.id < b.id ? -1 : a.id > b.id ? 1 : 0)
  );
}

/** A board as the list names it. */
export const summaryOf = (board: Board): BoardSummary => ({
  id: board.id,
  name: board.name,
  widgetCount: board.widgets.length,
  updatedAt: board.updatedAt,
});

/**
 * What `boards_list` returned, as a list that can be used: entries with a usable id (once
 * each), names cut, widget counts within `0…MAX_WIDGETS`, sorted by name. All of them: a
 * board is looked up by id in the whole list; only what is drawn is cut (`listedRows`).
 */
export function readSummaries(raw: unknown): BoardSummary[] {
  const boards: BoardSummary[] = [];
  const seen = new Set<string>();
  for (const v of Array.isArray(raw) ? raw : []) {
    if (!isObj(v) || !isBoardId(v.id) || seen.has(v.id)) continue;
    seen.add(v.id);
    boards.push({
      id: v.id,
      name: boardName(v.name),
      widgetCount: clampInt(v.widgetCount, 0, MAX_WIDGETS),
      updatedAt: timestamp(v.updatedAt),
    });
  }
  return boards.sort(byName);
}

/**
 * The rows the list draws: the first `MAX_BOARDS_LISTED` boards, plus the board shown when
 * it sorts past them (it is never missing from its own list). `cut`: there are more boards.
 */
export function listedRows(boards: readonly BoardSummary[], selectedId: string | null): { rows: BoardSummary[]; cut: boolean } {
  const rows = boards.slice(0, MAX_BOARDS_LISTED);
  const selected = boards.find((b) => b.id === selectedId);
  if (selected && !rows.includes(selected)) rows.push(selected);
  return { rows, cut: boards.length > MAX_BOARDS_LISTED };
}

/** The error of a board that cannot be shown (the backend has no error for it). */
export interface BoardProblemError extends AppError {
  problem: BoardProblem;
}

const problemError = (problem: BoardProblem): BoardProblemError => ({
  kind: "invalid",
  message: problem === "foreign" ? S.foreign : S.unreadable,
  problem,
});

/** Is `e` the error of a board that is another connection's, or that cannot be read? */
export const isBoardProblem = (e: AppError | null): e is BoardProblemError =>
  e !== null && typeof (e as Partial<BoardProblemError>).problem === "string";

/**
 * Reads one board of `connectionId`; rejects with an `AppError` (`notFound`: it is gone;
 * `isBoardProblem`: it is there but cannot be shown).
 */
export async function loadBoard(connectionId: string, boardId: string): Promise<Board> {
  const board = readBoard(await ipc.boardGet(boardId), connectionId, boardId);
  if (typeof board === "string") throw problemError(board);
  return board;
}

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
  /** Changes the board now and saves it: one save at a time, the latest change wins. */
  update: (fn: (board: Board) => Board) => void;
  /** Reads the board again (after an error, or when it was changed from the list). */
  reload: () => void;
}

/** One loaded board and its saves; `live` is false once the hook shows something else. */
interface Session {
  live: boolean;
  /** The last version the store holds, as far as this tab knows. */
  saved: Board | null;
  /** The version shown: `saved` plus the changes not saved yet. */
  local: Board | null;
  saving: boolean;
  /** `local` changed since the save in flight was sent. */
  dirty: boolean;
}

interface State {
  /** What this is the state of: a render for another board shows none of it. */
  connectionId: string;
  boardId: string | null;
  board: Board | null;
  loading: boolean;
  error: AppError | null;
  notice: string | null;
}

/**
 * The board `boardId` of `connectionId` (none for null). A change made while a save is in
 * flight is sent when that save ends, once, with the latest state. The store answers
 * `changed` when the board was saved elsewhere since it was read (another workspace of the
 * connection): the stored version replaces the local one and `notice` says so. A failed save
 * puts the last saved version back and sets `error`.
 */
export function useBoardDocument(connectionId: string, boardId: string | null): BoardDocument {
  const blank = (loading: boolean): State => ({ connectionId, boardId, board: null, loading, error: null, notice: null });
  const [state, setState] = useState<State>(() => blank(boardId !== null));
  const [round, setRound] = useState(0);
  const session = useRef<Session | null>(null);

  useEffect(() => {
    const s: Session = { live: true, saved: null, local: null, saving: false, dirty: false };
    session.current = s;
    if (boardId === null) {
      setState(blank(false));
    } else {
      // Reading the same board again keeps what was said about it.
      setState((prev) => ({
        ...blank(true),
        notice: prev.connectionId === connectionId && prev.boardId === boardId ? prev.notice : null,
      }));
      loadBoard(connectionId, boardId).then(
        (board) => {
          s.saved = board;
          s.local = board;
          if (s.live) setState((prev) => ({ ...prev, board, loading: false, error: null }));
        },
        (e) => {
          if (s.live) setState({ ...blank(false), error: toAppError(e) });
        },
      );
    }
    return () => {
      // A save in flight still ends, and a change waiting behind it is still sent: only
      // nothing of it is shown any more.
      s.live = false;
    };
    // `round` reads the same board again (`reload`); `blank` only reads the two ids.
  }, [connectionId, boardId, round]);

  const update = useCallback((fn: (board: Board) => Board) => {
    const s = session.current;
    if (!s || !s.live || s.local === null) return;
    s.local = fn(s.local);
    setState((prev) => ({ ...prev, board: s.local, error: null, notice: null }));
    if (s.saving) {
      s.dirty = true;
      return;
    }
    void (async () => {
      s.saving = true;
      try {
        do {
          s.dirty = false;
          const sent = s.local as Board;
          let outcome: Awaited<ReturnType<typeof ipc.boardSave>>;
          try {
            outcome = await ipc.boardSave(sent);
          } catch (e) {
            // Nothing of the change is stored: back to the last saved version.
            s.dirty = false;
            s.local = s.saved;
            if (s.live) setState((prev) => ({ ...prev, board: s.saved, error: toAppError(e) }));
            return;
          }
          const stored = readBoard(outcome?.v, sent.connectionId, sent.id);
          if (typeof stored === "string") {
            s.dirty = false;
            s.local = s.saved;
            if (s.live) setState((prev) => ({ ...prev, board: s.saved, error: problemError(stored) }));
            return;
          }
          s.saved = stored;
          if (outcome.t === "changed") {
            // Saved elsewhere since it was read: that version wins, and the user is told.
            s.dirty = false;
            s.local = stored;
            if (s.live) setState((prev) => ({ ...prev, board: stored, error: null, notice: S.changedElsewhere }));
            return;
          }
          // Saved. A change made meanwhile goes next, on top of the version just stored.
          s.local = s.dirty ? { ...(s.local as Board), updatedAt: stored.updatedAt } : stored;
          if (s.live) setState((prev) => ({ ...prev, board: s.local }));
        } while (s.dirty);
      } finally {
        s.saving = false;
      }
    })();
  }, []);

  const reload = useCallback(() => setRound((n) => n + 1), []);

  // The render that brings another board shows nothing of the last one.
  const shown = state.connectionId === connectionId && state.boardId === boardId ? state : blank(boardId !== null);
  return { board: shown.board, loading: shown.loading, error: shown.error, notice: shown.notice, update, reload };
}
