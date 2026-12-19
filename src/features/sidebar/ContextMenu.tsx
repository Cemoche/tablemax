import { type KeyboardEvent, type RefObject, useEffect, useLayoutEffect, useRef, useState } from "react";
import { menuItems, moveMenuFocus } from "../../lib/menuFocus";
import { useDismissOnModalOpen } from "../../lib/transientOverlay";
import { FOCUSABLE, guardFocusRestore } from "../workspace/focusActiveTab";
import { useSyncRef } from "../../lib/useSyncRef";

export interface MenuEntry {
  label: string;
  /** Accessible name when the label alone is not enough (under a heading). */
  ariaLabel?: string;
  run: () => void;
  /** Shown under the heading before it. */
  indent?: boolean;
}
export type MenuItem = MenuEntry | { heading: string };

const isEntry = (i: MenuItem): i is MenuEntry => "run" in i;

/**
 * Why a menu closed. "modal": a dialog opened over it (`useDismissOnModalOpen`); the dialog
 * holds the focus and gives it back to the menu's opener when it closes, so nothing restores it.
 */
export type MenuCloseReason = "escape" | "item" | "tab" | "outside" | "modal";

/**
 * Gives the focus back to the menu's trigger: after Escape, Tab (the menu took it: it must
 * not fall to the body) or an item; after a press outside only if nothing took the focus
 * (the SQL editor and the grid focus themselves on mousedown, before the menu's document
 * listener runs; a plain field takes it after the event), checked once the press is over.
 * Split view: never into the pane that is not the focused one (`guardFocusRestore`).
 *
 * `pressed` is what an outside press landed on (the mousedown's target). When nothing took
 * the focus and the press was on a control that can take it, that control gets it, not the
 * trigger (#158): WebKit on macOS focuses no button, checkbox or link on a press, so the
 * focus stayed on the body and went back to the trigger (the tree row…) behind the user's
 * press, before the control's click. Engines that focus the pressed control did so before
 * this check, which then changes nothing for them. The control is the user's own press, not
 * a give-back: it is not held to the split view's rule (PaneView focused its pane first).
 * A press whose default was prevented names no control (`pressTarget`): its handler chose to
 * keep the focus off what was pressed.
 */
export function restoreFocusOnClose(
  reason: MenuCloseReason,
  restore: () => void,
  pressed?: EventTarget | null,
): void {
  if (reason === "escape" || reason === "tab" || reason === "item") {
    guardFocusRestore(restore);
    return;
  }
  if (reason !== "outside") return;
  setTimeout(() => {
    const active = document.activeElement;
    if (active && active !== document.body) return;
    const control = pressed instanceof Element ? pressed.closest<HTMLElement>(FOCUSABLE) : null;
    if (control?.isConnected) {
      control.focus({ preventScroll: true });
      // A disabled control takes no focus: the trigger gets it back, as after a press on nothing.
      if (document.activeElement === control) return;
    }
    guardFocusRestore(restore);
  }, 0);
}

/**
 * What a press that closes a menu hands to `restoreFocusOnClose`: its target, unless a
 * handler prevented its default, which is how a control says "do not focus me" (a button that
 * leaves the focus in the editor). No engine focuses such a control, so neither do we.
 */
export function pressTarget(e: MouseEvent): EventTarget | null {
  return e.defaultPrevented ? null : e.target;
}

/** Where a menu opens: the pointer, or under the focused row for the keyboard. */
export interface MenuAnchor {
  x: number;
  y: number;
}

/** The anchor of a context menu opened from the keyboard (ContextMenu key, Shift+F10). */
export function keyboardMenuAnchor(e: KeyboardEvent<HTMLElement>): MenuAnchor | null {
  if (e.key !== "ContextMenu" && !(e.key === "F10" && e.shiftKey)) return null;
  e.preventDefault();
  const r = e.currentTarget.getBoundingClientRect();
  return { x: r.left, y: r.bottom };
}

/**
 * A small context menu of the sidebar: focus on the first item, arrows (wrapping), Home /
 * End, Escape, Tab and any press outside close it; it stays inside the window (scrolling
 * when taller). The caller gives the focus back with `restoreFocusOnClose`, to which it
 * hands what an outside press landed on (`onClose`'s second argument). A press on `trigger`
 * (the button that opened it, which toggles it itself) does not count as outside.
 */
export function ContextMenu({
  label,
  anchor,
  items,
  onClose,
  trigger,
}: {
  label: string;
  anchor: MenuAnchor;
  items: MenuItem[];
  /** `pressed`: the target of the outside press that closed the menu (reason "outside"). */
  onClose: (reason: MenuCloseReason, pressed?: EventTarget | null) => void;
  trigger?: RefObject<HTMLElement | null>;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState(anchor);
  const closeRef = useRef(onClose);
  useSyncRef(closeRef, onClose);
  useDismissOnModalOpen(ref, () => closeRef.current("modal"));

  // Keep the whole menu in the window (measured once it is laid out).
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const { width, height } = el.getBoundingClientRect();
    setPos({
      x: Math.max(0, Math.min(anchor.x, window.innerWidth - width - 4)),
      y: Math.max(0, Math.min(anchor.y, window.innerHeight - height - 4)),
    });
  }, [anchor.x, anchor.y]);

  useEffect(() => {
    ref.current?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
    const onKey = (e: globalThis.KeyboardEvent) => {
      if (e.key === "Escape") closeRef.current("escape");
    };
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node;
      if (ref.current?.contains(target) || trigger?.current?.contains(target)) return;
      closeRef.current("outside", pressTarget(e));
    };
    document.addEventListener("keydown", onKey);
    document.addEventListener("mousedown", onDown);
    return () => {
      document.removeEventListener("keydown", onKey);
      document.removeEventListener("mousedown", onDown);
    };
  }, []); // `trigger` is a ref, read at press time

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (moveMenuFocus(e, menuItems(ref.current))) e.preventDefault();
    else if (e.key === "Tab") {
      e.preventDefault();
      onClose("tab");
    }
  };

  return (
    <div
      ref={ref}
      role="menu"
      aria-label={label}
      onKeyDown={onKeyDown}
      style={{ left: pos.x, top: pos.y }}
      className="fixed z-modal-popover flex max-h-[calc(100vh-8px)] min-w-48 flex-col overflow-y-auto rounded-lg border border-pill-border bg-pill py-1 text-text shadow-lg"
    >
      {items.map((item) =>
        isEntry(item) ? (
          <button
            key={item.ariaLabel ?? item.label}
            type="button"
            role="menuitem"
            aria-label={item.ariaLabel}
            onClick={() => {
              onClose("item");
              item.run();
            }}
            className={`mx-1 rounded-md py-1 text-left outline-none hover:bg-accent-strong hover:text-accent-contrast focus-visible:bg-accent-strong focus-visible:text-accent-contrast focus-visible:focus-ring-inset ${item.indent ? "pr-3 pl-6" : "px-3"}`}
          >
            {item.label}
          </button>
        ) : (
          <div key={`h:${item.heading}`} role="presentation" className="px-3 pt-1.5 pb-0.5 text-xs text-text-2">
            {item.heading}
          </div>
        ),
      )}
    </div>
  );
}
