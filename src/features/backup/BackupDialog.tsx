import { useEffect, useId, useMemo, useRef, useState } from "react";
import { isConfirmationRequired, toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { BackupContent, BackupFormat, BackupPreview, DumpTool, ObjectRef } from "../../lib/types";
import { useModalFocus } from "../../lib/useModalFocus";
import { catalogKey, useCatalog } from "../../stores/catalog";
import { useChrome } from "../../stores/chrome";
import { transferListener, useTransfers } from "../../stores/transfers";
import type { Workspace } from "../../stores/workspaces";
import { StatusText } from "../chrome/StatusText";
import { TransferProgress } from "../transfer/TransferProgress";
import { ConfirmDialog } from "../workspace/ConfirmDialog";
import { useLiveEnv } from "../workspace/useLiveEnv";
import { type BackupFormState, defaultForm, formRules, toRequest, withPrefs } from "./backupForm";
import { loadBackupPrefs, saveBackupPrefs } from "./backupPrefs";

const S = strings.backup;

/** The preview is asked again this long after the last change (one call for a burst of clicks). */
export const PREVIEW_DELAY_MS = 200;

const button =
  "rounded-md border border-pill-border bg-btn px-2.5 py-1 text-text outline-none hover:bg-seg-sel focus-visible:focus-ring aria-disabled:text-icon-dim aria-disabled:hover:bg-btn";
const smallButton =
  "rounded-md border border-pill-border bg-btn px-2 py-0.5 text-xs text-text outline-none hover:bg-seg-sel focus-visible:focus-ring";
const primary =
  "rounded-md px-2.5 py-1 bg-accent-strong text-accent-contrast outline-none focus-visible:focus-ring aria-disabled:opacity-40";
const check = "accent-accent-control outline-none focus-visible:focus-ring";
const field =
  "h-7 min-w-0 rounded-md border border-pill-border bg-search px-2 text-text outline-none focus-visible:focus-ring-inset";
const hint = "text-xs text-text-2";

const CONTENTS: BackupContent[] = ["full", "schemaOnly", "dataOnly"];

const toolText = (t: DumpTool) => `${S.toolName[t.kind]} ${t.version}`;

/** The workspace's current database: PostgreSQL's open one, MySQL's current schema, none for SQLite. */
function currentDatabase(w: Workspace): string | null {
  if (w.dialect === "sqlite") return null;
  if (w.dialect === "postgres") return w.database;
  return w.currentSchema ?? w.database;
}

const sameRef = (a: ObjectRef, b: ObjectRef) => a.schema === b.schema && a.name === b.name;

interface Props {
  workspace: Workspace;
  onClose: () => void;
}

/**
 * The backup window (backup plan, Task 11; spec §4): database, tool (picked by the backend for
 * the server's version, or chosen among the usable ones), content, tables, format, gzip, the
 * engine's options and the exact command, rebuilt by the backend 200 ms after the last change.
 * Back Up… asks the backend, which confirms on a protected connection first
 * (`confirmationRequired`: the question here, then the call again, confirmed), opens the save
 * dialog itself (cancelled: the window stays) and starts the job, whose progress then shows
 * here; Run in Background (or Escape) leaves it to the transfer center. The choices are
 * remembered per connection, never the tables. Names, paths and the tool's text are data.
 */
export function BackupDialog({ workspace, onClose }: Props) {
  const ref = useRef<HTMLDivElement>(null);
  const busy = useRef(false);
  useModalFocus(ref, undefined, () => {
    if (!busy.current) onClose();
  });
  const titleId = useId();
  const commandId = useId();
  const dialect = workspace.dialect;
  const sqlite = dialect === "sqlite";
  const pgEngine = dialect === "postgres";
  const workspaceDatabase = currentDatabase(workspace);
  const env = useLiveEnv(workspace);

  const [form, setForm] = useState<BackupFormState>(() =>
    withPrefs(defaultForm(dialect, workspaceDatabase), loadBackupPrefs(workspace.connectionId), dialect),
  );
  const set = (patch: Partial<BackupFormState>) => setForm((f) => ({ ...f, ...patch }));
  const [databases, setDatabases] = useState<string[] | null>(sqlite ? [] : null);
  const [preview, setPreview] = useState<BackupPreview | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [previewing, setPreviewing] = useState(true);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [jobId, setJobId] = useState<string | null>(null);
  const transfer = useTransfers((s) => (jobId ? s.transfers.find((t) => t.jobId === jobId) : undefined));
  const flavor = preview?.flavor ?? null;

  const live = useRef(true);
  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
    };
  }, []);

  // The first focus: the first control of the window.
  useEffect(() => {
    ref.current?.querySelector<HTMLElement>("select, input, button")?.focus();
  }, []);

  // The databases (PostgreSQL) or schemas (MySQL / MariaDB) to choose from.
  useEffect(() => {
    if (sqlite) return;
    let on = true;
    ipc.databasesList(workspace.id).then(
      (list) => on && setDatabases(Array.isArray(list) ? list : []),
      () => on && setDatabases([]),
    );
    return () => {
      on = false;
    };
  }, [workspace.id, sqlite]);
  const databaseOptions = useMemo(() => {
    const all = [...(form.database !== null ? [form.database] : []), ...(databases ?? [])];
    return [...new Set(all)].sort((a, b) => a.localeCompare(b));
  }, [databases, form.database]);

  // What is hidden or off, and the form as it will be sent: a selection that is off is "All".
  const ctx = { dialect, workspaceDatabase, flavor };
  const first = formRules(form, ctx);
  const eff: BackupFormState =
    first.selectedTables.off && form.tablesMode === "selected" ? { ...form, tablesMode: "all" } : form;
  const rules = formRules(eff, ctx);

  // The preview: asked again PREVIEW_DELAY_MS after the last change, the newest answer only.
  const key = JSON.stringify(toRequest(eff, new Date(0), flavor));
  const seq = useRef(0);
  useEffect(() => {
    const mine = ++seq.current;
    setPreviewing(true);
    const id = setTimeout(() => {
      ipc.backupPreview(workspace.id, toRequest(eff, new Date(), flavor)).then(
        (p) => {
          if (!live.current || seq.current !== mine) return;
          setPreview(p);
          setPreviewError(null);
          setPreviewing(false);
        },
        (e: unknown) => {
          if (!live.current || seq.current !== mine) return;
          const err = toAppError(e);
          // A remembered tool that is gone (uninstalled, folder removed): back to Automatic.
          if (eff.toolId !== null && err.kind === "invalid") {
            set({ toolId: null });
            return;
          }
          setPreview(null);
          setPreviewError(err.message);
          setPreviewing(false);
        },
      );
    }, PREVIEW_DELAY_MS);
    return () => clearTimeout(id);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `key` is the request
  }, [key, workspace.id]);

  // The tables of the chosen schema, for a selection (PostgreSQL: the workspace's schema).
  const tableSchema = pgEngine ? workspace.currentSchema : form.database;
  const wantTables = rules.tables && eff.tablesMode === "selected";
  const catalog = useCatalog((s) => s.catalogs[workspace.id]?.[tableSchema ?? ""]?.catalog);
  const catalogError = useCatalog((s) => s.errors[catalogKey(workspace.id, tableSchema)]);
  useEffect(() => {
    if (wantTables) void useCatalog.getState().ensureCatalog(workspace.id, tableSchema);
  }, [wantTables, workspace.id, tableSchema]);
  const tableRefs: ObjectRef[] = (catalog?.tables ?? [])
    .filter((t) => t.kind === "table" || t.kind === "view")
    .map((t) => ({ schema: catalog?.schema ?? tableSchema, name: t.name }));
  const chosen = (r: ObjectRef) => form.tables.some((t) => sameRef(t, r));
  const toggleTable = (r: ObjectRef, on: boolean) =>
    set({ tables: on ? [...form.tables.filter((t) => !sameRef(t, r)), r] : form.tables.filter((t) => !sameRef(t, r)) });

  const missing = preview?.missing ?? null;
  const reason = previewing
    ? S.previewing
    : previewError !== null
      ? S.previewFailed(previewError)
      : missing
        ? S.missing(S.toolName[missing.kind], missing.minVersion, missing.serverVersion)
        : wantTables && eff.tables.length === 0
          ? S.noTableChosen
          : null;

  const start = (confirmed = false) => {
    if (busy.current || reason !== null) return;
    busy.current = true;
    setStarting(true);
    setError(null);
    const { content, format, gzip, toolId, pg, mysql } = form;
    saveBackupPrefs(workspace.connectionId, { content, format, gzip, toolId, pg, mysql });
    const request = toRequest(eff, new Date(), flavor);
    const name = request.database ?? workspace.name;
    const listener = transferListener();
    ipc.backupStart(workspace.id, request, listener.onEvent, confirmed).then(
      (started) => {
        busy.current = false;
        if (started) {
          useTransfers
            .getState()
            .started({ workspaceId: workspace.id, kind: "backup", title: S.transferTitle(name) }, started);
          listener.bind(started.jobId);
        }
        if (!live.current) return;
        setStarting(false);
        // The save dialog cancelled: the window and its choices stay.
        if (started) setJobId(started.jobId);
      },
      (e: unknown) => {
        busy.current = false;
        if (!live.current) return;
        setStarting(false);
        const err = toAppError(e);
        if (isConfirmationRequired(err) && !confirmed) setConfirming(true);
        else setError(err.message);
      },
    );
  };

  // The Back Up button unmounts when the job starts: the focus goes to the progress.
  const progressRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (jobId !== null) progressRef.current?.querySelector("button")?.focus();
  }, [jobId, transfer !== undefined]);

  const tools = preview?.tool ? [preview.tool, ...preview.alternatives.filter((t) => t.id !== preview.tool?.id)] : [];

  return (
    <div className="fixed inset-0 z-modal flex items-center justify-center bg-bg/70">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-busy={starting}
        className="flex max-h-[85vh] w-[38rem] max-w-[90vw] flex-col gap-3 overflow-auto rounded-md border border-border bg-surface p-4 text-sm text-text shadow-lg"
      >
        <h2 id={titleId} className="text-lg font-semibold">
          {S.title}
        </h2>
        {transfer ? (
          <div ref={progressRef}>
            <TransferProgress transfer={transfer} onBackground={onClose} onClose={onClose} />
          </div>
        ) : (
          <>
            <div className="grid grid-cols-[8rem_minmax(0,1fr)] items-start gap-x-3 gap-y-3">
              {sqlite ? (
                <>
                  <span className="pt-1 text-text-2">{S.file}</span>
                  <p className="truncate pt-1" {...tipIfCut(workspace.name)}>
                    {workspace.name}
                  </p>
                </>
              ) : (
                <>
                  <label htmlFor={`${titleId}-db`} className="pt-1 text-text-2">
                    {S.database}
                  </label>
                  <div className="flex min-w-0 flex-col gap-1">
                    <select
                      id={`${titleId}-db`}
                      className={`${field} w-full`}
                      value={form.database ?? ""}
                      onChange={(e) => set({ database: e.target.value })}
                    >
                      {databaseOptions.map((d) => (
                        <option key={d} value={d}>
                          {d}
                        </option>
                      ))}
                    </select>
                    <StatusText text={databases === null ? S.loadingDatabases : null} className={hint} />
                  </div>
                </>
              )}

              {!sqlite && (
                <>
                  <label htmlFor={`${titleId}-tool`} className="pt-1 text-text-2">
                    {S.tool}
                  </label>
                  <div className="flex min-w-0 flex-col gap-1">
                    {tools.length > 0 && (
                      <select
                        id={`${titleId}-tool`}
                        className={`${field} w-full`}
                        value={form.toolId ?? ""}
                        onChange={(e) => set({ toolId: e.target.value === "" ? null : e.target.value })}
                      >
                        <option value="">{S.toolAuto}</option>
                        {tools.map((t) => (
                          <option key={t.id} value={t.id}>
                            {toolText(t)}
                          </option>
                        ))}
                      </select>
                    )}
                    {preview?.tool && (
                      <>
                        <p className="truncate font-mono text-xs" {...tipIfCut(preview.tool.path)}>
                          {S.toolLine(S.toolName[preview.tool.kind], preview.tool.version, preview.tool.path)}
                        </p>
                        <p className={hint}>
                          {form.toolId !== null ? S.toolChosen : S.toolReason(preview.serverVersion)}
                        </p>
                      </>
                    )}
                    {missing && (
                      <div className="flex flex-col items-start gap-1">
                        <p role="alert" className="text-danger-text">
                          {S.missing(S.toolName[missing.kind], missing.minVersion, missing.serverVersion)}
                        </p>
                        <ul aria-label={S.installLabel} className="flex flex-col gap-0.5 text-xs">
                          {S.install.map((l) => (
                            <li key={l.system}>
                              <span className="font-medium">{l.system}</span>
                              <span className="text-text-2">: {l.how}</span>
                            </li>
                          ))}
                        </ul>
                        <button
                          type="button"
                          className={smallButton}
                          onClick={() => {
                            onClose();
                            useChrome.getState().requestSettings("backupTools");
                          }}
                        >
                          {S.openSettings}
                        </button>
                      </div>
                    )}
                    {preview && preview.warnings.length > 0 && (
                      <ul aria-label={S.warnings} className="list-disc pl-4 text-xs text-warning">
                        {preview.warnings.map((w, i) => (
                          <li key={i} className="break-words">
                            {w}
                          </li>
                        ))}
                      </ul>
                    )}
                  </div>
                </>
              )}

              {rules.content && (
                <>
                  <span id={`${titleId}-content`} className="pt-1 text-text-2">
                    {S.content}
                  </span>
                  <div role="radiogroup" aria-labelledby={`${titleId}-content`} className="flex flex-wrap gap-x-4 gap-y-1 pt-1">
                    {CONTENTS.map((c) => (
                      <label key={c} className="flex items-center gap-1.5">
                        <input
                          type="radio"
                          name={`${titleId}-content`}
                          className={check}
                          checked={form.content === c}
                          onChange={() => set({ content: c })}
                        />
                        {S.contents[c]}
                      </label>
                    ))}
                  </div>
                </>
              )}

              {rules.tables && (
                <>
                  <span id={`${titleId}-tables`} className="pt-1 text-text-2">
                    {S.tables}
                  </span>
                  <div className="flex min-w-0 flex-col gap-1 pt-1">
                    <div role="radiogroup" aria-labelledby={`${titleId}-tables`} className="flex flex-wrap gap-x-4 gap-y-1">
                      <label className="flex items-center gap-1.5">
                        <input
                          type="radio"
                          name={`${titleId}-tables`}
                          className={check}
                          checked={eff.tablesMode === "all"}
                          onChange={() => set({ tablesMode: "all" })}
                        />
                        {S.tablesAll}
                      </label>
                      <label className="flex items-center gap-1.5">
                        <input
                          type="radio"
                          name={`${titleId}-tables`}
                          className={check}
                          checked={eff.tablesMode === "selected"}
                          disabled={rules.selectedTables.off}
                          aria-describedby={rules.selectedTables.off ? `${titleId}-sel-why` : undefined}
                          onChange={() => set({ tablesMode: "selected" })}
                        />
                        {S.tablesSelected}
                      </label>
                    </div>
                    {rules.selectedTables.reason && (
                      <p id={`${titleId}-sel-why`} className={hint}>
                        {rules.selectedTables.reason}
                      </p>
                    )}
                    {wantTables && (
                      <>
                        <div className="flex gap-2">
                          <button type="button" className={smallButton} onClick={() => set({ tables: tableRefs })}>
                            {S.selectAll}
                          </button>
                          <button type="button" className={smallButton} onClick={() => set({ tables: [] })}>
                            {S.selectNone}
                          </button>
                        </div>
                        <StatusText text={!catalog && !catalogError ? S.loadingTables : null} className={hint} />
                        {catalogError && <p className="text-xs text-danger-text">{catalogError}</p>}
                        {catalog && tableRefs.length === 0 && <p className={hint}>{S.noTables}</p>}
                        {tableRefs.length > 0 && (
                          <ul
                            aria-label={S.tablesList}
                            className="flex max-h-40 flex-col overflow-auto rounded-md border border-sep p-1"
                          >
                            {tableRefs.map((r) => (
                              <li key={r.name}>
                                <label className="flex min-w-0 items-center gap-1.5 px-1">
                                  <input
                                    type="checkbox"
                                    className={check}
                                    checked={chosen(r)}
                                    onChange={(e) => toggleTable(r, e.target.checked)}
                                  />
                                  <span className="truncate" {...tipIfCut(r.name)}>
                                    {r.name}
                                  </span>
                                </label>
                              </li>
                            ))}
                          </ul>
                        )}
                        {pgEngine && <p className={hint}>{S.pgSelectionNote}</p>}
                      </>
                    )}
                  </div>
                </>
              )}

              <span id={`${titleId}-format`} className="pt-1 text-text-2">
                {S.format}
              </span>
              <div className="flex min-w-0 flex-col gap-1 pt-1">
                {rules.formats.length > 1 ? (
                  <div role="radiogroup" aria-labelledby={`${titleId}-format`} className="flex flex-wrap gap-x-4 gap-y-1">
                    {rules.formats.map((f: BackupFormat) => (
                      <label key={f} className="flex items-center gap-1.5">
                        <input
                          type="radio"
                          name={`${titleId}-format`}
                          className={check}
                          checked={form.format === f}
                          onChange={() => set({ format: f })}
                        />
                        {S.formats[f]}
                      </label>
                    ))}
                  </div>
                ) : (
                  <p>{sqlite ? S.formats.sqliteFile : S.formatSql}</p>
                )}
                {rules.gzip && (
                  <label className="flex items-center gap-1.5">
                    <input
                      type="checkbox"
                      className={check}
                      checked={form.gzip}
                      onChange={(e) => set({ gzip: e.target.checked })}
                    />
                    {S.gzip}
                  </label>
                )}
              </div>

              {!sqlite && (
                <>
                  <span className="pt-1 text-text-2">{S.options}</span>
                  <fieldset className="flex min-w-0 flex-col gap-1 pt-1" aria-label={S.options}>
                    {pgEngine ? (
                      <>
                        {(["noOwner", "noPrivileges", "create"] as const).map((k) => (
                          <label key={k} className="flex items-center gap-1.5">
                            <input
                              type="checkbox"
                              className={check}
                              checked={form.pg[k]}
                              onChange={(e) => set({ pg: { ...form.pg, [k]: e.target.checked } })}
                            />
                            {S.pg[k]}
                          </label>
                        ))}
                        {rules.pgClean && (
                          <label className="flex items-center gap-1.5">
                            <input
                              type="checkbox"
                              className={check}
                              checked={form.pg.clean}
                              onChange={(e) => set({ pg: { ...form.pg, clean: e.target.checked } })}
                            />
                            {S.pg.clean}
                          </label>
                        )}
                      </>
                    ) : (
                      <>
                        {(["routines", "events", "singleTransaction"] as const).map((k) => (
                          <label key={k} className="flex items-center gap-1.5">
                            <input
                              type="checkbox"
                              className={check}
                              checked={form.mysql[k]}
                              onChange={(e) => set({ mysql: { ...form.mysql, [k]: e.target.checked } })}
                            />
                            {S.mysql[k]}
                            {k === "singleTransaction" && <span className={hint}>{S.mysql.singleTransactionNote}</span>}
                          </label>
                        ))}
                        <label className="flex items-center gap-1.5">
                          <input
                            type="checkbox"
                            className={check}
                            checked={eff.tablesMode !== "selected" && form.mysql.createDatabase}
                            disabled={rules.createDatabase.off}
                            aria-describedby={rules.createDatabase.off ? `${titleId}-cdb-why` : undefined}
                            onChange={(e) => set({ mysql: { ...form.mysql, createDatabase: e.target.checked } })}
                          />
                          {S.mysql.createDatabase}
                          {rules.createDatabase.reason && (
                            <span id={`${titleId}-cdb-why`} className={hint}>
                              {rules.createDatabase.reason}
                            </span>
                          )}
                        </label>
                        {rules.gtid && (
                          <label className="flex items-center gap-1.5">
                            <input
                              type="checkbox"
                              className={check}
                              checked={form.mysql.gtid}
                              onChange={(e) => set({ mysql: { ...form.mysql, gtid: e.target.checked } })}
                            />
                            {S.mysql.gtid}
                          </label>
                        )}
                      </>
                    )}
                  </fieldset>
                </>
              )}

              {!sqlite && (
                <>
                  <label htmlFor={commandId} className="pt-1 text-text-2">
                    {S.command}
                  </label>
                  <div className="flex min-w-0 flex-col gap-1">
                    <textarea
                      id={commandId}
                      readOnly
                      rows={3}
                      value={preview?.command ?? ""}
                      aria-describedby={`${commandId}-note`}
                      className="w-full resize-none rounded-md border border-pill-border bg-search p-2 font-mono text-xs text-text outline-none focus-visible:focus-ring-inset"
                    />
                    <p id={`${commandId}-note`} className={hint}>
                      {S.commandNote}
                    </p>
                  </div>
                </>
              )}
            </div>

            <StatusText text={previewing ? S.previewing : starting ? S.starting : ""} className={hint} />
            {previewError !== null && (
              <p role="alert" className="break-words text-danger-text">
                {S.previewFailed(previewError)}
              </p>
            )}
            {error !== null && (
              <div role="alert" className="text-danger-text">
                <p className="font-semibold">{S.failed}</p>
                <p className="break-words whitespace-pre-wrap">{error}</p>
              </div>
            )}
            <div className="flex justify-end gap-2">
              <button type="button" className={button} {...softDisabled(starting, onClose)}>
                {S.cancel}
              </button>
              <button
                type="button"
                className={primary}
                {...tip(reason ?? S.backUpHint)}
                {...softDisabled(starting || reason !== null, () => start())}
              >
                {S.backUp}
              </button>
            </div>
          </>
        )}
      </div>
      {confirming && (
        <ConfirmDialog
          title={S.confirmTitle}
          message={S.confirmMessage({
            connection: workspace.name,
            tag: strings.statusPill.tags[env.envTag],
            database: eff.database ?? workspace.name,
            tool: preview?.tool ? toolText(preview.tool) : S.sqliteCopy,
            command: preview?.command ?? "",
          })}
          confirmLabel={S.confirm}
          cancelLabel={S.cancel}
          onCancel={() => setConfirming(false)}
          onConfirm={() => {
            setConfirming(false);
            start(true);
          }}
        />
      )}
    </div>
  );
}
