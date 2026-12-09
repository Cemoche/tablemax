// Runs the widgets of a metrics board (spec M5, M6): one dedicated read-only session per
// board tab, one query at a time, one timer per board. The decisions are the scheduler's
// (`scheduler.ts`); the state lives in the `boardRuns` store, by tab id.
import { useEffect, useMemo } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { AppError, Board, SafeMode, StatementOutcome, Widget } from "../../lib/types";
import {
  capOutcome,
  idleRun,
  useBoardRuns,
  type BoardBlocked,
  type BoardRunState,
  type WidgetRun,
  type WidgetRunStatus,
} from "../../stores/boardRuns";
import { type Workspace, useWorkspaces } from "../../stores/workspaces";
import { MAX_SAMPLE_COLUMNS, MAX_VALUE_COLUMNS, MAX_WIDGETS, WIDGET_TIMEOUT_SECS } from "./limits";
import { Scheduler, refreshIntervalMs, type Job } from "./scheduler";
import type { Sample } from "./types";

export interface BoardRunner {
  /**
   * The run of each widget of the board shown, by widget id. A widget whose query is not
   * the one its stored run was made for (just edited) shows an idle run, never the old
   * query's result.
   */
  runs: Record<string, WidgetRun>;
  /** False until `start` (or `confirm`): a board never runs just because it is shown. */
  started: boolean;
  paused: boolean;
  blocked: BoardBlocked;
  /** The query texts to confirm before their widgets run ("confirm every query"), in board order. */
  pendingConfirm: string[];
  /**
   * Starts the board shown: its widgets run now and then at their rate, while the tab is
   * visible. To call again for each board shown (another board is not started); asked
   * while the board is still loading, it takes effect when the board arrives.
   */
  start: () => void;
  /** Back to not started: the query in flight is cancelled and nothing more is sent. */
  stop: () => void;
  /** Each widget once, as soon as possible; asking again while they wait adds nothing. */
  refreshAll: () => void;
  refresh: (widgetId: string) => void;
  setPaused: (paused: boolean) => void;
  /** The user confirmed these exact texts (for as long as the tab is open); starts the board. */
  confirm: (sqls: string[]) => void;
  /** After `blocked === "connectionLost"`: opens a new session and resumes. */
  retryConnection: () => void;
  /**
   * Runs one query on the board's session ahead of the widgets (the editor's preview),
   * without touching their runs. Rejects with an `AppError`; kind `cancelled` when the
   * tab was left or closed before the answer (nothing to show).
   */
  runAdHoc: (sql: string, confirmed: boolean) => Promise<StatementOutcome>;
}

interface Inputs {
  workspaceId: string;
  connected: boolean;
  database: string | null;
  board: Board | null;
  mode: SafeMode;
}

interface AdHoc {
  sql: string;
  confirmed: boolean;
  resolve: (outcome: StatementOutcome) => void;
  reject: (error: AppError) => void;
}

/** What one query on the session came to. */
interface Exchange {
  /** The session it ran on; null when none could be opened. */
  sessionId: string | null;
  outcome: StatementOutcome | null;
  error: AppError | null;
}

/**
 * How long the runner waits for one answer (a query, the session opening, a cancel). The
 * backend stops a widget query after `WIDGET_TIMEOUT_SECS`, gives up 5 s later and its
 * cancel may take 5 s more (`CANCEL_TIMEOUT`, manager.rs): twice the time limit is past
 * all of that. Without it, one call that never answers would hold the board for good.
 */
export const WIDGET_DEADLINE_MS = 2 * WIDGET_TIMEOUT_SECS * 1000;

/** A run or a preview this runner gave up itself (tab left or closed); nothing to show. */
const CANCELLED: AppError = { kind: "cancelled", message: strings.boardRunner.cancelled };

/** No answer within the deadline: the session is unusable. Compared by identity. */
const NO_ANSWER: AppError = {
  kind: "connectionLost",
  message: strings.boardRunner.noAnswer(WIDGET_DEADLINE_MS / 1000),
};

const NO_RUNS: Record<string, WidgetRun> = {};

/**
 * The scheduler's clock: monotonic, so a system clock set back (NTP, the user, a resumed
 * laptop) never freezes the board. `Date.now()` is only for what is shown (`updatedAt`,
 * the time of a sample).
 */
const tick = (): number => performance.now();

/** The widgets a board runs: `MAX_WIDGETS` at most, and one per id (a saved board is not trusted). */
function runnableWidgets(board: Board): Widget[] {
  const byId = new Map<string, Widget>();
  for (const widget of board.widgets.slice(0, MAX_WIDGETS)) {
    if (!byId.has(widget.id)) byId.set(widget.id, widget);
  }
  return [...byId.values()];
}

/** Where a widget stands once its run is no longer in flight and brought nothing new. */
const settledStatus = (run: WidgetRun): WidgetRunStatus => (run.error ? "error" : run.outcome ? "ok" : "idle");

/**
 * The "Time of refresh" reading of a result: its first row (none without rows), cut to
 * `MAX_SAMPLE_COLUMNS` columns. The columns the widget names (label, values) are kept
 * first, wherever they are in the row; the first columns fill what is left.
 */
export function sampleOf(outcome: StatementOutcome, widget: Widget, at: number): Sample | null {
  const result = outcome.result;
  const row = result?.rows[0];
  if (!result || !row) return null;
  const names = result.columns.map((c) => c.name);
  const width = Math.min(names.length, row.length);
  const keep = new Set<number>();
  const add = (i: number) => {
    if (i >= 0 && i < width && keep.size < MAX_SAMPLE_COLUMNS) keep.add(i);
  };
  const { labelColumn, valueColumns } = widget.options;
  for (const name of valueColumns.slice(0, MAX_VALUE_COLUMNS)) add(names.indexOf(name));
  if (labelColumn !== null) add(names.indexOf(labelColumn));
  for (let i = 0; i < width; i++) add(i);
  const kept = [...keep].sort((a, b) => a - b);
  return { at, columns: kept.map((i) => names[i]), row: kept.map((i) => row[i]) };
}

/** Sends a call whose failure does not matter; settles when it has been answered. */
function quiet(call: () => Promise<unknown>): Promise<void> {
  try {
    return Promise.resolve(call()).then(
      () => undefined,
      () => undefined,
    );
  } catch {
    return Promise.resolve();
  }
}

/** Cancel first: closing a session does not stop a query the server still runs. */
function closeSession(sessionId: string): void {
  void quiet(() => ipc.sqlCancel(sessionId)).then(() => quiet(() => ipc.sqlSessionClose(sessionId)));
}

/**
 * The run loop of one board tab. It lives as long as the tab's state in `boardRuns` (not
 * as long as a component): a tab switch pauses it and keeps what the scheduler knows, so
 * coming back runs only what is late. Whatever shows the tab (either pane) attaches to
 * the same engine.
 */
class BoardEngine {
  private readonly scheduler = new Scheduler();
  /**
   * The only timer of the board waiting for a job to be due. (While a call is on the wire
   * this one is not armed; the call has its own deadline.)
   */
  private timer: ReturnType<typeof setTimeout> | null = null;
  /** Components showing the tab. */
  private mounts = 0;
  private disposed = false;
  private inputs: Inputs | null = null;
  /**
   * A call is on the wire for the session (opening it, a widget query, a preview, the
   * cancel of a dropped run): one at a time, and nothing else is sent until it settled.
   */
  private busy = false;
  /** Ends the wait of the call on the wire with an error (the tab was closed). */
  private abortWire: ((error: AppError) => void) | null = null;
  /** The widget run whose result is still wanted; a result for another request id is dropped. */
  private current: { requestId: number; widgetId: string } | null = null;
  private requests = 0;
  /** Cancels sent for the run on the wire: they must be answered before the next query. */
  private cancels: Promise<void>[] = [];
  /** What the session was (or is being) opened on; null = no session. */
  private sessionFor: { workspaceId: string; database: string | null } | null = null;
  /** Bumped when the session is forgotten: one that finishes opening after that is closed. */
  private sessionEpoch = 0;
  /** The session was reopened after a loss and nothing succeeded since. */
  private reopened = false;
  /** `start` was asked while the board was still loading. */
  private startPending = false;
  /** The pause the board is in was set by a block, not by the user: unblocking ends it. */
  private pausedByBlock = false;
  /** The database the confirmed texts were confirmed on (undefined: not known yet). */
  private confirmedOn: string | null | undefined = undefined;
  private adHoc: AdHoc[] = [];
  /** The widgets of the board shown, by id. */
  private widgets = new Map<string, Widget>();
  private readonly unsubscribe: () => void;
  private readonly unfollow: () => void;

  constructor(private readonly tabId: string) {
    useBoardRuns.getState().ensure(tabId);
    // The tab was closed (`drop`): stop for good.
    this.unsubscribe = useBoardRuns.subscribe((s) => {
      if (!s.tabs[tabId]) this.dispose();
    });
    // The tab's workspace, whether or not the tab is shown: a session must not stay open on
    // a database the workspace has left, nor be kept after its connection went.
    this.unfollow = useWorkspaces.subscribe((state, prev) => {
      if (state.workspaces !== prev.workspaces) this.followWorkspace(state.workspaces);
    });
  }

  /**
   * The workspace that holds the tab changed its database, its connection or its id while
   * nothing may be showing the tab: the inputs follow at once (a hook that is mounted brings
   * the same values with its next render).
   */
  private followWorkspace(workspaces: readonly Workspace[]): void {
    const inputs = this.inputs;
    if (this.disposed || !inputs) return;
    const ws = workspaces.find((w) => w.tabs.some((t) => t.id === this.tabId));
    // Not a tab of the store (closing: `drop` ends this engine).
    if (!ws) return;
    const connected = ws.status === "connected";
    if (ws.id === inputs.workspaceId && connected === inputs.connected && ws.database === inputs.database) return;
    this.inputs = { ...inputs, workspaceId: ws.id, connected, database: ws.database };
    this.reconcile();
  }

  attach(): void {
    this.mounts += 1;
    if (this.mounts === 1) document.addEventListener("visibilitychange", this.onVisibility);
  }

  detach(): void {
    this.mounts = Math.max(0, this.mounts - 1);
    if (this.mounts > 0) return;
    document.removeEventListener("visibilitychange", this.onVisibility);
    // Nobody is left to read a preview that has not started, nor to want a start.
    this.rejectAdHoc();
    this.startPending = false;
    this.apply();
  }

  sync(inputs: Inputs): void {
    if (this.disposed) return;
    this.inputs = inputs;
    this.reconcile();
  }

  start(): void {
    if (this.disposed) return;
    if (this.showsItsBoard()) useBoardRuns.getState().update(this.tabId, { started: true });
    // Still loading: the board is started when it arrives.
    else this.startPending = true;
    this.reconcile();
  }

  stop(): void {
    this.startPending = false;
    useBoardRuns.getState().update(this.tabId, { started: false });
    this.supersede(true);
    this.apply();
  }

  setPaused(paused: boolean): void {
    // The user's own pause: nothing but the user ends it.
    this.pausedByBlock = false;
    useBoardRuns.getState().update(this.tabId, { paused });
    this.apply();
  }

  /** The board waits for the user (a confirmation, a lost connection): paused until then. */
  private block(blocked: "confirm" | "connectionLost"): void {
    if (this.state()?.paused === false) this.pausedByBlock = true;
    useBoardRuns.getState().update(this.tabId, { blocked, paused: true });
  }

  /**
   * What the board was waiting for came: the pause the block set ends with it. A board the
   * user had paused before stays paused.
   */
  private unblock(patch: { started?: boolean } = {}): void {
    const paused = this.pausedByBlock ? false : (this.state()?.paused ?? false);
    this.pausedByBlock = false;
    useBoardRuns.getState().update(this.tabId, { ...patch, blocked: null, paused });
  }

  refresh(widgetId?: string): void {
    this.scheduler.requestNow(widgetId);
    this.pump();
  }

  confirm(sqls: string[]): void {
    const tab = this.state();
    if (this.disposed || !tab || sqls.length === 0) return;
    const store = useBoardRuns.getState();
    // The texts are the tab's; the start is the board's.
    store.confirmSql(this.tabId, sqls);
    if (!this.showsItsBoard()) this.startPending = true;
    else if (tab.blocked === "confirm") this.unblock({ started: true });
    else store.update(this.tabId, { started: true });
    this.reconcile();
  }

  retryConnection(): void {
    if (this.state()?.blocked !== "connectionLost") return;
    this.reopened = false;
    this.forgetSession(true);
    this.unblock();
    this.apply();
  }

  runAdHoc(sql: string, confirmed: boolean): Promise<StatementOutcome> {
    if (this.disposed || this.mounts === 0 || !this.inputs?.connected) return Promise.reject(CANCELLED);
    return new Promise<StatementOutcome>((resolve, reject) => {
      this.adHoc.push({ sql, confirmed, resolve, reject });
      this.pump();
    });
  }

  private readonly onVisibility = () => this.apply();

  private state(): BoardRunState | undefined {
    return useBoardRuns.getState().tabs[this.tabId];
  }

  /** A board is shown and the tab's state is that board's (not one still loading or just replaced). */
  private showsItsBoard(): boolean {
    const board = this.inputs?.board;
    return board != null && this.state()?.boardId === board.id;
  }

  /** Brings the session, the store and the scheduler in line with the inputs. */
  private reconcile(): void {
    const inputs = this.inputs;
    if (this.disposed || !inputs || !this.state()) return;
    const store = useBoardRuns.getState();
    const now = tick();

    // A confirmation is for a text on a database: on another one the same text is another
    // query, to confirm again (whether or not a session was open when the workspace moved).
    if (inputs.connected) {
      if (this.confirmedOn !== undefined && this.confirmedOn !== inputs.database) store.forgetConfirmed(this.tabId);
      this.confirmedOn = inputs.database;
    }

    if (this.sessionFor !== null) {
      if (!inputs.connected || inputs.workspaceId !== this.sessionFor.workspaceId) {
        // The backend closes the session with its workspace (a disconnect, a reconnect in
        // place): the query in flight is cancelled first, in case it is still there.
        this.supersede(true);
        this.forgetSession(false);
      } else if (inputs.database !== this.sessionFor.database) {
        // The workspace moved to another database: what is shown belongs to the old one.
        this.forgetSession(true);
        this.scheduler.setJobs([], now);
        store.pruneWidgets(this.tabId, []);
      }
    }

    const board = inputs.board;
    // No board (it is loading): nothing runs, and what the tab knows stays.
    if (board !== null) {
      if (board.id !== this.state()?.boardId) {
        this.supersede(true);
        store.showBoard(this.tabId, board.id);
        this.scheduler.setJobs([], now);
      }
      if (this.startPending) {
        this.startPending = false;
        store.update(this.tabId, { started: true });
      }
      const tab = this.state();
      if (!tab) return;
      this.widgets = new Map(runnableWidgets(board).map((w) => [w.id, w]));
      // Under "confirm every query" (or once the backend asked): only confirmed texts run.
      const gated = inputs.mode === "confirmAll" || tab.blocked === "confirm";
      const jobs: Job[] = [];
      for (const widget of this.widgets.values()) {
        const inFlight = this.current?.widgetId === widget.id;
        // An edited query: the run in flight is the old text's, and so is what the store has.
        if (inFlight && tab.widgets[widget.id]?.sql !== widget.sql) this.supersede(true);
        store.track(this.tabId, widget.id, widget.sql);
        const status = this.state()?.widgets[widget.id]?.status;
        if (gated && !tab.confirmedSql.includes(widget.sql)) {
          if (this.current?.widgetId === widget.id) this.supersede(true);
          if (status !== "needsConfirm") store.setStatus(this.tabId, widget.id, "needsConfirm");
        } else {
          if (status === "needsConfirm") store.setStatus(this.tabId, widget.id, "idle");
          jobs.push({ id: widget.id, intervalMs: refreshIntervalMs(widget.refreshSecs), key: widget.sql });
        }
      }
      if (this.current && !this.widgets.has(this.current.widgetId)) this.supersede(true);
      store.pruneWidgets(this.tabId, [...this.widgets.keys()]);
      this.scheduler.setJobs(jobs, now);
    }
    this.apply();
  }

  /** May widget queries be sent now? */
  private runnable(): boolean {
    const tab = this.state();
    const inputs = this.inputs;
    return (
      !this.disposed &&
      this.mounts > 0 &&
      tab !== undefined &&
      inputs !== null &&
      inputs.connected &&
      this.showsItsBoard() &&
      tab.started &&
      !tab.paused &&
      tab.blocked === null &&
      document.visibilityState !== "hidden"
    );
  }

  private apply(): void {
    if (this.runnable()) this.scheduler.resume(tick());
    else this.scheduler.pause();
    this.pump();
  }

  /** Sends the next call if none is on the wire, else arms the one timer. */
  private pump(): void {
    if (this.timer !== null) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    if (this.disposed || this.busy) return;
    // A preview goes ahead of the widgets, and does not need the board to be running.
    const preview = this.mounts > 0 && this.inputs?.connected ? this.adHoc.shift() : undefined;
    if (preview) {
      void this.runPreview(preview);
      return;
    }
    if (!this.runnable()) return;
    const now = tick();
    const id = this.scheduler.next(now);
    const widget = id === null ? undefined : this.widgets.get(id);
    if (widget) {
      void this.runWidget(widget);
      return;
    }
    const wait = this.scheduler.msUntilNext(now);
    if (id === null && wait !== null) {
      this.timer = setTimeout(() => {
        this.timer = null;
        this.pump();
      }, wait);
    }
  }

  /**
   * Waits for one answer, `WIDGET_DEADLINE_MS` at most (then `NO_ANSWER`). An answer that
   * comes after the wait ended goes to `late` (a session opened for nobody is closed).
   */
  private wire<T>(call: () => Promise<T>, late?: (value: T) => void): Promise<T> {
    return new Promise<T>((resolve, reject) => {
      let waiting = true;
      const end = (settle: () => void): boolean => {
        if (!waiting) return false;
        waiting = false;
        clearTimeout(deadline);
        this.abortWire = null;
        settle();
        return true;
      };
      const deadline = setTimeout(() => end(() => reject(NO_ANSWER)), WIDGET_DEADLINE_MS);
      this.abortWire = (error) => end(() => reject(error));
      let answer: Promise<T>;
      try {
        answer = Promise.resolve(call());
      } catch (e) {
        answer = Promise.reject(e);
      }
      answer.then(
        (value) => {
          if (!end(() => resolve(value))) late?.(value);
        },
        (e) => {
          end(() => reject(e));
        },
      );
    });
  }

  /** The board's session, opened at the first need. */
  private async session(): Promise<string> {
    const tab = this.state();
    const inputs = this.inputs;
    if (!tab || !inputs?.connected) throw CANCELLED;
    if (tab.sessionId !== null) return tab.sessionId;
    const epoch = this.sessionEpoch;
    const target = { workspaceId: inputs.workspaceId, database: inputs.database };
    this.sessionFor = target;
    let sessionId: string;
    try {
      sessionId = await this.wire(() => ipc.boardSessionOpen(target.workspaceId), closeSession);
    } catch (e) {
      if (epoch === this.sessionEpoch) this.sessionFor = null;
      throw e;
    }
    if (this.disposed || epoch !== this.sessionEpoch || !this.state()) {
      // The tab was closed, or the workspace changed, while it opened: nothing owns it.
      closeSession(sessionId);
      throw CANCELLED;
    }
    useBoardRuns.getState().update(this.tabId, { sessionId, sessionDatabase: target.database });
    return sessionId;
  }

  /** The session is gone or no longer the right one; `close` when the backend still has it. */
  private forgetSession(close: boolean): void {
    this.sessionEpoch += 1;
    this.sessionFor = null;
    this.supersede(false);
    const sessionId = this.state()?.sessionId ?? null;
    if (sessionId === null) return;
    useBoardRuns.getState().update(this.tabId, { sessionId: null, sessionDatabase: null });
    if (close) closeSession(sessionId);
  }

  /** No answer within the deadline: the session is given up, and the board waits for "Retry". */
  private sessionStuck(): void {
    this.forgetSession(true);
    this.block("connectionLost");
  }

  /**
   * The result of the run in flight is no longer wanted. The run keeps the wire (and the
   * scheduler's slot) until its call, and the cancel sent here, have been answered: the
   * backend cancels whatever the session runs when the cancel arrives, so a query sent
   * before that could be the one it stops.
   */
  private supersede(cancel: boolean): void {
    const current = this.current;
    if (!current) return;
    this.current = null;
    const tab = this.state();
    const run = tab?.widgets[current.widgetId];
    if (run?.status === "running") {
      useBoardRuns.getState().setStatus(this.tabId, current.widgetId, settledStatus(run));
    }
    const sessionId = tab?.sessionId ?? null;
    if (cancel && sessionId !== null) this.cancels.push(quiet(() => ipc.sqlCancel(sessionId)));
  }

  /**
   * One query on the board's session. `busy` from here until the caller's `settled()`;
   * it comes back only once the query and every cancel sent for it have been answered
   * (or the deadline passed: `NO_ANSWER`).
   */
  private async exchange(sql: string, confirmed: () => boolean, wanted: () => boolean): Promise<Exchange> {
    this.busy = true;
    let sessionId: string | null = null;
    let outcome: StatementOutcome | null = null;
    let error: AppError | null = null;
    try {
      const id = await this.session();
      sessionId = id;
      if (wanted()) outcome = await this.wire(() => ipc.boardQuery(id, sql, confirmed()));
    } catch (e) {
      error = toAppError(e);
    }
    try {
      // However the query ended. Not after `NO_ANSWER`: the session is given up anyway.
      while (error !== NO_ANSWER && this.cancels.length > 0) {
        const sent = this.cancels;
        this.cancels = [];
        await this.wire(() => Promise.all(sent));
      }
    } catch (e) {
      outcome = null;
      error = toAppError(e);
    }
    this.cancels = [];
    return { sessionId, outcome, error };
  }

  /** The call is over, whatever it gave: the wire is free again. */
  private settled(): void {
    this.busy = false;
    this.apply();
  }

  private async runWidget(widget: Widget): Promise<void> {
    const store = useBoardRuns.getState();
    const id = widget.id;
    const requestId = ++this.requests;
    const wanted = () => !this.disposed && this.current?.requestId === requestId;
    this.current = { requestId, widgetId: id };
    this.scheduler.started(id);
    try {
      store.setStatus(this.tabId, id, "running");
      const { sessionId, outcome, error } = await this.exchange(
        widget.sql,
        () => this.state()?.confirmedSql.includes(widget.sql) ?? false,
        wanted,
      );
      const mine = wanted();
      if (mine) this.current = null;
      if (error === NO_ANSWER) {
        // Still due: "Retry" runs it on a new session.
        this.scheduler.abandon(id);
        if (mine) store.failed(this.tabId, id, error, "error");
        this.sessionStuck();
      } else if (!mine) {
        // Cancelled, replaced, another board, tab closed: a late result is dropped.
        this.scheduler.abandon(id);
      } else if (outcome) {
        this.widgetSucceeded(widget, outcome);
      } else {
        this.widgetFailed(widget, error ?? CANCELLED, sessionId);
      }
    } catch (e) {
      // Not the query's failure (a result this code cannot read): still this widget's error.
      if (this.current?.requestId === requestId) this.current = null;
      if (!this.disposed) store.failed(this.tabId, id, toAppError(e), "error");
    } finally {
      // Whatever happened above, the slot is not kept.
      if (this.scheduler.running() === id) this.scheduler.finished(id, "retry", tick());
      this.settled();
    }
  }

  private widgetSucceeded(widget: Widget, outcome: StatementOutcome): void {
    const at = Date.now();
    const capped = capOutcome(outcome);
    const sampled = widget.kind === "line" && widget.options.xAxis === "refreshTime";
    useBoardRuns
      .getState()
      .succeeded(this.tabId, widget.id, capped, at, sampled ? sampleOf(capped, widget, at) : null);
    this.reopened = false;
    this.scheduler.finished(widget.id, "ok", tick());
  }

  /** One widget's failure never stops the others, except when the whole board must wait. */
  private widgetFailed(widget: Widget, error: AppError, sessionId: string | null): void {
    const store = useBoardRuns.getState();
    const id = widget.id;
    const run = this.state()?.widgets[id];
    const lost = error.kind === "connectionLost" || error.kind === "notFound";
    if (sessionId === null || lost) {
      // The session could not be opened, or is gone: no widget can run on it.
      if (sessionId !== null) this.forgetSession(true);
      this.scheduler.abandon(id);
      if (sessionId !== null && !this.reopened) {
        // Once: a new session, and this widget again at once (it is still due).
        this.reopened = true;
        if (run) store.setStatus(this.tabId, id, settledStatus(run));
      } else {
        store.failed(this.tabId, id, error, "error");
        this.block("connectionLost");
      }
    } else if (error.kind === "confirmationRequired") {
      // The connection now confirms every query: the board waits for the user.
      this.scheduler.abandon(id);
      this.block("confirm");
      this.reconcile();
    } else if (error.kind === "invalid") {
      // Not a read: it will never run as it is.
      store.failed(this.tabId, id, error, "stopped");
      this.scheduler.finished(id, "stop", tick());
    } else {
      // A query error, a time limit, or a cancel this runner did not ask for (another
      // tool stopped the query): shown, and tried again after the backoff.
      store.failed(this.tabId, id, error, "error");
      this.scheduler.finished(id, "retry", tick());
    }
  }

  private async runPreview(preview: AdHoc): Promise<void> {
    try {
      const { sessionId, outcome, error } = await this.exchange(
        preview.sql,
        () => preview.confirmed,
        () => !this.disposed,
      );
      if (outcome) {
        preview.resolve(capOutcome(outcome));
        return;
      }
      const failure = error ?? CANCELLED;
      const lost = failure.kind === "connectionLost" || failure.kind === "notFound";
      if (failure === NO_ANSWER) this.sessionStuck();
      // The next run opens a new session.
      else if (lost && sessionId !== null && this.state()?.sessionId === sessionId) this.forgetSession(true);
      preview.reject(failure);
    } catch (e) {
      preview.reject(toAppError(e));
    } finally {
      this.settled();
    }
  }

  private rejectAdHoc(): void {
    const waiting = this.adHoc;
    this.adHoc = [];
    for (const preview of waiting) preview.reject(CANCELLED);
  }

  private dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    if (this.timer !== null) clearTimeout(this.timer);
    this.timer = null;
    this.current = null;
    this.startPending = false;
    document.removeEventListener("visibilitychange", this.onVisibility);
    this.unsubscribe();
    this.unfollow();
    this.rejectAdHoc();
    // Whoever waits for an answer stops waiting (and its deadline timer goes).
    this.abortWire?.(CANCELLED);
    if (engines.get(this.tabId) === this) engines.delete(this.tabId);
  }
}

/** One engine per board tab with run state. */
const engines = new Map<string, BoardEngine>();

function engineFor(tabId: string): BoardEngine {
  let engine = engines.get(tabId);
  if (!engine) {
    engine = new BoardEngine(tabId);
    engines.set(tabId, engine);
  }
  return engine;
}

/**
 * The run of one widget of the board `boardId` shown in the tab `tabId`, read by its own
 * frame: a result that arrives draws that frame again, not the board. Like `BoardRunner.runs`,
 * it is an idle run while the stored one is another board's or another query's (just edited).
 */
export function useWidgetRun(tabId: string, boardId: string, widget: Widget): WidgetRun {
  const run = useBoardRuns((s) => {
    const tab = s.tabs[tabId];
    return tab !== undefined && tab.boardId === boardId ? tab.widgets[widget.id] : undefined;
  });
  const sql = widget.sql;
  return useMemo(() => (run !== undefined && run.sql === sql ? run : idleRun(sql)), [run, sql]);
}

/**
 * Runs the widgets of `board` in the board tab `tabId` while this hook is mounted and the
 * window is visible. Nothing is sent before `start()` (or `confirm()` under "confirm every
 * query"); unmounting pauses without closing the session, which `useBoardRuns.drop(tabId)`
 * closes with the tab. `mode` is the safe mode the backend enforces (`useLiveEnv`).
 */
export function useBoardRunner(workspace: Workspace, tabId: string, board: Board | null, mode: SafeMode): BoardRunner {
  const tab = useBoardRuns((s) => s.tabs[tabId]);

  useEffect(() => {
    const engine = engineFor(tabId);
    engine.attach();
    return () => engine.detach();
  }, [tabId]);

  const workspaceId = workspace.id;
  const connected = workspace.status === "connected";
  const database = workspace.database;
  useEffect(() => {
    engines.get(tabId)?.sync({ workspaceId, connected, database, board, mode });
  }, [tabId, workspaceId, connected, database, board, mode]);

  const actions = useMemo(
    () => ({
      start: () => engines.get(tabId)?.start(),
      stop: () => engines.get(tabId)?.stop(),
      refreshAll: () => engines.get(tabId)?.refresh(),
      refresh: (widgetId: string) => engines.get(tabId)?.refresh(widgetId),
      setPaused: (paused: boolean) => engines.get(tabId)?.setPaused(paused),
      confirm: (sqls: string[]) => engines.get(tabId)?.confirm(sqls),
      retryConnection: () => engines.get(tabId)?.retryConnection(),
      runAdHoc: (sql: string, confirmed: boolean) =>
        engines.get(tabId)?.runAdHoc(sql, confirmed) ?? Promise.reject(CANCELLED),
    }),
    [tabId],
  );

  // The state of another board (just replaced in the tab) is not this board's.
  const mine = tab !== undefined && board !== null && tab.boardId === board.id ? tab : undefined;
  const blocked = mine?.blocked ?? null;
  const confirmedSql = tab?.confirmedSql;
  const pendingConfirm = useMemo(() => {
    if (board === null || (mode !== "confirmAll" && blocked !== "confirm")) return [];
    const sqls = runnableWidgets(board).map((w) => w.sql);
    return [...new Set(sqls)].filter((sql) => !confirmedSql?.includes(sql));
  }, [board, mode, blocked, confirmedSql]);

  // By query text, not only by id: the render that brings an edited query must not show
  // the old query's result while the store catches up (it does in an effect).
  const stored = mine?.widgets;
  const runs = useMemo(() => {
    if (!stored || board === null) return NO_RUNS;
    const shown: Record<string, WidgetRun> = {};
    for (const widget of runnableWidgets(board)) {
      const run = stored[widget.id];
      shown[widget.id] = run && run.sql === widget.sql ? run : idleRun(widget.sql);
    }
    return shown;
  }, [stored, board]);
  const started = mine?.started ?? false;
  const paused = mine?.paused ?? false;
  return useMemo(
    () => ({ runs, started, paused, blocked, pendingConfirm, ...actions }),
    [runs, started, paused, blocked, pendingConfirm, actions],
  );
}
