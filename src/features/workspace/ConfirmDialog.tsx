import { useEffect, useId, useRef } from "react";
import { isTopModal, useModalFocus } from "../../lib/useModalFocus";

interface Props {
  title: string;
  message: string;
  confirmLabel: string;
  cancelLabel: string;
  onConfirm: () => void;
  onCancel: () => void;
  /**
   * The button focused on open (Enter presses it). Default "cancel"; "confirm" for a dialog
   * that is itself the guard of a deliberate key press (Discard's shortcut, #90).
   */
  initialFocus?: "cancel" | "confirm";
  /** Where the focus goes on close when the element that had it is gone (a closed palette's field). */
  fallbackFocus?: () => Element | null | undefined;
  /**
   * Drawn at the level of the other modal dialogs (z-50: Settings, the run confirmation, Quick
   * Look) instead of the confirmation level, for a question that can arrive while one of them
   * is open (the window's close question: it comes from outside the page).
   */
  aboveDialogs?: boolean;
}

/**
 * A modal asking to confirm a destructive action; Escape cancels (not its repeats), Cancel has
 * the focus by default, Tab stays inside and the focus goes back to the opener on close.
 */
export function ConfirmDialog({
  title,
  message,
  confirmLabel,
  cancelLabel,
  onConfirm,
  onCancel,
  initialFocus = "cancel",
  fallbackFocus,
  aboveDialogs = false,
}: Props) {
  const ref = useRef<HTMLDivElement>(null);
  const titleId = useId();
  const messageId = useId();
  useModalFocus(ref, fallbackFocus);
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // Only the topmost question answers: Escape never cancels two stacked ones at once.
      if (e.key === "Escape" && isTopModal(ref.current)) {
        e.preventDefault();
        // A held key acts once: its repeats never cancel a question they just opened.
        if (!e.repeat) onCancel();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onCancel]);
  return (
    <div className={`fixed inset-0 ${aboveDialogs ? "z-50" : "z-30"} flex items-center justify-center bg-bg/70`}>
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={messageId}
        // A held Enter (it started before the dialog opened, or on a button) never presses one.
        onKeyDown={(e) => {
          if (e.key === "Enter" && e.repeat) e.preventDefault();
        }}
        className="w-80 rounded-md border border-border bg-surface p-4 shadow-lg"
      >
        <h2 id={titleId} className="mb-1 text-lg font-semibold">{title}</h2>
        <p id={messageId} className="mb-3 break-words text-muted">
          {message}
        </p>
        <div className="flex justify-end gap-2">
          <button
            type="button"
            autoFocus={initialFocus === "cancel"}
            onClick={onCancel}
            className="rounded-sm border border-border px-3 py-1 outline-none focus-visible:focus-ring"
          >
            {cancelLabel}
          </button>
          <button
            type="button"
            autoFocus={initialFocus === "confirm"}
            onClick={onConfirm}
            className="rounded-sm bg-danger-strong px-3 py-1 text-danger-contrast outline-none focus-visible:focus-ring"
          >
            {confirmLabel}
          </button>
        </div>
      </div>
    </div>
  );
}
