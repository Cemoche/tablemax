import type { PaneIndex } from "../../stores/workspaces";

/**
 * DOM ids that tie the tab bar to the tab content: each tab is `tabDomId`, and the content
 * of a pane's active tab is the tabpanel `tabPanelDomId` that tab controls (one workspace
 * view is shown at a time; a split workspace has one panel per pane, inside its pane
 * `paneDomId`, which the split separator controls).
 */
export const tabDomId = (wsId: string, tabId: string) => `tab-${wsId}-${tabId}`;
export const tabPanelDomId = (wsId: string, pane: PaneIndex) => `tabpanel-${wsId}-${pane}`;
export const paneDomId = (wsId: string, pane: PaneIndex) => `pane-${wsId}-${pane}`;
/** The attribute of a pane's root that holds its index (PaneView's `data-pane`). */
export const PANE_ATTR = "data-pane";
