import { type ReactNode, useCallback, useEffect, useRef, useState } from "react";
import { strings } from "../../lib/strings";
import { tipIfCut } from "../../lib/tooltip";
import type { BoardSummary } from "../../lib/types";
import { type Tab, type Workspace, canOpenBoards, capabilitiesOf, useWorkspaces } from "../../stores/workspaces";
import { focusActiveTab } from "../workspace/focusActiveTab";
import { BoardList, shownName } from "./BoardList";
import { isBoardProblem, useBoardDocument } from "./useBoardDocument";

const S = strings.boards;
const button =
  "rounded-sm border border-border px-3 py-1 text-text outline-none hover:bg-surface-2 focus-visible:focus-ring";

export type BoardTabData = Extract<Tab, { kind: "board" }>;

/**
 * The workspace's Metrics Board tab: the connection's boards on the left, the board shown on
 * the right (at this step its name and how many widgets it has; the live board is Task 10's).
 * On a connection without metrics boards (a tab restored from another version, or on a
 * connection that is not SQL) it says so and offers to close: nothing is read, nothing runs.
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
  /** The connection's boards as last read (null: not read, or the read failed). */
  const [boards, setBoards] = useState<BoardSummary[] | null>(null);
  /** Boards the store said are not there although the list named them: not read again by themselves. */
  const [gone, setGone] = useState<ReadonlySet<string>>(() => new Set());
  /** The board the tab showed was not there any more: another one (or none) is shown. */
  const [missing, setMissing] = useState(false);
  const [listRound, setListRound] = useState(0);

  // Only a board the list holds is read: one that was deleted, or that another connection
  // owns, is never asked for (and a board that is not shown runs nothing).
  const usable = boards?.filter((b) => !gone.has(b.id)) ?? null;
  const listed = usable?.find((b) => b.id === boardId) ?? null;
  const doc = useBoardDocument(connectionId, listed?.id ?? null);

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
      setBoards(list);
      if (list) follow(list, goneRef.current);
    },
    [follow],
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
    [setBoardTabBoard, wsId, tabId, boardId, shownAt, reload],
  );

  const notice = doc.notice ?? (missing ? S.missing : "");
  let body: ReactNode;
  if (usable === null) {
    // The list says what it is doing (loading, or why it failed, with its own Try again).
    body = null;
  } else if (shown) {
    const name = shownName(shown);
    body = (
      <>
        <h2 {...tipIfCut(name)} className="max-w-full truncate text-lg font-semibold">
          {name}
        </h2>
        {doc.error && (
          <p role="alert" className="text-danger-text">
            {S.saveFailed(doc.error.message)}
          </p>
        )}
        <p className="text-text-2">{shown.widgets.length === 0 ? S.noWidgets : S.widgetCount(shown.widgets.length)}</p>
      </>
    );
  } else if (doc.error && doc.error.kind !== "notFound") {
    // Never tried again by itself: the user asks, or picks another board.
    body = (
      <>
        <p role="alert" className="text-danger-text">
          {isBoardProblem(doc.error) ? doc.error.message : S.loadFailed(doc.error.message)}
        </p>
        <button type="button" onClick={reload} className={button}>
          {S.retry}
        </button>
      </>
    );
  } else if (listed) {
    body = <p className="text-text-2">{S.loading}</p>;
  } else {
    body = <p className="text-text-2">{usable.length === 0 ? S.emptyHint : S.choose}</p>;
  }

  return (
    <div className="flex h-full min-h-0">
      <BoardList
        connectionId={connectionId}
        selectedId={listed?.id ?? null}
        onSelect={onSelect}
        onBoards={onBoards}
        reloadKey={listRound}
      />
      <div className="flex min-w-0 flex-1 flex-col items-start gap-2 p-5">
        {/* Always there, so a message that arrives is announced. */}
        <p role="status" className={notice ? "text-warning" : "sr-only"}>
          {notice}
        </p>
        {body}
      </div>
    </div>
  );
}
