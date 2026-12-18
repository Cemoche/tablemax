import { CircleAlert } from "lucide-react";
import { type KeyboardEvent, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useEffectiveShortcut } from "../../lib/keymap";
import { formatShortcut } from "../../lib/platform";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import { type Dialect, MAX_RESULT_ROWS, MAX_RESULT_SETS, type ResultSet, type StatementOutcome } from "../../lib/types";
import type { QueryRun } from "../../stores/queryRuns";
import { StatusText } from "../chrome/StatusText";
import { ResultGrid } from "../grid/ResultGrid";
import { setsOf } from "./resultExport";
import { type RowKey, useWindowedList } from "./useWindowedList";
import { useSyncRef } from "../../lib/useSyncRef";

type View = "data" | "message";

const tabClass = (selected: boolean) =>
  `flex h-6 items-center rounded-md px-2.5 text-sm outline-none focus-visible:focus-ring ${
    selected ? "bg-seg-sel text-text" : "text-text-2 hover:bg-seg-sel"
  }`;

/** A button of the results' header (Copy all messages): the tabs' size, never a fill. */
const headerButton =
  "flex h-6 shrink-0 items-center rounded-md px-2.5 text-sm text-text-2 outline-none hover:bg-seg-sel focus-visible:focus-ring";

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
function shownSql(text: string | undefined): string | null {
  const sql = text?.trim();
  if (!sql) return null;
  return sql.length > MESSAGE_SQL_MAX ? strings.query.sqlCut(sql.slice(0, MESSAGE_SQL_MAX)) : sql;
}

/** One line of the Message view, as text: what is drawn and what "Copy all messages" copies. */
interface MessageLine {
  text: string;
  /** The error: drawn as an alert. */
  alert?: boolean;
  /** A note of the run (running, cancelled, the reconnect hint): secondary text. */
  note?: boolean;
  /** Running / cancelled: drawn in the polite live region (StatusText), announced once. */
  status?: boolean;
}

/** One entry of the Message view: a statement (1-based `stmt`), its SQL as shown, its lines. */
interface MessageItem {
  key: RowKey;
  stmt: number;
  sql: string | null;
  lines: MessageLine[];
  /** The statement the run failed at (always the last entry). */
  failed?: boolean;
}

/** From this many entries the Message list is windowed; below, every entry is drawn as ever. */
export const MESSAGE_WINDOW_FROM = 60;
/** The space between two entries (`gap-2`); a windowed row adds it after itself. */
const MESSAGE_GAP = 8;
/** "Copy all messages" stops before going past this many bytes (UTF-8). */
export const MESSAGE_COPY_MAX = 1024 * 1024;

function Line({ line }: { line: MessageLine }) {
  if (line.alert)
    return (
      <p role="alert" className="break-words text-danger-text">
        {line.text}
      </p>
    );
  return <p className={line.note ? "text-text-2" : undefined}>{line.text}</p>;
}

function Entry({ item }: { item: MessageItem }) {
  return (
    <>
      {item.sql !== null && <pre className="whitespace-pre-wrap break-words text-text-2">{item.sql}</pre>}
      {item.lines.map((line, n) => (
        <Line key={n} line={line} />
      ))}
    </>
  );
}

/**
 * The text "Copy all messages" puts on the clipboard: one block per entry, in order (`#n`,
 * its SQL as the list shows it, cut the same way, then its lines), then the run's own lines;
 * nothing the list does not show. Past `max` bytes (UTF-8) it cuts from the MIDDLE: the
 * failed entry (the last one, the thing pasted into a ticket) and the run's own lines are
 * always kept, the first entries fill the rest, and one line saying how many entries were
 * left out stands where they were. `copied` counts the entries in the text.
 */
export function messagesText(items: MessageItem[], trailing: MessageLine[], max = MESSAGE_COPY_MAX) {
  const enc = new TextEncoder();
  const blockOf = (it: MessageItem) =>
    [`#${it.stmt}`, ...(it.sql === null ? [] : [it.sql]), ...it.lines.map((l) => l.text)].join("\n");
  const sizeOf = (block: string) => enc.encode(block).length + 2;
  const last = items[items.length - 1] as MessageItem | undefined;
  const kept = last?.failed ? last : undefined;
  const head = kept ? items.slice(0, -1) : items;
  const tail: string[] = [];
  if (kept) tail.push(blockOf(kept));
  if (trailing.length > 0) tail.push(trailing.map((l) => l.text).join("\n"));
  // Room for the kept blocks and for the line that says what was left out.
  let size = tail.reduce((n, b) => n + sizeOf(b), 0) + sizeOf(strings.query.messagesCopyCut(items.length));
  const blocks: string[] = [];
  for (const it of head) {
    const block = blockOf(it);
    if (size + sizeOf(block) > max) break;
    blocks.push(block);
    size += sizeOf(block);
  }
  const left = head.length - blocks.length;
  if (left > 0) blocks.push(strings.query.messagesCopyCut(left));
  blocks.push(...tail);
  return { text: blocks.join("\n\n"), copied: items.length - left, total: items.length };
}

/**
 * The Message view: one `<li>` per statement, then the run's own lines (running, cancelled,
 * an error with no statement). ONE scroller and one list whatever the number of entries, so
 * a streaming run that crosses `MESSAGE_WINDOW_FROM` keeps its scroll position, its rows and
 * a text selection. Below that, the entries are drawn as ever (a plain list, every entry,
 * measured but not placed). From it the list is windowed (#434): only the entries near the
 * viewport are in the DOM, each carrying `aria-setsize` / `aria-posinset`; the scroller is a
 * named region and a Tab stop then, so the arrow / Page / Home / End keys scroll it natively;
 * a run that failed keeps its failed entry (the last one) in view until the user scrolls.
 */
function MessageView({
  run,
  items,
  trailing,
  labelledBy,
}: {
  run: QueryRun;
  items: MessageItem[];
  trailing: MessageLine[];
  labelledBy: string;
}) {
  const keys = useMemo(() => items.map((it) => it.key), [items]);
  const windowed = items.length >= MESSAGE_WINDOW_FROM;
  const { scroller, indices, total, offsets, measure, pin, onScroll, onWheel, onTouchStart, onPointerDown, onKeyDown } =
    useWindowedList(keys, {
    gap: MESSAGE_GAP,
    enabled: windowed,
  });
  // The run stopped on an error: bring the failed statement (the last entry) into view.
  const failed = windowed && run.error?.index != null;
  const lastIndex = items.length - 1;
  useLayoutEffect(() => {
    if (failed) pin(lastIndex);
  }, [failed, lastIndex, pin]);
  return (
    <div
      ref={scroller}
      onScroll={onScroll}
      onWheel={onWheel}
      onTouchStart={onTouchStart}
      onPointerDown={onPointerDown}
      onKeyDown={onKeyDown}
      // A scroll container with no focusable child must be a Tab stop to scroll by keyboard.
      {...(windowed && { tabIndex: 0, role: "region", "aria-labelledby": labelledBy })}
      className={`min-h-0 flex-1 overflow-auto px-3 py-2 font-mono text-sm${
        windowed ? " outline-none [overflow-anchor:none] focus-visible:focus-ring" : ""
      }`}
    >
      <ol className={windowed ? "relative" : "flex flex-col gap-2"} style={windowed ? { height: total } : undefined}>
        {(windowed ? indices : items.map((_, i) => i)).map((i) => (
          <li
            key={items[i].key}
            ref={measure(items[i].key)}
            {...(windowed && {
              "aria-setsize": items.length,
              "aria-posinset": i + 1,
              className: "absolute inset-x-0",
              style: { top: offsets[i] },
            })}
          >
            <Entry item={items[i]} />
          </li>
        ))}
      </ol>
      <StatusText text={trailing.find((l) => l.status)?.text} className="text-text-2" />
      {trailing
        .filter((l) => !l.status)
        .map((line, n) => (
          <Line key={n} line={line} />
        ))}
    </div>
  );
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
  /**
   * Export… in the Data view's bar (import / export plan, Task 11): the whole result of the
   * statement shown (`index`), run again. Absent: no button (a connection that cannot export).
   */
  onExport?: (index: number) => void;
}

/**
 * The results of a SQL tab: Data (the result sets in the grid, one tab per set when there
 * are several, a statement that sent several sets giving one tab to each, #36) and Message
 * (what each statement did, the error, a cancel). A run shows Data when it returned rows and
 * nothing went wrong, else Message (statements without rows, an error or a cancel are only
 * seen there); a tab chosen by hand stays until the next run. Only the set shown has a grid.
 */
export function ResultsPanel({ run, onShownRow, onToggleDetails, focusRequest, dialect, onExport }: Props) {
  // Both choices hold for the run they were made in only.
  const [selected, setSelected] = useState<{ run: number; index: number; set: number } | null>(null);
  const [chosen, setChosen] = useState<{ run: number; view: View } | null>(null);
  /** The row selected in the grid, for the result set it was selected in. */
  const [pick, setPick] = useState<ShownRow | null>(null);
  /** The run whose error Message has shown: its mark on the Message tab is gone for good (#156). */
  const [errorSeen, setErrorSeen] = useState<number | null>(null);
  const runShortcut = useEffectiveShortcut("editor.run");
  const uid = useId();
  /** What "Copy all messages" did, for the run it did it in; gone after a few seconds. */
  const [copy, setCopy] = useState<{ run: number; text: string } | null>(null);
  useEffect(() => {
    if (!copy) return;
    const id = setTimeout(() => setCopy(null), 3000);
    return () => clearTimeout(id);
  }, [copy]);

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
  useSyncRef(onShownRowRef, onShownRow);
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
  /** What one statement did, as Message words it (#156). */
  const statementLine = (r: (typeof run.results)[number]) => {
    const all = setsOf(r.outcome);
    if (all.length > 1) {
      const cap = all.some((set) => set.truncated) ? MAX_RESULT_ROWS : null;
      return strings.query.statementSets(r.index + 1, all.length, rowsIn(all), r.outcome.elapsedMs, cap);
    }
    if (r.outcome.result) {
      const { rows, truncated } = r.outcome.result;
      return strings.query.statementRows(r.index + 1, rows.length, r.outcome.elapsedMs, truncated);
    }
    return r.outcome.rowsAffected === null
      ? strings.query.done(r.index + 1, r.outcome.elapsedMs)
      : strings.query.rowsAffected(r.index + 1, r.outcome.rowsAffected, r.outcome.elapsedMs);
  };
  // Announced once, when the run has ended well: the last statement's line, never one per statement.
  const lastDone = ordered.length > 0 ? ordered[ordered.length - 1] : undefined;
  const finished = !run.running && !run.cancelled && !run.error && lastDone;
  const doneSummary = finished ? strings.query.runFinished(statementLine(lastDone)) : null;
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

  // Each statement that ran or failed: its SQL, then what it did (#156). Keys hold the run:
  // a height measured in one run is never taken for another.
  const messageItems: MessageItem[] = ordered
    .filter((r) => r !== received)
    .map((r) => {
      const dropped = r.outcome.setsDropped ?? 0;
      const lines: MessageLine[] = [
        {
          text: statementLine(r),
        },
      ];
      if (dropped > 0) lines.push({ text: strings.query.setsDropped(r.index + 1, dropped, MAX_RESULT_SETS) });
      // A command that also returned rows (a PostgreSQL rule's SELECT, a CALL that ended with a write): its own count too.
      if (r.outcome.result && r.outcome.rowsAffected !== null)
        lines.push({ text: strings.query.rowsAffected(r.index + 1, r.outcome.rowsAffected, r.outcome.elapsedMs) });
      return { key: `${run.id}:${r.index}`, stmt: r.index + 1, sql: shownSql(run.statements[r.index]), lines };
    });
  if (run.error && failedAt !== null) {
    const lines: MessageLine[] = [];
    if (receivedSets.length > 0)
      lines.push({ text: strings.query.receivedBeforeError(failedAt + 1, receivedSets.length, rowsIn(receivedSets)) });
    lines.push({ text: strings.query.failed(failedAt + 1, run.error.message), alert: true });
    // Its own key: the statement's partial result it replaces never lends it its height.
    messageItems.push({
      key: `${run.id}:failed`,
      stmt: failedAt + 1,
      sql: shownSql(run.statements[failedAt]),
      lines,
      failed: true,
    });
  }
  const trailing: MessageLine[] = [];
  if (run.running) trailing.push({ text: strings.query.running, note: true, status: true });
  if (run.cancelled) trailing.push({ text: strings.query.cancelled, note: true, status: true });
  if (run.error && run.error.index === null) trailing.push({ text: strings.query.failedNoIndex(run.error.message), alert: true });
  if (run.error?.kind === "connectionLost") trailing.push({ text: strings.query.connectionLostHint, note: true });

  const copyAll = async () => {
    const { text, copied, total } = messagesText(messageItems, trailing);
    try {
      await navigator.clipboard.writeText(text);
      setCopy({ run: run.id, text: strings.query.messagesCopied(copied, total, run.running) });
    } catch {
      setCopy({ run: run.id, text: strings.query.messagesCopyFailed });
    }
  };

  return (
    <div className="flex h-full min-h-0 flex-col bg-content">
      <StatusText text={doneSummary} srOnly />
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
          <div className="ml-auto flex min-w-0 items-center gap-2">
            <span className="truncate text-sm text-text-2">
              {setHeader ?? strings.query.resultHeader(result.rows.length, active.outcome.elapsedMs, result.truncated)}
            </span>
            {/* One set of a finished run: a statement that sent several (a CALL) is not run again. */}
            {onExport && !run.running && active.of === 1 && (
              <button
                type="button"
                className={headerButton}
                {...tip(strings.transfer.export.resultHint)}
                onClick={() => onExport(active.index)}
              >
                {strings.transfer.export.resultButton}
              </button>
            )}
          </div>
        )}
        {view === "message" && (
          <div className="ml-auto flex min-w-0 items-center gap-2">
            {/* A live region mounted empty, then filled: what a screen reader announces. */}
            <span aria-live="polite" aria-atomic="true" className="truncate text-sm text-text-2">
              {copy?.run === run.id ? copy.text : ""}
            </span>
            {messageItems.length > 0 && (
              <button type="button" onClick={() => void copyAll()} className={headerButton}>
                {strings.query.copyAllMessages}
              </button>
            )}
          </div>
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
              <StatusText
                text={run.running ? strings.query.running : strings.query.noData}
                className="p-3 text-sm text-text-2"
              />
            )}
          </>
        ) : (
          <MessageView run={run} items={messageItems} trailing={trailing} labelledBy={`${uid}-message`} />
        )}
      </div>
    </div>
  );
}
