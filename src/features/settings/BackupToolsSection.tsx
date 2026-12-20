import { useEffect, useId, useRef, useState } from "react";
import * as ipc from "../../lib/ipc";
import { toAppError } from "../../lib/errors";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tipIfCut } from "../../lib/tooltip";
import type { BackupToolsState } from "../../lib/types";
import { StatusText } from "../chrome/StatusText";

const B = strings.backupTools;
const button =
  "h-7 shrink-0 rounded-md border border-pill-border bg-btn px-3 text-text hover:bg-seg-sel aria-disabled:opacity-50 aria-disabled:hover:bg-btn outline-none focus-visible:focus-ring";
const smallButton =
  "h-6 shrink-0 rounded-md border border-pill-border bg-btn px-2 text-sm text-text hover:bg-seg-sel aria-disabled:opacity-50 aria-disabled:hover:bg-btn outline-none focus-visible:focus-ring";
const hint = "text-sm text-text-2";

/** The major of a pg_dump version (`11.22` → 11); NaN reads as "no reason to say". */
const pgDumpMajor = (version: string) => Number.parseInt(version, 10);

/**
 * Settings → Backup Tools (backup plan, Task 10): the dump tools the backend found (tool,
 * version, family, where it was found, its path), the folders the user added (removed by
 * index) and Add Folder… (the folder dialog is opened by Rust: no path ever leaves the
 * page). The first scan runs when the section is first shown; Rescan scans again.
 */
export function BackupToolsSection({ shown, focusHeading = false }: { shown: boolean; focusHeading?: boolean }) {
  const [state, setState] = useState<BackupToolsState | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [addError, setAddError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const started = useRef(false);
  const live = useRef(true);
  const addErrorId = useId();
  const heading = useRef<HTMLHeadingElement>(null);

  // Opened on this section (the backup window's "Open Settings…"): the heading takes the focus.
  useEffect(() => {
    if (focusHeading) heading.current?.focus();
  }, [focusHeading]);

  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
    };
  }, []);

  /** Runs one backend call at a time; a press while one runs does nothing. */
  const run = async (call: () => Promise<void>) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    try {
      await call();
    } finally {
      busyRef.current = false;
      if (live.current) setBusy(false);
    }
  };

  const scan = () =>
    run(async () => {
      setLoadError(null);
      try {
        const s = await ipc.backupTools();
        if (live.current) setState(s);
      } catch (e) {
        if (live.current) setLoadError(toAppError(e).message);
      }
    });

  useEffect(() => {
    if (!shown || started.current) return;
    started.current = true;
    void scan();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- once, when first shown
  }, [shown]);

  const addFolder = () =>
    run(async () => {
      setAddError(null);
      try {
        const s = await ipc.backupToolsAddFolder();
        // null: the dialog was cancelled, nothing changes.
        if (s && live.current) setState(s);
      } catch (e) {
        if (live.current) setAddError(toAppError(e).message);
      }
    });

  const removeFolder = (index: number) =>
    run(async () => {
      setAddError(null);
      try {
        const s = await ipc.backupToolsRemoveFolder(index);
        if (live.current) setState(s);
      } catch (e) {
        if (live.current) setAddError(toAppError(e).message);
      }
    });

  const tools = state?.tools ?? [];
  const folders = state?.folders ?? [];
  const loading = busy && state === null && loadError === null;

  return (
    <>
      <section aria-labelledby={`${addErrorId}-tools`} className="flex flex-col gap-3">
        <div className="flex items-center justify-between gap-3">
          <h3 id={`${addErrorId}-tools`} ref={heading} tabIndex={-1} className="font-semibold outline-none focus-visible:focus-ring">
            {B.toolsTitle}
          </h3>
          <button type="button" className={button} {...softDisabled(busy, () => void scan())}>
            {B.rescan}
          </button>
        </div>
        <p className={hint}>{B.intro}</p>
        <StatusText text={loading ? B.loading : null} className={hint} />
        {loadError !== null && (
          <p role="alert" className="text-danger-text">
            {B.loadFailed(loadError)}
          </p>
        )}
        {state !== null && tools.length > 0 && (
          <ul aria-label={B.toolsLabel} className="flex flex-col divide-y divide-sep rounded-md border border-sep">
            {tools.map((t) => (
              <li key={t.id} className="flex min-w-0 flex-col gap-0.5 px-3 py-2">
                <div className="flex min-w-0 flex-wrap items-baseline gap-x-2">
                  <span className="font-medium">{B.kind[t.kind]}</span>
                  <span>{t.version}</span>
                  <span className={hint}>{B.flavor[t.flavor]}</span>
                  <span className={`${hint} ml-auto`}>{B.source[t.source]}</span>
                </div>
                <p className={`${hint} truncate`} {...tipIfCut(t.path)}>
                  {t.path}
                </p>
                {t.kind === "pgDump" && pgDumpMajor(t.version) < (state?.pgDumpMinMajor ?? 0) && (
                  <p className="text-sm text-warning">{B.tooOld(state?.pgDumpMinMajor ?? 0)}</p>
                )}
              </li>
            ))}
          </ul>
        )}
        {state !== null && tools.length === 0 && (
          <div className="flex flex-col gap-2 rounded-md border border-sep px-3 py-2">
            <p className="font-medium">{B.emptyTitle}</p>
            <p className={hint}>{B.emptyHint}</p>
            <ul aria-label={B.installLabel} className="flex flex-col gap-1">
              {B.install.map((line) => (
                <li key={line.system} className="text-sm">
                  <span className="font-medium">{line.system}</span>
                  <span className="text-text-2">: {line.how}</span>
                </li>
              ))}
            </ul>
          </div>
        )}
      </section>
      <section aria-labelledby={`${addErrorId}-folders`} className="flex flex-col gap-3">
        <h3 id={`${addErrorId}-folders`} className="font-semibold">
          {B.foldersTitle}
        </h3>
        <p className={hint}>{B.foldersHint}</p>
        {folders.length > 0 ? (
          <ul aria-label={B.foldersLabel} className="flex flex-col divide-y divide-sep rounded-md border border-sep">
            {folders.map((f, i) => (
              <li key={`${i}:${f}`} className="flex min-w-0 items-center gap-2 px-3 py-1.5">
                <span className="min-w-0 flex-1 truncate" {...tipIfCut(f)}>
                  {f}
                </span>
                <button
                  type="button"
                  aria-label={B.removeFolder(f)}
                  className={smallButton}
                  {...softDisabled(busy, () => void removeFolder(i))}
                >
                  {B.remove}
                </button>
              </li>
            ))}
          </ul>
        ) : (
          state !== null && <p className={hint}>{B.noFolders}</p>
        )}
        <div className="flex flex-col items-start gap-1">
          <button
            type="button"
            className={button}
            aria-describedby={addError !== null ? addErrorId : undefined}
            {...softDisabled(busy, () => void addFolder())}
          >
            {B.addFolder}
          </button>
          {addError !== null && (
            <p id={addErrorId} role="alert" className="text-sm text-danger-text">
              {addError}
            </p>
          )}
        </div>
      </section>
    </>
  );
}
