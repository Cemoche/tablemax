import { Check } from "lucide-react";
import { type KeyboardEvent, type ReactNode, useEffect, useId, useRef, useState } from "react";
import { menuItems, moveMenuFocus } from "../../lib/menuFocus";
import { ariaShortcut, formatShortcut } from "../../lib/platform";
import { tip } from "../../lib/tooltip";
import { useDismissOnModalOpen } from "../../lib/transientOverlay";

export interface MenuEntry {
  /** The item's text. */
  label: string;
  /** Its accessible name when the text alone is not enough. */
  ariaLabel?: string;
  /** A shortcut spec, shown on the right and announced. */
  shortcut?: string;
  /** Set on every item of a radio menu (one choice among several): the current one is true. */
  checked?: boolean;
  /**
   * Why the item cannot be chosen now: it stays in the menu, off (`aria-disabled`, so it
   * keeps the focus and its tooltip, #110), with this reason as its tooltip.
   */
  off?: string | null;
  onSelect: () => void;
}

interface Props {
  /** The button's accessible name. */
  label: string;
  title?: string;
  menuLabel: string;
  className: string;
  children: ReactNode;
  /** The items, or a function giving them when the menu opens (they may depend on the focus). */
  items: MenuEntry[] | (() => MenuEntry[]);
  /** Which edge of the button the menu lines up with. */
  align?: "start" | "end";
  /** True closes an open menu (its container was hidden). */
  closed?: boolean;
  /** The button cannot be pressed (an open menu closes). */
  disabled?: boolean;
}

// An off item is in --text-2 and takes no fill (--text-2 does not read on --seg-sel).
const itemClass =
  "flex w-full items-center gap-2 rounded-md px-2 py-1 text-left whitespace-nowrap outline-none hover:bg-seg-sel focus-visible:bg-seg-sel focus-visible:focus-ring-inset aria-disabled:text-text-2 aria-disabled:hover:bg-transparent aria-disabled:focus-visible:bg-transparent";

/**
 * A button that opens a menu below it (WAI-ARIA menu button): the focus moves to the checked
 * or first item; ↑ / ↓ (wrapping), Home and End move it; Enter or Space chooses; Escape or
 * Tab closes and gives the focus back to the button; a press outside closes it. A choice
 * gives the focus back to the button before it acts, so an action that moves the focus wins.
 */
export function MenuButton({
  label,
  title,
  menuLabel,
  className,
  children,
  items,
  align = "start",
  closed = false,
  disabled = false,
}: Props) {
  const [open, setOpen] = useState(false);
  if ((closed || disabled) && open) setOpen(false);
  const button = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  const menuId = useId();

  const close = (refocus: boolean) => {
    setOpen(false);
    if (refocus) button.current?.focus();
  };
  useDismissOnModalOpen(menu, () => setOpen(false), { active: open, returnTo: () => button.current });

  useEffect(() => {
    if (!open) return;
    const el = menu.current;
    (el?.querySelector<HTMLElement>('[aria-checked="true"]') ?? el?.querySelector<HTMLElement>("[role^='menuitem']"))?.focus();
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (target && (menu.current?.contains(target) || button.current?.contains(target))) return;
      setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    return () => document.removeEventListener("mousedown", onDown);
  }, [open]);

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Escape" || e.key === "Tab") {
      // Not the filter bar's Escape (it would hide the bar): the menu's. Tab must not leave
      // the focus on the body once the menu is gone.
      e.preventDefault();
      e.stopPropagation();
      close(true);
    } else if (moveMenuFocus(e, menuItems(menu.current))) {
      e.preventDefault();
    }
  };

  return (
    <div className="relative">
      <button
        ref={button}
        type="button"
        aria-label={label}
        {...tip(title)}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        disabled={disabled}
        onClick={() => (open ? close(false) : setOpen(true))}
        className={className}
      >
        {children}
      </button>
      {open && (
        <div
          ref={menu}
          id={menuId}
          role="menu"
          aria-label={menuLabel}
          onKeyDown={onKeyDown}
          className={`absolute top-full z-popover mt-1 min-w-48 rounded-lg border border-pill-border bg-content p-1 text-sm text-text shadow-lg ${align === "end" ? "right-0" : "left-0"}`}
        >
          {(typeof items === "function" ? items() : items).map((item) => (
            <button
              key={item.ariaLabel ?? item.label}
              type="button"
              role={item.checked === undefined ? "menuitem" : "menuitemradio"}
              aria-checked={item.checked}
              // The name without the shortcut text (announced by aria-keyshortcuts).
              aria-label={item.ariaLabel ?? item.label}
              aria-keyshortcuts={item.shortcut ? ariaShortcut(item.shortcut) : undefined}
              tabIndex={-1}
              aria-disabled={item.off ? true : undefined}
              {...tip(item.off)}
              onClick={() => {
                // Off: the menu stays open on it, with its reason.
                if (item.off) return;
                close(true);
                item.onSelect();
              }}
              className={itemClass}
            >
              {item.checked !== undefined && (
                <Check aria-hidden size={14} className={item.checked ? "shrink-0" : "invisible shrink-0"} />
              )}
              <span className="flex-1">{item.label}</span>
              {item.shortcut && <span aria-hidden="true">{formatShortcut(item.shortcut)}</span>}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
