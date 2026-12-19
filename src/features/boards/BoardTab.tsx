import { AlertTriangle, Lock, LockOpen, Pause, Play, Plus, RefreshCw } from "lucide-react";
import { type ReactNode, type RefObject, memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { AppError, Board, BoardSummary, Widget } from "../../lib/types";
import { useBoardDocs } from "../../stores/boardDocs";
import { type Tab, type Workspace, canOpenBoards, capabilitiesOf, useWorkspaces } from "../../stores/workspaces";
import { safeLabel } from "../diagram/draw";
import { ConfirmRunDialog } from "../safety/ConfirmRunDialog";
import { ConfirmDialog } from "../workspace/ConfirmDialog";
import { focusActiveTab, guardFocusRestore } from "../workspace/focusActiveTab";
import { useLiveEnv } from "../workspace/useLiveEnv";
import { BoardGrid, DRAG_HANDLE_PROPS, ROW_PX } from "./BoardGrid";
import { BoardList, shownName } from "./BoardList";
import {
  DEFAULT_SIZE,
  addWidget,
  canAddWidget,
  duplicateWidget,
  hasWidget,
  newWidget,
  removeWidget,
  replaceWidget,
} from "./boardEdits";
import { type Rect, compact } from "./layout";
import { MAX_WIDGETS } from "./limits";
import { refreshIntervalMs } from "./scheduler";
import { type BoardSaveResult, isBoardProblem, useBoardDocument } from "./useBoardDocument";
import { useBoardRunner, useWidgetRun } from "./useBoardRunner";
import { WidgetEditor } from "./WidgetEditor";
import { sameWidget } from "./widgetForm";
import { WidgetFrame } from "./WidgetFrame";
import { useSyncRef } from "../../lib/useSyncRef";

const S = strings.boards;
const E = S.edit;
const button =
  "rounded-sm border border-border px-3 py-1 text-text outline-none hover:bg-surface-2 focus-visible:focus-ring";
/** A button of the board's bar: its icon and its words. Off, it keeps its tooltip (the reason). */
const barButton =
  "flex h-6 shrink-0 items-center gap-1 rounded-md px-1.5 text-text outline-none hover:bg-seg-sel focus-visible:focus-ring aria-disabled:text-text-2 aria-disabled:hover:bg-transparent";

export type BoardTabData = Extract<Tab, { kind: "board" }>;

/**
 * The workspace's Metrics Board tab: the connection's boards on the left, the board shown on
 * the right, live (its widgets in their frames, refreshed at their rate while the tab is
 * shown). On a connection without metrics boards (a tab restored from another version, or on
 * a connection that is not SQL) it says so and offers to close: nothing is read, nothing runs.
 */
export function BoardTab({ workspace, tab }: { workspace: Workspace; tab: BoardTabData }) {
  const closeTab = useWorkspaces((s) => s.closeTab);
  if (!canOpenBoards(capabilitiesOf(workspace))) {
    return (
      <div className="flex flex-col items-start gap-2 p-5">
        <p className="font-semibold">{S.unavailable}</p>
        <button
          type="button"
          onClick={() => {
            closeTab(workspace.id, tab.id);
            // The button goes with its tab: the tab now shown takes the focus.
            setTimeout(() => {
              const active = document.activeElement;
              if (!active || active === document.body) focusActiveTab();
            }, 0);
          }}
          className={button}
        >
          {S.closeTab}
        </button>
      </div>
    );
  }
  return <Boards workspace={workspace} tab={tab} />;
}

/** The board saved last among `boards` (the first of them in list order on a tie). */
function mostRecent(boards: readonly BoardSummary[]): BoardSummary | null {
  return boards.reduce<BoardSummary | null>((best, b) => (best === null || b.updatedAt > best.updatedAt ? b : best), null);
}

function Boards({ workspace, tab }: { workspace: Workspace; tab: BoardTabData }) {
  const setBoardTabBoard = useWorkspaces((s) => s.setBoardTabBoard);
  const { id: wsId, connectionId } = workspace;
  const { id: tabId, boardId } = tab;
  /**
   * The connection's boards as last read (null: never read). Kept with the tab
   * (`boardDocs`), like the board shown: coming back to the tab shows both at once, while
   * the list is read again behind.
   */
  const cached = useBoardDocs((s) => s.tabs[tabId]?.list);
  const boards = cached && cached.connectionId === connectionId ? cached.boards : null;
  const setBoards = useCallback(
    (list: BoardSummary[] | null) => useBoardDocs.getState().setList(tabId, connectionId, list),
    [tabId, connectionId],
  );
  /** The list as it was when this was mounted: the list shows it while it reads again. */
  const [initialBoards] = useState(boards);
  /** Boards the store said are not there although the list named them: not read again by themselves. */
  const [gone, setGone] = useState<ReadonlySet<string>>(() => new Set());
  /** The board the tab showed was not there any more: another one (or none) is shown. */
  const [missing, setMissing] = useState(false);
  const [listRound, setListRound] = useState(0);

  // Only a board the list holds is read: one that was deleted, or that another connection
  // owns, is never asked for (and a board that is not shown runs nothing).
  const usable = boards?.filter((b) => !gone.has(b.id)) ?? null;
  const listed = usable?.find((b) => b.id === boardId) ?? null;
  const doc = useBoardDocument(tabId, connectionId, listed?.id ?? null);

  /**
   * The tab follows the list, each time it was read: the board it names when it is there
   * (with its name as the title), else the most recently saved board for a tab that names
   * none, the first one for a board that is gone. A tab closed meanwhile is left alone.
   */
  const follow = useCallback(
    (list: readonly BoardSummary[], without: ReadonlySet<string>) => {
      const ws = useWorkspaces.getState().workspaces.find((w) => w.id === wsId);
      const now = ws?.tabs.find((t) => t.id === tabId);
      if (now?.kind !== "board") return;
      const left = list.filter((b) => !without.has(b.id));
      const named = left.find((b) => b.id === now.boardId);
      if (named) {
        setBoardTabBoard(wsId, tabId, named.id, shownName(named));
        return;
      }
      if (now.boardId !== null) setMissing(true);
      const next = now.boardId === null ? mostRecent(left) : (left[0] ?? null);
      setBoardTabBoard(wsId, tabId, next?.id ?? null, next ? shownName(next) : "");
    },
    [setBoardTabBoard, wsId, tabId],
  );
  const goneRef = useRef(gone);
  useSyncRef(goneRef, gone);
  const onBoards = useCallback(
    (list: BoardSummary[] | null) => {
      // A read that ends after the tab was closed tells nobody.
      const open = useWorkspaces.getState().workspaces.some((w) => w.id === wsId && w.tabs.some((t) => t.id === tabId));
      if (!open) return;
      // A list that could not be read again (it says so itself) leaves the last one known,
      // and so the board shown, where they are.
      if (list === null && useBoardDocs.getState().tabs[tabId]?.list?.connectionId === connectionId) return;
      setBoards(list);
      if (list) follow(list, goneRef.current);
    },
    [follow, setBoards, wsId, tabId, connectionId],
  );

  // Deleted between the list and its read: it is gone. Another board is shown, and the
  // list is read again (once: the board is not asked for again by itself).
  const lostId = doc.error?.kind === "notFound" ? (listed?.id ?? null) : null;
  useEffect(() => {
    if (lostId === null) return;
    const without = new Set(goneRef.current).add(lostId);
    setGone(without);
    if (boards) follow(boards, without);
    setListRound((n) => n + 1);
    // Only when a board is found gone, on the list as it is then.
  }, [lostId]);

  // The board was saved (here, or reloaded after a change elsewhere): the list shows its
  // name and count again. Asked once per version: a row whose stored time never matches its
  // document (a hand-edited store) does not make the list read itself in a loop.
  const asked = useRef<string | null>(null);
  const shown = doc.board;
  useEffect(() => {
    if (!shown || !listed || listed.updatedAt === shown.updatedAt) return;
    const version = `${shown.id}:${shown.updatedAt}`;
    if (asked.current === version) return;
    asked.current = version;
    setListRound((n) => n + 1);
  }, [shown, listed]);

  const reload = doc.reload;
  const shownAt = shown?.updatedAt;
  const onSelect = useCallback(
    (board: BoardSummary | null) => {
      setMissing(false);
      if (board === null) {
        // None is left: the list says so once it is read again.
        setBoards([]);
        setBoardTabBoard(wsId, tabId, null, "");
        return;
      }
      // Picked by the user: a board the store said was gone gets another try.
      setGone((prev) => {
        if (!prev.has(board.id)) return prev;
        const next = new Set(prev);
        next.delete(board.id);
        return next;
      });
      setBoardTabBoard(wsId, tabId, board.id, shownName(board));
      // The board shown, changed from the list (renamed): read again.
      if (board.id === boardId && shownAt !== undefined && board.updatedAt !== shownAt) reload();
    },
    [setBoardTabBoard, setBoards, wsId, tabId, boardId, shownAt, reload],
  );

  const notice = doc.notice ?? (missing ? S.missing : "");
  let body: ReactNode;
  if (usable === null) {
    // The list says what it is doing (loading, or why it failed, with its own Try again).
    body = null;
  } else if (shown) {
    body = (
      <LiveBoard
        workspace={workspace}
        tabId={tabId}
        board={shown}
        update={doc.update}
        save={doc.save}
        saveError={doc.error}
      />
    );
  } else if (doc.error && doc.error.kind !== "notFound") {
    // Never tried again by itself: the user asks, or picks another board.
    body = (
      <div className="flex flex-col items-start gap-2 px-5 pb-5">
        <p role="alert" className="text-danger-text">
          {isBoardProblem(doc.error) ? doc.error.message : S.loadFailed(doc.error.message)}
        </p>
        <button type="button" onClick={reload} className={button}>
          {S.retry}
        </button>
      </div>
    );
  } else if (listed) {
    body = <p className="px-5 text-text-2">{S.loading}</p>;
  } else {
    body = <p className="px-5 text-text-2">{usable.length === 0 ? S.emptyHint : S.choose}</p>;
  }

  return (
    <div className="flex h-full min-h-0">
      <BoardList
        connectionId={connectionId}
        selectedId={listed?.id ?? null}
        onSelect={onSelect}
        onBoards={onBoards}
        reloadKey={listRound}
        initialBoards={initialBoards}
      />
      {/* --content under everything on this side: the frames, the bar and their texts are
          checked against it (tokens.test.ts). */}
      <div className="flex min-w-0 flex-1 flex-col bg-content text-text">
        {/* Always there, so a message that arrives is announced. In --text, marked by its
            edge: --warning is not a text colour (under 4.5:1 on the light theme). */}
        <p role="status" className={notice ? "mx-5 mt-3 border-l-2 border-warning pl-2 text-text" : "sr-only"}>
          {notice}
        </p>
        {body}
      </div>
    </div>
  );
}

/** Rows drawn above and below the visible ones, so a scroll shows frames already drawn. */
const OVERSCAN_ROWS = 4;

/**
 * The grid rows near the visible part of `scroller` (`first` included, `last` excluded). It
 * changes when a scroll or a resize reaches another row, not at each pixel. An area that
 * has no size yet counts as tall as the window.
 */
function useRowWindow(scroller: RefObject<HTMLDivElement | null>): { first: number; last: number; onScroll: () => void } {
  const rows = (top: number, height: number) => ({
    first: Math.max(0, Math.floor(top / ROW_PX) - OVERSCAN_ROWS),
    last: Math.ceil((top + height) / ROW_PX) + OVERSCAN_ROWS,
  });
  const [shown, setShown] = useState(() => rows(0, window.innerHeight));
  const measure = useCallback(() => {
    const el = scroller.current;
    const next = rows(el?.scrollTop ?? 0, el?.clientHeight || window.innerHeight);
    setShown((prev) => (prev.first === next.first && prev.last === next.last ? prev : next));
    // `rows` only reads its arguments.
  }, [scroller]);
  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, [scroller, measure]);
  return { ...shown, onScroll: measure };
}

/** The grid, drawn again only for what it shows (a layout, the lock, the rows in view): not at each result. */
const Grid = memo(BoardGrid);

interface LiveFrameProps {
  tabId: string;
  boardId: string;
  widget: Widget;
  onRefresh: (widgetId: string) => void;
  /** Why the board cannot refresh now; null: it can. */
  off: string | null;
  offscreen: boolean;
  onEdit: (widgetId: string) => void;
  onDuplicate: (widgetId: string) => void;
  onDelete: (widgetId: string) => void;
  /** Why Duplicate / Delete cannot act now; null: they can. */
  duplicateOff: string | null;
  deleteOff: string | null;
}

/** One widget's frame with its run, read from the store by the frame itself. */
const LiveFrame = memo(function LiveFrame({ tabId, boardId, widget, off, ...frame }: LiveFrameProps) {
  const run = useWidgetRun(tabId, boardId, widget);
  return (
    <WidgetFrame
      {...frame}
      widget={widget}
      run={run}
      dragHandleProps={DRAG_HANDLE_PROPS}
      refreshOff={run.status === "needsConfirm" ? S.off.confirm : off}
    />
  );
});

/** A widget's refresh rate in words: "refresh off", "every 5 s", "every 15 min" (the rate it really runs at). */
function rateLabel(widget: Widget): string {
  const ms = refreshIntervalMs(widget.refreshSecs);
  if (ms === null) return S.rateOff;
  const seconds = ms / 1000;
  return seconds < 60 ? S.rateSeconds(seconds) : S.rateMinutes(seconds / 60);
}

/** The widgets' places as the grid takes them. */
const rectsOf = (widgets: readonly Widget[]): Rect[] => widgets.map((w) => ({ id: w.id, ...w.layout }));

interface LiveBoardProps {
  workspace: Workspace;
  tabId: string;
  board: Board;
  update: (fn: (board: Board) => Board) => void;
  /** `update`, with the outcome of that change (`useBoardDocument().save`). */
  save: (fn: (board: Board) => Board) => Promise<BoardSaveResult>;
  /** Why the last change was not saved. */
  saveError: AppError | null;
}

/** Characters of a widget's title shown in the delete question (the rest is cut). */
const MAX_TITLE_SHOWN = 80;

/** The widget being edited is no longer on the board (deleted in another tab). */
const GONE: AppError = { kind: "notFound", message: E.gone };
/** The board filled up (another tab) before a new widget or a copy could go on it. */
const FULL: AppError = { kind: "invalid", message: E.boardFull(MAX_WIDGETS) };
/** The widget being edited was edited in another tab since this edit began. */
const EDITED: AppError = { kind: "invalid", message: E.editedElsewhere };
/** The layout was locked (in another tab) before a widget could be added, copied or deleted. */
const LOCKED: AppError = { kind: "invalid", message: E.locked };
/** The edit would leave the board as it is: never saved, never reported as saved. */
const NOT_APPLIED: AppError = { kind: "invalid", message: E.notApplied };

/** `edit`, refused when it changes nothing (a change that did not happen is never "saved"). */
const applied =
  (edit: (b: Board) => Board) =>
  (b: Board): Board => {
    const next = edit(b);
    if (next === b) throw NOT_APPLIED;
    return next;
  };
const isEditError = (e: AppError, which: AppError) => e.kind === which.kind && e.message === which.message;

/** The widget editor open on the board: a new widget, or one of the board's. */
interface Editing {
  /** Save adds the widget, or replaces the one with its id. */
  mode: "add" | "edit";
  /** What the editor opened with. */
  widget: Widget;
  /** A new widget's draft (`newWidget`): it takes the default size of the kind chosen. */
  fresh: boolean;
  /** The version of the widget this edit replaces (another tab may have edited it since). */
  base: Widget;
  /** The id the widget gets when Save adds it (a widget put back after a deletion elsewhere gets a new one). */
  addId: string;
}

/** A new widget at its kind's default size (the draft was made as a Value; the user may have picked another kind). */
const sized = (w: Widget): Widget => ({ ...w, layout: { ...w.layout, ...DEFAULT_SIZE[w.kind] } });

/**
 * The board shown, live: its name and its bar (Refresh All, Pause / Resume, Lock / Unlock),
 * what makes it wait (a lost connection, the confirmation of safe mode "confirm all
 * queries"), and its widgets on the grid, each in its frame.
 *
 * The widgets only ever run through the board runner (`boardSessionOpen`, `boardQuery`,
 * `sqlCancel`, `sqlSessionClose`): the board starts when it is shown, except under "confirm
 * all queries", where nothing is sent before Start and its confirmation. A result that
 * arrives draws its own frame again, not the grid, and a frame outside the visible rows
 * draws nothing of its result: a board of fifty widgets costs what is on screen.
 */
function LiveBoard({ workspace, tabId, board, update, save, saveError }: LiveBoardProps) {
  const env = useLiveEnv(workspace);
  const runner = useBoardRunner(workspace, tabId, board, env.mode);
  const { start, refresh, runs, started, paused, blocked, pendingConfirm } = runner;
  /**
   * The texts shown in the confirmation dialog (as they were when Start was pressed), each
   * with the widgets that run it and their rates (spec M5).
   */
  const [confirming, setConfirming] = useState<{ sqls: string[]; labels: string[] } | null>(null);

  // A board runs once it is shown. Not while a query waits for a confirmation: Start asks.
  const unconfirmed = pendingConfirm.length > 0;
  const boardId = board.id;
  useEffect(() => {
    if (!unconfirmed) start();
  }, [boardId, unconfirmed, start]);

  const widgets = board.widgets;
  const byId = useMemo(() => new Map(widgets.map((w) => [w.id, w])), [widgets]);
  // No widget under another, whatever was stored: what the grid's own moves always give.
  const items = useMemo(() => compact(rectsOf(widgets)), [widgets]);
  const rects = useMemo(() => new Map(items.map((r) => [r.id, r])), [items]);
  const titleOf = useCallback((id: string) => byId.get(id)?.title || S.frame.untitled, [byId]);
  const onLayout = useCallback(
    (next: Rect[]) =>
      update((b) => ({
        ...b,
        widgets: b.widgets.map((w) => {
          const r = next.find((x) => x.id === w.id);
          const l = w.layout;
          if (!r || (r.x === l.x && r.y === l.y && r.w === l.w && r.h === l.h)) return w;
          return { ...w, layout: { x: r.x, y: r.y, w: r.w, h: r.h } };
        }),
      })),
    [update],
  );

  const scroller = useRef<HTMLDivElement>(null);
  const { first, last, onScroll } = useRowWindow(scroller);

  /** Why a refresh cannot act now (asked anyway, it would wait and look dead); null: it can. */
  const off: string | null =
    blocked === "connectionLost"
      ? S.off.connectionLost
      : blocked === "confirm" || (!started && unconfirmed)
        ? S.off.confirm
        : !started
          ? S.off.notStarted
          : paused
            ? S.off.paused
            : null;
  const refreshAllOff = widgets.length === 0 ? S.off.noWidgets : off;
  // A refused query is not sent again until it is edited: Refresh All leaves it out.
  const refreshAll = () => {
    for (const w of widgets) if (runs[w.id]?.status !== "stopped") refresh(w.id);
  };
  /** Pause and Resume are the user's: not while the board waits for something else. */
  const pauseOff = blocked !== null || !started ? (off ?? S.off.notStarted) : null;
  const name = shownName(board);
  const askToStart = () =>
    setConfirming({
      sqls: pendingConfirm,
      labels: pendingConfirm.map((sql) =>
        widgets
          .filter((w) => w.sql === sql)
          .map((w) => S.confirmWidget(w.title || S.frame.untitled, rateLabel(w)))
          .join(S.confirmWidgetSeparator),
      ),
    });
  // Said once for the board, politely: its frames carry their own message as plain text.
  let failed = 0;
  let refused = 0;
  for (const w of widgets) {
    const run = runs[w.id];
    if (run?.status === "stopped") refused += 1;
    else if (run?.error) failed += 1;
  }

  // ---- Adding, editing, duplicating, deleting widgets ----
  const [editing, setEditing] = useState<Editing | null>(null);
  const editingRef = useRef(editing);
  useSyncRef(editingRef, editing);
  const [deleting, setDeleting] = useState<Widget | null>(null);
  /** Why the last duplicate was not made (the board filled up in another tab). */
  const [editProblem, setEditProblem] = useState<string | null>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const boardRef = useRef(board);
  useSyncRef(boardRef, board);
  /**
   * Add, Duplicate and Delete move other widgets (a copy pushes them down, a deletion lets
   * them float up): not while the layout is locked. Edit keeps every place and size.
   */
  const addOff = !canAddWidget(board) ? E.full(MAX_WIDGETS) : board.locked ? E.locked : null;
  const deleteOff = board.locked ? E.locked : null;

  /**
   * Saves one edit. `apply` is pure and gets the board as it is then: saved elsewhere
   * meanwhile (`changed`), the edit is made once more on that version, never over it.
   */
  const saveEdit = useCallback(
    async (apply: (b: Board) => Board): Promise<BoardSaveResult> => {
      const first = await save(apply);
      return first.t === "changed" ? save(apply) : first;
    },
    [save],
  );

  const openAdd = () => {
    setEditProblem(null);
    const draft = newWidget(boardRef.current, "value");
    setEditing({ mode: "add", widget: draft, fresh: true, base: draft, addId: draft.id });
  };
  const onEdit = useCallback((id: string) => {
    const widget = boardRef.current.widgets.find((w) => w.id === id);
    if (!widget) return;
    setEditProblem(null);
    setEditing({ mode: "edit", widget, fresh: false, base: widget, addId: widget.id });
  }, []);
  /**
   * Why a duplicate or a deletion was not made, when it is news: the board filled up or its
   * layout was locked in another tab. Gone meanwhile: nothing to do, nothing to say. Other
   * failures are the board's own (`saveError`).
   */
  const sayWhyNot = useCallback((result: BoardSaveResult) => {
    if (result.t !== "failed") return;
    if (isEditError(result.error, FULL) || isEditError(result.error, LOCKED)) setEditProblem(result.error.message);
  }, []);
  const onDuplicate = useCallback(
    (id: string) => {
      setEditProblem(null);
      // Made here, not in the change: the change stays pure (it may run twice).
      const copyId = crypto.randomUUID();
      void saveEdit(
        applied((b) => {
          if (!hasWidget(b, id)) throw GONE;
          if (b.locked) throw LOCKED;
          if (!canAddWidget(b)) throw FULL;
          return duplicateWidget(b, id, () => copyId);
        }),
      ).then(sayWhyNot);
    },
    [saveEdit, sayWhyNot],
  );
  const onDelete = useCallback((id: string) => {
    const widget = boardRef.current.widgets.find((w) => w.id === id);
    if (widget) setDeleting(widget);
  }, []);
  const confirmDelete = (id: string) => {
    setDeleting(null);
    setEditProblem(null);
    // Already gone (deleted elsewhere, the board reloaded): nothing is sent, nothing is said.
    void saveEdit(
      applied((b) => {
        if (!hasWidget(b, id)) throw GONE;
        if (b.locked) throw LOCKED;
        return removeWidget(b, id);
      }),
    ).then(sayWhyNot);
  };

  /**
   * The editor's Save (#512's contract: resolve closes it, a rejection keeps it open with
   * the user's text and shows the reason). A refusal, a failure, a board changed twice
   * elsewhere, a board that filled up, the widget deleted elsewhere (Save then puts it
   * back), the widget edited elsewhere (Save then replaces that version): the dialog stays.
   * Never `update`: a refused query would close the dialog and lose the text.
   */
  const onSaveWidget = useCallback(
    async (w: Widget): Promise<void> => {
      const session = editingRef.current;
      if (!session) return;
      const { base } = session;
      const added: Widget = { ...(session.fresh ? sized(w) : w), id: session.addId };
      const apply = applied(
        session.mode === "add"
          ? (b: Board) => {
              // Already there: an earlier Save of this add landed late. `addWidget` replaces
              // it, so the newest text wins and nothing moves.
              if (!hasWidget(b, added.id)) {
                if (b.locked) throw LOCKED;
                if (!canAddWidget(b)) throw FULL;
              }
              return addWidget(b, added);
            }
          : (b: Board) => {
              const now = b.widgets.find((x) => x.id === w.id);
              if (!now) throw GONE;
              // Another tab edited this very widget since: never replaced without the user knowing.
              if (!sameWidget(now, base)) throw EDITED;
              return replaceWidget(b, w);
            },
      );
      const result = await saveEdit(apply);
      // Saved; or nobody waits any more (the tab was left or closed, the save goes on).
      if (result.t === "saved" || (result.t === "failed" && result.error.kind === "cancelled")) {
        setEditing((now) => (now === session ? null : now));
        return;
      }
      if (result.t === "failed" && isEditError(result.error, GONE)) {
        // The next Save puts it back, under a new id, at a free place: the user's text is not lost.
        const addId = crypto.randomUUID();
        setEditing((now) => (now === session ? { ...session, mode: "add", addId } : now));
      } else if (result.t === "failed" && isEditError(result.error, EDITED)) {
        // The next Save replaces the version now on the board (the one the user was told of).
        const theirs = useBoardDocs.getState().tabs[tabId]?.doc.board?.widgets.find((x) => x.id === w.id);
        if (theirs) setEditing((now) => (now === session ? { ...session, base: theirs } : now));
      }
      throw result.t === "changed" ? ({ kind: "io", message: E.changedTwice } satisfies AppError) : result.error;
    },
    [saveEdit, tabId],
  );

  // The editor closed with the focus nowhere (its opener is gone: the empty board's
  // button, a widget deleted meanwhile): the widget's menu button, else Add Widget.
  const edited = useRef<string | null>(null);
  useEffect(() => {
    if (editing) {
      edited.current = editing.mode === "edit" ? editing.widget.id : editing.addId;
      return;
    }
    const id = edited.current;
    edited.current = null;
    if (id === null) return;
    const now = document.activeElement;
    if (now && now !== document.body) return;
    const frame = [...(scroller.current?.querySelectorAll<HTMLElement>("[data-widget-frame]") ?? [])].find(
      (el) => el.getAttribute("data-widget-frame") === id,
    );
    const target = frame?.querySelector<HTMLElement>('[aria-haspopup="menu"]') ?? addButton.current;
    guardFocusRestore(() => target?.focus());
  }, [editing]);

  const renderItem = useCallback(
    (id: string) => {
      const widget = byId.get(id);
      const rect = rects.get(id);
      if (!widget || !rect) return null;
      return (
        <LiveFrame
          tabId={tabId}
          boardId={boardId}
          widget={widget}
          onRefresh={refresh}
          off={off}
          offscreen={rect.y + rect.h <= first || rect.y >= last}
          onEdit={onEdit}
          onDuplicate={onDuplicate}
          onDelete={onDelete}
          duplicateOff={addOff}
          deleteOff={deleteOff}
        />
      );
    },
    [byId, rects, tabId, boardId, refresh, off, first, last, onEdit, onDuplicate, onDelete, addOff, deleteOff],
  );
  // The widget the editor saves is already on the board (an edit, or an add whose save landed late): not one more.
  const editingThere = editing !== null && hasWidget(board, editing.mode === "edit" ? editing.widget.id : editing.addId);

  return (
    <>
      <div className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-1 px-5 pt-3 pb-2">
        <h2 {...tipIfCut(name)} className="max-w-full min-w-0 truncate text-lg font-semibold">
          {name}
        </h2>
        <p className="shrink-0 text-text-2">{widgets.length === 0 ? S.noWidgets : S.widgetCount(widgets.length)}</p>
        {started && paused && blocked === null && <p className="shrink-0 font-semibold">{S.paused}</p>}
        {/* Always there, so a count that changes is announced (and one that does not is not). */}
        <p role="status" data-board-problems="" className={failed + refused > 0 ? "shrink-0 font-semibold" : "sr-only"}>
          {S.problems(failed, refused)}
        </p>
        <span className="flex-1" />
        <div role="group" aria-label={S.toolbar} className="flex shrink-0 items-center gap-0.5">
          <button ref={addButton} type="button" {...tip(addOff)} {...softDisabled(addOff !== null, openAdd)} className={barButton}>
            <Plus size={14} aria-hidden="true" />
            {E.addWidget}
          </button>
          <button type="button" {...tip(refreshAllOff)} {...softDisabled(refreshAllOff !== null, refreshAll)} className={barButton}>
            <RefreshCw size={14} aria-hidden="true" />
            {S.refreshAll}
          </button>
          <button
            type="button"
            {...tip(pauseOff)}
            {...softDisabled(pauseOff !== null, () => runner.setPaused(!paused))}
            className={barButton}
          >
            {paused && pauseOff === null ? <Play size={14} aria-hidden="true" /> : <Pause size={14} aria-hidden="true" />}
            {paused && pauseOff === null ? S.resume : S.pause}
          </button>
          <button
            type="button"
            {...tip(board.locked ? S.unlockHint : S.lockHint)}
            onClick={() => update((b) => ({ ...b, locked: !b.locked }))}
            className={barButton}
          >
            {board.locked ? <LockOpen size={14} aria-hidden="true" /> : <Lock size={14} aria-hidden="true" />}
            {board.locked ? S.unlock : S.lock}
          </button>
        </div>
      </div>
      {saveError && (
        <p role="alert" className="shrink-0 px-5 pb-2 text-danger-text">
          {S.saveFailed(saveError.message)}
        </p>
      )}
      {editProblem && (
        <p role="alert" className="shrink-0 px-5 pb-2 text-danger-text">
          {editProblem}
        </p>
      )}
      {blocked === "connectionLost" && (
        <div className="flex shrink-0 items-center gap-2 border-y border-sep px-5 py-1.5">
          <AlertTriangle size={14} aria-hidden="true" className="shrink-0 text-warning" />
          <p role="alert" className="min-w-0 flex-1">
            {S.connectionLost}
          </p>
          <button type="button" onClick={runner.retryConnection} className={button}>
            {S.retryConnection}
          </button>
        </div>
      )}
      {unconfirmed && blocked !== "connectionLost" && (
        <div className="flex shrink-0 items-center gap-2 border-y border-sep px-5 py-1.5">
          <AlertTriangle size={14} aria-hidden="true" className="shrink-0 text-warning" />
          <p role="status" className="min-w-0 flex-1">
            {S.confirmAll} {S.confirmCount(pendingConfirm.length)}
          </p>
          <button type="button" onClick={askToStart} className={button}>
            {S.start}
          </button>
        </div>
      )}
      <div
        ref={scroller}
        role="group"
        aria-label={S.widgetsLabel}
        onScroll={onScroll}
        className="min-h-0 flex-1 overflow-auto px-3.5 pb-3"
      >
        {widgets.length > 0 && (
          <Grid items={items} locked={board.locked} titleOf={titleOf} renderItem={renderItem} onChange={onLayout} />
        )}
      </div>
      {confirming && (
        <ConfirmRunDialog
          connectionName={workspace.name}
          envTag={env.envTag}
          safeMode={env.mode}
          statements={confirming.sqls}
          labels={confirming.labels}
          flagged={confirming.sqls.map((_, i) => i)}
          onCancel={() => setConfirming(null)}
          onRun={() => {
            const { sqls } = confirming;
            setConfirming(null);
            runner.confirm(sqls);
          }}
        />
      )}
      {editing && (
        // The preview runs on the board's read-only session and nothing else; under
        // "confirm all queries" it asks first, and that confirmation is the preview's only:
        // the saved widget waits for its own (Start), as an edited query does (spec M5).
        <WidgetEditor
          workspace={workspace}
          initial={editing.widget}
          title={editing.fresh ? E.addTitle : E.editTitle}
          confirmEach={env.mode === "confirmAll"}
          run={runner.runAdHoc}
          onSave={onSaveWidget}
          onCancel={() => setEditing(null)}
          otherWidgets={widgets.length - (editingThere ? 1 : 0)}
        />
      )}
      {deleting && (
        <ConfirmDialog
          title={E.deleteTitle}
          // The title is the user's text: cut, its invisible and reordering characters shown as marks.
          message={E.deleteBody(safeLabel(deleting.title || S.frame.untitled, MAX_TITLE_SHOWN))}
          confirmLabel={E.deleteConfirm}
          cancelLabel={E.cancel}
          onConfirm={() => confirmDelete(deleting.id)}
          onCancel={() => setDeleting(null)}
          // Its widget is gone once deleted: the focus goes to Add Widget.
          fallbackFocus={() => addButton.current}
        />
      )}
    </>
  );
}
