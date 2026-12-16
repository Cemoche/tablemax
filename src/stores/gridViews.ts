import { create } from "zustand";
import type { ColumnLayout } from "../lib/columnLayout";
import { registerPendingFlush } from "../lib/pendingFlush";
import type { Filter, FilterCombine, ObjectRef, SortDir } from "../lib/types";
import {
  clearPendingChanges,
  commitMerged,
  connectionOfKey,
  DELETED_CONNECTIONS_KEY,
  markConnectionDeleted,
  hasPendingChanges,
  noPendingChanges,
  onOtherWindowWrite,
  readStored,
  withDeletedConnections,
  withPendingChanges,
} from "./layoutSync";

export interface GridView {
  /** Pages of `pageSize` rows after `startOffset`. */
  page: number;
  sort: [string, SortDir] | null;
  /** Changing them goes back to the first row (usePagedTable.setFilters). */
  filters: Filter[];
  /** How `filters` are joined; absent = AND. */
  combine?: FilterCombine;
  /** The page size the tab latched (usePagedTable); absent = the current setting. */
  pageSize?: number;
  /** The limit chosen in the page popover: it replaces the page size setting for this tab. */
  limit?: number;
  /** The offset chosen in the page popover, where page 0 starts; absent = 0. */
  startOffset?: number;
}

/** A table a tab showed before following a foreign key, with its view at that moment. */
export interface TrailEntry {
  object: ObjectRef;
  view: GridView;
}

const DEFAULT_VIEW: GridView = { page: 0, sort: null, filters: [] };
const NO_TRAIL: TrailEntry[] = [];

interface GridViewsState {
  views: Record<string, GridView>;
  /** Per tab, the tables left by following foreign keys (oldest first). */
  trails: Record<string, TrailEntry[]>;
  /** Per tab, the tables Back left along the trail, for Forward (the next one last, #154). */
  ahead: Record<string, TrailEntry[]>;
  getView: (tabId: string) => GridView;
  setView: (tabId: string, patch: Partial<GridView>) => void;
  getTrail: (tabId: string) => TrailEntry[];
  getAhead: (tabId: string) => TrailEntry[];
  /**
   * Replaces the tab's view, trail and steps ahead at once (foreign key navigation, see
   * workspaces); a new step drops the steps ahead (`ahead` absent).
   */
  setNavigation: (tabId: string, view: GridView, trail: TrailEntry[], ahead?: TrailEntry[]) => void;
  /** Forgets the tab's view, trail and steps ahead. */
  dropView: (tabId: string) => void;
  /**
   * The table the tab shows had columns renamed (`renames`: old name to new name) and
   * dropped: its sort and filters follow a renamed column and go with a dropped one. A view
   * naming none of them is left as it is; a dropped filter goes back to the first page.
   */
  followColumns: (tabId: string, renames: Readonly<Record<string, string>>, dropped: readonly string[]) => void;
  /**
   * The table `from` was renamed `to`: the foreign key trails (and steps ahead) of the tabs
   * `tabIds` name it by its new name.
   */
  retargetTrails: (tabIds: readonly string[], from: ObjectRef, to: ObjectRef) => void;
  /**
   * Column widths, order and hidden columns per table (key: connection, database, schema,
   * table), kept across tabs and sessions (localStorage, COLUMN_LAYOUTS_KEY), least
   * recently changed first. Read them through `reconcileLayout`: the table's columns may
   * have changed since.
   */
  layouts: Record<string, ColumnLayout>;
  setLayout: (key: string, patch: Partial<ColumnLayout>) => void;
  /** Forgets one part of a table's layout (Reset positions: the order). */
  resetLayout: (key: string, part: keyof ColumnLayout) => void;
  /** Forgets a table's whole layout (Reset layout): its columns are sized and shown afresh. */
  dropLayout: (key: string) => void;
  /** The connection was deleted: its tables' layouts go with it, in every window's next write. */
  forgetConnectionLayouts: (connectionId: string) => void;
  /** The connection exists (again): this window no longer drops its layouts (`markConnectionsPresent`). */
  connectionPresent: (connectionId: string) => void;
}

const EMPTY_LAYOUT: ColumnLayout = { widths: {}, order: [], hidden: [] };

/**
 * Where the column layouts are kept between sessions (per machine, like the panel widths):
 * `{ v: 1, layouts: [[key, layout], …] }`, least recently changed first.
 */
export const COLUMN_LAYOUTS_KEY = "tablemax.columnLayouts";
/** At most this many tables keep a layout; past it the least recently changed are forgotten. */
export const MAX_LAYOUTS = 300;
/** A change is written this long after the last one (a drag reports a width per move). */
export const LAYOUT_SAVE_MS = 400;

const textItems = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x) => typeof x === "string") : []);

/** A stored layout's parts of the right shape (`reconcileLayout` checks them against the table). */
function layoutOf(v: unknown): ColumnLayout | null {
  if (typeof v !== "object" || v === null || Array.isArray(v)) return null;
  const o = v as Record<string, unknown>;
  const widths: Record<string, number> = {};
  if (typeof o.widths === "object" && o.widths !== null && !Array.isArray(o.widths)) {
    for (const [name, w] of Object.entries(o.widths)) {
      if (typeof w === "number" && Number.isFinite(w)) widths[name] = w;
    }
  }
  return { widths, order: textItems(o.order), hidden: textItems(o.hidden) };
}

/** The last `MAX_LAYOUTS` layouts of `layouts` (insertion order: least recently changed first). */
export function trimLayouts(layouts: Record<string, ColumnLayout>): Record<string, ColumnLayout> {
  const entries = Object.entries(layouts);
  return entries.length <= MAX_LAYOUTS ? layouts : Object.fromEntries(entries.slice(-MAX_LAYOUTS));
}

/** The layouts of a stored value; nothing when it is missing, foreign or broken. */
function parseLayouts(text: string | null): Record<string, ColumnLayout> {
  try {
    const raw = JSON.parse(text ?? "null") as unknown;
    if (typeof raw !== "object" || raw === null || (raw as { v?: unknown }).v !== 1) return {};
    const list = (raw as { layouts?: unknown }).layouts;
    if (!Array.isArray(list)) return {};
    const out: Record<string, ColumnLayout> = {};
    for (const entry of list) {
      if (!Array.isArray(entry) || typeof entry[0] !== "string") continue;
      const layout = layoutOf(entry[1]);
      if (layout) out[entry[0]] = layout;
    }
    return trimLayouts(out);
  } catch {
    return {};
  }
}

/** The layouts saved by the last sessions; nothing when the value is missing, foreign or broken. */
export function loadLayouts(): Record<string, ColumnLayout> {
  return parseLayouts(readStored(COLUMN_LAYOUTS_KEY) ?? null);
}

/**
 * What this window changed since its last write (see `layoutSync`): only those tables are
 * written over what the other windows stored.
 */
const pending = noPendingChanges();

/** `stored` with this window's pending changes, within the cap; `local` itself when equal. */
function merged(stored: Record<string, ColumnLayout>, local: Record<string, ColumnLayout>) {
  const out = withPendingChanges(new Map(Object.entries(stored)), new Map(Object.entries(local)), withDeletedConnections(pending));
  const kept = trimLayouts(Object.fromEntries(out));
  const keys = Object.keys(kept);
  const before = Object.keys(local);
  const same = keys.length === before.length && keys.every((k, i) => before[i] === k && local[k] === kept[k]);
  return same ? local : kept;
}

/** Writes this window's changes over the stored layouts; a failed write keeps them pending. */
function saveLayouts() {
  const local = useGridViews.getState().layouts;
  let layouts: Record<string, ColumnLayout>;
  try {
    layouts = commitMerged(COLUMN_LAYOUTS_KEY, (text) => {
      // Unreadable storage: this window's whole copy, as before (better than only its changes).
      const out = merged(text === undefined ? local : parseLayouts(text), local);
      return { text: JSON.stringify({ v: 1, layouts: Object.entries(out) }), result: out };
    });
  } catch {
    // Storage unavailable or full: the layouts only last for this session (the change stays
    // pending, so the next write tries it again).
    return;
  }
  clearPendingChanges(pending);
  if (layouts !== local) useGridViews.setState({ layouts });
}

/** `layouts` with `key` set to `layout` as the most recently changed one, within the cap. */
const touched = (layouts: Record<string, ColumnLayout>, key: string, layout: ColumnLayout) => {
  const rest = { ...layouts };
  delete rest[key];
  return trimLayouts({ ...rest, [key]: layout });
};

const omit = <T,>(r: Record<string, T>, key: string) => {
  const c = { ...r };
  delete c[key];
  return c;
};

/** Per-tab page/sort/filters and trail, kept outside the component so they survive tab switches. */
export const useGridViews = create<GridViewsState>((set, get) => ({
  views: {},
  trails: {},
  ahead: {},
  getView: (tabId) => get().views[tabId] ?? DEFAULT_VIEW,
  setView: (tabId, patch) =>
    set((s) => ({
      views: { ...s.views, [tabId]: { ...(s.views[tabId] ?? DEFAULT_VIEW), ...patch } },
    })),
  getTrail: (tabId) => get().trails[tabId] ?? NO_TRAIL,
  getAhead: (tabId) => get().ahead[tabId] ?? NO_TRAIL,
  setNavigation: (tabId, view, trail, ahead = NO_TRAIL) =>
    set((s) => ({
      views: { ...s.views, [tabId]: view },
      trails: { ...s.trails, [tabId]: trail },
      ahead: { ...s.ahead, [tabId]: ahead },
    })),
  dropView: (tabId) =>
    set((s) => {
      if (!(tabId in s.views) && !(tabId in s.trails) && !(tabId in s.ahead)) return s;
      return { views: omit(s.views, tabId), trails: omit(s.trails, tabId), ahead: omit(s.ahead, tabId) };
    }),
  followColumns: (tabId, renames, dropped) =>
    set((s) => {
      const view = s.views[tabId];
      if (!view) return s;
      // Own keys only: a column may be named `constructor`.
      const renamed = (column: string) =>
        Object.prototype.hasOwnProperty.call(renames, column) ? renames[column] : column;
      const gone = new Set(dropped);
      const sort = view.sort && (gone.has(view.sort[0]) ? null : ([renamed(view.sort[0]), view.sort[1]] as [string, SortDir]));
      // A filter on any column (`column: null`) names none.
      const filters = view.filters
        .filter((f) => f.column === null || !gone.has(f.column))
        .map((f) => (f.column === null || renamed(f.column) === f.column ? f : { ...f, column: renamed(f.column) }));
      const sameSort = JSON.stringify(sort) === JSON.stringify(view.sort);
      const sameFilters = JSON.stringify(filters) === JSON.stringify(view.filters);
      if (sameSort && sameFilters) return s;
      const lost = filters.length !== view.filters.length;
      const next: GridView = { ...view, sort, filters, ...(lost ? { page: 0 } : {}) };
      return { views: { ...s.views, [tabId]: next } };
    }),
  retargetTrails: (tabIds, from, to) =>
    set((s) => {
      const same = (o: ObjectRef) => o.schema === from.schema && o.name === from.name;
      const moved = (list: Record<string, TrailEntry[]>) => {
        let out = list;
        for (const id of tabIds) {
          const trail = list[id];
          if (!trail?.some((e) => same(e.object))) continue;
          if (out === list) out = { ...list };
          out[id] = trail.map((e) => (same(e.object) ? { ...e, object: to } : e));
        }
        return out;
      };
      const trails = moved(s.trails);
      const ahead = moved(s.ahead);
      return trails === s.trails && ahead === s.ahead ? s : { trails, ahead };
    }),
  layouts: loadLayouts(),
  setLayout: (key, patch) => {
    set((s) => ({ layouts: touched(s.layouts, key, { ...(s.layouts[key] ?? EMPTY_LAYOUT), ...patch }) }));
    changed(key);
  },
  resetLayout: (key, part) => {
    set((s) => ({
      layouts: touched(s.layouts, key, { ...(s.layouts[key] ?? EMPTY_LAYOUT), [part]: EMPTY_LAYOUT[part] }),
    }));
    changed(key);
  },
  dropLayout: (key) => {
    // Written even when this window has no copy: another window may have stored one.
    changed(key);
    set((s) => {
      if (!(key in s.layouts)) return s;
      return { layouts: omit(s.layouts, key) };
    });
  },
  forgetConnectionLayouts: (connectionId) => {
    markConnectionDeleted(connectionId);
    pending.connections.add(connectionId);
    scheduleSave();
    set((s) => {
      const gone = Object.keys(s.layouts).filter((k) => connectionOfKey(k) === connectionId);
      if (gone.length === 0) return s;
      const layouts = { ...s.layouts };
      for (const k of gone) delete layouts[k];
      return { layouts };
    });
  },
  connectionPresent: (connectionId) => {
    pending.connections.delete(connectionId);
  },
}));

// The layouts outlive the session: written a moment after they change, right away when the
// window is about to close (the close gate flushes the pending writes before it lets the
// window go) or when the page goes away, with a write still waiting.
let saveTimer: ReturnType<typeof setTimeout> | null = null;
function scheduleSave() {
  if (saveTimer !== null) clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    saveTimer = null;
    saveLayouts();
  }, LAYOUT_SAVE_MS);
}
function changed(key: string) {
  pending.keys.add(key);
  scheduleSave();
}
/** Writes a waiting change now (the window closes; tests). */
export const flushLayouts = () => {
  if (saveTimer !== null) {
    clearTimeout(saveTimer);
    saveTimer = null;
  }
  if (hasPendingChanges(pending)) saveLayouts();
};
registerPendingFlush(flushLayouts);
if (typeof window !== "undefined") window.addEventListener("pagehide", flushLayouts);
// Another window wrote: take in its tables, keeping what this one has not written yet.
onOtherWindowWrite(COLUMN_LAYOUTS_KEY, (text) => {
  const local = useGridViews.getState().layouts;
  const layouts = merged(parseLayouts(text), local);
  if (layouts !== local) useGridViews.setState({ layouts });
});
// A connection was deleted elsewhere: drop its tables here too, and what this window changed of them.
onOtherWindowWrite(DELETED_CONNECTIONS_KEY, () => {
  const local = useGridViews.getState().layouts;
  const layouts = merged(parseLayouts(readStored(COLUMN_LAYOUTS_KEY) ?? null), local);
  if (layouts !== local) useGridViews.setState({ layouts });
});
