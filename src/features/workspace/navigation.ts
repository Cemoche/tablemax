// Back / forward in a workspace (spec §5.3, Alt+← / Alt+→, and the tab bar's arrows): a table
// tab showing its rows first goes back along its foreign key trail, and forward through the
// steps Back left (#154), then the workspace's history of visited tabs (stores/workspaces).
import { useAction } from "../../lib/keymap";
import { useChrome } from "../../stores/chrome";
import { useGridViews } from "../../stores/gridViews";
import { type Workspace, canNavigate, useWorkspaces } from "../../stores/workspaces";
import { back, forward } from "../grid/tableNavigation";

type Steps = Record<string, unknown[]>;

/**
 * The active table tab whose foreign key steps (`steps`: its trail for Back, its steps ahead
 * for Forward) the move would follow, or null.
 */
function stepTab(w: Workspace, steps: Steps, views: Record<string, string>): string | null {
  const tab = w.tabs.find((t) => t.id === w.activeTabId);
  if (tab?.kind !== "table" || (views[tab.id] ?? "data") !== "data") return null;
  return (steps[tab.id]?.length ?? 0) > 0 ? tab.id : null;
}

/** Goes one step back: the trail of the table shown, else the previous tab visited. */
export function goBack(wsId: string): void {
  const w = useWorkspaces.getState().workspaces.find((x) => x.id === wsId);
  if (!w) return;
  const tabId = stepTab(w, useGridViews.getState().trails, useChrome.getState().tableViews);
  // A trail step refused (pending changes) flags the tab; it does not skip to another tab.
  if (tabId) back(wsId, tabId);
  else useWorkspaces.getState().navigate(wsId, -1);
}

/** Goes one step forward: a foreign key step Back undid in the table shown, else the next tab visited. */
export function goForward(wsId: string): void {
  const w = useWorkspaces.getState().workspaces.find((x) => x.id === wsId);
  if (!w) return;
  const tabId = stepTab(w, useGridViews.getState().ahead, useChrome.getState().tableViews);
  if (tabId) forward(wsId, tabId);
  else useWorkspaces.getState().navigate(wsId, 1);
}

function can(w: Workspace, trails: Steps, ahead: Steps, views: Record<string, string>) {
  return {
    back: stepTab(w, trails, views) !== null || canNavigate(w, -1),
    forward: stepTab(w, ahead, views) !== null || canNavigate(w, 1),
  };
}

/** Can the workspace go back / forward now? (The palette's entries.) */
export function canGo(w: Workspace): { back: boolean; forward: boolean } {
  const { trails, ahead } = useGridViews.getState();
  return can(w, trails, ahead, useChrome.getState().tableViews);
}

/** Can the workspace go back / forward? Re-renders when the trail or the view changes. */
export function useCanNavigate(w: Workspace): { back: boolean; forward: boolean } {
  const trails = useGridViews((s) => s.trails);
  const ahead = useGridViews((s) => s.ahead);
  const views = useChrome((s) => s.tableViews);
  return can(w, trails, ahead, views);
}

/**
 * Binds `nav.back` / `nav.forward` for the workspace: not while typing in a field or the SQL
 * editor (Alt+arrows move the caret there), in the capture phase so the grid does not take
 * them first.
 */
export function useNavigationShortcuts(wsId: string, enabled: boolean): void {
  const opts = { capture: true, stopPropagation: true, skipInEditable: true, enabled };
  useAction("nav.back", () => goBack(wsId), opts);
  useAction("nav.forward", () => goForward(wsId), opts);
}
