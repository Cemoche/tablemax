import type { KeyboardEvent } from "react";

/**
 * ← / → (Home / End) move the focus along a toolbar's buttons (WAI-ARIA toolbar); the keys
 * stay a menu's while one is open. Put it on the `role="toolbar"` element's `onKeyDown`.
 */
export function onToolbarKey(e: KeyboardEvent<HTMLElement>) {
  if (e.ctrlKey || e.metaKey || e.altKey || (e.target as Element).closest('[role="menu"]')) return;
  const buttons = [...e.currentTarget.querySelectorAll<HTMLButtonElement>("button:not(:disabled)")].filter(
    (b) => !b.closest('[role="menu"]'),
  );
  const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
  if (at < 0) return;
  const next =
    e.key === "ArrowRight" ? at + 1 : e.key === "ArrowLeft" ? at - 1 : e.key === "Home" ? 0 : e.key === "End" ? -1 : null;
  if (next === null) return;
  e.preventDefault();
  buttons[(next + buttons.length) % buttons.length]?.focus();
}
