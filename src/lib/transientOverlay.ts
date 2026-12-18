import { type RefObject, useEffect, useRef } from "react";
import { onModalOpen } from "./useModalFocus";
import { registerFocusHandoff } from "./useRestoreFocus";
import { useSyncRef } from "./useSyncRef";

/**
 * The shared rule for a transient overlay (context menu, popover, menu button's list): a
 * dialog that opens (`onModalOpen`: every `useFocusTrap` / `useModalFocus` modal, so Open
 * anything, Settings, the confirmations) closes it, because a menu is above the dialog it
 * would otherwise sit over (z-modal-popover over z-modal) and keeps its items clickable (#743).
 *
 * `dismiss` closes the overlay WITHOUT moving the focus: the dialog already holds it.
 * While the overlay is open, the dialog's focus return goes to `returnTo` (the element that
 * had the focus before the overlay opened: its trigger, the tree row), not to the overlay's
 * own item that vanishes. Default: the element focused when the hook first ran, which is right
 * for an overlay that mounts when it opens; an overlay mounted with its trigger gives `returnTo`.
 */
export function useDismissOnModalOpen(
  root: RefObject<HTMLElement | null>,
  dismiss: () => void,
  { active = true, returnTo }: { active?: boolean; returnTo?: () => Element | null | undefined } = {},
): void {
  const dismissRef = useRef(dismiss);
  useSyncRef(dismissRef, dismiss);
  const returnRef = useRef(returnTo);
  useSyncRef(returnRef, returnTo);
  const first = useRef<Element | null | undefined>(undefined);
  if (first.current === undefined) first.current = document.activeElement;
  useEffect(() => {
    if (!active) return;
    const el = root.current;
    const unregister = el ? registerFocusHandoff(el, () => (returnRef.current ? returnRef.current() : first.current)) : undefined;
    const off = onModalOpen(() => dismissRef.current());
    return () => {
      unregister?.();
      off();
    };
  }, [active, root]);
}
