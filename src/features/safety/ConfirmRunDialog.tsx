import { TriangleAlert } from "lucide-react";
import { useEffect, useId, useRef } from "react";
import { hasHidden } from "../../lib/hiddenChars";
import { safeModeBannerText } from "../../lib/safeMode";
import { strings } from "../../lib/strings";
import { isTopModal, useModalFocus } from "../../lib/useModalFocus";
import type { EnvTag, SafeMode } from "../../lib/types";
import { tagDotClass } from "../chrome/swatch";
import { InertSql } from "./InertSql";

interface Props {
  connectionName: string;
  envTag: EnvTag;
  /** The mode the backend enforces (stricter of saved and opened, Ruling R16). */
  safeMode?: SafeMode;
  /** Every statement of the refused batch, in order. */
  statements: string[];
  /** Indices (into `statements`) the backend wants confirmed. */
  flagged: number[];
  /**
   * What the backend says about the statements besides their text (a structure commit's
   * notes), in words: shown under them, as part of what Run approves.
   */
  notes?: { label: string; items: string[] };
  /** Indices (into `statements`) of dangerous commands (the console's `admin` class): marked as such. */
  dangerous?: number[];
  /** The label of each statement instead of "Statement n" (the console: its editor line). */
  labels?: string[];
  /** Said under the introduction (the console: a long batch lists only the lines to confirm). */
  note?: string;
  onRun: () => void;
  onCancel: () => void;
}

const btn = "rounded-sm border border-border px-3 py-1 hover:bg-surface-2 outline-none focus-visible:focus-ring";

/**
 * Modal shown when a protected connection refused an unconfirmed batch (nothing ran yet).
 * Cancel has the focus, and a held key's repeats are ignored.
 */
export function ConfirmRunDialog({
  connectionName,
  envTag,
  safeMode,
  statements,
  flagged,
  notes,
  dangerous = [],
  labels,
  note,
  onRun,
  onCancel,
}: Props) {
  const dialogRef = useRef<HTMLDivElement>(null);
  useModalFocus(dialogRef);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const onCancelRef = useRef(onCancel);
  onCancelRef.current = onCancel;

  useEffect(() => {
    cancelRef.current?.focus();
    // On the document so Escape cancels even when focus fell to the body (a click on the
    // overlay); stopped there so window listeners never see it.
    const onKey = (e: KeyboardEvent) => {
      // Only the topmost question answers (the window's close question may open above this
      // one, #495), and a held key acts once: its repeats never cancel a question.
      if (e.key === "Escape" && isTopModal(dialogRef.current)) {
        e.stopPropagation();
        if (!e.repeat) onCancelRef.current();
      }
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  const titleId = useId();
  const introId = useId();
  const modeId = useId();
  const tag = envTag.toUpperCase();
  return (
    <div className="fixed inset-0 z-modal flex items-center justify-center bg-bg/70">
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={safeMode ? `${introId} ${modeId}` : introId}
        // A key held down answers nothing: the Enter (or Space) that asked for the run and is
        // still down when the question opens neither cancels nor runs it by its repeats.
        onKeyDown={(e) => {
          if (e.repeat && (e.key === "Enter" || e.key === " ")) e.preventDefault();
        }}
        className="flex max-h-[80vh] w-[40rem] max-w-[90vw] flex-col gap-3 rounded-md border border-border bg-surface p-4 shadow-lg"
      >
        <h2 id={titleId} className="flex items-center gap-2 font-semibold">
          <span aria-hidden className={`size-2 rounded-full ${tagDotClass(envTag)}`} />
          {strings.safety.dialogTitle}
        </h2>
        <p id={introId} className="text-muted">{strings.safety.dialogIntro(connectionName, tag)}</p>
        {safeMode && <p id={modeId} className="text-muted">{strings.safety.bannerMode(safeModeBannerText(safeMode))}</p>}
        {note && <p className="text-muted">{note}</p>}
        {statements.some(hasHidden) && (
          <p data-hidden-chars-note className="text-warning">
            {strings.safety.hiddenCharsShown}
          </p>
        )}
        <ol className="flex min-h-0 flex-col gap-1 overflow-auto">
          {statements.map((s, i) => {
            const isFlagged = flagged.includes(i);
            const isDangerous = dangerous.includes(i);
            return (
              <li
                key={i}
                data-flagged={isFlagged ? "true" : undefined}
                data-dangerous={isDangerous ? "true" : undefined}
                className={`rounded-sm border-l-4 px-2 py-1 ${
                  isDangerous
                    ? "border-danger bg-warning/15"
                    : isFlagged
                      ? "border-warning bg-warning/15"
                      : "border-border bg-bg"
                }`}
              >
                <span className="text-muted">{labels?.[i] ?? strings.safety.statementLabel(i + 1)}</span>
                {isFlagged && <span className="ml-2 text-warning">{strings.safety.needsConfirmation}</span>}
                {isDangerous && <span className="ml-2 font-semibold text-warning">{strings.console.confirm.dangerous}</span>}
                {/* Display only: Run resends nothing of what is drawn here. */}
                <pre className="mt-0.5 whitespace-pre-wrap break-words font-mono text-sm">
                  <InertSql sql={s} />
                </pre>
              </li>
            );
          })}
        </ol>
        {notes && notes.items.length > 0 && (
          <ul aria-label={notes.label} className="flex max-h-[25vh] shrink-0 flex-col gap-1 overflow-auto">
            {notes.items.map((text, i) => (
              <li key={i} className="flex items-start gap-1 text-warning">
                <TriangleAlert aria-hidden size={14} className="mt-0.5 shrink-0" />
                <span className="break-words">{text}</span>
              </li>
            ))}
          </ul>
        )}
        <div className="flex justify-end gap-2">
          <button ref={cancelRef} type="button" className={btn} onClick={onCancel}>
            {strings.safety.confirmCancel}
          </button>
          <button type="button" className={`${btn} text-danger-text`} onClick={onRun}>
            {strings.safety.confirmRun}
          </button>
        </div>
      </div>
    </div>
  );
}
