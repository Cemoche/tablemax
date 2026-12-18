import { ArrowDownUp } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import { useDismissOnModalOpen } from "../../lib/transientOverlay";
import { type Transfer, useTransfers } from "../../stores/transfers";
import { ICON, iconButton, pillGroup } from "../chrome/toolbarStyles";
import { TransferProgress } from "./TransferProgress";
import { useSyncRef } from "../../lib/useSyncRef";

const t = strings.transfer;

/** The text announced when a transfer ends. */
function announcement(x: Transfer): string {
  if (x.status === "finished") return t.announce.finished(x.fileName);
  if (x.status === "cancelled") return t.announce.cancelled(x.fileName);
  return t.announce.failed(x.fileName);
}

/**
 * Two live regions, mounted as soon as a transfer exists, so a later change is read: a
 * finished or cancelled transfer through role status, a failed one through role alert. They
 * never take the focus. A transfer is announced once, when it ends (dismissing another one
 * does not read an old end again); several ending together read the newest.
 */
function Announcer({ transfers }: { transfers: Transfer[] }) {
  const seen = useRef<Set<string> | null>(null);
  seen.current ??= new Set(transfers.filter((x) => x.status !== "running").map((x) => x.jobId));
  const [said, setSaid] = useState<{ text: string; failed: boolean } | null>(null);
  useEffect(() => {
    const fresh = transfers.filter((x) => x.status !== "running" && !seen.current?.has(x.jobId));
    if (fresh.length === 0) return;
    for (const x of fresh) seen.current?.add(x.jobId);
    const last = fresh.reduce((a, b) => ((b.endedAt ?? 0) >= (a.endedAt ?? 0) ? b : a));
    setSaid({ text: announcement(last), failed: last.status === "failed" });
  }, [transfers]);
  return (
    <>
      <span role="status" className="sr-only">
        {said && !said.failed ? said.text : ""}
      </span>
      <span role="alert" className="sr-only">
        {said?.failed ? said.text : ""}
      </span>
    </>
  );
}

function Popover({ transfers, onClose }: { transfers: Transfer[]; onClose: (refocus: boolean) => void }) {
  const ref = useRef<HTMLDivElement>(null);
  const close = useRef(onClose);
  useSyncRef(close, onClose);
  useDismissOnModalOpen(ref, () => close.current(false), {
    returnTo: () => ref.current?.parentElement?.querySelector('[aria-haspopup="dialog"]'),
  });

  useEffect(() => {
    ref.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !e.defaultPrevented) {
        e.preventDefault();
        close.current(true);
      }
    };
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      const trigger = ref.current?.parentElement?.querySelector('[aria-haspopup="dialog"]');
      if (target && (ref.current?.contains(target) || trigger?.contains(target))) return;
      close.current(false);
    };
    document.addEventListener("keydown", onKey);
    document.addEventListener("mousedown", onDown);
    return () => {
      document.removeEventListener("keydown", onKey);
      document.removeEventListener("mousedown", onDown);
    };
  }, []);

  // A dismissed row takes its focused button with it: keep the focus in the popover.
  const count = transfers.length;
  useEffect(() => {
    const el = ref.current;
    if (el && !el.contains(document.activeElement)) el.focus();
  }, [count]);

  return (
    <div
      ref={ref}
      role="dialog"
      aria-label={t.list}
      tabIndex={-1}
      className="absolute top-full right-0 z-popover mt-1.5 flex max-h-96 w-80 flex-col gap-3 overflow-y-auto rounded-lg border border-pill-border bg-content p-3 text-sm whitespace-normal text-text shadow-lg outline-none"
    >
      {[...transfers].reverse().map((x) => (
        <div key={x.jobId} className="border-b border-sep pb-3 last:border-b-0 last:pb-0">
          <TransferProgress transfer={x} compact onClose={() => useTransfers.getState().dismiss(x.jobId)} />
        </div>
      ))}
    </div>
  );
}

/**
 * The toolbar's transfer center: a button present as soon as a transfer exists in the
 * application (not per tab, pane or workspace), with a badge of the running ones, opening the
 * list of transfers (newest first). A non-modal popover: Escape or a press outside closes it,
 * Escape gives the focus back to the button.
 */
export function TransferCenter() {
  const transfers = useTransfers((s) => s.transfers);
  const [open, setOpen] = useState(false);
  const button = useRef<HTMLButtonElement>(null);
  const running = transfers.filter((x) => x.status === "running").length;
  const none = transfers.length === 0;
  // The list went empty (everything dismissed): a later transfer starts with it closed.
  useEffect(() => {
    if (none) setOpen(false);
  }, [none]);
  if (transfers.length === 0) return null;
  const label = t.centerLabel(running);
  return (
    <div role="group" aria-label={t.center} className={pillGroup}>
      <div className="relative">
        <button
          ref={button}
          type="button"
          aria-label={label}
          {...tip(label)}
          aria-haspopup="dialog"
          aria-expanded={open}
          onClick={() => setOpen((o) => !o)}
          className={`${iconButton} relative`}
        >
          <ArrowDownUp aria-hidden {...ICON} />
          {running > 0 && (
            <span
              data-testid="transfer-count"
              aria-hidden="true"
              className="absolute -top-0.5 -right-0.5 min-w-4 rounded-full bg-accent-strong px-1 text-center text-[10px] leading-4 font-semibold text-accent-contrast tabular-nums"
            >
              {running > 9 ? t.badgeMax : running}
            </span>
          )}
        </button>
        {open && (
          <Popover
            transfers={transfers}
            onClose={(refocus) => {
              setOpen(false);
              if (refocus) button.current?.focus();
            }}
          />
        )}
      </div>
      <Announcer transfers={transfers} />
    </div>
  );
}
