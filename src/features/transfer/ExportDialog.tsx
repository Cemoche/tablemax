import { useEffect, useId, useRef, useState } from "react";
import { isConfirmationRequired, toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { ExportFormat, ExportSource } from "../../lib/types";
import { useModalFocus } from "../../lib/useModalFocus";
import { type ExportDialogRequest, transferListener, useTransfers } from "../../stores/transfers";
import { useWorkspaces } from "../../stores/workspaces";
import { ConfirmRunDialog } from "../safety/ConfirmRunDialog";
import { type LiveEnvSource, useLiveEnv } from "../workspace/useLiveEnv";
import { StatusText } from "../chrome/StatusText";
import { cutText, visibleName } from "../documents/fieldNames";
import { type ColumnChoice, ColumnPicker } from "./ColumnPicker";
import { ExportOptions } from "./ExportOptions";
import {
  type CsvPrefs,
  type ExportFormatKind,
  MAX_ROWS_PER_STATEMENT,
  type SqlPrefs,
  loadExportPrefs,
  saveExportPrefs,
} from "./exportPrefs";
import { TransferProgress } from "./TransferProgress";

const S = strings.transfer.export;

/** The live environment of a workspace closed meanwhile: nothing to look up. */
const NO_WORKSPACE: LiveEnvSource = { connectionId: "", envTag: "local", safeMode: null };

const button =
  "rounded-md border border-pill-border bg-btn px-2.5 py-1 text-text outline-none hover:bg-seg-sel focus-visible:focus-ring aria-disabled:text-icon-dim aria-disabled:hover:bg-btn";
const primary =
  "rounded-md px-2.5 py-1 bg-accent-strong text-accent-contrast outline-none focus-visible:focus-ring aria-disabled:opacity-40";
const check = "accent-accent-control outline-none focus-visible:focus-ring";

const FORMATS: { kind: ExportFormatKind; label: string }[] = [
  { kind: "csv", label: S.formats.csv },
  { kind: "json", label: S.formats.json },
  { kind: "sql", label: S.formats.sql },
];

/** What the window says it exports. `name` is already made visible and cut. */
function scopeText(source: ExportSource, name: string, rowCount: number | undefined): string {
  const rows = strings.transfer.rows;
  switch (source.kind) {
    case "table":
      return source.filters.length > 0 ? S.scopeTableFiltered(name) : S.scopeTable(name);
    case "page":
      return S.scopePage(rowCount === undefined ? null : rows(rowCount));
    case "rows":
      return S.scopeRows(rows(rowCount ?? source.keys.length));
    case "sqlResult":
      return S.scopeResult(name);
  }
}

/** The exported table or view; none for a query result. */
const objectOf = (source: ExportSource) =>
  source.kind === "page" ? source.request.object : source.kind === "sqlResult" ? null : source.object;

/**
 * The request's source with the chosen columns: names for a table, positions in the result for
 * a query result (the window's labels tell apart a name the result gives twice).
 */
function withColumns(source: ExportSource, offered: string[], chosen: string[]): ExportSource {
  if (source.kind === "sqlResult") return { ...source, columns: chosen.map((c) => offered.indexOf(c)) };
  return { ...source, columns: chosen };
}

/** Rows per INSERT as typed: a whole number in range, else null. */
function rowsPerStatement(text: string): number | null {
  if (!/^\d{1,4}$/.test(text.trim())) return null;
  const n = Number(text.trim());
  return n >= 1 && n <= MAX_ROWS_PER_STATEMENT ? n : null;
}

interface Props {
  request: ExportDialogRequest;
  onClose: () => void;
}

/**
 * The export window (import / export plan, Task 8): format (CSV, JSON, SQL) and its options,
 * the columns and their order, what is exported. Export… asks the backend, which checks the
 * request, opens the native save dialog itself and starts the job (`exportStart`); a cancelled
 * save dialog keeps the window and its choices. Once the job runs, its progress shows here;
 * Run in Background (or Escape) closes the window and leaves the job to the transfer center.
 * The last format and options are remembered (`exportPrefs`). Names are server data: text.
 */
export function ExportDialog({ request, onClose }: Props) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref);
  const titleId = useId();
  const [prefs] = useState(loadExportPrefs);
  const [format, setFormat] = useState<ExportFormatKind>(prefs.format);
  const [csv, setCsv] = useState<CsvPrefs>(prefs.csv);
  const [sql, setSql] = useState<SqlPrefs>(prefs.sql);
  const [rowsText, setRowsText] = useState(String(prefs.sql.rowsPerStatement));
  const [targetTable, setTargetTable] = useState("");
  const [columns, setColumns] = useState<ColumnChoice[]>(() => {
    const checked = new Set(request.checked);
    return request.columns.map((name) => ({ name, checked: checked.has(name) }));
  });
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [jobId, setJobId] = useState<string | null>(null);
  /** A query result's statement safe mode asks about before it is run again. */
  const [confirming, setConfirming] = useState<string | null>(null);
  const workspace = useWorkspaces((s) => s.workspaces.find((w) => w.id === request.workspaceId));
  const env = useLiveEnv(workspace ?? NO_WORKSPACE);
  const transfer = useTransfers((s) => (jobId ? s.transfers.find((t) => t.jobId === jobId) : undefined));

  // The Export button unmounts when the job starts: focus goes to the progress section.
  const progressRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (jobId !== null) progressRef.current?.querySelector("button")?.focus();
  }, [jobId, transfer !== undefined]);

  const live = useRef(true);
  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
    };
  }, []);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const busy = useRef(false);
  const confirmingRef = useRef(false);
  confirmingRef.current = confirming !== null;
  useEffect(() => {
    // Escape closes (a running export goes on in the background), except while the save
    // dialog is being opened.
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      // The confirmation on top answers its own Escape.
      if (!e.repeat && !busy.current && !confirmingRef.current) onCloseRef.current();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  const name = cutText(visibleName(request.title), 120);
  const chosen = columns.filter((c) => c.checked).map((c) => c.name);
  const rows = rowsPerStatement(rowsText);
  const tableSource = request.tableSource;
  const reason =
    chosen.length === 0
      ? S.noColumns
      : format === "sql" && rows === null
        ? S.badRowsPerStatement
        : format === "sql" && !tableSource && targetTable.trim() === ""
          ? S.needsTargetTable
          : null;

  const buildFormat = (): ExportFormat => {
    if (format === "csv") return { kind: "csv", ...csv };
    if (format === "json") return { kind: "json" };
    const object = objectOf(request.source);
    return {
      kind: "sql",
      table: tableSource ? null : { schema: object?.schema ?? null, name: targetTable.trim() },
      rowsPerStatement: rows ?? 1,
      dropTable: tableSource && sql.createTable && sql.dropTable,
      createTable: tableSource && sql.createTable,
    };
  };

  const start = (confirmed = false) => {
    if (busy.current || reason !== null) return;
    busy.current = true;
    setStarting(true);
    setError(null);
    saveExportPrefs({ format, csv, sql: { ...sql, rowsPerStatement: rows ?? prefs.sql.rowsPerStatement } });
    const workspaceId = request.workspaceId;
    const source = withColumns(request.source, request.columns, chosen);
    const listener = transferListener();
    ipc.exportStart(workspaceId, { source, format: buildFormat() }, listener.onEvent, confirmed).then(
      (started) => {
        busy.current = false;
        if (started) {
          useTransfers.getState().started({ workspaceId, kind: "export", title: S.transferTitle(name) }, started);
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
        // Safe mode asks before a query result is run again: the statement, then Export again.
        if (isConfirmationRequired(err) && source.kind === "sqlResult") setConfirming(source.sql);
        else setError(err.message);
      },
    );
  };

  return (
    <div className="fixed inset-0 z-modal flex items-center justify-center bg-bg/70">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-busy={starting}
        className="flex max-h-[85vh] w-[36rem] max-w-[90vw] flex-col gap-3 overflow-auto rounded-md border border-border bg-surface p-4 text-sm text-text shadow-lg"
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
            <section className="flex min-w-0 flex-col gap-1">
              <h3 className="font-medium">{S.scope}</h3>
              <p className="truncate text-text-2" {...tipIfCut(scopeText(request.source, name, request.rowCount))}>
                {scopeText(request.source, name, request.rowCount)}
              </p>
              {request.note && <p className="text-warning">{request.note}</p>}
            </section>
            <fieldset className="flex min-w-0 flex-col gap-1">
              <legend className="mb-1 font-medium">{S.format}</legend>
              <div className="flex gap-4">
                {FORMATS.map((f) => (
                  <label key={f.kind} className="flex items-center gap-2">
                    <input
                      type="radio"
                      name="export-format"
                      className={check}
                      checked={format === f.kind}
                      // The window's first focus: the chosen format.
                      autoFocus={format === f.kind && !jobId}
                      onChange={() => setFormat(f.kind)}
                    />
                    {f.label}
                  </label>
                ))}
              </div>
            </fieldset>
            <fieldset className="flex min-w-0 flex-col gap-1">
              <legend className="mb-1 font-medium">{S.options}</legend>
              <ExportOptions
                format={format}
                csv={csv}
                onCsv={setCsv}
                sql={sql}
                onSql={setSql}
                rowsText={rowsText}
                onRowsText={setRowsText}
                tableSource={tableSource}
                targetTable={targetTable}
                onTargetTable={setTargetTable}
              />
            </fieldset>
            <ColumnPicker value={columns} onChange={setColumns} />
            {reason !== null && <p className="text-text-2">{reason}</p>}
            <StatusText text={starting ? S.starting : ""} className="text-text-2" />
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
                {...tip(reason ?? S.exportHint)}
                {...softDisabled(starting || reason !== null, () => start())}
              >
                {S.export}
              </button>
            </div>
          </>
        )}
      </div>
      {confirming !== null && (
        <ConfirmRunDialog
          connectionName={workspace?.name ?? ""}
          envTag={env.envTag}
          safeMode={env.mode}
          statements={[confirming]}
          flagged={[0]}
          onCancel={() => setConfirming(null)}
          onRun={() => {
            setConfirming(null);
            start(true);
          }}
        />
      )}
    </div>
  );
}
