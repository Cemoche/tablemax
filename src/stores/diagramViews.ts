import { create } from "zustand";
import type { DiagramModel, Point, Size, Viewport } from "../features/diagram/types";
import { persistedWidth } from "../lib/persistedWidth";

/** The tables' places for one model: what the layout gave, with the user's moves. */
export interface DiagramLayoutEntry {
  /** The model it was laid out for (one graph read, one "Keys only" choice). */
  model: DiagramModel;
  /** The fonts the sizes were measured in. */
  fonts: string;
  sizes: Map<string, Size>;
  /** By table id; no prototype, since a table may be called `__proto__` (#487). */
  positions: Record<string, Point>;
  /** What a run took from a saved layout and placed itself, to say once (the tab clears it). */
  notice?: { placed: number; separated: number } | null;
}

/** What a diagram tab shows besides its graph (`useDiagramGraphs`), kept across tab switches. */
export interface DiagramView {
  /** Only the primary and foreign key columns. */
  keysOnly: boolean;
  /** The selected table's id. */
  selected: string | null;
  /** Where the view is; null: fit the diagram when it is next shown. */
  viewport: Viewport | null;
  /** The last layout; replaced when the model changes (a reread, "Keys only"). */
  layout: DiagramLayoutEntry | null;
  /** Every table, or only `focus` and the tables `depth` links away from it (Task 11). */
  mode: "all" | "neighbours";
  depth: 1 | 2;
  /** The table the neighbours view is about. */
  focus: string | null;
  /** The find field's text: the panel's list is filtered by it and the canvas marks its matches. */
  query: string;
  /** The neighbours view's own layout and view: in memory only, never saved. */
  neighbourLayout: DiagramLayoutEntry | null;
  neighbourViewport: Viewport | null;
  /** A table to bring to the middle of the view once the canvas shows it (then null). */
  center: string | null;
  /** Text handed to the find field, which takes the focus (Task 12: letters typed on the canvas). */
  findRequest: { text: string; n: number } | null;
}

export const DEFAULT_DIAGRAM_VIEW: DiagramView = {
  keysOnly: false,
  selected: null,
  viewport: null,
  layout: null,
  mode: "all",
  depth: 1,
  focus: null,
  query: "",
  neighbourLayout: null,
  neighbourViewport: null,
  center: null,
  findRequest: null,
};

/** Whether the "Tables" panel is shown, kept per machine ("0" / "1"; unreadable: shown). */
export const DIAGRAM_PANEL_KEY = "tablemax.diagramPanel";
export const DIAGRAM_PANEL_WIDTH_KEY = "tablemax.diagramPanelWidth";
export const DIAGRAM_PANEL_DEFAULT = 280;
export const DIAGRAM_PANEL_MIN = 200;
export const DIAGRAM_PANEL_MAX = 640;
const panelWidth = persistedWidth(DIAGRAM_PANEL_WIDTH_KEY, DIAGRAM_PANEL_DEFAULT, DIAGRAM_PANEL_MIN, DIAGRAM_PANEL_MAX);

/** The panel as the last session left it; storage unavailable: shown, at its default width. */
export function loadDiagramPanel(): { shown: boolean; width: number } {
  let shown = true;
  try {
    shown = localStorage.getItem(DIAGRAM_PANEL_KEY) !== "0";
  } catch {
    // Unreadable storage: the panel is shown.
  }
  return { shown, width: panelWidth.load() };
}

interface DiagramViewsState {
  /** By tab id. */
  views: Map<string, DiagramView>;
  getView: (tabId: string) => DiagramView;
  /** Sets a tab's view, creating it (the tab's first layout). */
  setView: (tabId: string, patch: Partial<DiagramView>) => void;
  /**
   * Changes a view the tab already has, and nothing for a tab without one: a tab closed (its
   * view dropped) whose canvas reports its view while it unmounts must not get it back.
   */
  patchView: (tabId: string, patch: Partial<DiagramView>) => void;
  /** Forgets a tab's view (the workspaces store calls it when the tab or its workspace closes). */
  dropView: (tabId: string) => void;
  /**
   * Selects `name` and brings it to the middle of the view; with `neighbours`, shows only it and
   * its neighbours (`focus`). Creates the tab's view ("Show in Diagram" on a tab just opened).
   */
  focusTable: (tabId: string, name: string, neighbours: boolean) => void;
  /** Hands `text` to the tab's find field (a tab with a view only). */
  requestFind: (tabId: string, text: string) => void;
  /** The "Tables" panel, the same for every diagram tab. */
  panel: { shown: boolean; width: number };
  setPanelShown: (shown: boolean) => void;
  /** Clamps and applies (every move of a drag). */
  setPanelWidth: (px: number) => void;
  /** Saves the width for the next start (the end of a drag or a key press). */
  savePanelWidth: () => void;
}

/**
 * Per diagram tab: its "Keys only" choice, its selection, where its view is and its layout.
 * Outside the component, so a tab switch (which unmounts the tab) and "Open Data" then back
 * neither lay the diagram out again nor move the view. Memory only: never in the session
 * snapshot (saved positions are Task 10's `diagramLayouts`).
 */
export const useDiagramViews = create<DiagramViewsState>((set, get) => ({
  views: new Map(),
  getView: (tabId) => get().views.get(tabId) ?? DEFAULT_DIAGRAM_VIEW,
  setView: (tabId, patch) =>
    set((s) => {
      const views = new Map(s.views);
      views.set(tabId, { ...(s.views.get(tabId) ?? DEFAULT_DIAGRAM_VIEW), ...patch });
      return { views };
    }),
  patchView: (tabId, patch) =>
    set((s) => {
      const view = s.views.get(tabId);
      if (!view) return s;
      const views = new Map(s.views);
      views.set(tabId, { ...view, ...patch });
      return { views };
    }),
  dropView: (tabId) =>
    set((s) => {
      if (!s.views.has(tabId)) return s;
      const views = new Map(s.views);
      views.delete(tabId);
      return { views };
    }),
  focusTable: (tabId, name, neighbours) =>
    get().setView(tabId, {
      selected: name,
      center: name,
      ...(neighbours ? { mode: "neighbours" as const, focus: name } : {}),
    }),
  requestFind: (tabId, text) => {
    const view = get().views.get(tabId);
    if (view) get().patchView(tabId, { findRequest: { text, n: (view.findRequest?.n ?? 0) + 1 } });
  },
  panel: loadDiagramPanel(),
  setPanelShown: (shown) => {
    set((s) => ({ panel: { ...s.panel, shown } }));
    try {
      localStorage.setItem(DIAGRAM_PANEL_KEY, shown ? "1" : "0");
    } catch {
      // Storage unavailable: the choice lasts for this session.
    }
  },
  setPanelWidth: (px) => set((s) => ({ panel: { ...s.panel, width: panelWidth.clamp(px) } })),
  savePanelWidth: () => panelWidth.save(get().panel.width),
}));
