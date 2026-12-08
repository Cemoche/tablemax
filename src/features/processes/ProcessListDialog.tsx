import { useEffect, useId, useMemo, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { KillAction, ProcessInfo } from "../../lib/types";
import { useModalFocus } from "../../lib/useModalFocus";
import type { Workspace } from "../../stores/workspaces";
import { useLiveEnv } from "../workspace/useLiveEnv";
import { KillConfirmDialog } from "./KillConfirmDialog";
import { type KillLine, type KillRequest, killReport, statementsMatch } from "./processKill";
import {
  type ProcessSort,
  databasesOf,
  filterProcesses,
  processColumns,
  sortProcesses,
} from "./processRows";
import { NO_SELECTION, type ProcessSelection, ProcessTable, keepSelected } from "./ProcessTable";
import {
  AUTO_REFRESH_CHOICES,
  type AutoRefresh,
  type KillFailure,
  processListChoices,
  rememberProcessListChoices,
  useProcessList,
} from "./useProcessList";

const S = strings.processes;

/**
 * Rows drawn at most. The list is sorted before it is cut, so these are the first of the
 * chosen order (by default the longest-running); a note says how many are left out.
 */
export const MAX_SHOWN_PROCESSES = 500;

const focusRing = "outline-none focus-visible:focus-ring";
const focusRingInset = "outline-none focus-visible:focus-ring-inset";
const field = `h-7 rounded-md border border-pill-border bg-search px-2 text-text placeholder:text-text-2 ${focusRingInset}`;
const button = `h-7 shrink-0 rounded-md border border-pill-border bg-btn px-3 text-text hover:bg-seg-sel ${focusRing}`;
const killButton = `${button} aria-disabled:text-icon-dim aria-disabled:hover:bg-btn`;
const check = `h-3.5 w-3.5 accent-accent-control ${focusRing}`;
const note = "text-sm text-text-2";

/** The first numeric sort of a duration shows the longest first; any other column starts ascending. */
const DESC_FIRST: ReadonlySet<keyof ProcessInfo> = new Set(["seconds", "transactionSeconds"]);

const clock = (at: number) =>
  new Date(at).toLocaleTimeString("en-US", { hourCycle: "h23", hour: "2-digit", minute: "2-digit", second: "2-digit" });

/**
 * What the last kill did, kept on screen until dismissed or the next one: being sent, a line
 * per confirmed process, or why there is none (the statements could not be prepared, so
 * nothing was asked; or the request itself failed, so nothing is known).
 */
type KillResult =
  | { state: "sending"; count: number }
  | { state: "done"; action: KillAction; lines: KillLine[] }
  | { state: "failed"; message: string; before: "confirmation" | "outcome" };

interface Props {
  /** The workspace (a connection, whatever its panes show) whose server is listed. */
  workspace: Pick<Workspace, "id" | "name" | "dialect" | "connectionId" | "envTag" | "safeMode">;
  onClose: () => void;
}

/**
 * The Process List: the server's sessions read on a connection of the dialog's own, with a
 * text filter, a database filter, "Hide idle" / "Hide background", sorting by column,
 * Refresh and an automatic refresh (off by default).
 *
 * "Kill Query" and "Kill Connection" stop the selected processes, always after a
 * confirmation (`KillConfirmDialog`) of the backend's own statements for the processes
 * selected when it opened: the list goes on refreshing under it, and the pruned selection
 * never changes what was asked. Once confirmed, the targets are read again and only those
 * that are still the sessions confirmed are sent (`useProcessList`). The result is one line
 * per process.
 *
 * Modal: Tab stays inside, Escape and Close close it, the focus goes back to the opener.
 */
export function ProcessListDialog({ workspace, onClose }: Props) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref);
  const titleId = useId();
  const nameId = useId();
  const autoId = useId();

  const { list, loading, error, refresh, autoRefresh, setAutoRefresh, updatedAt, sessionId, killSql, kill } =
    useProcessList(workspace.id);
  const env = useLiveEnv(workspace);

  const [choices] = useState(() => processListChoices(workspace.id));
  const [text, setText] = useState("");
  const [database, setDatabase] = useState<string | null>(null);
  const [hideIdle, setHideIdle] = useState(choices.hideIdle);
  const [hideBackground, setHideBackground] = useState(choices.hideBackground);
  const [sort, setSort] = useState<ProcessSort>(choices.sort);
  const [selection, setSelection] = useState<ProcessSelection>(NO_SELECTION);
  /** A read the user asked for (announced); the automatic ones stay silent. */
  const [asked, setAsked] = useState(false);
  /** The confirmation on screen: what it asks about never changes while it is open. */
  const [confirming, setConfirming] = useState<KillRequest | null>(null);
  /** A kill being prepared (its statements asked) or sent: no second one meanwhile. */
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const [result, setResult] = useState<KillResult | null>(null);

  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  useEffect(() => {
    // On the document so Escape works wherever the focus is; only for the topmost dialog
    // (a confirmation opened over this one closes first).
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented || e.repeat) return;
      const modals = [...document.querySelectorAll('[aria-modal="true"]')].filter((el) => !el.closest("[hidden]"));
      if (modals[modals.length - 1] !== ref.current) return;
      e.preventDefault();
      onCloseRef.current();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  const columns = useMemo(() => processColumns(workspace.dialect), [workspace.dialect]);
  const all = list?.processes;
  const matching = useMemo(
    () => sortProcesses(filterProcesses(all ?? [], { text, database, hideIdle, hideBackground }), sort),
    [all, text, database, hideIdle, hideBackground, sort],
  );
  const rows = useMemo(() => matching.slice(0, MAX_SHOWN_PROCESSES), [matching]);
  // The chosen database stays in the menu while no process is on it.
  const databases = useMemo(() => {
    const names = databasesOf(all ?? []);
    return database !== null && !names.includes(database) ? [database, ...names] : names;
  }, [all, database]);

  // A process that ended, or that the filters hide, is not selected any more: the selection
  // never names a row that is not on screen (nor a later process that reuses its id).
  const shownIds = useMemo(() => new Set(rows.map((p) => p.id)), [rows]);
  const shownSelection = useMemo(() => keepSelected(selection, shownIds), [selection, shownIds]);
  useEffect(() => setSelection((s) => keepSelected(s, shownIds)), [shownIds]);
  const activeProcess = shownSelection.active === null ? null : rows.find((p) => p.id === shownSelection.active);

  const onSort = (key: keyof ProcessInfo) => {
    const next: ProcessSort =
      sort[0] === key ? [key, sort[1] === "asc" ? "desc" : "asc"] : [key, DESC_FIRST.has(key) ? "desc" : "asc"];
    rememberProcessListChoices(workspace.id, { sort: next });
    setSort(next);
  };

  const onRefresh = () => {
    setAsked(true);
    void refresh().finally(() => setAsked(false));
  };

  const status = loading && (asked || !list) ? S.loading : list ? S.count(matching.length, list.processes.length) : "";

  const selected = useMemo(() => rows.filter((p) => shownSelection.ids.has(p.id)), [rows, shownSelection]);
  /** Why the kill buttons are off; null when they act. */
  const killOff =
    busy || confirming !== null
      ? S.kill.busy
      : sessionId === null
        ? S.kill.noSession
        : selected.length === 0
          ? S.kill.needSelection
          : null;

  /** Freezes the selected processes, asks the backend for their statements, then asks the user. */
  const askKill = async (action: KillAction) => {
    if (busyRef.current || killOff !== null) return;
    const targets = selected;
    busyRef.current = true;
    setBusy(true);
    try {
      const preview = await killSql(
        targets.map((p) => p.id),
        action,
      );
      // One statement per process, naming it, or what would run cannot be shown: then
      // nothing is asked.
      if (!statementsMatch(targets, preview.statements)) throw { kind: "invalid", message: S.kill.previewMismatch };
      // A confirmation opens: the reason an earlier one could not is out of date.
      setResult((r) => (r?.state === "failed" && r.before === "confirmation" ? null : r));
      setConfirming({
        action,
        targets,
        statements: preview.statements,
        sessionId: preview.sessionId,
        dialect: workspace.dialect,
      });
    } catch (e) {
      setResult({ state: "failed", before: "confirmation", message: S.kill.previewFailed(toAppError(e).message) });
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  };

  /** The confirmation was accepted: sends what it showed, once, and reports each process. */
  const sendKill = async () => {
    const request = confirming;
    if (busyRef.current || !request) return;
    busyRef.current = true;
    setBusy(true);
    setConfirming(null);
    setResult({ state: "sending", count: request.targets.length });
    try {
      // The hook reads the targets again and holds back those that are not the sessions
      // confirmed any more: only what the confirmation showed can be sent, or less.
      const { held, outcomes } = await kill(request);
      setResult({ state: "done", action: request.action, lines: killReport(request, held, outcomes) });
    } catch (e) {
      const { message } = toAppError(e);
      const nothingSent = (e as Partial<KillFailure> | null)?.sent === false;
      setResult({
        state: "failed",
        before: "outcome",
        message: nothingSent ? S.kill.notSent(message) : S.kill.requestFailed(message),
      });
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  };

  const dismissResult = () => {
    setResult(null);
    // The button that had the focus goes away with the results.
    ref.current?.querySelector<HTMLElement>('[role="grid"]')?.focus();
  };

  const killed = result?.state === "done" ? result.lines.filter((l) => l.error === null) : [];
  const failed = result?.state === "done" ? result.lines.filter((l) => l.error !== null) : [];

  return (
    <div className="fixed inset-0 z-30 flex items-center justify-center bg-bg/70">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={nameId}
        className="flex h-[85vh] w-full max-w-[95vw] flex-col overflow-hidden rounded-xl border border-pill-border bg-content text-text shadow-lg"
      >
        <div className="flex h-12 shrink-0 items-center gap-3 border-b border-sep bg-win px-4">
          <h2 id={titleId} className="shrink-0 font-semibold">
            {S.title}
          </h2>
          <span id={nameId} className="min-w-0 flex-1 truncate text-text-2" {...tipIfCut(workspace.name)}>
            {workspace.name}
          </span>
          <button type="button" className={button} onClick={onClose}>
            {S.close}
          </button>
        </div>

        <div className="flex shrink-0 flex-wrap items-center gap-x-3 gap-y-2 border-b border-sep px-4 py-2">
          <input
            type="text"
            autoFocus
            spellCheck={false}
            autoComplete="off"
            aria-label={S.filter}
            placeholder={S.filter}
            value={text}
            onChange={(e) => setText(e.target.value)}
            className={`${field} w-56`}
          />
          <select
            aria-label={S.database}
            value={database ?? ""}
            onChange={(e) => setDatabase(e.target.value === "" ? null : e.target.value)}
            className={`${field} max-w-48`}
          >
            <option value="">{S.allDatabases}</option>
            {databases.map((name) => (
              <option key={name} value={name}>
                {name}
              </option>
            ))}
          </select>
          <label className="flex items-center gap-1.5">
            <input
              type="checkbox"
              checked={hideIdle}
              onChange={(e) => {
                rememberProcessListChoices(workspace.id, { hideIdle: e.target.checked });
                setHideIdle(e.target.checked);
              }}
              className={check}
            />
            {S.hideIdle}
          </label>
          <label className="flex items-center gap-1.5">
            <input
              type="checkbox"
              checked={hideBackground}
              onChange={(e) => {
                rememberProcessListChoices(workspace.id, { hideBackground: e.target.checked });
                setHideBackground(e.target.checked);
              }}
              className={check}
            />
            {S.hideBackground}
          </label>
          <span className="flex-1" />
          <label htmlFor={autoId} className="text-text-2">
            {S.autoRefresh}
          </label>
          <select
            id={autoId}
            value={autoRefresh}
            onChange={(e) => setAutoRefresh(Number(e.target.value) as AutoRefresh)}
            className={field}
          >
            {AUTO_REFRESH_CHOICES.map((seconds) => (
              <option key={seconds} value={seconds}>
                {seconds === 0 ? S.autoRefreshOff : S.autoRefreshEvery(seconds)}
              </option>
            ))}
          </select>
          <button type="button" aria-busy={loading} className={button} onClick={onRefresh}>
            {S.refresh}
          </button>
          <span aria-hidden="true" className="h-5 border-l border-sep" />
          <button
            type="button"
            className={killButton}
            {...softDisabled(killOff !== null, () => void askKill("query"))}
            {...tip(killOff ?? S.kill.queryHint)}
          >
            {S.kill.query}
          </button>
          <button
            type="button"
            className={killButton}
            {...softDisabled(killOff !== null, () => void askKill("connection"))}
            {...tip(killOff ?? S.kill.connectionHint)}
          >
            {S.kill.connection}
          </button>
        </div>

        {error && (
          <p role="alert" className="shrink-0 border-b border-sep px-4 py-2 text-danger-text">
            {S.loadFailed(error.message)}
          </p>
        )}

        {result && (
          <section
            aria-label={S.kill.results}
            tabIndex={0}
            className={`flex max-h-32 shrink-0 items-start gap-3 overflow-auto border-b border-sep bg-win px-4 py-2 ${focusRingInset}`}
          >
            <div className="flex min-w-0 flex-1 flex-col gap-1">
              {(result.state === "failed" || failed.length > 0) && (
                <div role="alert" className="text-danger-text">
                  {result.state === "failed" ? (
                    <p className="break-words">{result.message}</p>
                  ) : (
                    <>
                      <p>{S.kill.summary(killed.length, failed.length)}</p>
                      <ul>
                        {failed.map((l) => (
                          <li key={l.id} className="break-words">
                            {S.kill.failedLine(l.id, l.error ?? "")}
                          </li>
                        ))}
                      </ul>
                    </>
                  )}
                </div>
              )}
              {/* There from the moment a kill is sent, so its outcome is a change of this live region. */}
              <div role="status">
                {result.state === "sending" && <p>{S.kill.sending(result.count)}</p>}
                {result.state === "done" && failed.length === 0 && <p>{S.kill.summary(killed.length, 0)}</p>}
                {result.state === "done" && killed.length > 0 && (
                  <ul className={note}>
                    {killed.map((l) => (
                      <li key={l.id}>{S.kill.killedLine[result.action](l.id)}</li>
                    ))}
                  </ul>
                )}
              </div>
            </div>
            {result.state !== "sending" && (
              <button type="button" className={`sticky top-0 ${button}`} onClick={dismissResult}>
                {S.kill.dismiss}
              </button>
            )}
          </section>
        )}

        <ProcessTable
          rows={rows}
          matching={matching.length}
          columns={columns}
          sort={sort}
          onSort={onSort}
          selection={shownSelection}
          onSelection={setSelection}
        />
        {list && matching.length === 0 && <p className={`shrink-0 px-4 py-2 ${note}`}>{S.empty}</p>}

        <section aria-label={S.statement} className="flex h-28 shrink-0 flex-col border-t border-sep bg-win">
          <h3 className={`shrink-0 px-4 pt-2 ${note}`}>
            {activeProcess ? S.statementOf(activeProcess.id) : S.statement}
          </h3>
          {activeProcess?.query ? (
            <pre
              tabIndex={0}
              className={`min-h-0 flex-1 overflow-auto px-4 py-1 font-mono text-sm break-words whitespace-pre-wrap ${focusRingInset}`}
            >
              {activeProcess.query}
            </pre>
          ) : (
            <p className={`px-4 py-1 ${note}`}>{activeProcess ? S.noStatement : S.statementHint}</p>
          )}
        </section>

        <div className="flex shrink-0 flex-col gap-1 border-t border-sep px-4 py-2">
          <div className="flex items-baseline gap-3">
            <p role="status" className="min-h-5">
              {status}
            </p>
            {updatedAt !== null && <p className={note}>{S.updatedAt(clock(updatedAt))}</p>}
          </div>
          {list?.truncated && <p className={note}>{S.truncated(list.processes.length)}</p>}
          {matching.length > rows.length && <p className={note}>{S.capped(rows.length, matching.length)}</p>}
          <p className={note}>{S.rightsNote}</p>
        </div>
      </div>
      {/* Inside this overlay (the list's own stacking context), after the panel: painted over it. */}
      {confirming && (
        <KillConfirmDialog
          action={confirming.action}
          targets={confirming.targets}
          statements={confirming.statements}
          connectionName={workspace.name}
          envTag={env.envTag}
          mode={env.mode}
          onConfirm={() => void sendKill()}
          onCancel={() => setConfirming(null)}
        />
      )}
    </div>
  );
}
