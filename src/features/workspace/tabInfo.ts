import { strings } from "../../lib/strings";
import { type PaneIndex, type Tab, type Workspace, focusedPane, paneMru, paneTabs } from "../../stores/workspaces";

export const tabKindLabel = (t: Tab) => strings.workspace.tabKind[t.kind];
export const tabSchema = (t: Tab) => (t.kind === "table" ? (t.object.schema ?? "") : "");

/**
 * The tabs of `pane` (default: the focused one, where Ctrl+Tab and the palette's Next /
 * Previous tab stay) in most-recently-used order; tabs missing from `mru` go last, in bar order.
 */
export function tabsByMru(w: Workspace, pane: PaneIndex = focusedPane(w)): Tab[] {
  const tabs = paneTabs(w, pane);
  const byId = new Map(tabs.map((t) => [t.id, t]));
  const ordered = paneMru(w, pane).flatMap((id) => byId.get(id) ?? []);
  const seen = new Set(ordered.map((t) => t.id));
  return [...ordered, ...tabs.filter((t) => !seen.has(t.id))];
}
