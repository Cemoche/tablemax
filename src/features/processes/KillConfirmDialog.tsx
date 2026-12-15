import { type KeyboardEvent, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { safeModeBannerText } from "../../lib/safeMode";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import type { EnvTag, KillAction, KillStatement, ProcessInfo, SafeMode } from "../../lib/types";
import { useModalFocus } from "../../lib/useModalFocus";
import { tagClass } from "../chrome/swatch";

const S = strings.processes.kill;

const focusRing = "outline-none focus-visible:focus-ring";
const buttonBase = `h-7 shrink-0 rounded-md px-3 ${focusRing}`;
const cancelButton = `${buttonBase} border border-pill-border bg-btn text-text hover:bg-seg-sel`;
const killButton = `${buttonBase} bg-danger-strong text-danger-contrast aria-disabled:opacity-60`;

/** A held key never presses a button here: the Enter that opened the dialog may still repeat. */
const ignoreRepeat = (e: KeyboardEvent) => {
  if (e.repeat && (e.key === "Enter" || e.key === " ")) e.preventDefault();
};

interface Props {
  action: KillAction;
  /** The processes asked about, as the list showed them when the confirmation opened. */
  targets: ProcessInfo[];
  /** The backend's statement for each target (`processesKillSql`), found by its id. */
  statements: KillStatement[];
  connectionName: string;
  /** The connection's live tag and the safe mode the backend enforces (`useLiveEnv`). */
  envTag: EnvTag;
  mode: SafeMode;
  /** Called once, whatever the number of presses. */
  onConfirm: () => void;
  onCancel: () => void;
}

/**
 * Asks before stopping other sessions' statements ("Kill query?") or closing their
 * connections ("Kill connection?"): the consequence, the connection and its environment
 * tag (with the safe mode when one protects it), then the exact statements the backend will
 * run, one per target, each with who the target was when the confirmation opened and a
 * warning on a server process (`background`, as the backend flagged it).
 *
 * Cancel has the focus, and nothing but a press on the destructive button confirms: Escape
 * cancels, a key held down presses nothing, and the destructive button acts once.
 *
 * Modal over the Process List: that dialog renders it inside its own overlay, after its
 * panel, so it is painted over the list whatever else the app stacks (no layer of its own to
 * keep above the list's), and it is the last modal, the one Escape and Tab belong to.
 */
export function KillConfirmDialog({
  action,
  targets,
  statements,
  connectionName,
  envTag,
  mode,
  onConfirm,
  onCancel,
}: Props) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref);
  const titleId = useId();
  const consequenceId = useId();
  const n = targets.length;

  // The ref refuses a second press of the same tick, the state shows why the button is off.
  const sentRef = useRef(false);
  const [sent, setSent] = useState(false);
  const confirm = () => {
    if (sentRef.current) return;
    sentRef.current = true;
    setSent(true);
    onConfirm();
  };

  const onCancelRef = useRef(onCancel);
  useLayoutEffect(() => {
    onCancelRef.current = onCancel;
  });
  useEffect(() => {
    // On the document so Escape cancels wherever the focus is; only for the topmost dialog,
    // and once per press (its repeats never reach the dialog behind).
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      const modals = [...document.querySelectorAll('[aria-modal="true"]')].filter((el) => !el.closest("[hidden]"));
      if (modals[modals.length - 1] !== ref.current) return;
      e.preventDefault();
      if (!e.repeat) onCancelRef.current();
    };
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, []);

  return (
    <div className="fixed inset-0 z-confirm flex items-center justify-center bg-bg/70">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={consequenceId}
        className="flex max-h-[80vh] w-[36rem] max-w-[90vw] flex-col gap-3 rounded-xl border border-pill-border bg-content p-4 text-text shadow-lg"
      >
        <h2 id={titleId} className="font-semibold">
          {S.title[action](n)}
        </h2>
        <p id={consequenceId}>{S.consequence[action](n)}</p>
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-text-2">
          <span className="min-w-0 break-words">{S.on(connectionName)}</span>
          <span
            className={`shrink-0 rounded-sm border border-current px-1.5 text-xs font-bold tracking-wide ${tagClass(envTag)}`}
          >
            {strings.statusPill.tags[envTag] ?? strings.statusPill.tags.local}
          </span>
          {mode !== "off" && <span>{strings.safety.bannerMode(safeModeBannerText(mode))}</span>}
        </div>
        <p className="text-text-2">{S.statements(n)}</p>
        <ol
          tabIndex={0}
          aria-label={S.statements(n)}
          className="flex min-h-0 flex-col gap-1 overflow-auto outline-none focus-visible:focus-ring-inset"
        >
          {targets.map((t) => {
            const statement = statements.find((s) => s.id === t.id);
            return (
              <li key={t.id} className="rounded-md border border-sep bg-win px-2 py-1">
                <span className="text-sm break-words text-text-2">{S.target(t.id, t.user, t.host, t.database)}</span>
                {statement?.background && <p className="text-sm text-warning">{S.backgroundTarget}</p>}
                <pre className="mt-0.5 font-mono text-sm break-words whitespace-pre-wrap">{statement?.sql}</pre>
              </li>
            );
          })}
        </ol>
        <div className="flex justify-end gap-2">
          <button type="button" autoFocus className={cancelButton} onKeyDown={ignoreRepeat} onClick={onCancel}>
            {S.cancel}
          </button>
          <button
            type="button"
            className={killButton}
            onKeyDown={ignoreRepeat}
            {...softDisabled(sent, confirm)}
            {...tip(sent ? S.alreadySent : null)}
          >
            {S.confirm[action](n)}
          </button>
        </div>
      </div>
    </div>
  );
}
