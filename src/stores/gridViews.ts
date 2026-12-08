import { create } from "zustand";
import type { ColumnLayout } from "../lib/columnLayout";
import type { Filter, FilterCombine, ObjectRef, SortDir } from "../lib/types";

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

/** The layouts saved by the last sessions; nothing when the value is missing, foreign or broken. */
export function loadLayouts(): Record<string, ColumnLayout> {
  try {
    const raw = JSON.parse(localStorage.getItem(COLUMN_LAYOUTS_KEY) ?? "null") as unknown;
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

function saveLayouts(layouts: Record<string, ColumnLayout>) {
  try {
    localStorage.setItem(COLUMN_LAYOUTS_KEY, JSON.stringify({ v: 1, layouts: Object.entries(layouts) }));
  } catch {
    // Storage unavailable or full: the layouts only last for this session.
  }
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
  layouts: loadLayouts(),
  setLayout: (key, patch) =>
    set((s) => ({ layouts: touched(s.layouts, key, { ...(s.layouts[key] ?? EMPTY_LAYOUT), ...patch }) })),
  resetLayout: (key, part) =>
    set((s) => ({
      layouts: touched(s.layouts, key, { ...(s.layouts[key] ?? EMPTY_LAYOUT), [part]: EMPTY_LAYOUT[part] }),
    })),
  dropLayout: (key) =>
    set((s) => {
      if (!(key in s.layouts)) return s;
      return { layouts: omit(s.layouts, key) };
    }),
}));

// The layouts outlive the session: written a moment after they change, and right away
// when the page goes away (the window closes) with a write still waiting.
let saveTimer: ReturnType<typeof setTimeout> | null = null;
/** Writes a waiting change now (the page goes away; tests). */
export const flushLayouts = () => {
  if (saveTimer === null) return;
  clearTimeout(saveTimer);
  saveTimer = null;
  saveLayouts(useGridViews.getState().layouts);
};
useGridViews.subscribe((s, prev) => {
  if (s.layouts === prev.layouts) return;
  if (saveTimer !== null) clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    saveTimer = null;
    saveLayouts(useGridViews.getState().layouts);
  }, LAYOUT_SAVE_MS);
});
if (typeof window !== "undefined") window.addEventListener("pagehide", flushLayouts);
