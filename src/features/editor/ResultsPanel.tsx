import { CircleAlert } from "lucide-react";
import { type KeyboardEvent, type ReactNode, useEffect, useId, useRef, useState } from "react";
import { useEffectiveShortcut } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import { strings } from "../../lib/strings";
import { type Dialect, MAX_RESULT_ROWS, MAX_RESULT_SETS, type ResultSet, type StatementOutcome } from "../../lib/types";
import type { QueryRun } from "../../stores/queryRuns";
import { ResultGrid } from "../grid/ResultGrid";
import { useWindowedList } from "./useWindowedList";

type View = "data" | "message";

const tabClass = (selected: boolean) =>
  `flex h-6 items-center rounded-md px-2.5 text-sm outline-none focus-visible:focus-ring ${
    selected ? "bg-seg-sel text-text" : "text-text-2 hover:bg-seg-sel"
  }`;

/**
 * ← / → (Home / End) between the tabs of a tab list, choosing as they go (automatic
 * activation): one Tab stop for the list, the selected tab.
 */
function onTabListKey(e: KeyboardEvent<HTMLElement>) {
  if (e.ctrlKey || e.metaKey || e.altKey) return;
  const tabs = [...e.currentTarget.querySelectorAll<HTMLElement>('[role="tab"]')];
  const at = tabs.indexOf(document.activeElement as HTMLElement);
  if (at < 0) return;
  const next =
    e.key === "ArrowRight" ? at + 1 : e.key === "ArrowLeft" ? at - 1 : e.key === "Home" ? 0 : e.key === "End" ? -1 : null;
  if (next === null) return;
  e.preventDefault();
  const tab = tabs[(next + tabs.length) % tabs.length];
  tab.focus();
  tab.click();
}

/** Message shows at most this many characters of a statement: a huge INSERT stays cheap to draw. */
const MESSAGE_SQL_MAX = 2000;

/** A statement's SQL as Message shows it above its outcome (#156): trimmed, cut when very long. */
function StatementSql({ text }: { text: string | undefined }) {
  const sql = text?.trim();
  if (!sql) return null;
  return (
    <pre className="whitespace-pre-wrap break-words text-text-2">
      {sql.length > MESSAGE_SQL_MAX ? strings.query.sqlCut(sql.slice(0, MESSAGE_SQL_MAX)) : sql}
    </pre>
  );
}

interface MessageItem {
  key: number | string;
  node: ReactNode;
}

/** From this many entries the Message list is windowed; below, every entry is drawn as ever. */
export const MESSAGE_WINDOW_FROM = 60;

/**
 * The Message view: one `<li>` per statement, then the run's own lines (running, cancelled,
 * an error with no statement). A long script is windowed (#434): only the entries near the
 * viewport are in the DOM, each carrying `aria-setsize` / `aria-posinset`; the scroller is a
 * Tab stop then, so the arrow / Page / Home / End keys scroll it natively.
 */
function MessageView({ run, items }: { run: QueryRun; items: MessageItem[] }) {
  const trailing = (
    <>
      {run.running && <p className="text-text-2">{strings.query.running}</p>}
      {run.cancelled && <p className="text-text-2">{strings.query.cancelled}</p>}
      {run.error && run.error.index === null && (
        <p role="alert" className="break-words text-danger-text">
          {strings.query.failedNoIndex(run.error.message)}
        </p>
      )}
      {run.error?.kind === "connectionLost" && <p className="text-text-2">{strings.query.connectionLostHint}</p>}
    </>
  );
  if (items.length < MESSAGE_WINDOW_FROM) {
    return (
      <div className="min-h-0 flex-1 overflow-auto px-3 py-2 font-mono text-sm">
        <ol className="flex flex-col gap-2">
          {items.map((it) => (
            <li key={it.key}>{it.node}</li>
          ))}
        </ol>
        {trailing}
      </div>
    );
  }
  return <WindowedMessages key={run.id} run={run} items={items} trailing={trailing} />;
}

function WindowedMessages({ run, items, trailing }: { run: QueryRun; items: MessageItem[]; trailing: ReactNode }) {
  const { scroller, indices, total, offsets, measure, scrollToRow, onScroll } = useWindowedList(items.length);
  // The run stopped on an error: bring the failed statement (the last entry) into view.
  const failed = run.error?.index != null;
  const scrollRef = useRef(scrollToRow);
  scrollRef.current = scrollToRow;
  const lastIndex = items.length - 1;
  useEffect(() => {
    if (failed) scrollRef.current(lastIndex);
  }, [failed, lastIndex]);
  return (
    <div
      ref={scroller}
      onScroll={onScroll}
      // A scroll container with no focusable child must be a Tab stop to scroll by keyboard.
      tabIndex={0}
      className="min-h-0 flex-1 overflow-auto px-3 py-2 font-mono text-sm outline-none focus-visible:focus-ring"
    >
      <ol className="relative" style={{ height: total }}>
        {indices.map((i) => (
          <li
            key={items[i].key}
            ref={measure(i)}
            aria-setsize={items.length}
            aria-posinset={i + 1}
            className="absolute inset-x-0 pb-2"
            style={{ top: offsets[i] }}
          >
            {items[i].node}
          </li>
        ))}
      </ol>
      {trailing}
    </div>
  );
}

/** Every result set of a statement: `result`, then the ones it sent after it (a MySQL CALL, #36). */
function setsOf(outcome: StatementOutcome): ResultSet[] {
  return outcome.result ? [outcome.result, ...(outcome.more ?? [])] : [];
}

/** One result set the Data view can show: set `set` (0-based) of the `of` that statement `index` returned. */
interface ShownSet {
  index: number;
  set: number;
  of: number;
  data: ResultSet;
  outcome: StatementOutcome;
}

/** What the row details panel of a SQL tab shows: the result set on screen and its selected row. */
export interface ShownRow {
  data: ResultSet;
  /** Row of `data` (the grid's active cell row), null when none is selected. */
  row: number | null;
}

interface Props {
  run: QueryRun | undefined;
  /**
   * The result set shown in the grid and its selected row, each time either changes; null
   * when no grid is shown (no run, the Message view, a run without rows yet) (#115).
   */
  onShownRow?: (shown: ShownRow | null) => void;
  /** Space / grid.rowDetails in the results grid. */
  onToggleDetails?: () => void;
  /** Each new value puts the focus in the results grid (Escape in the row details). */
  focusRequest?: number;
  /** The connection's dialect: the results' cell menu copies rows as SQL INSERT in it. */
  dialect?: Dialect;
}

/**
 * The results of a SQL tab: Data (the result sets in the grid, one tab per set when there
 * are several, a statement that sent several sets giving one tab to each, #36) and Message
 * (what each statement did, the error, a cancel). A run shows Data when it returned rows and
 * nothing went wrong, else Message (statements without rows, an error or a cancel are only
 * seen there); a tab chosen by hand stays until the next run. Only the set shown has a grid.
 */
export function ResultsPanel({ run, onShownRow, onToggleDetails, focusRequest, dialect }: Props) {
  // Both choices hold for the run they were made in only.
  const [selected, setSelected] = useState<{ run: number; index: number; set: number } | null>(null);
  const [chosen, setChosen] = useState<{ run: number; view: View } | null>(null);
  /** The row selected in the grid, for the result set it was selected in. */
  const [pick, setPick] = useState<ShownRow | null>(null);
  /** The run whose error Message has shown: its mark on the Message tab is gone for good (#156). */
  const [errorSeen, setErrorSeen] = useState<number | null>(null);
  const runShortcut = useEffectiveShortcut("editor.run");
  const uid = useId();

  const sets: ShownSet[] = run
    ? run.results.flatMap((r) => {
        const all = setsOf(r.outcome);
        return all.map((data, set) => ({ index: r.index, set, of: all.length, data, outcome: r.outcome }));
      })
    : [];
  const active =
    sets.find(
      (s) => run && selected?.run === run.id && s.index === selected.index && s.set === selected.set,
    ) ?? sets[0];
  const result = active?.data ?? null;
  const preferred: View = sets.length > 0 && !run?.error && !run?.cancelled ? "data" : "message";
  const view = run && chosen?.run === run.id ? chosen.view : preferred;
  const shownData = run && view === "data" ? result : null;
  // The grid starts each result set with no selection, and so does a grid shown again (after
  // the Message view): a row picked before is forgotten as soon as another set is on screen.
  if (pick !== null && pick.data !== shownData) setPick(null);
  const shownRow = pick && pick.data === shownData ? pick.row : null;
  if (run?.error && view === "message" && errorSeen !== run.id) setErrorSeen(run.id);
  const onShownRowRef = useRef(onShownRow);
  onShownRowRef.current = onShownRow;
  useEffect(() => {
    onShownRowRef.current?.(shownData ? { data: shownData, row: shownRow } : null);
  }, [shownData, shownRow]);

  if (!run) {
    return <p className="p-3 text-muted">{strings.query.empty(formatShortcut(runShortcut))}</p>;
  }
  const views: { view: View; label: string }[] = [
    { view: "data", label: strings.query.dataTab },
    { view: "message", label: strings.query.messageTab },
  ];
  const ordered = [...run.results].sort((a, b) => a.index - b.index);
  // An error the Data view hides: the Message tab carries a mark until it is shown (#156).
  const errorHidden = view === "data" && run.error !== null && errorSeen !== run.id;
  const failedAt = run.error?.index ?? null;
  /** What the statement the run failed at sent before its error (#36): shown with the error. */
  const received = failedAt === null ? undefined : run.results.find((r) => r.index === failedAt);
  const receivedSets = received ? setsOf(received.outcome) : [];
  const rowsIn = (all: ResultSet[]) => all.reduce((n, set) => n + set.rows.length, 0);
  // A set of a statement that sent several, or sent before an error, says which one it is.
  const setHeader =
    active && result && (active.of > 1 || active.index === failedAt)
      ? strings.query.setHeader(
          active.set + 1,
          active.of,
          active.outcome.setsDropped ?? 0,
          result.rows.length,
          active.outcome.elapsedMs,
          result.truncated ? MAX_RESULT_ROWS : null,
          active.index === failedAt,
        )
      : null;

  // Each statement that ran or failed: its SQL, then what it did (#156).
  const messageItems: MessageItem[] = ordered
    .filter((r) => r !== received)
    .map((r) => {
      const all = setsOf(r.outcome);
      const dropped = r.outcome.setsDropped ?? 0;
      return {
        key: r.index,
        node: (
          <>
            <StatementSql text={run.statements[r.index]} />
            <p>
              {all.length > 1
                ? strings.query.statementSets(
                    r.index + 1,
                    all.length,
                    rowsIn(all),
                    r.outcome.elapsedMs,
                    all.some((set) => set.truncated) ? MAX_RESULT_ROWS : null,
                  )
                : r.outcome.result
                  ? strings.query.statementRows(
                      r.index + 1,
                      r.outcome.result.rows.length,
                      r.outcome.elapsedMs,
                      r.outcome.result.truncated,
                    )
                  : r.outcome.rowsAffected === null
                    ? strings.query.done(r.index + 1, r.outcome.elapsedMs)
                    : strings.query.rowsAffected(r.index + 1, r.outcome.rowsAffected, r.outcome.elapsedMs)}
            </p>
            {dropped > 0 && <p>{strings.query.setsDropped(r.index + 1, dropped, MAX_RESULT_SETS)}</p>}
            {/* A command that also returned rows (a PostgreSQL rule's SELECT, a CALL that ended with a write): its own count too. */}
            {r.outcome.result && r.outcome.rowsAffected !== null && (
              <p>{strings.query.rowsAffected(r.index + 1, r.outcome.rowsAffected, r.outcome.elapsedMs)}</p>
            )}
          </>
        ),
      };
    });
  if (run.error && failedAt !== null) {
    messageItems.push({
      key: "failed",
      node: (
        <>
          <StatementSql text={run.statements[failedAt]} />
          {receivedSets.length > 0 && (
            <p>{strings.query.receivedBeforeError(failedAt + 1, receivedSets.length, rowsIn(receivedSets))}</p>
          )}
          <p role="alert" className="break-words text-danger-text">
            {strings.query.failed(failedAt + 1, run.error.message)}
          </p>
        </>
      ),
    });
  }

  return (
    <div className="flex h-full min-h-0 flex-col bg-content">
      <div
        role="tablist"
        aria-label={strings.query.resultsLabel}
        onKeyDown={onTabListKey}
        className="flex h-8 shrink-0 items-center gap-1 border-b border-grid-sep bg-bottom px-2"
      >
        {views.map((v) => {
          const marked = v.view === "message" && errorHidden;
          return (
            <button
              key={v.view}
              type="button"
              role="tab"
              id={`${uid}-${v.view}`}
              aria-selected={v.view === view}
              aria-controls={`${uid}-panel`}
              aria-label={marked ? strings.query.messageTabError : undefined}
              tabIndex={v.view === view ? 0 : -1}
              onClick={() => setChosen({ run: run.id, view: v.view })}
              className={`${tabClass(v.view === view)} gap-1`}
            >
              {v.label}
              {marked && <CircleAlert aria-hidden size={12} strokeWidth={2} className="text-danger-text" />}
            </button>
          );
        })}
        {view === "data" && active && result && (
          <span className="ml-auto truncate text-sm text-text-2">
            {setHeader ?? strings.query.resultHeader(result.rows.length, active.outcome.elapsedMs, result.truncated)}
          </span>
        )}
      </div>
      <div
        role="tabpanel"
        id={`${uid}-panel`}
        aria-labelledby={`${uid}-${view}`}
        className="flex min-h-0 flex-1 flex-col"
      >
        {view === "data" ? (
          <>
            {sets.length > 1 && (
              <div
                role="tablist"
                aria-label={strings.query.resultSetsLabel}
                onKeyDown={onTabListKey}
                // A CALL may send up to MAX_RESULT_SETS sets: the tabs scroll, they never wrap.
                className="flex shrink-0 scroll-px-2 gap-1 overflow-x-auto border-b border-grid-sep px-2 py-1"
              >
                {sets.map((s, n) => (
                  <button
                    key={`${s.index}-${s.set}`}
                    type="button"
                    role="tab"
                    id={`${uid}-set-${s.index}-${s.set}`}
                    aria-selected={s === active}
                    aria-controls={`${uid}-set-panel`}
                    tabIndex={s === active ? 0 : -1}
                    onClick={() => setSelected({ run: run.id, index: s.index, set: s.set })}
                    className={`${tabClass(s === active)} shrink-0 whitespace-nowrap`}
                  >
                    {strings.query.resultTab(n + 1)}
                  </button>
                ))}
              </div>
            )}
            {result ? (
              <div
                className="min-h-0 flex-1"
                // With several sets, the grid is the panel of the "Result N" tabs.
                {...(sets.length > 1 && {
                  role: "tabpanel",
                  id: `${uid}-set-panel`,
                  "aria-labelledby": `${uid}-set-${active?.index}-${active?.set}`,
                })}
              >
                <ResultGrid
                  data={result}
                  dialect={dialect}
                  onSelectRow={(row) => setPick({ data: result, row })}
                  onToggleDetails={onToggleDetails}
                  focusRequest={focusRequest}
                />
              </div>
            ) : (
              <p className="p-3 text-sm text-text-2">{run.running ? strings.query.running : strings.query.noData}</p>
            )}
          </>
        ) : (
          <MessageView run={run} items={messageItems} />
        )}
      </div>
    </div>
  );
}
