// Runs the widgets of a metrics board (spec M5, M6): one dedicated read-only session per
// board tab, one query at a time, one timer per board. The decisions are the scheduler's
// (`scheduler.ts`); the state lives in the `boardRuns` store, by tab id.
import { useEffect, useMemo } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import type { AppError, Board, SafeMode, StatementOutcome, Widget } from "../../lib/types";
import {
  capOutcome,
  useBoardRuns,
  type BoardBlocked,
  type BoardRunState,
  type WidgetRun,
  type WidgetRunStatus,
} from "../../stores/boardRuns";
import type { Workspace } from "../../stores/workspaces";
import { MAX_WIDGETS } from "./limits";
import { Scheduler, refreshIntervalMs, type Job } from "./scheduler";
import type { Sample } from "./types";

export interface BoardRunner {
  /** The runs of the board shown, by widget id. */
  runs: Record<string, WidgetRun>;
  /** False until `start` (or `confirm`): a board never runs just because it is shown. */
  started: boolean;
  paused: boolean;
  blocked: BoardBlocked;
  /** The query texts to confirm before their widgets run ("confirm every query"), in board order. */
  pendingConfirm: string[];
  /**
   * Starts the board shown: its widgets run now and then at their rate, while the tab is
   * visible. To call again for each board shown (another board is not started).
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
   * without touching their runs. Rejects with an `AppError`.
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

/** A run or a preview this runner gave up itself; never shown. */
const CANCELLED: AppError = { kind: "cancelled", message: "" };

const NO_RUNS: Record<string, WidgetRun> = {};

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

/** The "Time of refresh" reading of a result: its first row, or none without rows. */
function sampleOf(outcome: StatementOutcome, at: number): Sample | null {
  const result = outcome.result;
  const row = result?.rows[0];
  if (!result || !row) return null;
  return { at, columns: result.columns.map((c) => c.name), row };
}

function closeSession(sessionId: string): void {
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
}

/**
 * The run loop of one board tab. It lives as long as the tab's state in `boardRuns` (not
 * as long as a component): a tab switch pauses it and keeps what the scheduler knows, so
 * coming back runs only what is late. Whatever shows the tab (either pane) attaches to
 * the same engine.
 */
class BoardEngine {
  private readonly scheduler = new Scheduler();
  /** The only timer of the board: the wait until the next job is due. */
  private timer: ReturnType<typeof setTimeout> | null = null;
  /** Components showing the tab. */
  private mounts = 0;
  private disposed = false;
  private inputs: Inputs | null = null;
  /** A call is on the wire for the session (opening it, a widget query, a preview): one at a time. */
  private busy = false;
  /** The widget run whose result is still wanted; a result for another request id is dropped. */
  private current: { requestId: number; widgetId: string } | null = null;
  private requests = 0;
  /** What the session was (or is being) opened on; null = no session. */
  private sessionFor: { workspaceId: string; database: string | null } | null = null;
  /** Bumped when the session is forgotten: one that finishes opening after that is closed. */
  private sessionEpoch = 0;
  /** The session was reopened after a loss and nothing succeeded since. */
  private reopened = false;
  private adHoc: AdHoc[] = [];
  /** The widgets of the board shown, by id. */
  private widgets = new Map<string, Widget>();
  /** The query each widget had at the last look: a change makes it a new run. */
  private sqlOf = new Map<string, string>();
  private readonly unsubscribe: () => void;

  constructor(private readonly tabId: string) {
    useBoardRuns.getState().ensure(tabId);
    // The tab was closed (`drop`): stop for good.
    this.unsubscribe = useBoardRuns.subscribe((s) => {
      if (!s.tabs[tabId]) this.dispose();
    });
  }

  attach(): void {
    this.mounts += 1;
    if (this.mounts === 1) document.addEventListener("visibilitychange", this.onVisibility);
  }

  detach(): void {
    this.mounts = Math.max(0, this.mounts - 1);
    if (this.mounts > 0) return;
    document.removeEventListener("visibilitychange", this.onVisibility);
    // Nobody is left to read a preview that has not started.
    this.rejectAdHoc();
    this.apply();
  }

  sync(inputs: Inputs): void {
    if (this.disposed) return;
    this.inputs = inputs;
    this.reconcile();
  }

  start(): void {
    if (!this.showsItsBoard()) return;
    useBoardRuns.getState().update(this.tabId, { started: true });
    this.reconcile();
  }

  stop(): void {
    useBoardRuns.getState().update(this.tabId, { started: false });
    this.supersede(true);
    this.apply();
  }

  setPaused(paused: boolean): void {
    useBoardRuns.getState().update(this.tabId, { paused });
    this.apply();
  }

  refresh(widgetId?: string): void {
    this.scheduler.requestNow(widgetId);
    this.pump();
  }

  confirm(sqls: string[]): void {
    const tab = this.state();
    if (!tab || sqls.length === 0) return;
    const store = useBoardRuns.getState();
    // The texts are the tab's; the start is the board's.
    store.confirmSql(this.tabId, sqls);
    if (this.showsItsBoard()) {
      store.update(this.tabId, tab.blocked === "confirm" ? { started: true, blocked: null, paused: false } : { started: true });
    }
    this.reconcile();
  }

  retryConnection(): void {
    if (this.state()?.blocked !== "connectionLost") return;
    this.reopened = false;
    this.forgetSession(true);
    useBoardRuns.getState().update(this.tabId, { blocked: null, paused: false });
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
    const now = Date.now();

    if (this.sessionFor !== null) {
      if (!inputs.connected || inputs.workspaceId !== this.sessionFor.workspaceId) {
        // The backend closed the session with its workspace.
        this.forgetSession(false);
      } else if (inputs.database !== this.sessionFor.database) {
        // The workspace moved to another database: what is shown belongs to the old one.
        this.forgetSession(true);
        this.scheduler.setJobs([], now);
        this.sqlOf.clear();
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
        this.sqlOf.clear();
      }
      const tab = this.state();
      if (!tab) return;
      this.widgets = new Map(runnableWidgets(board).map((w) => [w.id, w]));
      // Under "confirm every query" (or once the backend asked): only confirmed texts run.
      const gated = inputs.mode === "confirmAll" || tab.blocked === "confirm";
      const jobs: Job[] = [];
      for (const widget of this.widgets.values()) {
        const before = this.sqlOf.get(widget.id);
        if (before !== undefined && before !== widget.sql) {
          if (this.current?.widgetId === widget.id) this.supersede(true);
          store.resetWidget(this.tabId, widget.id);
        }
        this.sqlOf.set(widget.id, widget.sql);
        const status = this.state()?.widgets[widget.id]?.status;
        if (gated && !tab.confirmedSql.includes(widget.sql)) {
          if (this.current?.widgetId === widget.id) this.supersede(true);
          if (status !== "needsConfirm") store.setStatus(this.tabId, widget.id, "needsConfirm");
        } else {
          if (status === undefined || status === "needsConfirm") store.setStatus(this.tabId, widget.id, "idle");
          jobs.push({ id: widget.id, intervalMs: refreshIntervalMs(widget.refreshSecs), key: widget.sql });
        }
      }
      for (const id of [...this.sqlOf.keys()]) {
        if (!this.widgets.has(id)) this.sqlOf.delete(id);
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
    if (this.runnable()) this.scheduler.resume(Date.now());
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
    const now = Date.now();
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
      sessionId = await ipc.boardSessionOpen(target.workspaceId);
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

  /**
   * The result of the run in flight is no longer wanted. The run keeps the wire (and the
   * scheduler's slot) until its call ends: nothing else is sent meanwhile.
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
    if (cancel && sessionId !== null) void Promise.resolve(ipc.sqlCancel(sessionId)).catch(() => {});
  }

  private async runWidget(widget: Widget): Promise<void> {
    const requestId = ++this.requests;
    const wanted = () => !this.disposed && this.current?.requestId === requestId;
    this.current = { requestId, widgetId: widget.id };
    this.scheduler.started(widget.id);
    useBoardRuns.getState().setStatus(this.tabId, widget.id, "running");
    this.busy = true;
    let sessionId: string | null = null;
    let outcome: StatementOutcome | null = null;
    let error: AppError | null = null;
    try {
      sessionId = await this.session();
      if (wanted()) {
        const confirmed = this.state()?.confirmedSql.includes(widget.sql) ?? false;
        outcome = await ipc.boardQuery(sessionId, widget.sql, confirmed);
      }
    } catch (e) {
      error = toAppError(e);
    }
    this.busy = false;
    const at = Date.now();
    if (!wanted()) {
      // Cancelled, replaced, another board, tab closed: a late result is dropped.
      this.scheduler.abandon(widget.id);
      this.pump();
      return;
    }
    this.current = null;
    if (outcome) this.widgetSucceeded(widget, outcome, at);
    else this.widgetFailed(widget, error ?? CANCELLED, sessionId, at);
    this.apply();
  }

  private widgetSucceeded(widget: Widget, outcome: StatementOutcome, at: number): void {
    this.reopened = false;
    const capped = capOutcome(outcome);
    const sampled = widget.kind === "line" && widget.options.xAxis === "refreshTime";
    useBoardRuns.getState().succeeded(this.tabId, widget.id, capped, at, sampled ? sampleOf(capped, at) : null);
    this.scheduler.finished(widget.id, "ok", at);
  }

  /** One widget's failure never stops the others, except when the whole board must wait. */
  private widgetFailed(widget: Widget, error: AppError, sessionId: string | null, at: number): void {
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
        store.update(this.tabId, { blocked: "connectionLost", paused: true });
      }
    } else if (error.kind === "confirmationRequired") {
      // The connection now confirms every query: the board waits for the user.
      this.scheduler.abandon(id);
      store.update(this.tabId, { blocked: "confirm", paused: true });
      this.reconcile();
    } else if (error.kind === "cancelled") {
      // Cancelled by someone else: nothing to show; the next round comes at the usual time.
      if (run) store.setStatus(this.tabId, id, settledStatus(run));
      this.scheduler.finished(id, "ok", at);
    } else if (error.kind === "invalid") {
      // Not a read: it will never run as it is.
      store.failed(this.tabId, id, error, "stopped");
      this.scheduler.finished(id, "stop", at);
    } else {
      store.failed(this.tabId, id, error, "error");
      this.scheduler.finished(id, "retry", at);
    }
  }

  private async runPreview(preview: AdHoc): Promise<void> {
    this.busy = true;
    let sessionId: string | null = null;
    try {
      sessionId = await this.session();
      const outcome = await ipc.boardQuery(sessionId, preview.sql, preview.confirmed);
      preview.resolve(capOutcome(outcome));
    } catch (e) {
      const error = toAppError(e);
      const lost = error.kind === "connectionLost" || error.kind === "notFound";
      // The next run opens a new session.
      if (lost && sessionId !== null && this.state()?.sessionId === sessionId) this.forgetSession(true);
      preview.reject(error);
    }
    this.busy = false;
    this.pump();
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
    document.removeEventListener("visibilitychange", this.onVisibility);
    this.unsubscribe();
    this.rejectAdHoc();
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

  const runs = mine?.widgets ?? NO_RUNS;
  const started = mine?.started ?? false;
  const paused = mine?.paused ?? false;
  return useMemo(
    () => ({ runs, started, paused, blocked, pendingConfirm, ...actions }),
    [runs, started, paused, blocked, pendingConfirm, actions],
  );
}
