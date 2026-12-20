import { useEffect, useId, useState } from "react";
import { strings } from "../../lib/strings";
import { softDisabled } from "../../lib/softDisabled";
import { tip, tipIfCut } from "../../lib/tooltip";
import { type Transfer, useTransfers } from "../../stores/transfers";
import { formatElapsed, formatSize, percentOf, shortPath } from "./format";

const t = strings.transfer;

const button =
  "rounded-md border border-pill-border bg-btn px-2.5 py-1 text-text outline-none hover:bg-seg-sel aria-disabled:text-icon-dim aria-disabled:hover:bg-btn focus-visible:focus-ring";

interface Props {
  transfer: Transfer;
  /** In a window: closes it and lets the transfer run (Run in Background). */
  onBackground?: () => void;
  /** Close (a window) or Dismiss (compact, in the transfer center). */
  onClose: () => void;
  /** The transfer center's row: smaller, "Dismiss" instead of "Close". */
  compact?: boolean;
}

/** Re-renders every second while `on` (the elapsed time of a running transfer). */
function useNow(on: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!on) return;
    setNow(Date.now());
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [on]);
  return now;
}

/**
 * One transfer's progress: a progress bar (indeterminate while the total is unknown), rows,
 * size, time, Run in Background and Cancel; once ended, the summary, notes, Copy path (done
 * only) and Close. Names, paths and errors are data: text nodes, cut with a tooltip, never a
 * link. The path shows only for a finished transfer; a failed or cancelled one says that no
 * file was written. Focus is never moved: the end is announced through role status / alert.
 */
export function TransferProgress({ transfer, onBackground, onClose, compact = false }: Props) {
  const titleId = useId();
  const [copy, setCopy] = useState<"idle" | "copied" | "failed">("idle");
  const [logOpen, setLogOpen] = useState(false);
  const logId = useId();
  // A dump tool reports no row count: a backup shows its size, time and current step.
  const backup = transfer.kind === "backup";
  const running = transfer.status === "running";
  const now = useNow(running);
  const pct = percentOf(transfer);
  const rows = t.rows(transfer.rows);
  const elapsed = formatElapsed((transfer.endedAt ?? now) - transfer.startedAt);

  useEffect(() => {
    if (copy === "idle") return;
    const id = setTimeout(() => setCopy("idle"), 3000);
    return () => clearTimeout(id);
  }, [copy]);

  const doCopy = async () => {
    try {
      await navigator.clipboard.writeText(transfer.path);
      setCopy("copied");
    } catch {
      setCopy("failed");
    }
  };

  const noWrite =
    transfer.status === "failed" || transfer.status === "cancelled"
      ? transfer.kind !== "import"
        ? t.noFileExport
        : t.nothingImported
      : null;

  return (
    <section
      aria-labelledby={titleId}
      className={`flex min-w-0 flex-col gap-1.5 font-sans text-sm text-text ${compact ? "" : "p-1"}`}
    >
      <div className="flex min-w-0 items-baseline gap-2">
        <p id={titleId} className="min-w-0 flex-1 truncate font-medium" {...tipIfCut(transfer.title)}>
          {transfer.title}
        </p>
        <span className="shrink-0 text-text-2">{transfer.cancelling ? t.cancelling : t.status[transfer.status]}</span>
      </div>
      <p className="truncate font-mono text-xs text-text-2" {...tipIfCut(transfer.fileName)}>
        {transfer.fileName}
      </p>

      {running && (
        <div
          role="progressbar"
          aria-labelledby={titleId}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={pct ?? undefined}
          aria-valuetext={
            backup
              ? pct === null
                ? formatSize(transfer.bytes)
                : t.progressValue(pct, formatSize(transfer.bytes))
              : pct === null
                ? rows
                : t.progressValue(pct, rows)
          }
          className="h-1.5 w-full overflow-hidden rounded-full bg-seg-sel"
        >
          <div
            data-indeterminate={pct === null ? "" : undefined}
            style={pct === null ? undefined : { width: `${pct}%` }}
            className={`h-full rounded-full bg-accent-strong ${pct === null ? "w-1/3 animate-pulse motion-reduce:animate-none" : ""}`}
          />
        </div>
      )}

      <p className="text-xs text-text-2 tabular-nums">
        {backup ? "" : `${rows} · `}
        {formatSize(transfer.bytes)}
        {transfer.totalBytes !== null && transfer.totalBytes > 0 && running ? ` / ${formatSize(transfer.totalBytes)}` : ""} ·{" "}
        {elapsed}
      </p>

      {running && backup && transfer.step && (
        <p className="truncate text-xs text-text-2" {...tipIfCut(transfer.step)}>
          {transfer.step}
        </p>
      )}
      {transfer.status === "finished" && (
        <p className="line-clamp-2 font-mono text-xs break-all" {...tip(transfer.path)}>
          {shortPath(transfer.path)}
        </p>
      )}
      {transfer.status === "finished" && transfer.notes.length > 0 && (
        <ul aria-label={t.notes} className="list-disc pl-4 text-xs text-text-2">
          {transfer.notes.map((n, i) => (
            <li key={i} className="break-words">
              {n}
            </li>
          ))}
        </ul>
      )}
      {transfer.status === "failed" && transfer.error && (
        <div className="text-danger-text">
          {transfer.line !== null && <p className="font-medium">{t.line(transfer.line)}</p>}
          <p className="line-clamp-3 break-words" {...tipIfCut(transfer.error.message)}>
            {transfer.error.message}
          </p>
        </div>
      )}
      {!running && transfer.log.length > 0 && (
        <div className="flex min-w-0 flex-col items-start gap-1">
          <button
            type="button"
            className={button}
            aria-expanded={logOpen}
            aria-controls={logOpen ? logId : undefined}
            onClick={() => setLogOpen((o) => !o)}
          >
            {logOpen ? t.hideLog : t.showLog}
          </button>
          {logOpen && (
            <pre
              id={logId}
              role="region"
              aria-label={t.logLabel}
              tabIndex={0}
              className="max-h-48 w-full overflow-auto rounded-sm border border-sep bg-bg p-2 font-mono text-xs whitespace-pre-wrap break-words text-text outline-none focus-visible:focus-ring-inset"
            >
              {transfer.log.join("\n")}
            </pre>
          )}
        </div>
      )}
      {noWrite && <p className="text-xs text-text-2">{noWrite}</p>}
      {transfer.cancelError && <p className="text-xs text-danger-text">{t.cancelFailed(transfer.cancelError.message)}</p>}
      {copy !== "idle" && (
        <p role="status" className="text-xs text-text-2">
          {copy === "copied" ? t.copied : t.copyFailed}
        </p>
      )}

      <div className="flex flex-wrap justify-end gap-2">
        {running ? (
          <>
            {onBackground && (
              <button type="button" className={button} onClick={onBackground}>
                {t.runInBackground}
              </button>
            )}
            <button
              type="button"
              className={button}
              {...(transfer.cancelling ? tip(t.cancelWait) : {})}
              {...softDisabled(transfer.cancelling, () => void useTransfers.getState().cancel(transfer.jobId))}
            >
              {t.cancel}
            </button>
          </>
        ) : (
          <>
            {transfer.status === "finished" && (
              <button type="button" className={button} onClick={() => void doCopy()}>
                {t.copyPath}
              </button>
            )}
            <button type="button" className={button} onClick={onClose}>
              {compact ? t.dismiss : t.close}
            </button>
          </>
        )}
      </div>
    </section>
  );
}
