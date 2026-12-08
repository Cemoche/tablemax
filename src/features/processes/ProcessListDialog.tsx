import { useEffect, useId, useMemo, useRef, useState } from "react";
import { strings } from "../../lib/strings";
import { tipIfCut } from "../../lib/tooltip";
import type { ProcessInfo } from "../../lib/types";
import { useModalFocus } from "../../lib/useModalFocus";
import type { Workspace } from "../../stores/workspaces";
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
const check = `h-3.5 w-3.5 accent-accent-control ${focusRing}`;
const note = "text-sm text-text-2";

/** The first numeric sort of a duration shows the longest first; any other column starts ascending. */
const DESC_FIRST: ReadonlySet<keyof ProcessInfo> = new Set(["seconds", "transactionSeconds"]);

const clock = (at: number) =>
  new Date(at).toLocaleTimeString("en-US", { hourCycle: "h23", hour: "2-digit", minute: "2-digit", second: "2-digit" });

interface Props {
  /** The workspace (a connection, whatever its panes show) whose server is listed. */
  workspace: Pick<Workspace, "id" | "name" | "dialect">;
  onClose: () => void;
}

/**
 * The Process List: the server's sessions read on a connection of the dialog's own, with a
 * text filter, a database filter, "Hide idle" / "Hide background", sorting by column,
 * Refresh and an automatic refresh (off by default). Read-only here: stopping a process
 * comes with its confirmation dialog.
 *
 * Modal: Tab stays inside, Escape and Close close it, the focus goes back to the opener.
 */
export function ProcessListDialog({ workspace, onClose }: Props) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref);
  const titleId = useId();
  const nameId = useId();
  const autoId = useId();

  const { list, loading, error, refresh, autoRefresh, setAutoRefresh, updatedAt } = useProcessList(workspace.id);

  const [choices] = useState(() => processListChoices(workspace.id));
  const [text, setText] = useState("");
  const [database, setDatabase] = useState<string | null>(null);
  const [hideIdle, setHideIdle] = useState(choices.hideIdle);
  const [hideBackground, setHideBackground] = useState(choices.hideBackground);
  const [sort, setSort] = useState<ProcessSort>(choices.sort);
  const [selection, setSelection] = useState<ProcessSelection>(NO_SELECTION);
  /** A read the user asked for (announced); the automatic ones stay silent. */
  const [asked, setAsked] = useState(false);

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
        </div>

        {error && (
          <p role="alert" className="shrink-0 border-b border-sep px-4 py-2 text-danger-text">
            {S.loadFailed(error.message)}
          </p>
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
    </div>
  );
}
