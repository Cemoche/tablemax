import { AlertTriangle, Lock, LockOpen, Pause, Play, RefreshCw } from "lucide-react";
import { type ReactNode, type RefObject, memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { AppError, Board, BoardSummary, Widget } from "../../lib/types";
import { useBoardDocs } from "../../stores/boardDocs";
import { type Tab, type Workspace, canOpenBoards, capabilitiesOf, useWorkspaces } from "../../stores/workspaces";
import { ConfirmRunDialog } from "../safety/ConfirmRunDialog";
import { focusActiveTab } from "../workspace/focusActiveTab";
import { useLiveEnv } from "../workspace/useLiveEnv";
import { BoardGrid, DRAG_HANDLE_PROPS, ROW_PX } from "./BoardGrid";
import { BoardList, shownName } from "./BoardList";
import { type Rect, compact } from "./layout";
import { refreshIntervalMs } from "./scheduler";
import { isBoardProblem, useBoardDocument } from "./useBoardDocument";
import { useBoardRunner, useWidgetRun } from "./useBoardRunner";
import { WidgetFrame } from "./WidgetFrame";

const S = strings.boards;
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
  goneRef.current = gone;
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
    body = <LiveBoard workspace={workspace} tabId={tabId} board={shown} update={doc.update} saveError={doc.error} />;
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
}

/** One widget's frame with its run, read from the store by the frame itself. */
const LiveFrame = memo(function LiveFrame({ tabId, boardId, widget, onRefresh, off, offscreen }: LiveFrameProps) {
  const run = useWidgetRun(tabId, boardId, widget);
  return (
    <WidgetFrame
      widget={widget}
      run={run}
      onRefresh={onRefresh}
      dragHandleProps={DRAG_HANDLE_PROPS}
      refreshOff={run.status === "needsConfirm" ? S.off.confirm : off}
      offscreen={offscreen}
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
  /** Why the last change was not saved. */
  saveError: AppError | null;
}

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
function LiveBoard({ workspace, tabId, board, update, saveError }: LiveBoardProps) {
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
        />
      );
    },
    [byId, rects, tabId, boardId, refresh, off, first, last],
  );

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
    </>
  );
}
