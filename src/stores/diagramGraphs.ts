import { create } from "zustand";
import type { AppError, SchemaGraph } from "../lib/types";

/** How the last read of a diagram tab ended, and the last graph it read. */
export interface DiagramGraph {
  /** The workspace and schema it belongs to (`useSchemaGraph`): under another key it is not shown. */
  key: string;
  /** The last graph read, already bounded (`boundedGraph`); kept after a reread that failed. */
  graph: SchemaGraph | null;
  /** Why the last read failed (null: it did not). */
  error: AppError | null;
  /** The last read was cancelled. */
  cancelled: boolean;
}

interface DiagramGraphsState {
  /** By tab id. A tab without an entry has read nothing yet. */
  tabs: Record<string, DiagramGraph>;
  put: (tabId: string, entry: DiagramGraph) => void;
  /** Forgets a tab's graph (the workspaces store calls it when the tab or its workspace closes). */
  drop: (tabId: string) => void;
}

/**
 * Per-diagram-tab read state, outside the component so it survives tab switches: only the
 * active tab of a pane is mounted, and coming back to a diagram must not read its schema
 * again. Memory only: never part of the session (a restored tab reads its schema once its
 * workspace is connected).
 */
export const useDiagramGraphs = create<DiagramGraphsState>((set) => ({
  tabs: {},
  put: (tabId, entry) => set((s) => ({ tabs: { ...s.tabs, [tabId]: entry } })),
  drop: (tabId) =>
    set((s) => {
      if (!(tabId in s.tabs)) return s;
      const tabs = { ...s.tabs };
      delete tabs[tabId];
      return { tabs };
    }),
}));
