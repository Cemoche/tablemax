import { useMemo } from "react";
import { isConfirmationRequired, parseConfirmationIndices, toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { strings } from "../../lib/strings";
import type { AppError, CommandCheck, CommandClass, ConsoleEvent } from "../../lib/types";
import { useChrome } from "../../stores/chrome";
import {
  type ConsoleLine,
  type ConsoleProblem,
  type ConsoleRunState,
  EMPTY_CONSOLE_RUN,
  type OutputEntry,
  type PendingConfirmation,
  useConsoleRuns,
} from "../../stores/consoleRuns";
import { useWorkspaces } from "../../stores/workspaces";
import { formatReply, inertText, replyType } from "./formatReply";

export { useConsoleRuns };
export type { ConsoleLine, ConsoleProblem, ConsoleRunState, OutputEntry, PendingConfirmation };

/**
 * The runs of a command console (a query tab of a key-value workspace), one state per tab id,
 * outside the component so it survives tab switches and keeps receiving events while the tab
 * is not on screen.
 *
 * Rules this module keeps:
 *
 * - **The backend decides, the console shows.** Lines go to `console_check` and `console_run`
 *   exactly as typed; nothing here reads a command's name, builds a command or changes a line.
 *   The only thing looked at is whether a line is blank or a `#` comment (the plan's rule, and
 *   the one of `parse_line`): such a line is not sent, so it can never run.
 * - **A refused line stops everything.** A `refused` class, a rejected check or a rejected
 *   run sends nothing more; a confirmed run can only follow a `confirmationRequired` answer,
 *   and resends the very same lines.
 * - **No typed text is kept in the output.** It holds the replies and the editor line a
 *   command was on, never the command's text: the frontend cannot tell which line carries a
 *   password (it never classifies) and the wire has no redacted form to show yet. Messages
 *   name a line by its number, with the backend's own text. The one exception is `pending`:
 *   while a confirmation is open, the lines it asks about are held (the dialog shows them and
 *   the confirmed call resends them); they are dropped the moment it closes, whatever closes it.
 * - **A confirmation never asks about a line it does not show whole.** More lines to confirm
 *   than the dialog can list, or one too long to be shown in full, and there is no dialog and
 *   no confirmed call: the console says to run smaller batches.
 * - **"Nothing was sent" is said only when it is known**: the batch stopped before
 *   `console_run`, or the backend's guard refused it before any event. Otherwise the console
 *   says that part of it may have been sent.
 * - **One batch at a time**, and a late result is dropped: every run has an id, and an event
 *   or an answer of another run than the tab's current one is ignored.
 */

/** Rows kept in a tab's output (entry heads and reply lines); the oldest entries go first. */
export const MAX_LOG_ROWS = 50_000;
/** Characters kept in a tab's output. */
export const MAX_LOG_CHARS = 5_000_000;
/** Problems listed at once; the rest is counted. */
export const MAX_PROBLEMS = 20;
/** Lines a confirmation can ask about at once: each one is listed, whole. */
export const MAX_CONFIRM_LINES = 2_000;
/** Characters of one line a confirmation asks about (the backend takes lines up to 1 MiB). */
export const MAX_CONFIRM_LINE_CHARS = 20_000;
/** Characters of all the lines a confirmation asks about. */
export const MAX_CONFIRM_CHARS = 400_000;
/** Events of a busy batch are written to the store at most this often. */
const FLUSH_MS = 50;
/** History refresh after a batch: the backend records it just after it ends. */
const HISTORY_SETTLE_MS = 500;
/** A backend message longer than this is cut before it is shown. */
const MAX_MESSAGE_CHARS = 2_000;

const S = strings.console;

const EMPTY = EMPTY_CONSOLE_RUN;

const stateOf = (tabId: string): ConsoleRunState => useConsoleRuns.getState().tabs[tabId] ?? EMPTY;

function patch(tabId: string, change: Partial<ConsoleRunState>): void {
  useConsoleRuns.setState((s) => ({ tabs: { ...s.tabs, [tabId]: { ...(s.tabs[tabId] ?? EMPTY), ...change } } }));
}

// ---- What the store does not hold: the current run of each tab and its buffered events. ----

interface Run {
  id: number;
  /** `console_run` was called: a command may have reached the server. */
  sent: boolean;
  /** The session `console_run` was called on (the tab may have forgotten it since: a reconnect). */
  sessionId: string | null;
  /** That session was already closed here (the connection was lost). */
  sessionDropped: boolean;
  /** Events received from `console_run`. */
  events: number;
  commands: number;
  failed: number;
}
interface Buffer {
  entries: OutputEntry[];
  runningLine: number | null | undefined;
  db: number | undefined;
  timer: ReturnType<typeof setTimeout> | null;
  last: number;
}

const runs = new Map<string, Run>();
const buffers = new Map<string, Buffer>();
/** Tabs whose console connection was closed (cancel, loss): the next one is announced in the log. */
const reopening = new Set<string>();
let lastRunId = 0;
let lastEntryId = 0;

function begin(tabId: string): Run {
  const run: Run = { id: ++lastRunId, sent: false, sessionId: null, sessionDropped: false, events: 0, commands: 0, failed: 0 };
  runs.set(tabId, run);
  return run;
}
const isCurrent = (tabId: string, run: Run) => runs.get(tabId) === run;

/** The schema name of database `db` (mirror of `driver::redis::key::schema_name`). */
export const schemaName = (db: number) => `db${db}`;

/**
 * True for a line the console does not send: blank, or a `#` comment. The rule of the
 * backend's `parse_line` (spaces, tabs and line ends around the line do not count), so a line
 * skipped here is one the backend would skip too; anything else goes to the backend as typed.
 */
export function isSkippedLine(line: string): boolean {
  const start = line.replace(/^[ \t\r\n]+/, "");
  return start === "" || start.startsWith("#");
}

const clip = (text: string) =>
  inertText(text.length > MAX_MESSAGE_CHARS ? text.slice(0, MAX_MESSAGE_CHARS) + S.reply.textCut : text);

function entry(kind: OutputEntry["kind"], line: number | null, lines: string[], type = "", elapsedMs: number | null = null): OutputEntry {
  return { id: ++lastEntryId, kind, line, type, lines, elapsedMs };
}
const note = (text: string) => entry("note", null, [text]);

const sizeOf = (e: OutputEntry) => e.lines.reduce((n, l) => n + l.length, 0);

/** `add` at the end of the tab's output, the oldest entries dropped to stay under the caps. */
function append(tabId: string, add: OutputEntry[], change: Partial<ConsoleRunState> = {}): void {
  const s = stateOf(tabId);
  let entries = add.length > 0 ? s.entries.concat(add) : s.entries;
  let rows = s.rows + add.reduce((n, e) => n + e.lines.length + 1, 0);
  let chars = s.chars + add.reduce((n, e) => n + sizeOf(e), 0);
  let dropped = s.dropped;
  let from = 0;
  // The last entry always stays: one reply is bounded by `formatReply`.
  while (from < entries.length - 1 && (rows > MAX_LOG_ROWS || chars > MAX_LOG_CHARS)) {
    const gone = entries[from++];
    rows -= gone.lines.length + 1;
    chars -= sizeOf(gone);
    if (gone.kind !== "note") dropped += 1;
  }
  if (from > 0) entries = entries.slice(from);
  patch(tabId, { entries, rows, chars, dropped, ...change });
}

function bufferOf(tabId: string): Buffer {
  let b = buffers.get(tabId);
  if (!b) {
    b = { entries: [], runningLine: undefined, db: undefined, timer: null, last: 0 };
    buffers.set(tabId, b);
  }
  return b;
}

/** Writes the buffered events of `tabId` to the store, with `change`. */
function flush(tabId: string, change: Partial<ConsoleRunState> = {}): void {
  const b = buffers.get(tabId);
  if (b?.timer) clearTimeout(b.timer);
  const add = b?.entries ?? [];
  const live: Partial<ConsoleRunState> = {};
  if (b?.runningLine !== undefined) live.runningLine = b.runningLine;
  if (b?.db !== undefined) live.db = b.db;
  if (b) {
    b.entries = [];
    b.runningLine = undefined;
    b.db = undefined;
    b.timer = null;
    b.last = Date.now();
  }
  append(tabId, add, { ...live, ...change });
}

/** A busy batch (thousands of commands) must not render once per event: at once, then every `FLUSH_MS`. */
function schedule(tabId: string): void {
  const b = bufferOf(tabId);
  if (b.timer) return;
  const wait = b.last + FLUSH_MS - Date.now();
  if (wait <= 0) flush(tabId);
  else b.timer = setTimeout(() => flush(tabId), wait);
}

// ---- The tab and its session, read from the store (props may lag behind an action). ----

function workspaceOf(wsId: string) {
  return useWorkspaces.getState().workspaces.find((w) => w.id === wsId) ?? null;
}
function sessionOf(wsId: string, tabId: string): string | null {
  const t = workspaceOf(wsId)?.tabs.find((x) => x.id === tabId);
  return t?.kind === "query" ? t.sqlSessionId : null;
}
const tabExists = (wsId: string, tabId: string) => !!workspaceOf(wsId)?.tabs.some((t) => t.id === tabId);

/** A call whose failure changes nothing here (closing or cancelling a session that is gone). */
const quiet = (call: Promise<unknown> | undefined) => Promise.resolve(call).catch(() => {});

/** The console's connection is unusable (cancelled, lost): close it, the next run opens another. */
function dropSession(wsId: string, tabId: string, sid: string, cancelFirst = false): void {
  if (sessionOf(wsId, tabId) === sid) useWorkspaces.getState().updateTab(wsId, tabId, { sqlSessionId: null });
  reopening.add(tabId);
  void (cancelFirst ? quiet(ipc.sqlCancel(sid)) : Promise.resolve()).then(() => quiet(ipc.sqlSessionClose(sid)));
}

// ---- A run. ----

const CLASSES: readonly CommandClass[] = ["read", "write", "admin", "refused"];

/** What a rejected call says, on the line it names when it names one (`"<index>: <detail>"`). */
function problemOf(batch: ConsoleLine[], err: AppError): ConsoleProblem {
  const named = err.kind === "invalid" ? /^(\d+): ([\s\S]*)$/.exec(err.message) : null;
  const line = named ? batch[Number(named[1])] : undefined;
  if (named && line) return { line: line.line, text: clip(named[2]) };
  return { line: null, text: S.runFailed(clip(err.message)) };
}

/** A refusal reason as shown: the backend's text, or a neutral one when it gave none. */
const reasonText = (reason: string | null | undefined) =>
  typeof reason === "string" && reason !== "" ? clip(reason) : S.refusedNoReason;

/** At most `MAX_PROBLEMS` problems, the others counted. */
function capped(problems: ConsoleProblem[]): ConsoleProblem[] {
  if (problems.length <= MAX_PROBLEMS) return problems;
  return [...problems.slice(0, MAX_PROBLEMS), { line: null, text: S.moreProblems(problems.length - MAX_PROBLEMS) }];
}

/**
 * The batch ends on `problems`. `nothingSent`: nothing of it can have reached the server
 * (the alert says so only then).
 */
function stop(tabId: string, problems: ConsoleProblem[], nothingSent: boolean): void {
  runs.delete(tabId);
  flush(tabId, { running: false, runningLine: null, problems: capped(problems), nothingSent });
}

/**
 * Why a confirmation cannot be asked about lines `flagged` of `sent`, or null when it can:
 * every line it asks about must be listed, and shown whole.
 */
export function confirmationRefusal(batch: ConsoleLine[], flagged: number[]): ConsoleProblem | null {
  if (flagged.length > MAX_CONFIRM_LINES) {
    return { line: null, text: S.confirmTooMany(flagged.length, MAX_CONFIRM_LINES) };
  }
  let chars = 0;
  for (const i of flagged) {
    const length = batch[i].text.length;
    if (length > MAX_CONFIRM_LINE_CHARS) return { line: batch[i].line, text: S.confirmLineTooLong(length, MAX_CONFIRM_LINE_CHARS) };
    chars += length;
  }
  return chars > MAX_CONFIRM_CHARS ? { line: null, text: S.confirmTooLong } : null;
}

function finish(wsId: string, tabId: string, run: Run, cancelled: boolean): void {
  runs.delete(tabId);
  flush(tabId, {
    running: false,
    runningLine: null,
    announce: cancelled ? S.batchCancelled : S.batchDone(run.commands, run.failed),
  });
  // The sidebar's History reloads (and once more when the backend's write has surely landed).
  const connectionId = workspaceOf(wsId)?.connectionId;
  if (!connectionId) return;
  const bump = () => useChrome.getState().bumpHistory(connectionId);
  bump();
  setTimeout(bump, HISTORY_SETTLE_MS);
}

function onEvent(wsId: string, tabId: string, run: Run, sid: string, batch: ConsoleLine[], e: ConsoleEvent): void {
  // A late event of a cancelled or replaced run.
  if (!isCurrent(tabId, run)) return;
  run.events += 1;
  const b = bufferOf(tabId);
  const lineOf = (index: number) => batch[index]?.line ?? null;
  switch (e.event) {
    case "commandStarted":
      b.runningLine = lineOf(e.data.index);
      schedule(tabId);
      return;
    case "commandFinished": {
      const { reply, elapsedMs, db, index } = e.data;
      const failed = reply?.t === "error";
      run.commands += 1;
      if (failed) run.failed += 1;
      b.entries.push(
        entry(failed ? "error" : "reply", lineOf(index), formatReply(reply), replyType(reply), Number.isFinite(elapsedMs) ? elapsedMs : null),
      );
      if (Number.isSafeInteger(db) && db >= 0) b.db = db;
      b.runningLine = null;
      schedule(tabId);
      return;
    }
    case "commandFailed": {
      const { error, index } = e.data;
      run.commands += 1;
      run.failed += 1;
      b.entries.push(entry("error", lineOf(index), [S.reply.error(clip(String(error?.message ?? "")))], strings.console.types.error));
      b.runningLine = null;
      if (error?.kind === "connectionLost") {
        dropSession(wsId, tabId, sid);
        run.sessionDropped = true;
        b.entries.push(note(S.lostNote));
      }
      schedule(tabId);
      return;
    }
    case "batchFinished":
      finish(wsId, tabId, run, e.data.cancelled === true);
      return;
  }
}

async function send(
  wsId: string,
  tabId: string,
  run: Run,
  ctx: Omit<PendingConfirmation, "flagged">,
  confirmed: boolean,
): Promise<void> {
  let sid = sessionOf(wsId, tabId);
  try {
    if (!sid) {
      // The console's own connection: on the database it was last on, else the workspace's.
      const db = stateOf(tabId).db;
      const database = db !== null ? schemaName(db) : (workspaceOf(wsId)?.currentSchema ?? null);
      const opened = await ipc.sqlSessionOpen(wsId, database);
      if (!tabExists(wsId, tabId) || !isCurrent(tabId, run)) {
        // The tab was closed, or the run cancelled, while the session was opening: nothing
        // owns it (the next run opens its own, maybe already), so it is closed, never kept.
        void quiet(ipc.sqlSessionClose(opened));
        return;
      }
      useWorkspaces.getState().updateTab(wsId, tabId, { sqlSessionId: opened });
      sid = opened;
      if (reopening.delete(tabId) && database !== null) bufferOf(tabId).entries.push(note(S.reopenedNote(inertText(database))));
    }
    const session = sid;
    run.sent = true;
    run.sessionId = session;
    await ipc.consoleRun(session, ctx.sent, confirmed, (e) => onEvent(wsId, tabId, run, session, ctx.batch, e));
    // The end of a batch is `batchFinished`, which came before this; a backend that never
    // sent it must still not leave the tab running for ever.
    if (isCurrent(tabId, run)) finish(wsId, tabId, run, false);
  } catch (e) {
    if (!isCurrent(tabId, run)) return;
    const err = toAppError(e);
    // The backend guards a batch before it sends anything: its own refusal (`invalid`, a
    // confirmation wanted) with no event before it means nothing was sent. Any other
    // rejection once `console_run` was called proves nothing.
    const guarded = run.events === 0 && (err.kind === "invalid" || isConfirmationRequired(err));
    const nothingSent = !run.sent || guarded;
    if (isConfirmationRequired(err) && !confirmed && run.events === 0) {
      // Nothing ran: ask first, about the lines the backend names (an answer that names
      // none readably means all of them).
      const flagged = parseConfirmationIndices(err.message, ctx.sent.length);
      const refusal = confirmationRefusal(ctx.batch, flagged);
      if (refusal) return stop(tabId, [refusal], true);
      runs.delete(tabId);
      flush(tabId, { running: false, runningLine: null, pending: { ...ctx, flagged } });
      return;
    }
    if (err.kind === "connectionLost" && sid && !run.sessionDropped) dropSession(wsId, tabId, sid);
    stop(tabId, [problemOf(ctx.batch, err)], nothingSent);
  }
}

/**
 * Runs `lines`, the lines of a range of the editor as typed, the first one being line
 * `firstLine` there. Blank lines and `#` comments are not sent. The backend checks the rest
 * first (`console_check`): a line it refuses or cannot parse is reported with its editor line
 * and nothing is sent, not even to open the console's connection.
 */
export async function runConsole(wsId: string, tabId: string, lines: string[], firstLine = 1): Promise<void> {
  if (stateOf(tabId).running) return;
  const batch = lines.map((text, i): ConsoleLine => ({ text, line: firstLine + i })).filter((l) => !isSkippedLine(l.text));
  if (batch.length === 0) return;
  const sent = batch.map((l) => l.text);
  const run = begin(tabId);
  patch(tabId, { running: true, runningLine: null, problems: [], nothingSent: true, pending: null, announce: "" });
  let checks: CommandCheck[];
  try {
    checks = await ipc.consoleCheck(wsId, sent);
  } catch (e) {
    if (isCurrent(tabId, run)) stop(tabId, [problemOf(batch, toAppError(e))], true);
    return;
  }
  if (!isCurrent(tabId, run)) return;
  // An answer that is not one known class per line decides nothing: nothing is sent.
  if (!Array.isArray(checks) || checks.length !== sent.length || checks.some((check) => !CLASSES.includes(check?.class))) {
    stop(tabId, [{ line: null, text: S.checkMismatch }], true);
    return;
  }
  const refused = checks.flatMap((check, i) => (check.class === "refused" ? [i] : []));
  if (refused.length > 0) {
    stop(
      tabId,
      refused.map((i) => ({ line: batch[i].line, text: reasonText(checks[i].reason) })),
      true,
    );
    return;
  }
  const dangerous = checks.flatMap((check, i) => (check.class === "admin" ? [i] : []));
  await send(wsId, tabId, run, { batch, sent, dangerous }, false);
}

/**
 * The user confirmed the pending batch. `editorLines`: every line of the editor now. The
 * confirmation holds only if each line it was asked about is still there, unchanged: else it
 * is void, nothing is sent and the console says so. A confirmed batch is the same list of
 * lines, sent again with `confirmed`.
 */
export function confirmConsole(wsId: string, tabId: string, editorLines: string[]): void {
  const s = stateOf(tabId);
  const pending = s.pending;
  if (!pending || s.running) return;
  if (!pending.batch.every((l) => editorLines[l.line - 1] === l.text)) {
    patch(tabId, { pending: null, problems: [{ line: null, text: S.confirmationVoid }], nothingSent: true });
    return;
  }
  const run = begin(tabId);
  patch(tabId, { running: true, runningLine: null, problems: [], nothingSent: true, pending: null, announce: "" });
  void send(wsId, tabId, run, { batch: pending.batch, sent: pending.sent, dangerous: pending.dangerous }, true);
}

/** The user refused the pending batch: nothing ran, nothing will. */
export function dismissConfirmation(tabId: string): void {
  if (stateOf(tabId).pending) patch(tabId, { pending: null });
}

/**
 * Cancels the tab's batch, at once: its late results are dropped, and when `console_run` was
 * called its session is cancelled and closed (a blocking command such as `BLPOP … 0` ends no
 * other way; the next run opens a new connection). What the note says follows what was done:
 * "nothing was sent" only for a batch that never reached `console_run`.
 */
export function cancelConsole(wsId: string, tabId: string): void {
  const run = runs.get(tabId);
  if (!stateOf(tabId).running || !run) return;
  runs.delete(tabId);
  // The session of the run itself: the tab may have forgotten it (a reconnect), not the run.
  const sid = run.sessionDropped ? null : run.sessionId;
  bufferOf(tabId).entries.push(note(!run.sent ? S.cancelledUnsent : sid ? S.cancelledNote : S.cancelledSent));
  flush(tabId, { running: false, runningLine: null, announce: S.batchCancelled });
  if (sid) dropSession(wsId, tabId, sid, true);
}

export function clearConsole(tabId: string): void {
  const b = buffers.get(tabId);
  if (b) b.entries = [];
  patch(tabId, { entries: [], rows: 0, chars: 0, dropped: 0 });
}

export function dismissProblems(tabId: string): void {
  if (stateOf(tabId).problems.length > 0) patch(tabId, { problems: [] });
}

/** The tab's output as text (Copy output): what the log shows, so never a typed command. */
export function outputText(tabId: string): string {
  const out: string[] = [];
  for (const e of stateOf(tabId).entries) {
    if (e.line !== null) out.push(S.lineLabel(e.line));
    for (const l of e.lines) out.push(l);
  }
  return out.join("\n");
}

/** Forgets everything about `tabId` (the tab was closed). */
function forget(tabId: string): void {
  runs.delete(tabId);
  reopening.delete(tabId);
  const b = buffers.get(tabId);
  if (b?.timer) clearTimeout(b.timer);
  buffers.delete(tabId);
  useConsoleRuns.setState((s) => {
    if (!(tabId in s.tabs)) return s;
    const { [tabId]: _gone, ...tabs } = s.tabs;
    return { tabs };
  });
}

// A closed tab (or workspace) takes its console state with it; its session is closed by the
// workspaces store, like a SQL tab's.
useWorkspaces.subscribe((s) => {
  const known = new Set([...Object.keys(useConsoleRuns.getState().tabs), ...runs.keys(), ...buffers.keys()]);
  if (known.size === 0) return;
  for (const w of s.workspaces) for (const t of w.tabs) known.delete(t.id);
  for (const tabId of known) forget(tabId);
});

/** Test hook: every tab's state, run and buffer gone. */
export function resetConsoleRuns(): void {
  for (const tabId of new Set([...Object.keys(useConsoleRuns.getState().tabs), ...runs.keys(), ...buffers.keys()])) forget(tabId);
  reopening.clear();
}

/**
 * The console of query tab `tab` of key-value workspace `workspace`: its output, its state
 * and what the tab can ask of it. The console's connection is a dedicated session
 * (`sqlSessionOpen`), opened at the first run on the workspace's current database and opened
 * again after a cancel or a loss.
 */
export function useConsoleRun(workspace: { id: string }, tab: { id: string }) {
  const wsId = workspace.id;
  const tabId = tab.id;
  const state = useConsoleRuns((s) => s.tabs[tabId]) ?? EMPTY;
  return useMemo(
    () => ({
      ...state,
      run: (lines: string[], firstLine = 1) => runConsole(wsId, tabId, lines, firstLine),
      confirm: (editorLines: string[]) => confirmConsole(wsId, tabId, editorLines),
      dismiss: () => dismissConfirmation(tabId),
      cancel: () => cancelConsole(wsId, tabId),
      clear: () => clearConsole(tabId),
      dismissProblems: () => dismissProblems(tabId),
    }),
    [state, wsId, tabId],
  );
}
