import { strings } from "../../lib/strings";
import type { ObjectRef } from "../../lib/types";
import {
  type PaneIndex,
  type Tab,
  type Workspace,
  capabilitiesOf,
  focusedPane,
  paneMru,
  paneTabs,
} from "../../stores/workspaces";
import { keyLabel } from "../keys/keyLabel";

/**
 * The title a tab is SHOWN with (tab bar, its tooltip and close button, tab switcher, tab
 * list, palette). The store keeps `title === object.name` for a tab nobody renamed, and in a
 * key-value workspace that name is a whole Redis key: any bytes, megabytes at worst. Such a
 * tab is shown by the key's label (`keyLabel`: invisible and reordering characters as
 * `\xHH`, a long name cut with its length and a fingerprint), never by the raw name. A tab
 * the user renamed, and every tab of another kind of workspace, keeps its title.
 */
export function tabTitle(t: Tab, w: Pick<Workspace, "capabilities" | "dialect" | "kind">): string {
  if (t.kind === "table" && t.title === t.object.name && capabilitiesOf(w).keyValue) {
    return keyLabel(t.title);
  }
  return t.title;
}

export const tabKindLabel = (t: Tab) => strings.workspace.tabKind[t.kind];
/** The schema a tab shows (a table's, a diagram's); "" for a tab without one. */
export const tabSchema = (t: Tab) =>
  t.kind === "table" ? (t.object.schema ?? "") : t.kind === "diagram" ? t.schema : "";

/** A table as a message names it: `schema.name`, the name alone without a schema (or SQLite's `main`). */
export const tableLabel = (o: ObjectRef) => (o.schema && o.schema !== "main" ? `${o.schema}.${o.name}` : o.name);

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
