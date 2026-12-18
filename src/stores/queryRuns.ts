import { create } from "zustand";
import type { AppError, ErrorKind, ExecEvent, StatementOutcome } from "../lib/types";

export interface StatementResult {
  /** Index within the batch that was sent (0-based). */
  index: number;
  /** What the statement returned; for the statement the run failed at, the sets it sent before its error. */
  outcome: StatementOutcome;
}

export interface QueryRun {
  /** Unique per run started (the results panel keeps a tab chosen by hand for one run only). */
  id: number;
  running: boolean;
  /** The texts of the batch's statements as sent, in order (the Message view shows them, #156). */
  statements: string[];
  /**
   * The same statements as written in the editor, before the automatic LIMIT: what an export
   * of a result runs again (the backend accepts only a statement the tab's last run ran).
   * Absent: as sent.
   */
  written?: string[];
  results: StatementResult[];
  /** `index` is null for errors not tied to a statement (e.g. a rejected batch). */
  error: { index: number | null; kind: ErrorKind; message: string } | null;
  cancelled: boolean;
}

interface QueryRunsState {
  runs: Record<string, QueryRun>;
  /** `written`: the statements before the automatic LIMIT (default: as sent). */
  start: (tabId: string, statements: string[], written?: string[]) => void;
  applyEvent: (tabId: string, e: ExecEvent) => void;
  /** The execute call itself rejected (unknown session, query already running...). */
  preflightFailed: (tabId: string, error: AppError) => void;
  drop: (tabId: string) => void;
  /** Put back the run a refused `start` replaced (or none: the tab had no run). */
  restore: (tabId: string, previous: QueryRun | undefined) => void;
}

/**
 * A SQL tab's run has rows for the row details panel (#115): it returned a result set, or
 * is still running (sets may come; the panel stays put meanwhile instead of flickering).
 * The toolbar's Row details button and the tab's panel both follow it.
 */
export function runHasResults(run: QueryRun | undefined): boolean {
  return run !== undefined && (run.running || run.results.some((r) => r.outcome.result !== null));
}

/** The last `QueryRun.id` given. */
let lastRunId = 0;

/**
 * Per-query-tab run state, outside the component so it survives tab switches and keeps
 * receiving channel events while the tab is unmounted. The end of a batch is the
 * `batchFinished` event, never the execute promise.
 */
export const useQueryRuns = create<QueryRunsState>((set) => {
  const patch = (tabId: string, fn: (r: QueryRun) => QueryRun) =>
    set((s) => {
      const r = s.runs[tabId];
      return r ? { runs: { ...s.runs, [tabId]: fn(r) } } : s;
    });

  return {
    runs: {},
    start: (tabId, statements, written = statements) =>
      set((s) => ({
        runs: {
          ...s.runs,
          [tabId]: {
            id: ++lastRunId,
            running: true,
            statements,
            written,
            results: [],
            error: null,
            cancelled: false,
          },
        },
      })),
    applyEvent: (tabId, e) =>
      patch(tabId, (r) => {
        switch (e.event) {
          case "statementStarted":
            return r;
          case "statementFinished":
            return {
              ...r,
              results: [...r.results, { index: e.data.index, outcome: e.data.outcome }],
            };
          case "statementFailed":
            return {
              ...r,
              // The sets a procedure sent before its error are shown with it (#36).
              results: e.data.received
                ? [...r.results, { index: e.data.index, outcome: e.data.received }]
                : r.results,
              error: { index: e.data.index, kind: e.data.error.kind, message: e.data.error.message },
            };
          case "batchFinished":
            return { ...r, running: false, cancelled: e.data.cancelled };
        }
      }),
    preflightFailed: (tabId, error) =>
      patch(tabId, (r) =>
        r.running
          ? { ...r, running: false, error: { index: null, kind: error.kind, message: error.message } }
          : r,
      ),
    restore: (tabId, previous) =>
      set((s) => {
        if (!previous) {
          if (!(tabId in s.runs)) return s;
          const runs = { ...s.runs };
          delete runs[tabId];
          return { runs };
        }
        return { runs: { ...s.runs, [tabId]: previous } };
      }),
    drop: (tabId) =>
      set((s) => {
        if (!(tabId in s.runs)) return s;
        const runs = { ...s.runs };
        delete runs[tabId];
        return { runs };
      }),
  };
});
