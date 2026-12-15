import { create } from "zustand";
import * as ipc from "../lib/ipc";
import type { SavedQuery } from "../lib/types";
import { useChrome } from "./chrome";
import { useWorkspaces } from "./workspaces";

/**
 * Saved queries per connection (files managed by the backend, Plan 4 Task 8). Every
 * mutation goes through the backend first (it validates the name and confines the file
 * to the connection's folder), then the linked query tabs follow and the list reloads.
 * Failures reject with the backend's AppError for the caller to show.
 */
interface SavedQueriesState {
  /** Connection id -> saved queries, as last listed. */
  lists: Record<string, SavedQuery[]>;
  load: (connectionId: string) => Promise<void>;
  /** Writes `sql` as `name` and links the tab to it (its title becomes `name`). */
  saveTab: (wsId: string, tabId: string, name: string, sql: string) => Promise<void>;
  rename: (connectionId: string, from: string, to: string) => Promise<void>;
  remove: (connectionId: string, name: string) => Promise<void>;
  /**
   * Activates the tab linked to `name`, else reads it into a new linked tab (on a disconnected
   * workspace, once connected: #371); `run` runs it.
   */
  open: (wsId: string, name: string, opts?: { run?: boolean }) => Promise<void>;
}

/** Patches every query tab of `connectionId` linked to `name`. */
function patchLinked(
  connectionId: string,
  name: string,
  patch: (title: string) => Partial<{ title: string; savedName: string | null; savedSql: string | null }>,
) {
  const st = useWorkspaces.getState();
  for (const w of st.workspaces) {
    if (w.connectionId !== connectionId) continue;
    for (const t of w.tabs) {
      if (t.kind === "query" && t.savedName === name) st.updateTab(w.id, t.id, patch(t.title));
    }
  }
}

export const useSavedQueries = create<SavedQueriesState>((set, get) => ({
  lists: {},

  load: async (connectionId) => {
    const list = await ipc.savedQueriesList(connectionId);
    set((s) => ({ lists: { ...s.lists, [connectionId]: Array.isArray(list) ? list : [] } }));
  },

  saveTab: async (wsId, tabId, name, sql) => {
    const ws = useWorkspaces.getState().workspaces.find((w) => w.id === wsId);
    if (!ws) return;
    await ipc.savedQueryWrite(ws.connectionId, name, sql);
    useWorkspaces.getState().updateTab(wsId, tabId, { title: name, savedName: name, savedSql: sql });
    await get().load(ws.connectionId).catch(() => {});
  },

  rename: async (connectionId, from, to) => {
    await ipc.savedQueryRename(connectionId, from, to);
    // A tab still titled after the query follows the new name.
    patchLinked(connectionId, from, (title) => (title === from ? { title: to, savedName: to } : { savedName: to }));
    await get().load(connectionId).catch(() => {});
  },

  remove: async (connectionId, name) => {
    await ipc.savedQueryDelete(connectionId, name);
    // The tabs keep their text and title, they are just no longer linked.
    patchLinked(connectionId, name, () => ({ savedName: null, savedSql: null }));
    await get().load(connectionId).catch(() => {});
  },

  open: async (wsId, name, opts) => {
    const ws = useWorkspaces.getState().workspaces.find((w) => w.id === wsId);
    if (!ws) return;
    const linked = ws.tabs.find((t) => t.kind === "query" && t.savedName === name);
    if (linked) {
      // Disconnected (#667): activating the tab would connect at once, and Run would then run
      // it unasked. Same offer as a new tab (#371); accepted, it shows the tab and runs it
      // (through the tab's normal Run, safe mode included) only for Run; declined, nothing.
      if (ws.status === "disconnected") {
        useWorkspaces.getState().requestQueryTab(wsId, { sql: linked.kind === "query" ? linked.sql : undefined, savedName: name, run: opts?.run });
        return;
      }
      useWorkspaces.getState().activateTab(wsId, linked.id);
      if (opts?.run) useChrome.getState().requestRun(linked.id);
      return;
    }
    const sql = await ipc.savedQueryRead(ws.connectionId, name);
    // A disconnected workspace offers to connect first (#371): the tab opens (and runs) after.
    useWorkspaces.getState().requestQueryTab(wsId, { sql, savedName: name, run: opts?.run });
  },
}));
