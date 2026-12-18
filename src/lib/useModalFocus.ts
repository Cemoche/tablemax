import { type RefObject, useLayoutEffect, useRef } from "react";
import { isComposing } from "./shortcuts";
import { canRestoreTo, useRestoreFocus } from "./useRestoreFocus";
import { useSyncRef } from "./useSyncRef";

const CANDIDATES =
  'a[href], area[href], button, input, select, textarea, iframe, summary, [tabindex], [contenteditable]:not([contenteditable="false"])';

const isRadio = (el: Element): el is HTMLInputElement => el instanceof HTMLInputElement && el.type === "radio";

/**
 * The Tab stops inside `root`, in document order: no natively disabled control, no
 * `tabindex="-1"` (roving lists, a section tab that is not selected), nothing under
 * `[hidden]` or `[inert]`. A named radio group is one stop, as in the browser: the focused
 * radio, else the checked one, else the first. An `aria-disabled` control stays a stop (#110).
 */
export function tabStops(root: HTMLElement): HTMLElement[] {
  const all = [...root.querySelectorAll<HTMLElement>(CANDIDATES)].filter(
    (el) =>
      el.tabIndex >= 0 &&
      !el.matches(":disabled") &&
      !(el instanceof HTMLInputElement && el.type === "hidden") &&
      !el.closest("[hidden], [inert]"),
  );
  const active = document.activeElement;
  return all.filter((el) => {
    if (!isRadio(el) || !el.name) return true;
    const group = all.filter((o) => isRadio(o) && o.name === el.name && o.form === el.form);
    const stop = group.find((o) => o === active) ?? group.find((o) => (o as HTMLInputElement).checked) ?? group[0];
    return el === stop;
  });
}

/** An open trap: its dialog, and the element the dialog focused first (its safe default). */
interface Trap {
  ref: RefObject<HTMLElement | null>;
  initial: HTMLElement | null;
  /** What Escape does for this modal (the latest one the dialog passed); none: Escape is not its. */
  onEscape: (() => void) | null;
}

/** The open traps, oldest first: only the last one (the topmost dialog) handles Tab. */
const traps: Trap[] = [];
const openListeners = new Set<() => void>();

/**
 * Is `root` the topmost open modal (the last one that trapped the focus)? A dialog whose Escape
 * must close only itself asks it, so one key press never cancels two stacked questions. True
 * when no trap is open (a dialog that does not use `useFocusTrap`).
 */
export function isTopModal(root: Element | null): boolean {
  const top = traps[traps.length - 1];
  return !top || top.ref.current === root;
}

/**
 * The one Escape rule of every modal (#426): the TOPMOST trap owns the key, wherever the focus
 * is (the body after a press on the overlay included). One press runs exactly one handler, the
 * top one's, and a modal whose handler does nothing (busy) still consumes it, so the modal
 * below never closes on the same press. A document listener in the bubble phase, taking the key
 * from the window listeners after it. A menu or popover inside the modal keeps its own Escape
 * only on its element (a React `onKeyDown` that stops or prevents it) or in the capture phase;
 * a document listener it registers after the trap opened never sees the key (an open
 * `role="menu"` is the exception: the modal leaves the key to it). A key already taken, an IME
 * composition, a trap under `[hidden]` and a held key's repeats never close a modal. The top
 * is the last OPENED trap, not the one drawn on top. Installed while a trap is open.
 */
function onEscapeKey(e: KeyboardEvent): void {
  if (e.key !== "Escape" || e.defaultPrevented || isComposing(e)) return;
  const top = [...traps].reverse().find((t) => !t.ref.current?.closest("[hidden]"));
  if (!top?.onEscape) return;
  // A modal that does not trap the focus (not ours to know) shown over it answers its own Escape.
  const untrapped = [...document.querySelectorAll('[aria-modal="true"]')].some(
    (el) => !el.closest("[hidden]") && !traps.some((t) => t.ref.current === el),
  );
  if (untrapped) return;
  // An open menu (a context menu listens on the document or the window, after this listener)
  // is above the modal: its Escape closes it first, the modal stays.
  if (document.querySelector('[role="menu"]:not([hidden])')) return;
  e.preventDefault();
  e.stopImmediatePropagation();
  if (!e.repeat) top.onEscape();
}

/** Focuses the first of `order` that takes the focus (one laid out invisible does not). */
function focusFirst(order: HTMLElement[]): boolean {
  for (const el of order) {
    el.focus();
    if (document.activeElement === el) return true;
  }
  return false;
}

/** Holds the focus on the dialog itself when it has no stop (never behind it). */
function focusContainer(root: HTMLElement): void {
  if (!root.hasAttribute("tabindex")) root.tabIndex = -1;
  root.focus();
}

/**
 * Where the focus enters a dialog from outside it (the body after a press on its
 * background, the page behind, a closed dialog over it): the element it focused first (Cancel,
 * its field: never a destructive button it did not choose), else its first stop (its last
 * going back), else the dialog itself.
 */
function enter(trap: Trap, back = false): void {
  const root = trap.ref.current;
  if (!root) return;
  const stops = tabStops(root);
  const initial = trap.initial;
  const order = initial && root.contains(initial) && stops.includes(initial) ? [initial] : [];
  order.push(...(back ? [...stops].reverse() : stops));
  if (!focusFirst(order)) focusContainer(root);
}

/** Tab inside the dialog: the next (or previous) stop, wrapping. */
function moveFocus(trap: Trap, back: boolean): void {
  const root = trap.ref.current;
  if (!root) return;
  const active = document.activeElement;
  if (!active || active === root || !root.contains(active)) {
    enter(trap, back);
    return;
  }
  const stops = tabStops(root);
  let order: HTMLElement[];
  const at = stops.indexOf(active as HTMLElement);
  if (at >= 0) {
    order = [...stops.slice(at + 1), ...stops.slice(0, at)];
    if (back) order.reverse();
    order.push(stops[at]); // the only stop: it keeps the focus
  } else {
    // Inside but not a stop (a read-only body, a radio of the group): from where it is.
    const after = stops.filter((el) => active.compareDocumentPosition(el) & Node.DOCUMENT_POSITION_FOLLOWING);
    const before = stops.filter((el) => !after.includes(el));
    order = back ? [...before.reverse(), ...after.reverse()] : [...after, ...before];
  }
  if (!focusFirst(order)) focusContainer(root);
}

/**
 * Calls `listener` each time a modal opens (a trap becomes active), e.g. to close a popup
 * that would stay drawn over it. Returns the unsubscribe function.
 */
export function onModalOpen(listener: () => void): () => void {
  openListeners.add(listener);
  return () => {
    openListeners.delete(listener);
  };
}

/**
 * Tells the listeners of `onModalOpen` that a dialog (or an overlay that takes the keys, such
 * as the tab switcher's list) has just opened. `useFocusTrap` does it for every modal.
 */
export function notifyModalOpen(): void {
  for (const listener of [...openListeners]) listener();
}

/**
 * Keeps Tab and Shift+Tab inside `ref` while `active`: a `document` listener, so it also
 * works when the focus fell to the body (a press on the dialog's background) or stayed on
 * the page behind; from there it enters at the element the dialog focused first. With
 * modals stacked, only the last opened one acts. Tab with Ctrl, Alt or Meta and a Tab
 * already handled (`defaultPrevented`) are left alone.
 */
export function useFocusTrap(ref: RefObject<HTMLElement | null>, active = true, onEscape?: () => void): void {
  // The latest handler, kept for the trap without re-running its effect (set after render).
  const escapeRef = useRef(onEscape);
  useLayoutEffect(() => {
    escapeRef.current = onEscape;
  });
  const hasEscape = onEscape !== undefined;
  // A layout effect: the trap holds before the first paint, and is gone from the stack
  // before a closing dialog's focus restore (a passive cleanup) looks at it.
  useLayoutEffect(() => {
    if (!active) return;
    const root = ref.current;
    const trap: Trap = { ref, initial: null, onEscape: hasEscape ? () => escapeRef.current?.() : null };
    // The element the dialog focuses first: already focused (autoFocus runs before layout
    // effects), else the first one focused inside it (a focus effect of the dialog).
    const now = document.activeElement;
    if (root && now instanceof HTMLElement && now !== root && root.contains(now)) trap.initial = now;
    const onFocusIn = (e: FocusEvent) => {
      if (trap.initial === null && e.target instanceof HTMLElement && e.target !== root) trap.initial = e.target;
    };
    root?.addEventListener("focusin", onFocusIn);
    if (traps.length === 0) document.addEventListener("keydown", onEscapeKey);
    traps.push(trap);
    notifyModalOpen();
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Tab" || e.defaultPrevented || e.ctrlKey || e.altKey || e.metaKey) return;
      if (traps[traps.length - 1] !== trap || !ref.current) return;
      e.preventDefault();
      moveFocus(trap, e.shiftKey);
    };
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("keydown", onKey);
      root?.removeEventListener("focusin", onFocusIn);
      traps.splice(traps.indexOf(trap), 1);
      if (traps.length === 0) document.removeEventListener("keydown", onEscapeKey);
    };
  }, [ref, active, hasEscape]);
}

/**
 * Focus handling of a modal dialog, in one call: Tab stays inside it (`useFocusTrap`) and,
 * when it closes with the focus on the body, the focus goes back to its opener
 * (`useRestoreFocus`). With another dialog still open, the focus never goes behind it: the
 * opener if it is inside that dialog, else that dialog's entry point. With none, an opener
 * that is gone (a closed palette's field) gives way to `fallback` (where the caller wants it).
 * The dialog still chooses its own first focus (`autoFocus` or an effect). Escape is the
 * topmost modal's, wherever the focus is: `onEscape` runs for it (doing nothing while busy is
 * fine: the press is consumed all the same), once per press; without it, Escape is not the
 * dialog's. No dialog listens for Escape itself.
 */
export function useModalFocus(
  ref: RefObject<HTMLElement | null>,
  fallback?: () => Element | null | undefined,
  onEscape?: () => void,
): void {
  const fallbackRef = useRef(fallback);
  useSyncRef(fallbackRef, fallback);
  useRestoreFocus((opener) => {
    const top = traps[traps.length - 1];
    const topRoot = top?.ref.current;
    if (top && topRoot?.isConnected) {
      if (canRestoreTo(opener) && topRoot.contains(opener)) return opener;
      enter(top);
      return null;
    }
    if (canRestoreTo(opener)) return opener;
    const other = fallbackRef.current?.();
    return canRestoreTo(other) ? other : null;
  });
  useFocusTrap(ref, true, onEscape);
}
