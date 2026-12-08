import { useEffect, useRef } from "react";
import { guardFocusRestore } from "../features/workspace/focusActiveTab";

/**
 * Can the focus go back to `el`: an element still connected, not `<body>`, not natively
 * disabled and not inside a hidden subtree (an `aria-disabled` control, #110, still takes it:
 * it is focusable, and better than `<body>`).
 */
export function canRestoreTo(el: Element | null | undefined): el is HTMLElement {
  return (
    el instanceof HTMLElement &&
    el !== document.body &&
    el.isConnected &&
    !el.closest("[hidden]") &&
    !(el as HTMLButtonElement).disabled
  );
}

/**
 * For a modal dialog: remembers the element that had the focus when the dialog rendered
 * (before its own autofocus moves it) and, when the dialog unmounts, focuses what `target`
 * picks from it (by default that opener, if `canRestoreTo` it). A dialog whose closing already
 * decides where the focus goes (the grid commit confirmation) runs its own effect after this
 * cleanup in the same commit, so its choice wins. Split view: never into the pane that is not
 * the focused one (`guardFocusRestore`: the focused pane's content takes it instead).
 */
export function useRestoreFocus(
  target: (opener: Element | null) => HTMLElement | null = (o) => (canRestoreTo(o) ? o : null),
): void {
  const opener = useRef<Element | null | undefined>(undefined);
  if (opener.current === undefined) opener.current = document.activeElement;
  const targetRef = useRef(target);
  targetRef.current = target;
  useEffect(() => {
    const el = opener.current ?? null;
    return () => {
      // Only when the focus fell to body (the dialog's own element was removed). Under
      // StrictMode's simulated unmount the dialog still holds the focus, and a focus that
      // moved elsewhere is not ours to take.
      const now = document.activeElement;
      if (now && now !== document.body) return;
      guardFocusRestore(() => targetRef.current(el)?.focus());
    };
  }, []);
}
