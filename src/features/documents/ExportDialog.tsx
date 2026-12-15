import { useEffect, useId, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import * as ipc from "../../lib/ipc";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip, tipIfCut } from "../../lib/tooltip";
import type { DocExportFormat, DocExportScope, DocumentQuery, ObjectRef } from "../../lib/types";
import { useModalFocus } from "../../lib/useModalFocus";
import { transferListener, useTransfers } from "../../stores/transfers";
import { TransferProgress } from "../transfer/TransferProgress";
import { cutText, visibleName } from "./fieldNames";

const S = strings.documents.export;
const nf = new Intl.NumberFormat("en-US");

const btnBase =
  "rounded-md border border-pill-border px-2.5 py-1 outline-none hover:bg-seg-sel focus-visible:focus-ring aria-disabled:text-icon-dim aria-disabled:hover:bg-btn";
const button = `${btnBase} bg-btn text-text`;
const primary =
  "rounded-md px-2.5 py-1 bg-accent-strong text-accent-contrast outline-none focus-visible:focus-ring aria-disabled:opacity-40";
const check = "accent-accent-control outline-none focus-visible:focus-ring";

type FormatKind = DocExportFormat["kind"];
const FORMATS: { kind: FormatKind; label: string }[] = [
  { kind: "jsonRelaxed", label: S.jsonRelaxed },
  { kind: "jsonCanonical", label: S.jsonCanonical },
  { kind: "csv", label: S.csv },
];

interface Props {
  workspaceId: string;
  object: ObjectRef;
  /** The query of the page shown (as last run): what is exported. */
  query: DocumentQuery;
  /**
   * The page shown: its offset and how many documents it holds (fewer than the page size
   * when the page was cut at its byte cap): "This page" exports exactly those.
   */
  offset: number;
  pageRows: number;
  /** The table view's columns: the CSV columns, all checked to start with. */
  columns: string[];
  onClose: () => void;
}

/**
 * Export of a collection tab's query to a file (`documentsExport`): every document the query
 * selects or the page shown, as relaxed or canonical Extended JSON, or CSV of the chosen
 * top-level fields (the table view's columns, all checked). The file is chosen in the native
 * save dialog the backend opens; once the job runs, its progress and Cancel show here (the
 * transfer center keeps it after the dialog closes: Run in Background). Field names are
 * server data: text, hidden characters written as escapes.
 */
export function ExportDialog({ workspaceId, object, query, offset, pageRows, columns, onClose }: Props) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref);
  const titleId = useId();
  const [scope, setScope] = useState<"all" | "page">("all");
  const [format, setFormat] = useState<FormatKind>("jsonRelaxed");
  const [fields, setFields] = useState<Set<string>>(() => new Set(columns));
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [jobId, setJobId] = useState<string | null>(null);
  const transfer = useTransfers((s) => (jobId ? s.transfers.find((t) => t.jobId === jobId) : undefined));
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
  useEffect(() => {
    // Escape closes (a running export goes on in the background), except while the save
    // dialog is being opened.
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      if (!e.repeat && !busy.current) onCloseRef.current();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  const csv = format === "csv";
  const chosen = columns.filter((c) => fields.has(c));
  const noFields = csv && chosen.length === 0;

  const start = () => {
    if (busy.current || noFields) return;
    busy.current = true;
    setStarting(true);
    setError(null);
    const exportScope: DocExportScope = scope === "all" ? { kind: "all" } : { kind: "page", offset, limit: pageRows };
    const exportFormat: DocExportFormat = csv ? { kind: "csv", fields: chosen } : { kind: format as "jsonRelaxed" | "jsonCanonical" };
    const listener = transferListener();
    ipc
      .documentsExport(workspaceId, { object, query, scope: exportScope, format: exportFormat }, listener.onEvent)
      .then(
        (started) => {
          busy.current = false;
          if (started) {
            useTransfers
              .getState()
              .started({ workspaceId, kind: "export", title: S.transferTitle(cutText(visibleName(object.name), 120)) }, started);
            listener.bind(started.jobId);
          }
          if (!live.current) return;
          setStarting(false);
          // The save dialog cancelled: the choices stay.
          if (started) setJobId(started.jobId);
        },
        (e: unknown) => {
          busy.current = false;
          if (!live.current) return;
          setStarting(false);
          setError(toAppError(e).message);
        },
      );
  };

  const toggle = (name: string) =>
    setFields((cur) => {
      const next = new Set(cur);
      if (next.has(name)) next.delete(name);
      else next.add(name);
      return next;
    });

  return (
    <div className="fixed inset-0 z-modal flex items-center justify-center bg-bg/70">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-busy={starting}
        className="flex max-h-[80vh] w-[34rem] max-w-[90vw] flex-col gap-3 rounded-md border border-border bg-surface p-4 text-sm text-text shadow-lg"
      >
        <h2 id={titleId} className="text-lg font-semibold">
          {S.title}
        </h2>
        {transfer ? (
          <TransferProgress transfer={transfer} onBackground={onClose} onClose={onClose} />
        ) : (
          <>
            <fieldset className="flex flex-col gap-1">
              <legend className="mb-1 font-medium">{S.scope}</legend>
              <label className="flex items-center gap-2">
                <input type="radio" name="scope" className={check} checked={scope === "all"} onChange={() => setScope("all")} />
                {S.scopeAll}
              </label>
              <label className="flex items-center gap-2">
                <input type="radio" name="scope" className={check} checked={scope === "page"} onChange={() => setScope("page")} />
                {S.scopePage(nf.format(pageRows))}
              </label>
            </fieldset>
            <fieldset className="flex flex-col gap-1">
              <legend className="mb-1 font-medium">{S.format}</legend>
              {FORMATS.map((f) => (
                <label key={f.kind} className="flex items-center gap-2">
                  <input type="radio" name="format" className={check} checked={format === f.kind} onChange={() => setFormat(f.kind)} />
                  {f.label}
                </label>
              ))}
            </fieldset>
            {csv && (
              <fieldset className="flex min-h-0 flex-col gap-1">
                <legend className="mb-1 font-medium">{S.fields}</legend>
                <p className="text-text-2">{S.fieldsHint}</p>
                <p className="text-text-2">{S.csvRule}</p>
                {columns.length === 0 ? (
                  <p className="text-text-2">{S.noColumns}</p>
                ) : (
                  <>
                    <div className="flex gap-2">
                      <button type="button" className={button} onClick={() => setFields(new Set(columns))}>
                        {S.selectAll}
                      </button>
                      <button type="button" className={button} onClick={() => setFields(new Set())}>
                        {S.selectNone}
                      </button>
                    </div>
                    <ul className="max-h-48 overflow-auto rounded-sm border border-border px-2 py-1">
                      {columns.map((c) => {
                        const shown = cutText(visibleName(c), 200);
                        return (
                          <li key={c}>
                            <label className="flex min-w-0 items-center gap-2">
                              <input type="checkbox" className={check} checked={fields.has(c)} onChange={() => toggle(c)} />
                              <span className="truncate font-mono" {...tipIfCut(shown)}>
                                {shown}
                              </span>
                            </label>
                          </li>
                        );
                      })}
                    </ul>
                  </>
                )}
                {noFields && columns.length > 0 && <p className="text-text-2">{S.noFields}</p>}
              </fieldset>
            )}
            <p role="status" className="text-text-2">
              {starting ? S.starting : ""}
            </p>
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
                {...tip(noFields ? S.noFields : S.exportHint)}
                {...softDisabled(starting || noFields, start)}
              >
                {S.export}
              </button>
            </div>
          </>
        )}
      </div>
    </div>
  );
}
