import { focusedPane, useWorkspaces } from "../../stores/workspaces";
import { runEditorCommand } from "../editor/editorCommands";
import { tabPanelDomId } from "./tabDom";

/**
 * The opener is gone (its tab was replaced), or F6 moved to the other pane: focus the active
 * tab's editor, else the tab content of the focused pane.
 */
export function focusActiveTab(): void {
  const { workspaces, activeWorkspaceId } = useWorkspaces.getState();
  const w = workspaces.find((x) => x.id === activeWorkspaceId);
  if (w?.activeTabId && runEditorCommand(w.activeTabId, "focus")) return;
  const panel = w ? document.getElementById(tabPanelDomId(w.id, focusedPane(w))) : null;
  (panel ?? document.querySelector<HTMLElement>("[data-tab-content]"))?.focus();
}
