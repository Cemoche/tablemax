import { Check, Lock, LockOpen, X } from "lucide-react";
import { type KeyboardEvent, useEffect, useId, useRef, useState } from "react";
import { toAppError } from "../../lib/errors";
import { menuItems, moveMenuFocus } from "../../lib/menuFocus";
import { useDismissOnModalOpen } from "../../lib/transientOverlay";
import { confirmAllApplies, defaultSafeMode, safeModeBannerText, safeModeLabel } from "../../lib/safeMode";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import type { SafeMode } from "../../lib/types";
import { useConnections } from "../../stores/connections";
import { type Workspace, capabilitiesOf } from "../../stores/workspaces";
import { useLiveEnv } from "../workspace/useLiveEnv";
import { ICON, iconButtonBase } from "./toolbarStyles";

const t = strings.toolbar;
/** null = Default (by tag), as in the connection form. */
const LEVELS: (SafeMode | null)[] = [null, "off", "confirmWrites", "confirmAll"];

/**
 * The safe mode button of the toolbar: its label is the mode the backend enforces on this
 * workspace (the stricter of the saved and the opened one); its menu sets the saved
 * connection's level, as the connection form does. Tightening applies at once, loosening
 * the next time the connection opens (unchanged safe mode rules).
 */
export function SafeModeMenu({ workspace }: { workspace: Workspace }) {
  const cfg = useConnections((s) => s.items.find((c) => c.id === workspace.connectionId));
  const { envTag, mode } = useLiveEnv(workspace);
  const [open, setOpen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const errorId = useId();
  const button = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const saved = cfg?.safeMode ?? null;
  const chosen = saved ?? defaultSafeMode(envTag);
  // A document connection never asks (#754): "Confirm all queries" is not offered there, and a
  // saved one is not shown as active.
  const allApplies = confirmAllApplies(capabilitiesOf(workspace));
  const moot = !allApplies && mode === "confirmAll";
  const label = moot ? t.safeModeNotApplicable : t.safeMode(safeModeBannerText(mode));
  const reasonId = useId();

  const close = (refocus: boolean) => {
    setOpen(false);
    if (refocus) button.current?.focus();
  };
  useDismissOnModalOpen(menu, () => setOpen(false), { active: open, returnTo: () => button.current });

  /** The failed save's message is read: it goes, and so does the button's red (#153). */
  const dismissError = () => {
    setError(null);
    button.current?.focus();
  };

  useEffect(() => {
    if (!open) return;
    // The checked level; none is checked when the saved one does not apply (#754): the first.
    (menu.current?.querySelector<HTMLElement>('[aria-checked="true"]') ?? menuItems(menu.current)[0])?.focus();
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (target && (menu.current?.contains(target) || button.current?.contains(target))) return;
      setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [open]);

  const pick = (level: SafeMode | null) => {
    close(true);
    if (!cfg || level === saved) return;
    setError(null);
    useConnections
      .getState()
      .save({ ...cfg, safeMode: level }, null)
      .catch((e) => setError(strings.settings.saveFailed(toAppError(e).message)));
  };

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Escape" || e.key === "Tab") {
      // Tab too: the focus goes back to the button instead of falling to the body.
      e.preventDefault();
      e.stopPropagation();
      close(true);
    } else if (moveMenuFocus(e, menuItems(menu.current))) {
      e.preventDefault();
    }
  };

  const Icon = mode === "off" || moot ? LockOpen : Lock;
  return (
    <div className="relative">
      <button
        ref={button}
        type="button"
        aria-label={label}
        {...tip(error ?? label)}
        aria-describedby={error ? errorId : undefined}
        aria-haspopup="menu"
        aria-expanded={open}
        disabled={!cfg}
        onClick={() => (open ? close(false) : setOpen(true))}
        className={`${iconButtonBase} ${error ? "text-danger-text" : "text-icon"}`}
      >
        <Icon aria-hidden {...ICON} />
      </button>
      {open && (
        <div
          ref={menu}
          role="menu"
          aria-label={t.safeModeMenu}
          onKeyDown={onKeyDown}
          className="absolute top-full left-0 z-popover mt-1.5 w-72 rounded-lg border border-pill-border bg-content p-1 text-sm text-text shadow-lg"
        >
          {LEVELS.map((level) => {
            const checked = level === saved && (allApplies || level !== "confirmAll");
            const unavailable = level === "confirmAll" && !allApplies;
            return (
              <button
                key={level ?? "default"}
                type="button"
                role="menuitemradio"
                aria-checked={checked}
                aria-disabled={unavailable || undefined}
                aria-describedby={unavailable ? reasonId : undefined}
                onClick={() => (unavailable ? undefined : pick(level))}
                className="flex w-full items-center gap-2 rounded-md px-2 py-1 text-left outline-none hover:bg-seg-sel focus-visible:bg-seg-sel focus-visible:focus-ring-inset"
              >
                <Check aria-hidden size={14} className={checked ? "" : "invisible"} />
                {level === null ? strings.safety.defaultOption(safeModeLabel(defaultSafeMode(envTag))) : safeModeLabel(level)}
              </button>
            );
          })}
          {!allApplies && (
            <p id={reasonId} className="border-t border-pill-border px-2 pt-1.5 pb-1 text-text-2">
              {strings.safety.confirmAllNotApplicable}
            </p>
          )}
          {mode !== chosen && allApplies && <p className="border-t border-pill-border px-2 pt-1.5 pb-1 text-text-2">{t.safeModeLater}</p>}
        </div>
      )}
      {/* Why the last save failed, read with the button (not only its tooltip). */}
      {error && (
        <span id={errorId} hidden>
          {error}
        </span>
      )}
      {error && !open && (
        <div
          role="alert"
          className="absolute top-full left-0 z-popover mt-1.5 flex w-72 items-start gap-1 rounded-md bg-content py-1 pr-1 pl-2 text-sm shadow-lg"
        >
          <p className="min-w-0 flex-1 break-words text-danger-text">{error}</p>
          <button
            type="button"
            aria-label={t.dismissError}
            {...tip(t.dismissError)}
            onClick={dismissError}
            className="flex size-5 shrink-0 items-center justify-center rounded-sm text-icon outline-none hover:bg-seg-sel focus-visible:focus-ring"
          >
            <X aria-hidden size={14} />
          </button>
        </div>
      )}
    </div>
  );
}
