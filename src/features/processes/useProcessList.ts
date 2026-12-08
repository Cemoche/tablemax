import { useCallback, useEffect, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { AppError, KillAction, KillOutcome, ProcessList } from "../../lib/types";
import { useWorkspaces } from "../../stores/workspaces";
import { DEFAULT_PROCESS_SORT, type ProcessSort } from "./processRows";

/** Seconds between two automatic reads; 0 = off. */
export type AutoRefresh = 0 | 2 | 5 | 10;
export const AUTO_REFRESH_CHOICES: readonly AutoRefresh[] = [0, 2, 5, 10];

/** What the list remembers until the app quits (spec P7), per workspace: never saved. */
export interface ProcessListChoices {
  autoRefresh: AutoRefresh;
  hideIdle: boolean;
  hideBackground: boolean;
  sort: ProcessSort;
}

const DEFAULT_CHOICES: ProcessListChoices = {
  autoRefresh: 0,
  hideIdle: true,
  hideBackground: true,
  sort: DEFAULT_PROCESS_SORT,
};

// Per workspace, not app-wide: an auto refresh chosen on one connection never starts
// repeated reads on another one (a `prod` database opened later).
const remembered = new Map<string, ProcessListChoices>();

export const processListChoices = (workspaceId: string): ProcessListChoices =>
  remembered.get(workspaceId) ?? DEFAULT_CHOICES;

export function rememberProcessListChoices(workspaceId: string, patch: Partial<ProcessListChoices>): void {
  remembered.set(workspaceId, { ...processListChoices(workspaceId), ...patch });
}

/** Back to the defaults for every workspace (tests). */
export function forgetProcessListChoices(): void {
  remembered.clear();
}

/** One mount on one connected workspace: its session and the call in flight on it. */
interface Run {
  live: boolean;
  sessionId: string | null;
  /** The read in flight, or the kill that holds the session: never two calls at once. */
  reading: Promise<void> | null;
  /** A kill waits for the session or runs on it. */
  killing: boolean;
}

const notConnected = (): AppError => ({ kind: "connection", message: strings.processes.disconnected });

/** Stops what the session runs (when asked), then closes it; a session already gone is fine. */
async function closeSession(sessionId: string, cancel: boolean): Promise<void> {
  if (cancel) {
    try {
      await ipc.sqlCancel(sessionId);
    } catch {
      // Nothing left to cancel.
    }
  }
  try {
    await ipc.sqlSessionClose(sessionId);
  } catch {
    // Closed with its workspace.
  }
}

interface State {
  list: ProcessList | null;
  loading: boolean;
  error: AppError | null;
  sessionId: string | null;
  /** When `list` was read (`Date.now()`). */
  updatedAt: number | null;
  /** Reads ended so far: the automatic refresh is armed again after each one. */
  rounds: number;
}

/**
 * The server's processes, read on a session of their own (never the browse connection, so
 * the list answers while a commit waits on a lock): opened when the dialog mounts on a
 * connected workspace, closed when it unmounts or the workspace disconnects.
 *
 * - One read at a time: `refresh` during a read returns that read, and the automatic one is
 *   armed only once the previous read has ended (never two in flight, none queued).
 * - A read that fails with `connectionLost` reopens the session and tries once more.
 * - After an error the automatic refresh waits for a successful `refresh`: a failing read is
 *   not repeated every two seconds.
 * - Closing cancels a read in flight, then closes the session; a session that was still
 *   opening is closed as soon as it exists.
 * - `kill` runs on the same session, alone: it waits for the read in flight, no read starts
 *   under it, and the list is read once when it ends.
 */
export function useProcessList(workspaceId: string) {
  const connected = useWorkspaces((s) => s.workspaces.find((w) => w.id === workspaceId)?.status === "connected");
  const [state, setState] = useState<State>({
    list: null,
    loading: connected,
    error: null,
    sessionId: null,
    updatedAt: null,
    rounds: 0,
  });
  const [autoRefresh, setAuto] = useState<AutoRefresh>(() => processListChoices(workspaceId).autoRefresh);
  const runRef = useRef<Run | null>(null);

  const read = useCallback((): Promise<void> => {
    const run = runRef.current;
    if (!run?.live) return Promise.resolve();
    if (run.reading) return run.reading;

    const session = async (): Promise<string> => {
      if (run.sessionId) return run.sessionId;
      const id = await ipc.sqlSessionOpen(workspaceId);
      if (!run.live) {
        // Closed while the session was opening: it must not outlive the dialog.
        void closeSession(id, false);
        throw new Error("closed");
      }
      run.sessionId = id;
      setState((s) => ({ ...s, sessionId: id }));
      return id;
    };

    setState((s) => ({ ...s, loading: true }));
    const work = (async () => {
      try {
        let list: ProcessList;
        try {
          list = await ipc.processesList(await session());
        } catch (e) {
          if (!run.live || toAppError(e).kind !== "connectionLost") throw e;
          const lost = run.sessionId;
          run.sessionId = null;
          if (lost) void closeSession(lost, false);
          list = await ipc.processesList(await session());
        }
        if (run.live) setState((s) => ({ ...s, list, error: null, updatedAt: Date.now() }));
      } catch (e) {
        if (run.live) setState((s) => ({ ...s, error: toAppError(e) }));
      } finally {
        run.reading = null;
        if (run.live) setState((s) => ({ ...s, loading: false, sessionId: run.sessionId, rounds: s.rounds + 1 }));
      }
    })();
    run.reading = work;
    return work;
  }, [workspaceId]);

  useEffect(() => {
    if (!connected) {
      // The last list stays on screen, under the reason nothing is read any more.
      setState((s) => ({
        ...s,
        loading: false,
        sessionId: null,
        error: { kind: "connection", message: strings.processes.disconnected },
      }));
      return;
    }
    const run: Run = { live: true, sessionId: null, reading: null, killing: false };
    runRef.current = run;
    void read();
    return () => {
      run.live = false;
      if (runRef.current === run) runRef.current = null;
      if (run.sessionId) void closeSession(run.sessionId, run.reading !== null);
    };
  }, [connected, read]);

  // Armed when a read ends, for one read: the interval is counted from the end of the
  // previous read, so a slow server is never asked twice at once. `rounds` arms it again
  // even when a read was so quick that `loading` never showed.
  const { loading, error, rounds } = state;
  useEffect(() => {
    if (autoRefresh === 0 || !connected || loading || error) return;
    const timer = setTimeout(() => void read(), autoRefresh * 1000);
    return () => clearTimeout(timer);
  }, [autoRefresh, connected, loading, error, rounds, read]);

  const setAutoRefresh = useCallback(
    (seconds: AutoRefresh) => {
      rememberProcessListChoices(workspaceId, { autoRefresh: seconds });
      setAuto(seconds);
    },
    [workspaceId],
  );

  /** The exact statements `kill` would send for `ids`, from the backend (nothing is sent). */
  const killSql = useCallback((ids: number[], action: KillAction): Promise<string[]> => {
    const sessionId = runRef.current?.live ? runRef.current.sessionId : null;
    return sessionId ? ipc.processesKillSql(sessionId, ids, action) : Promise.reject(notConnected());
  }, []);

  /**
   * Kills `ids` (confirmed by the caller's dialog: `confirmed` is sent) and answers with the
   * backend's outcome per id; rejects with an `AppError` when the request itself failed.
   * One kill at a time: a second one while the first waits or runs is refused.
   */
  const kill = useCallback(
    async (ids: number[], action: KillAction): Promise<KillOutcome[]> => {
      const run = runRef.current;
      if (!run?.live || !run.sessionId) throw notConnected();
      if (run.killing) throw { kind: "invalid", message: strings.processes.kill.busy } satisfies AppError;
      run.killing = true;
      let sent = false;
      try {
        // The session runs one call at a time: the read in flight ends first…
        while (run.reading) await run.reading;
        const sessionId = run.live ? run.sessionId : null;
        if (!sessionId) throw notConnected();
        const sending = ipc.processesKill(sessionId, ids, action, true);
        sent = true;
        // …and the kill holds its place: `read` joins it instead of starting under it, and
        // closing the dialog meanwhile cancels it.
        const held = sending.then(
          () => {},
          () => {},
        );
        run.reading = held;
        try {
          return await sending;
        } finally {
          if (run.reading === held) run.reading = null;
        }
      } finally {
        run.killing = false;
        // Whatever the answer, the list shows what the server did.
        if (sent && run.live) void read();
      }
    },
    [read],
  );

  const { list, sessionId, updatedAt } = state;
  return { list, loading, error, sessionId, updatedAt, refresh: read, autoRefresh, setAutoRefresh, killSql, kill };
}
