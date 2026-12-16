import { useEffect, useId, useRef } from "react";
import { strings } from "../../lib/strings";
import { useModalFocus } from "../../lib/useModalFocus";

interface Props {
  /** The SSH server whose key is checked ("host:port" after ~/.ssh/config). */
  host: string;
  /** "SHA256:…", as `ssh-keygen -lf` prints it. */
  fingerprint: string;
  onTrust: () => void;
  onCancel: () => void;
}

/** Modal asking to trust the key of an SSH server known_hosts has no key for. */
export function HostKeyPrompt({ host, fingerprint, onTrust, onCancel }: Props) {
  const ref = useRef<HTMLDivElement>(null);
  const titleId = useId();
  const hostId = useId();
  const explainId = useId();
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
  return (
    <div className="fixed inset-0 z-confirm flex items-center justify-center bg-bg/70">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={`${hostId} ${explainId}`}
        className="w-[28rem] rounded-md border border-border bg-surface p-4 shadow-lg"
      >
        <h2 id={titleId} className="mb-1 text-lg font-semibold">{strings.ssh.unknownHostTitle}</h2>
        <p id={hostId} className="mb-2 font-semibold break-all">{host}</p>
        <p id={explainId} className="mb-3 text-muted">{strings.ssh.unknownHostExplain}</p>
        <p className="text-xs text-muted">{strings.ssh.fingerprint}</p>
        <p className="mb-3 rounded-sm border border-border bg-bg px-2 py-1 font-mono break-all select-all">
          {fingerprint}
        </p>
        <div className="flex justify-end gap-2">
          {/* Cancel first and focused: Enter never trusts a key by accident. */}
          <button
            type="button"
            autoFocus
            onClick={onCancel}
            className="rounded-sm border border-border px-3 py-1 outline-none focus-visible:focus-ring"
          >
            {strings.ssh.cancel}
          </button>
          <button
            type="button"
            onClick={onTrust}
            className="rounded-sm bg-accent-strong px-3 py-1 text-accent-contrast outline-none focus-visible:focus-ring"
          >
            {strings.ssh.trust}
          </button>
        </div>
      </div>
    </div>
  );
}
