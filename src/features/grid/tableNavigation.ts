// Foreign key navigation inside one table tab: the tab's object (workspaces), its view and
// its trail (gridViews) change together. Refused while changes are pending, row changes
// like a page change and structure changes too (they belong to the table shown):
// guardTableSwitch flags the tab with the reason.
import type { Filter, ObjectRef } from "../../lib/types";
import { type TrailEntry, useGridViews } from "../../stores/gridViews";
import { guardTableSwitch } from "../../stores/pendingChanges";
import { useWorkspaces } from "../../stores/workspaces";
import { pageFiltersKey } from "./usePagedTable";

/**
 * Shows `to` filtered by `filters` (page 0, no sort) in the tab, after pushing what the tab
 * shows now (`from` and its view) on the trail; the steps ahead are dropped, as a browser
 * does. False when refused.
 */
export function openReferenced(
  workspaceId: string,
  tabId: string,
  from: ObjectRef,
  to: ObjectRef,
  filters: Filter[],
): boolean {
  if (!guardTableSwitch(tabId)) return false;
  const views = useGridViews.getState();
  const trail = [...views.getTrail(tabId), { object: from, view: views.getView(tabId) }];
  jumped.set(tabId, pageFiltersKey(to, filters));
  useWorkspaces.getState().navigateTableTab(workspaceId, tabId, to, { page: 0, sort: null, filters }, trail);
  return true;
}

/**
 * Table tabs that just followed a foreign key, with the rows asked for (`pageFiltersKey`),
 * until a page of those rows is shown.
 */
const jumped = new Map<string, string>();

/**
 * True once, for the first page of the rows `openReferenced` asked for (`loaded`: the
 * `pageFiltersKey` of the page shown): that page then selects the referenced row when it
 * is the only one, so an open row details panel shows it (#44). A key referencing its own
 * table keeps the tab's view mounted, with the old page shown until the new one loads: that
 * one never takes the flag. Back, Forward and the breadcrumb restore a view as it was and
 * select nothing.
 */
export function takeJumpSelection(tabId: string, loaded: string | null): boolean {
  if (loaded === null || jumped.get(tabId) !== loaded) return false;
  jumped.delete(tabId);
  return true;
}

/** What the table tab shows now, as a trail entry (null for no such table tab). */
function shown(workspaceId: string, tabId: string): TrailEntry | null {
  const tab = useWorkspaces
    .getState()
    .workspaces.find((w) => w.id === workspaceId)
    ?.tabs.find((t) => t.id === tabId);
  return tab?.kind === "table" ? { object: tab.object, view: useGridViews.getState().getView(tabId) } : null;
}

/**
 * Goes back to trail entry `index`: its object and its exact view (filters, sort, page).
 * The entries after it and what the tab shows now become steps ahead, for Forward (#154).
 * False when there is no such entry or when refused.
 */
export function backTo(workspaceId: string, tabId: string, index: number): boolean {
  const views = useGridViews.getState();
  const trail = views.getTrail(tabId);
  const entry = trail[index];
  const now = shown(workspaceId, tabId);
  if (!entry || !now || !guardTableSwitch(tabId)) return false;
  jumped.delete(tabId);
  const ahead = [...views.getAhead(tabId), now, ...trail.slice(index + 1).reverse()];
  useWorkspaces.getState().navigateTableTab(workspaceId, tabId, entry.object, entry.view, trail.slice(0, index), ahead);
  return true;
}

/** One step back (Alt+←); false with an empty trail or when refused. */
export function back(workspaceId: string, tabId: string): boolean {
  return backTo(workspaceId, tabId, useGridViews.getState().getTrail(tabId).length - 1);
}

/**
 * One step forward (Alt+→): the table Back left last, with its view, what the tab shows now
 * going back on the trail. False with no step ahead or when refused.
 */
export function forward(workspaceId: string, tabId: string): boolean {
  const views = useGridViews.getState();
  const ahead = views.getAhead(tabId);
  const entry = ahead[ahead.length - 1];
  const now = shown(workspaceId, tabId);
  if (!entry || !now || !guardTableSwitch(tabId)) return false;
  jumped.delete(tabId);
  useWorkspaces
    .getState()
    .navigateTableTab(workspaceId, tabId, entry.object, entry.view, [...views.getTrail(tabId), now], ahead.slice(0, -1));
  return true;
}
