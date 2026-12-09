import { create } from "zustand";
import { MAX_SAMPLES, MAX_SAMPLE_COLUMNS, MAX_WIDGET_ROWS } from "../features/boards/limits";
import type { Sample } from "../features/boards/types";
import * as ipc from "../lib/ipc";
import type { AppError, StatementOutcome } from "../lib/types";

export type WidgetRunStatus = "idle" | "running" | "ok" | "error" | "stopped" | "needsConfirm";

/** What a board tab knows about one widget's query. */
export interface WidgetRun {
  /** The query text this run is about: a widget whose query differs has no run yet. */
  sql: string;
  status: WidgetRunStatus;
  /** The last result, kept while a later run fails (shown as stale). */
  outcome: StatementOutcome | null;
  error: AppError | null;
  /** When `outcome` arrived (ms since the Unix epoch). */
  updatedAt: number | null;
  /** Failed runs in a row. */
  failures: number;
  /** "Time of refresh" readings, oldest first, `MAX_SAMPLES` at most; memory only. */
  samples: Sample[];
}

export type BoardBlocked = "confirm" | "connectionLost" | null;

/** The run state of one board tab. */
export interface BoardRunState {
  /** The board these runs belong to (null until one is shown). */
  boardId: string | null;
  /**
   * Nothing is sent before the board was started (`BoardRunner.start` or `confirm`): a
   * board never runs its queries just because its tab was opened or restored.
   */
  started: boolean;
  /** The tab's dedicated read-only session, opened at the first run. */
  sessionId: string | null;
  /** The workspace database `sessionId` was opened on. */
  sessionDatabase: string | null;
  paused: boolean;
  /** Why the board waits for the user: a confirmation (safe mode), or a lost connection. */
  blocked: BoardBlocked;
  /** Query texts confirmed under "confirm every query", for as long as the tab is open. */
  confirmedSql: string[];
  widgets: Record<string, WidgetRun>;
}

/** A widget that has not run its query `sql` yet. */
export const idleRun = (sql: string): WidgetRun => ({
  sql,
  status: "idle",
  outcome: null,
  error: null,
  updatedAt: null,
  failures: 0,
  samples: [],
});

const emptyTab = (): BoardRunState => ({
  boardId: null,
  started: false,
  sessionId: null,
  sessionDatabase: null,
  paused: false,
  blocked: null,
  confirmedSql: [],
  widgets: {},
});

/**
 * A widget result as the store keeps it. What a query returns is not trusted to be small:
 * `MAX_WIDGET_ROWS` rows at most (marked truncated when cut), and no row wider than the
 * columns.
 */
export function capOutcome(outcome: StatementOutcome): StatementOutcome {
  const result = outcome.result;
  if (result === null) return outcome;
  const width = result.columns.length;
  const cut = result.rows.length > MAX_WIDGET_ROWS;
  const ragged = result.rows.some((row) => row.length > width);
  if (!cut && !ragged) return outcome;
  const rows = (cut ? result.rows.slice(0, MAX_WIDGET_ROWS) : result.rows).map((row) =>
    row.length > width ? row.slice(0, width) : row,
  );
  return { ...outcome, result: { ...result, rows, truncated: result.truncated || cut } };
}

/**
 * A reading holds `MAX_SAMPLE_COLUMNS` cells at most: 500 readings of a 1,600-column row
 * would be most of a million cells for one widget. The runner chooses which columns
 * (`sampleOf`); this only makes sure nothing wider is kept.
 */
function capSample(sample: Sample): Sample {
  const width = Math.min(sample.columns.length, sample.row.length, MAX_SAMPLE_COLUMNS);
  if (sample.columns.length === width && sample.row.length === width) return sample;
  return { at: sample.at, columns: sample.columns.slice(0, width), row: sample.row.slice(0, width) };
}

interface BoardRunsState {
  /** By tab id (a tab keeps its id whichever pane shows it). */
  tabs: Record<string, BoardRunState>;
  /** Creates the tab's state if it has none. */
  ensure: (tabId: string) => void;
  /** Board-level fields; nothing for a tab without state (closed meanwhile) or without a change. */
  update: (
    tabId: string,
    patch: Partial<Pick<BoardRunState, "started" | "sessionId" | "sessionDatabase" | "paused" | "blocked">>,
  ) => void;
  /**
   * The tab shows another board: its widgets' runs are forgotten and it is not started.
   * The session and the confirmed texts stay (they belong to the tab).
   */
  showBoard: (tabId: string, boardId: string) => void;
  /** Adds query texts confirmed by the user. */
  confirmSql: (tabId: string, sqls: readonly string[]) => void;
  /** The confirmed texts no longer count (the workspace moved to another database). */
  forgetConfirmed: (tabId: string) => void;
  /**
   * The widget's query is `sql`: a fresh idle run unless it already has one for that
   * exact text (an edited query never keeps the old one's result, error or readings).
   */
  track: (tabId: string, widgetId: string, sql: string) => void;
  /** Moves a tracked widget between `idle`, `running` and `needsConfirm`; its data stays. */
  setStatus: (tabId: string, widgetId: string, status: WidgetRunStatus) => void;
  /**
   * A run succeeded at `at`: the result (capped) replaces the last one, the error and the
   * failure count go, and `sample`, if any, joins the readings (the oldest leave past
   * `MAX_SAMPLES`).
   */
  succeeded: (tabId: string, widgetId: string, outcome: StatementOutcome, at: number, sample?: Sample | null) => void;
  /** A run failed: `error` to try again later, `stopped` for a query that never will run. */
  failed: (tabId: string, widgetId: string, error: AppError, status: "error" | "stopped") => void;
  /** Forgets the runs of widgets that are no longer on the board. */
  pruneWidgets: (tabId: string, keep: readonly string[]) => void;
  /**
   * The tab is closed: cancels the query in flight, closes the session (errors ignored)
   * and forgets the tab's state.
   */
  drop: (tabId: string) => void;
}

/**
 * Per-board-tab run state, outside the components: it survives a tab switch, and a query
 * that ends after its tab was hidden still writes its result here.
 */
export const useBoardRuns = create<BoardRunsState>((set, get) => {
  const patchTab = (tabId: string, fn: (t: BoardRunState) => BoardRunState) =>
    set((s) => {
      const tab = s.tabs[tabId];
      if (!tab) return s;
      const next = fn(tab);
      return next === tab ? s : { tabs: { ...s.tabs, [tabId]: next } };
    });
  /** Changes the run of a tracked widget; a widget the tab does not track has none to change. */
  const patchWidget = (tabId: string, widgetId: string, fn: (r: WidgetRun) => WidgetRun) =>
    patchTab(tabId, (t) => {
      const run = t.widgets[widgetId];
      if (!run) return t;
      const next = fn(run);
      return next === run ? t : { ...t, widgets: { ...t.widgets, [widgetId]: next } };
    });

  return {
    tabs: {},
    ensure: (tabId) =>
      set((s) => (s.tabs[tabId] ? s : { tabs: { ...s.tabs, [tabId]: emptyTab() } })),
    update: (tabId, patch) =>
      patchTab(tabId, (t) => {
        const keys = Object.keys(patch) as Array<keyof typeof patch>;
        return keys.every((k) => t[k] === patch[k]) ? t : { ...t, ...patch };
      }),
    showBoard: (tabId, boardId) =>
      patchTab(tabId, (t) =>
        t.boardId === boardId
          ? t
          : { ...t, boardId, started: false, paused: false, blocked: null, widgets: {} },
      ),
    forgetConfirmed: (tabId) => patchTab(tabId, (t) => (t.confirmedSql.length === 0 ? t : { ...t, confirmedSql: [] })),
    confirmSql: (tabId, sqls) =>
      patchTab(tabId, (t) => {
        const added = [...new Set(sqls)].filter((sql) => !t.confirmedSql.includes(sql));
        return added.length === 0 ? t : { ...t, confirmedSql: [...t.confirmedSql, ...added] };
      }),
    track: (tabId, widgetId, sql) =>
      patchTab(tabId, (t) =>
        t.widgets[widgetId]?.sql === sql ? t : { ...t, widgets: { ...t.widgets, [widgetId]: idleRun(sql) } },
      ),
    setStatus: (tabId, widgetId, status) =>
      patchWidget(tabId, widgetId, (r) => (r.status === status ? r : { ...r, status })),
    succeeded: (tabId, widgetId, outcome, at, sample) =>
      patchWidget(tabId, widgetId, (r) => ({
        sql: r.sql,
        status: "ok",
        outcome: capOutcome(outcome),
        error: null,
        updatedAt: at,
        failures: 0,
        samples: sample ? [...r.samples, capSample(sample)].slice(-MAX_SAMPLES) : r.samples,
      })),
    failed: (tabId, widgetId, error, status) =>
      patchWidget(tabId, widgetId, (r) => ({ ...r, status, error, failures: r.failures + 1 })),
    pruneWidgets: (tabId, keep) =>
      patchTab(tabId, (t) => {
        const kept = new Set(keep);
        const ids = Object.keys(t.widgets);
        if (ids.every((id) => kept.has(id))) return t;
        return { ...t, widgets: Object.fromEntries(ids.filter((id) => kept.has(id)).map((id) => [id, t.widgets[id]])) };
      }),
    drop: (tabId) => {
      const tab = get().tabs[tabId];
      if (!tab) return;
      set((s) => {
        const tabs = { ...s.tabs };
        delete tabs[tabId];
        return { tabs };
      });
      const sessionId = tab.sessionId;
      if (sessionId === null) return;
      // Cancel first: closing a session does not stop a query the server still runs.
      void (async () => {
        try {
          await ipc.sqlCancel(sessionId);
        } catch {
          // Nothing was running, or the session is already gone.
        }
        try {
          await ipc.sqlSessionClose(sessionId);
        } catch {
          // Closed with its workspace.
        }
      })();
    },
  };
});
