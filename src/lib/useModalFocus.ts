import { type RefObject, useEffect } from "react";
import { useRestoreFocus } from "./useRestoreFocus";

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

/**
 * Moves the focus to the next (or previous) Tab stop of `root`, wrapping. From outside the
 * dialog (the body after a press on its background, the page behind) it enters at the first
 * stop, or the last one going back. A stop that does not take the focus (laid out
 * invisible) is passed over.
 */
function moveFocus(root: HTMLElement, back: boolean): void {
  const stops = tabStops(root);
  const active = document.activeElement;
  let order: HTMLElement[];
  const at = stops.indexOf(active as HTMLElement);
  if (at >= 0) {
    order = [...stops.slice(at + 1), ...stops.slice(0, at)];
    if (back) order.reverse();
  } else if (active && active !== root && root.contains(active)) {
    // Inside but not a stop (a read-only body, a radio of the group): from where it is.
    const after = stops.filter((el) => active.compareDocumentPosition(el) & Node.DOCUMENT_POSITION_FOLLOWING);
    const before = stops.filter((el) => !after.includes(el));
    order = back ? [...before.reverse(), ...after.reverse()] : [...after, ...before];
  } else {
    order = back ? [...stops].reverse() : stops;
  }
  for (const el of order) {
    el.focus();
    if (document.activeElement === el) return;
  }
}

/** The open traps, oldest first: only the last one (the topmost dialog) handles Tab. */
const traps: object[] = [];
const openListeners = new Set<() => void>();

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
 * Keeps Tab and Shift+Tab inside `ref` while `active`: a `document` listener, so it also
 * works when the focus fell to the body (a press on the dialog's background) or stayed on
 * the page behind. With modals stacked, only the last opened one acts. Tab with Ctrl, Alt
 * or Meta and a Tab already handled (`defaultPrevented`) are left alone.
 */
export function useFocusTrap(ref: RefObject<HTMLElement | null>, active = true): void {
  useEffect(() => {
    if (!active) return;
    const me = {};
    traps.push(me);
    for (const listener of [...openListeners]) listener();
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Tab" || e.defaultPrevented || e.ctrlKey || e.altKey || e.metaKey) return;
      const root = ref.current;
      if (traps[traps.length - 1] !== me || !root) return;
      e.preventDefault();
      moveFocus(root, e.shiftKey);
    };
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("keydown", onKey);
      traps.splice(traps.indexOf(me), 1);
    };
  }, [ref, active]);
}

/**
 * Focus handling of a modal dialog, in one call: Tab stays inside it (`useFocusTrap`) and
 * the focus goes back to its opener when it closes (`useRestoreFocus`). The dialog still
 * chooses its own first focus (`autoFocus` or an effect) and handles its own Escape.
 */
export function useModalFocus(ref: RefObject<HTMLElement | null>): void {
  useRestoreFocus();
  useFocusTrap(ref);
}
