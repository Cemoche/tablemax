import { useEffect, useId, useRef, useState } from "react";
import { StatusText } from "../chrome/StatusText";
import { strings } from "../../lib/strings";
import type { UpdateInfo } from "../../lib/types";
import { onUpdateAvailable } from "../../lib/updateEvents";
import { isTopModal, useModalFocus } from "../../lib/useModalFocus";
import { ConfirmDialog } from "../workspace/ConfirmDialog";
import {
  type DownloadState,
  type PendingWork,
  type UpdateDialogState,
  hasPendingWork,
  pendingWork,
  useUpdates,
} from "../../stores/updates";

const U = strings.updates;
const focusRing = "outline-none focus-visible:focus-ring";
const button = `h-7 shrink-0 rounded-md border border-pill-border bg-btn px-3 text-text hover:bg-seg-sel ${focusRing}`;
const primary = `h-7 shrink-0 rounded-md bg-accent-strong px-3 text-accent-contrast ${focusRing}`;

/** The warning's sentence: what a restart loses or interrupts. */
function warning(w: PendingWork): string {
  const parts: string[] = [];
  if (w.tabs > 0) parts.push(U.warnTabs(w.tabs));
  if (w.unsure) parts.push(U.warnUnsure);
  if (w.queries > 0) parts.push(U.warnQueries(w.queries));
  if (w.sessions > 0) parts.push(U.warnSessions(w.sessions));
  if (w.transfers > 0) parts.push(U.warnTransfers(w.transfers));
  return U.warnMessage(parts);
}

/** Download progress in percent; null while the size is unknown. */
const percentOf = (d: DownloadState) =>
  d.kind === "downloading" && d.total !== null && d.total > 0
    ? Math.min(100, Math.floor((d.downloaded * 100) / d.total))
    : null;

/** What the live region says about a download: its milestones only (start, every 25 %, end). */
function downloadStatus(d: DownloadState): string | null {
  switch (d.kind) {
    case "downloading": {
      const pct = percentOf(d);
      return pct === null ? U.downloadingUnknown : U.downloadMilestone(Math.floor(pct / 25) * 25);
    }
    case "ready":
      return U.ready;
    case "installing":
      return U.installing;
    default:
      return null;
  }
}

/**
 * The update dialog: an update found (the automatic check's `update-available` event, or a
 * manual check), or the answer of a manual check (checking, up to date, failed). The release
 * notes come from the manifest: they are shown as plain text, never as markup. The install
 * asks first when this window has work a restart would lose (`pendingWork`), and the session
 * is written before `update_install`. Mounted once by App; renders nothing without a dialog.
 */
export function UpdateDialog() {
  const dialog = useUpdates((s) => s.dialog);
  useEffect(() => {
    let live = true;
    let stop: (() => void) | undefined;
    void onUpdateAvailable((info) => useUpdates.getState().announce(info)).then((unlisten) => {
      if (live) stop = unlisten;
      else unlisten();
    });
    return () => {
      live = false;
      stop?.();
    };
  }, []);
  return dialog ? <Dialog dialog={dialog} /> : null;
}

function Dialog({ dialog }: { dialog: UpdateDialogState }) {
  const ref = useRef<HTMLDivElement>(null);
  const titleId = useId();
  useModalFocus(ref);
  const [warn, setWarn] = useState<string | null>(null);
  const store = useUpdates.getState;

  const dismiss = () => {
    if (dialog.kind === "available") {
      if (dialog.download.kind !== "installing") store().remindLater();
    } else store().close();
  };
  const dismissRef = useRef(dismiss);
  dismissRef.current = dismiss;
  useEffect(() => {
    // Capture: the dialog under it (Settings, after Check Now) never takes the same Escape.
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || !isTopModal(ref.current)) return;
      e.preventDefault();
      e.stopPropagation();
      if (!e.repeat) dismissRef.current();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, []);

  const restart = () => {
    const work = pendingWork();
    if (hasPendingWork(work)) setWarn(warning(work));
    else void store().install();
  };

  const title = dialog.kind === "available" ? U.availableTitle : U.dialogTitle;
  const status =
    dialog.kind === "checking"
      ? U.checking
      : dialog.kind === "upToDate"
        ? U.upToDate(dialog.version)
        : dialog.kind === "available"
          ? downloadStatus(dialog.download)
          : null;

  return (
    <div className="fixed inset-0 z-modal flex items-center justify-center bg-bg/70">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        className="flex max-h-[85vh] w-[32rem] max-w-[90vw] flex-col gap-3 rounded-xl border border-pill-border bg-content p-5 text-text shadow-lg"
      >
        <h2 id={titleId} className="shrink-0 font-semibold">
          {title}
        </h2>
        {dialog.kind === "available" && <Available info={dialog.info} />}
        <StatusText text={status} />
        {dialog.kind === "checkFailed" && (
          <p role="alert" className="break-words text-danger-text">
            {U.checkFailed(dialog.message)}
          </p>
        )}
        {dialog.kind === "available" && dialog.download.kind === "failed" && (
          <p role="alert" className="break-words text-danger-text">
            {dialog.download.message}
          </p>
        )}
        {dialog.kind === "available" && dialog.download.kind === "downloading" && (
          <Progress percent={percentOf(dialog.download)} />
        )}
        <div className="flex shrink-0 flex-wrap justify-end gap-2">
          {dialog.kind === "checking" && (
            <button type="button" autoFocus className={button} onClick={() => store().close()}>
              {U.cancel}
            </button>
          )}
          {dialog.kind === "upToDate" && (
            <button type="button" autoFocus className={primary} onClick={() => store().close()}>
              {U.ok}
            </button>
          )}
          {dialog.kind === "checkFailed" && (
            <>
              <button type="button" className={button} onClick={() => store().close()}>
                {U.close}
              </button>
              <button
                type="button"
                autoFocus
                className={primary}
                onClick={() => void store().checkNow({ dialog: true })}
              >
                {U.tryAgain}
              </button>
            </>
          )}
          {dialog.kind === "available" && <AvailableButtons info={dialog.info} download={dialog.download} onRestart={restart} />}
        </div>
      </div>
      {warn !== null && (
        <ConfirmDialog
          title={U.warnTitle}
          message={warn}
          confirmLabel={U.warnConfirm}
          cancelLabel={U.warnCancel}
          onConfirm={() => {
            setWarn(null);
            void store().install();
          }}
          onCancel={() => setWarn(null)}
        />
      )}
    </div>
  );
}

/** The versions, the notes (plain text, scrolled inside), and what this install can do. */
function Available({ info }: { info: UpdateInfo }) {
  const [copied, setCopied] = useState<string | null>(null);
  const copy = async (url: string) => {
    try {
      await navigator.clipboard.writeText(url);
      setCopied(U.linkCopied);
    } catch {
      setCopied(U.linkCopyFailed);
    }
  };
  return (
    <>
      <p className="shrink-0">{U.available(info.version, info.currentVersion)}</p>
      {/* A text node: tags or markdown in the manifest's notes are shown as they are written. */}
      <div
        role="region"
        aria-label={U.notes}
        tabIndex={0}
        className="min-h-16 flex-1 overflow-y-auto whitespace-pre-wrap break-words rounded-md border border-sep bg-search p-3 text-sm select-text outline-none focus-visible:focus-ring-inset"
      >
        {info.notes.trim() === "" ? U.noNotes : info.notes}
      </div>
      {info.install.kind === "downloadPage" && (
        <div className="flex shrink-0 flex-col gap-1">
          <p className="text-sm text-text-2">{U.downloadPageHint}</p>
          <p className="text-sm text-text-2">{U.downloadPage}:</p>
          {/* Text to select or copy, not a link: nothing is opened from the page. */}
          <p className="break-all font-mono text-sm select-text">{info.install.url}</p>
          <div className="flex items-center gap-2">
            <button type="button" className={button} onClick={() => void copy((info.install as { url: string }).url)}>
              {U.copyLink}
            </button>
            <StatusText text={copied} className="text-sm text-text-2" />
          </div>
        </div>
      )}
      {info.install.kind === "unsupported" && (
        <div className="flex shrink-0 flex-col gap-1 text-sm">
          <p>{U.unsupported}</p>
          <p className="break-words text-text-2">{info.install.reason}</p>
        </div>
      )}
    </>
  );
}

function AvailableButtons({
  info,
  download,
  onRestart,
}: {
  info: UpdateInfo;
  download: DownloadState;
  onRestart: () => void;
}) {
  const store = useUpdates.getState;
  if (download.kind === "installing") return null;
  if (download.kind === "downloading") {
    return (
      <button type="button" autoFocus className={button} onClick={() => store().cancelDownload()}>
        {U.cancel}
      </button>
    );
  }
  const inPlace = info.install.kind === "inPlace";
  return (
    <>
      <button type="button" className={`${button} mr-auto`} onClick={() => void store().skip()}>
        {U.skip}
      </button>
      <button type="button" autoFocus={!inPlace} className={button} onClick={() => store().remindLater()}>
        {U.remindLater}
      </button>
      {inPlace && download.kind === "idle" && (
        <button type="button" autoFocus className={primary} onClick={() => void store().startDownload()}>
          {U.install}
        </button>
      )}
      {download.kind === "ready" && (
        <button type="button" autoFocus className={primary} onClick={onRestart}>
          {U.restart}
        </button>
      )}
      {download.kind === "failed" && (
        <button
          type="button"
          autoFocus
          className={primary}
          onClick={() => (download.step === "install" ? onRestart() : void store().startDownload())}
        >
          {U.tryAgain}
        </button>
      )}
    </>
  );
}

function Progress({ percent }: { percent: number | null }) {
  return (
    <div
      role="progressbar"
      aria-label={U.progressLabel}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={percent ?? undefined}
      className="h-1.5 w-full shrink-0 overflow-hidden rounded-full bg-seg-sel"
    >
      <div
        style={percent === null ? undefined : { width: `${percent}%` }}
        className={`h-full rounded-full bg-accent-strong ${percent === null ? "w-1/3 animate-pulse motion-reduce:animate-none" : ""}`}
      />
    </div>
  );
}
