import { Eye } from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState } from "react";
import { parseConnectionUrl } from "../../lib/connectionUrl";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import { useModalFocus } from "../../lib/useModalFocus";
import type { ConnectionConfig } from "../../lib/types";
import { SecretInput } from "./SecretInput";

interface Props {
  /** MongoDB URIs are taken (experimental flag on, #70). */
  mongodb?: boolean;
  /**
   * SQL Server URLs are taken (experimental flag on). Off, they are not a valid URL, as
   * before the driver existed: nothing names it until the connection form offers it.
   */
  sqlserver?: boolean;
  /**
   * `redis://` and `rediss://` URLs are taken (experimental flag on, #297). Off, they are
   * not a valid URL, as before the driver existed: nothing names Redis without its flag,
   * and a `unix:` URL keeps that answer too (its own message comes with Redis).
   */
  redis?: boolean;
  onResult: (config: Partial<ConnectionConfig>, password: string | null, sslExplicit: boolean) => void;
  onCancel: () => void;
}

/** Modal to paste a connection URL; shows what the parser warns about before opening the form. */
export function UrlImportDialog({ onResult, onCancel, mongodb = false, sqlserver = false, redis = false }: Props) {
  const [text, setText] = useState("");
  const ref = useRef<HTMLFormElement>(null);
  useModalFocus(ref);
  // Masked by default: a pasted URL may carry user:password@. Local state: it dies with the dialog.
  const [revealed, setRevealed] = useState(false);
  const fieldId = useId();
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

  const parsed = useMemo(() => {
    if (!text.trim()) return null;
    if (!mongodb && /^\s*mongodb(\+srv)?:/i.test(text)) return { error: strings.url.mongoOff };
    if (!sqlserver && /^\s*(sqlserver|mssql):/i.test(text)) return { error: strings.url.invalid };
    if (!redis && /^\s*(?:rediss?(?:\+unix)?|unix):/i.test(text)) return { error: strings.url.invalid };
    try {
      return { ok: parseConnectionUrl(text) };
    } catch (e) {
      return { error: e instanceof Error ? e.message : strings.url.invalid };
    }
  }, [text, mongodb, sqlserver, redis]);
  const ok = parsed && "ok" in parsed ? parsed.ok : null;

  return (
    <div className="fixed inset-0 z-10 flex items-center justify-center bg-bg/70">
      <form
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-label={strings.url.dialogTitle}
        onSubmit={(e) => {
          e.preventDefault();
          if (ok) onResult(ok.config, ok.password, ok.sslExplicit);
        }}
        className="w-[32rem] rounded-md border border-border bg-surface p-4 shadow-lg"
      >
        <h2 className="mb-2 text-lg font-semibold">{strings.url.dialogTitle}</h2>
        <div className="flex flex-col gap-1">
          <label htmlFor={fieldId} className="text-muted">
            {strings.url.label}
          </label>
          <div className="flex gap-2">
            {/* A SecretInput: the URL (its password included) stays out of the markup. */}
            <SecretInput
              id={fieldId}
              autoFocus
              revealed={revealed}
              placeholder={strings.url.placeholder}
              value={text}
              onValueChange={setText}
              className="min-w-0 flex-1 rounded-sm border border-border bg-bg px-2 py-1 font-mono outline-none focus-visible:focus-ring"
            />
            {/* A toggle keeps its name; aria-pressed tells the state (like the toolbar's). */}
            <button
              type="button"
              aria-pressed={revealed}
              aria-label={strings.url.show}
              {...tip(strings.url.show)}
              onClick={() => setRevealed((r) => !r)}
              className="rounded-sm border border-border p-1 text-icon outline-none hover:bg-seg-sel aria-pressed:bg-seg-sel focus-visible:focus-ring"
            >
              <Eye size={16} aria-hidden />
            </button>
          </div>
        </div>
        {parsed && "error" in parsed && (
          <p role="alert" className="mt-2 text-danger-text">
            {parsed.error}
          </p>
        )}
        {ok?.password && <p className="mt-2 text-muted">{strings.url.passwordNote}</p>}
        {ok && ok.warnings.length > 0 && (
          <div className="mt-2">
            <p className="text-muted">{strings.url.warningsTitle}</p>
            <ul role="list" className="list-disc pl-5">
              {ok.warnings.map((w) => (
                <li key={w}>{w}</li>
              ))}
            </ul>
          </div>
        )}
        <div className="mt-3 flex justify-end gap-2">
          <button type="button" onClick={onCancel} className="rounded-sm border border-border px-3 py-1 outline-none focus-visible:focus-ring">
            {strings.url.cancel}
          </button>
          <button
            type="submit"
            disabled={!ok}
            className="rounded-sm bg-accent-strong px-3 py-1 text-accent-contrast outline-none focus-visible:focus-ring disabled:opacity-50"
          >
            {strings.url.open}
          </button>
        </div>
      </form>
    </div>
  );
}
