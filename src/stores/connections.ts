import { create } from "zustand";
import * as ipc from "../lib/ipc";
import type { ConnectionConfig } from "../lib/types";
import { useDiagramLayouts } from "./diagramLayouts";
import { useGridViews } from "./gridViews";
import { markConnectionsPresent } from "./layoutSync";

/** These connections exist: a deletion recorded for one of them (same id created again) no longer applies. */
function present(ids: readonly string[]) {
  markConnectionsPresent(ids);
  for (const id of ids) {
    useDiagramLayouts.getState().connectionPresent(id);
    useGridViews.getState().connectionPresent(id);
  }
}

const byName = (a: ConnectionConfig, b: ConnectionConfig) =>
  a.name.localeCompare(b.name, undefined, { sensitivity: "base" }) || a.id.localeCompare(b.id);

interface ConnectionsState {
  items: ConnectionConfig[];
  load: () => Promise<void>;
  save: (
    cfg: ConnectionConfig,
    password: string | null,
    sshSecret?: string | null,
  ) => Promise<ConnectionConfig>;
  remove: (id: string) => Promise<void>;
}

export const useConnections = create<ConnectionsState>((set, get) => ({
  items: [],
  load: async () => {
    const list = await ipc.connectionsList();
    present(list.map((c) => c.id));
    set({ items: [...list].sort(byName) });
  },
  save: async (cfg, password, sshSecret = null) => {
    const saved = await ipc.connectionSave(cfg, password, sshSecret);
    present([saved.id]);
    set({ items: [...get().items.filter((c) => c.id !== saved.id), saved].sort(byName) });
    return saved;
  },
  remove: async (id) => {
    await ipc.connectionDelete(id);
    set({ items: get().items.filter((c) => c.id !== id) });
    // Its ER diagrams' saved positions and its tables' column layouts name its tables: they go with it.
    useDiagramLayouts.getState().forgetConnection(id);
    useGridViews.getState().forgetConnectionLayouts(id);
  },
}));
