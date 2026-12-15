import { useEffect, useId, useRef } from "react";
import { strings } from "../../lib/strings";
import { useModalFocus } from "../../lib/useModalFocus";
import type { TlsProblem } from "./useConnectFlow";

interface Props {
  /** A certificate that failed verification, or a server without TLS. */
  problem: TlsProblem;
  /** The backend's fixed text of why (`CERT_*` / `TLS_UNAVAILABLE` in driver/tls.rs). */
  message: string;
  /** "Connect without verifying / encryption": the connection's mode is lowered, then it connects again. */
  onLower: () => void;
  /** "Provide the CA certificate" (certificate only): the form's CA… button takes the focus. */
  onProvideCa: () => void;
  onCancel: () => void;
}

/**
 * Modal after a connection refused for its TLS (#588), on the model of the unknown host key
 * question: what failed, and what the user can do about it. Nothing is lowered unless the
 * lowering button is pressed: Cancel is first and focused, so Enter and Escape cancel.
 */
export function TlsPrompt({ problem, message, onLower, onProvideCa, onCancel }: Props) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref);
  useEffect(() => {
    // Taken (preventDefault): the connection form behind does not close on the same press.
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      onCancel();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onCancel]);
  const titleId = useId();
  const messageId = useId();
  const explainId = useId();
  const consequenceId = useId();
  const certificate = problem === "certificate";
  const title = certificate ? strings.tls.certificateTitle : strings.tls.unavailableTitle;
  return (
    <div className="fixed inset-0 z-confirm flex items-center justify-center bg-bg/70">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={`${messageId} ${explainId} ${consequenceId}`}
        className="w-[30rem] rounded-md border border-border bg-surface p-4 shadow-lg"
      >
        <h2 id={titleId} className="mb-2 text-lg font-semibold">{title}</h2>
        <p id={messageId} className="mb-2 font-semibold">{message}</p>
        <p id={explainId} className="mb-3 text-muted">{certificate ? strings.tls.certificateExplain : strings.tls.unavailableExplain}</p>
        {!certificate && <p className="mb-3 text-muted">{strings.tls.sshHint}</p>}
        {/* What the lowering button gives up, said before it is pressed. */}
        <p id={consequenceId} role="note" className="mb-3 text-sm text-warning">
          {certificate ? strings.tls.unverifiedConsequence : strings.tls.cleartextConsequence}
        </p>
        <div className="flex flex-wrap items-center justify-end gap-2">
          <button
            type="button"
            onClick={onLower}
            className="mr-auto rounded-sm border border-border px-3 py-1 text-danger-text outline-none focus-visible:focus-ring"
          >
            {certificate ? strings.tls.connectUnverified : strings.tls.connectUnencrypted}
          </button>
          {/* Cancel first and focused: Enter never lowers the connection's security. */}
          <button
            type="button"
            autoFocus
            onClick={onCancel}
            className="rounded-sm border border-border px-3 py-1 outline-none focus-visible:focus-ring"
          >
            {strings.tls.cancel}
          </button>
          {certificate && (
            <button
              type="button"
              onClick={onProvideCa}
              className="rounded-sm bg-accent-strong px-3 py-1 text-accent-contrast outline-none focus-visible:focus-ring"
            >
              {strings.tls.provideCa}
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
