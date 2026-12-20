import { useRef, useState, type FormEvent } from "react";
import { serverText, strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import { useModalFocus } from "../../lib/useModalFocus";
import type { SecretPromptKind } from "./useConnectFlow";
import { SecretInput } from "./SecretInput";

interface Props {
  kind: SecretPromptKind;
  connectionName: string;
  error?: string | null;
  /** The OK button's label: Connect by default; Save when Save asks (#597). */
  okLabel?: string;
  onSubmit: (secret: string) => void;
  onCancel: () => void;
  /** Offers "No password" (#608): the account has none, the connection stops asking. */
  onNoPassword?: () => void;
}

/** Modal asking for the DB password, the SSH password or the SSH key passphrase. */
export function SecretPrompt({ kind, connectionName, error, okLabel, onSubmit, onCancel, onNoPassword }: Props) {
  const text = strings.secretPrompt[kind];
  const [secret, setSecret] = useState("");
  const ref = useRef<HTMLFormElement>(null);
  useModalFocus(ref, undefined, onCancel);
  const submit = (e: FormEvent) => {
    e.preventDefault();
    onSubmit(secret);
  };
  return (
    <div className="fixed inset-0 z-confirm flex items-center justify-center bg-bg/70">
      <form
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-label={text.title}
        onSubmit={submit}
        className="w-80 rounded-md border border-border bg-surface p-4 shadow-lg"
      >
        <h2 className="mb-1 text-lg font-semibold">{text.title}</h2>
        <p className="mb-3 text-muted">{text.body(connectionName)}</p>
        <SecretInput
          autoFocus
          aria-label={text.label}
          value={secret}
          onValueChange={setSecret}
          className="w-full rounded-sm border border-border bg-bg px-2 py-1 outline-none focus-visible:focus-ring"
        />
        {/* A server's refusal is its own text, of any length: cut (#597). */}
        {error && <p className="mt-2 text-danger-text">{serverText(error)}</p>}
        <div className="mt-3 flex justify-end gap-2">
          <button type="button" onClick={onCancel} className="rounded-sm border border-border px-3 py-1 outline-none focus-visible:focus-ring">
            {strings.secretPrompt.cancel}
          </button>
          {onNoPassword && (
            <button
              type="button"
              onClick={onNoPassword}
              {...tip(strings.secretPrompt.noPasswordTip)}
              className="rounded-sm border border-border px-3 py-1 outline-none focus-visible:focus-ring"
            >
              {strings.secretPrompt.noPassword}
            </button>
          )}
          <button type="submit" className="rounded-sm bg-accent-strong px-3 py-1 text-accent-contrast outline-none focus-visible:focus-ring">
            {okLabel ?? strings.secretPrompt.ok}
          </button>
        </div>
      </form>
    </div>
  );
}
