import { useCallback, useEffect, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { AppError, KillAction, KillOutcome, KillStatement, KillTarget, ProcessList } from "../../lib/types";
import { useWorkspaces } from "../../stores/workspaces";
import { type KillRequest, heldBack, killTarget, statementOf } from "./processKill";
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
  /** A kill waits for the session, checks its targets or is being sent. */
  killing: boolean;
  /** The kill statements are with the server: never cancelled, the session closes after them. */
  sending: boolean;
  closeAfterKill: boolean;
}

/** What `kill` answers: the targets held back (not sent, with the reason), the backend's outcome of the others. */
export interface KillAnswer {
  held: Map<number, string>;
  outcomes: KillOutcome[];
}

/** A kill request that failed as a whole. `sent` false: no kill statement reached the server. */
export interface KillFailure extends AppError {
  sent: boolean;
}

const failure = (e: unknown, sent: boolean): KillFailure => ({ ...toAppError(e), sent });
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
 * - `kill` runs on the same session, alone: it waits for the read in flight, reads the list
 *   once to check its targets, sends the kill for those that are still the sessions
 *   confirmed, and the list is read once more when it ends; no other read starts meanwhile.
 *   Closing while the kill statements are with the server cancels nothing: the session is
 *   closed when they have answered.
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
    const run: Run = {
      live: true,
      sessionId: null,
      reading: null,
      killing: false,
      sending: false,
      closeAfterKill: false,
    };
    runRef.current = run;
    void read();
    return () => {
      run.live = false;
      if (runRef.current === run) runRef.current = null;
      // Kill statements in flight are never cancelled (a kill of several processes would
      // stop between two of them, unreported): the session is closed when they have answered.
      if (run.sending) run.closeAfterKill = true;
      else if (run.sessionId) void closeSession(run.sessionId, run.reading !== null);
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

  /**
   * The exact statements `kill` would send for `targets`, from the backend (nothing is sent),
   * with the session that gave them: the one the targets are frozen on.
   */
  const killSql = useCallback(
    async (targets: KillTarget[], action: KillAction): Promise<{ sessionId: string; statements: KillStatement[] }> => {
      const sessionId = runRef.current?.live ? runRef.current.sessionId : null;
      if (!sessionId) throw notConnected();
      return { sessionId, statements: await ipc.processesKillSql(sessionId, targets, action) };
    },
    [],
  );

  /**
   * Kills the targets of `request` (confirmed by the caller's dialog: `confirmed` is sent).
   *
   * The list on screen may be minutes old (auto refresh is off by default) and a server
   * gives an ended session's id to a new one. So, holding the session: the list is read
   * once, every target that is not the session confirmed any more is held back (`heldBack`),
   * and only the others are sent, with the statements confirmed for them (the backend runs
   * nothing else). A list that reconnected since the targets were frozen may be on another
   * server: then nothing is sent at all.
   *
   * Rejects with a `KillFailure` when the request failed as a whole. One kill at a time: a
   * second one while the first waits or runs is refused.
   */
  const kill = useCallback(
    async (request: KillRequest): Promise<KillAnswer> => {
      const run = runRef.current;
      if (!run?.live || !run.sessionId) throw failure(notConnected(), false);
      if (run.killing) throw failure({ kind: "invalid", message: strings.processes.kill.busy }, false);
      run.killing = true;
      let readAfter = false;
      try {
        // The session runs one call at a time: the read in flight ends first…
        while (run.reading) await run.reading;
        const sessionId = run.live ? run.sessionId : null;
        if (!sessionId) throw failure(notConnected(), false);
        if (sessionId !== request.sessionId) {
          const why = strings.processes.kill.reconnected;
          return { held: new Map(request.targets.map((t) => [t.id, why])), outcomes: [] };
        }
        const work = (async (): Promise<KillAnswer> => {
          let fresh: ProcessList;
          try {
            fresh = await ipc.processesList(sessionId);
          } catch (e) {
            // Not reopened here: a new session is not the one the targets were read on.
            readAfter = true;
            const error = toAppError(e);
            throw failure({ ...error, message: strings.processes.kill.checkFailed(error.message) }, false);
          }
          // Closed during the check: nothing was sent, nothing will be.
          if (!run.live) throw failure(notConnected(), false);
          setState((s) => ({ ...s, list: fresh, error: null, updatedAt: Date.now() }));
          const held = heldBack(request, fresh.processes);
          const sent = request.targets.filter((t) => !held.has(t.id));
          if (sent.length === 0) return { held, outcomes: [] };
          const approved = sent.map((t) => statementOf(request, t.id) ?? "");
          readAfter = true;
          run.sending = true;
          try {
            const outcomes = await ipc.processesKill(sessionId, sent.map(killTarget), request.action, true, approved);
            return { held, outcomes };
          } catch (e) {
            throw failure(e, true);
          } finally {
            run.sending = false;
          }
        })();
        // …and the kill holds its place from its check to its answer: `read` joins it
        // instead of starting under it.
        const holding = work.then(
          () => {},
          () => {},
        );
        run.reading = holding;
        try {
          return await work;
        } finally {
          if (run.reading === holding) run.reading = null;
        }
      } finally {
        run.killing = false;
        if (!run.live) {
          if (run.closeAfterKill && run.sessionId) void closeSession(run.sessionId, false);
        } else if (readAfter) {
          // Whatever the answer, the list shows what the server did.
          void read();
        } else {
          // Nothing to read again; an automatic refresh that fell during the kill is armed again.
          setState((s) => ({ ...s, rounds: s.rounds + 1 }));
        }
      }
    },
    [read],
  );

  const { list, sessionId, updatedAt } = state;
  return { list, loading, error, sessionId, updatedAt, refresh: read, autoRefresh, setAutoRefresh, killSql, kill };
}
