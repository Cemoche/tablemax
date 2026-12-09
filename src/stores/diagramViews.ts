import { create } from "zustand";
import type { DiagramModel, Point, Size, Viewport } from "../features/diagram/types";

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
}

export const DEFAULT_DIAGRAM_VIEW: DiagramView = { keysOnly: false, selected: null, viewport: null, layout: null };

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
}));
