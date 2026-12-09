import { type PaneIndex, focusedPane, paneActiveTabId, useWorkspaces } from "../../stores/workspaces";
import { runEditorCommand } from "../editor/editorCommands";
import { PANE_ATTR, tabPanelDomId } from "./tabDom";

/**
 * What takes the focus on a press, in engines that focus the pressed control (WebKit on macOS
 * leaves buttons, checkboxes and links unfocused): a press elsewhere in a pane focuses its
 * content (PaneView), and a press that closes a menu hands the focus to such a control
 * (`restoreFocusOnClose`).
 */
export const FOCUSABLE = 'button, input, select, textarea, a[href], [tabindex], [contenteditable="true"]';

/** The workspace on screen, as the store has it now. */
function shownWorkspace() {
  const { workspaces, activeWorkspaceId } = useWorkspaces.getState();
  return workspaces.find((x) => x.id === activeWorkspaceId) ?? null;
}

/** Puts the focus in `pane`'s content: its SQL tab's editor, else its tab panel. */
export function focusPaneContent(pane: PaneIndex): void {
  const w = shownWorkspace();
  const tabId = w ? paneActiveTabId(w, pane) : null;
  if (tabId && runEditorCommand(tabId, "focus")) return;
  const panel = w ? document.getElementById(tabPanelDomId(w.id, pane)) : null;
  (panel ?? document.querySelector<HTMLElement>("[data-tab-content]"))?.focus();
}

/**
 * The opener is gone (its tab was replaced), or F6 moved to the other pane: focus the active
 * tab's editor, else the tab content of the focused pane.
 */
export function focusActiveTab(): void {
  const w = shownWorkspace();
  focusPaneContent(w ? focusedPane(w) : 0);
}

/**
 * Is `el` inside the pane that is not the focused one (split view)? The store's focused pane
 * and the DOM focus always agree (the focus in a pane focuses it, PaneView), so focus given
 * back there (a dialog's or menu's opener) would undo a pane switch: `restoreFocus` sends it
 * to the focused pane instead.
 */
export function inUnfocusedPane(el: Element | null): boolean {
  const root = el?.closest(`[${PANE_ATTR}]`);
  const w = shownWorkspace();
  return !!root && !!w?.split && Number(root.getAttribute(PANE_ATTR)) !== w.split.focused;
}

/** Nonzero while a closing dialog or menu gives the focus back (`guardFocusRestore`). */
let restoring = 0;

/** Is a closing dialog or menu giving the focus back now? Its focus does not switch panes (PaneView). */
export function restoringFocus(): boolean {
  return restoring > 0;
}

/**
 * Runs `restore`, a closing dialog's or menu's give-back of the focus (`useRestoreFocus`,
 * `restoreFocusOnClose`), under the split view's rule: a focus it puts in the pane that is not
 * the focused one switches no pane and moves on to the focused pane's content.
 */
export function guardFocusRestore(restore: () => void): void {
  restoring++;
  try {
    restore();
  } finally {
    restoring--;
  }
  if (inUnfocusedPane(document.activeElement)) focusActiveTab();
}

/**
 * Gives the focus back to `el` (the opener of a palette, dialog or menu that closed), unless
 * it is gone or in the pane that is no longer the focused one: then the focused pane's
 * content takes it.
 */
export function restoreFocus(el: Element | null): void {
  if (el instanceof HTMLElement && el.isConnected && !inUnfocusedPane(el)) el.focus();
  else focusActiveTab();
}
