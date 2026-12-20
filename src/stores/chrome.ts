import { useEffect, useRef } from "react";
import { create } from "zustand";
import { persistedWidth } from "../lib/persistedWidth";
import { useSyncRef } from "../lib/useSyncRef";

/** What a toolbar button asks the command palette to show. */
/** A section of the settings dialog that another screen can ask for. */
export type SettingsSectionRequest = "backupTools";

export interface PaletteRequest {
  kind: "all" | "database";
  /** Bumped per request, so the same kind twice opens twice. */
  seq: number;
}

/** Spec §5.2: the row details panel is 280 px wide by default, never under 240. */
export const ROW_DETAILS_DEFAULT = 280;
export const ROW_DETAILS_MIN = 240;
export const ROW_DETAILS_MAX = 720;
/** The width is a per-machine convenience, like the sidebar's. */
export const ROW_DETAILS_WIDTH_KEY = "tablemax.rowDetailsWidth";

const rowDetailsWidth = persistedWidth(ROW_DETAILS_WIDTH_KEY, ROW_DETAILS_DEFAULT, ROW_DETAILS_MIN, ROW_DETAILS_MAX);
export const clampRowDetailsWidth = rowDetailsWidth.clamp;
/** The width saved by the last session, or the default. */
export const loadRowDetailsWidth = rowDetailsWidth.load;

/** Whether the panel is open is kept per machine too, as TablePlus keeps its right panel (#156). */
export const ROW_DETAILS_OPEN_KEY = "tablemax.rowDetailsOpen";

/** The open state the last session left ("1" / "0"); closed when unknown or unreadable. */
function loadRowDetailsOpen(): boolean {
  try {
    return localStorage.getItem(ROW_DETAILS_OPEN_KEY) === "1";
  } catch {
    return false;
  }
}

/** Saves the open state and returns it; a storage failure only loses it for the next start. */
function savedRowDetailsOpen(open: boolean): boolean {
  try {
    localStorage.setItem(ROW_DETAILS_OPEN_KEY, open ? "1" : "0");
  } catch {
    // Storage unavailable: the state only lasts for this session.
  }
  return open;
}

/**
 * Requests from the window's toolbar (features/chrome) to the parts that own the state:
 * the table tab (row details, page reload), its pending changes panel (Preview), the
 * sidebar (reload) and the command palette. Counters are bumped per request; a component
 * acts on a change, never on the value it mounted with.
 */
interface ChromeState {
  /**
   * The row details panel is shown (one switch for the window, like the toolbar button that
   * reads it): every table tab showing its rows shows it, so it stays open across tab and
   * workspace switches (#79), and is saved for the next start (#156).
   */
  rowDetailsOpen: boolean;
  toggleRowDetails: () => void;
  setRowDetails: (open: boolean) => void;
  /** The panel's width (px), saved for the next start by `saveRowDetailsWidth`. */
  rowDetailsWidth: number;
  /** Clamps and applies (a drag calls it on every move). */
  setRowDetailsWidth: (px: number) => void;
  /** Saves the width (once, at the end of a drag or a key press). */
  saveRowDetailsWidth: () => void;
  /** Reload requests: a workspace id (its sidebar) or a table tab id (its page). */
  reloads: Record<string, number>;
  requestReload: (id: string) => void;
  /** Requests to show a table tab's pending changes and their SQL. */
  previews: Record<string, number>;
  requestPreview: (tabId: string) => void;
  /** The palette's Export Table…: the table tab opens the export window on its rows. */
  exports: Record<string, number>;
  requestExport: (tabId: string) => void;
  /**
   * The palette's Discard changes (#154): the toolbar asks first, as for the shortcut.
   * One counter for the window, so a tab switch never reads as a request.
   */
  discardRequest: { tabId: string; seq: number } | null;
  requestDiscard: (tabId: string) => void;
  paletteRequest: PaletteRequest | null;
  requestPalette: (kind: PaletteRequest["kind"]) => void;
  /** The frameless window is maximized (Restore label, no resize grips). */
  maximized: boolean;
  setMaximized: (maximized: boolean) => void;
  /**
   * The window is in full screen. Followed only under the macOS traffic lights, which full
   * screen hides: the toolbar takes back their room (`hasTrafficLights`).
   */
  fullscreen: boolean;
  setFullscreen: (fullscreen: boolean) => void;
  /** Requests to open the settings dialog (the sidebar's gear; App owns the dialog). */
  settingsRequest: number;
  /** The section the last request asked for (null: the dialog's first one). */
  settingsSection: SettingsSectionRequest | null;
  requestSettings: (section?: SettingsSectionRequest) => void;
  /**
   * Requests to open the Process List of the workspace on screen (the palette's action;
   * WorkspaceView owns the dialog and decides whether its connection has one).
   */
  processListRequest: number;
  requestProcessList: () => void;
  /**
   * The workspace whose view is on screen and would answer `requestProcessList` (connected,
   * its connection lists its processes); null behind the connection list. The palette lists
   * the action for that workspace only.
   */
  processListHost: string | null;
  /** WorkspaceView offers while it can show the Process List; withdrawing drops `workspaceId`'s own offer only. */
  setProcessListHost: (workspaceId: string, hosting: boolean) => void;
  /** Bumped when a run of a connection ended: its sidebar History reloads. */
  historyBumps: Record<string, number>;
  bumpHistory: (connectionId: string) => void;
  /**
   * The last request to open Users and Privileges, for one workspace (the palette's action).
   * The WorkspaceView of that workspace owns the dialog and answers a new `seq` only.
   */
  usersRequest: { workspaceId: string; seq: number } | null;
  requestUsers: (workspaceId: string) => void;
  /**
   * The workspace whose view is on screen and would answer `requestUsers` (connected, its
   * connection reads users); null behind the connection list. The palette lists the action
   * for that workspace only: an action nobody would answer is not listed.
   */
  usersHost: string | null;
  /** WorkspaceView offers while it can show the dialog; withdrawing drops `workspaceId`'s own offer only. */
  setUsersHost: (workspaceId: string, hosting: boolean) => void;
  /**
   * The last request to open the backup window (backup plan, Task 11) for one workspace (the
   * palette's and the sidebar's Back Up Database…, Task 12). The WorkspaceView of that
   * workspace owns the window and answers a new `seq` only, when its connection can back up.
   */
  backupRequest: { workspaceId: string; seq: number } | null;
  requestBackup: (workspaceId: string) => void;
  /**
   * One-shot requests to a SQL tab, consumed by the tab (also when it mounts after the
   * request, e.g. a tab just opened): run all of it, insert text at the cursor.
   */
  runRequests: Record<string, number>;
  requestRun: (tabId: string) => void;
  takeRun: (tabId: string) => boolean;
  editorInserts: Record<string, string>;
  requestInsert: (tabId: string, sql: string) => void;
  takeInsert: (tabId: string) => string | null;
  /**
   * The view each table tab shows (absent: Data). Kept here, not in the tab's component:
   * only the active tab of the active workspace is mounted, so a tab or workspace switch
   * unmounts it. Set by the tab's switch and by the sidebar's "Open structure"; dropped
   * when the tab closes (workspaces).
   */
  tableViews: Record<string, "data" | "structure" | "index">;
  setTableView: (tabId: string, view: "data" | "structure" | "index") => void;
  /**
   * Drops what the maps keep for a tab or a workspace that closed (its view, its reload,
   * preview, run and insert requests), so they do not pile up for the session (#153).
   * Called by the workspaces store when a tab or workspace goes.
   */
  forget: (id: string) => void;
}

const bump = (m: Record<string, number>, id: string) => ({ ...m, [id]: (m[id] ?? 0) + 1 });

const omit = <T,>(m: Record<string, T>, id: string): Record<string, T> => {
  const c = { ...m };
  delete c[id];
  return c;
};

/** `m` without `id`; `m` itself when it has no such key (no new object, no re-render). */
const without = <T,>(m: Record<string, T>, id: string): Record<string, T> => (id in m ? omit(m, id) : m);

export const useChrome = create<ChromeState>((set, get) => ({
  rowDetailsOpen: loadRowDetailsOpen(),
  toggleRowDetails: () => set((s) => ({ rowDetailsOpen: savedRowDetailsOpen(!s.rowDetailsOpen) })),
  setRowDetails: (open) => set({ rowDetailsOpen: savedRowDetailsOpen(open) }),
  rowDetailsWidth: loadRowDetailsWidth(),
  setRowDetailsWidth: (px) => set({ rowDetailsWidth: clampRowDetailsWidth(px) }),
  saveRowDetailsWidth: () => rowDetailsWidth.save(get().rowDetailsWidth),
  reloads: {},
  requestReload: (id) => set((s) => ({ reloads: bump(s.reloads, id) })),
  previews: {},
  requestPreview: (tabId) => set((s) => ({ previews: bump(s.previews, tabId) })),
  exports: {},
  requestExport: (tabId) => set((s) => ({ exports: bump(s.exports, tabId) })),
  discardRequest: null,
  requestDiscard: (tabId) => set((s) => ({ discardRequest: { tabId, seq: (s.discardRequest?.seq ?? 0) + 1 } })),
  paletteRequest: null,
  requestPalette: (kind) => set((s) => ({ paletteRequest: { kind, seq: (s.paletteRequest?.seq ?? 0) + 1 } })),
  maximized: false,
  setMaximized: (maximized) => set({ maximized }),
  fullscreen: false,
  setFullscreen: (fullscreen) => set({ fullscreen }),
  settingsRequest: 0,
  settingsSection: null,
  requestSettings: (section) =>
    set((s) => ({ settingsRequest: s.settingsRequest + 1, settingsSection: section ?? null })),
  processListRequest: 0,
  requestProcessList: () => set((s) => ({ processListRequest: s.processListRequest + 1 })),
  processListHost: null,
  setProcessListHost: (workspaceId, hosting) =>
    set((s) => {
      if (hosting) return s.processListHost === workspaceId ? s : { processListHost: workspaceId };
      // Another view that took over since keeps its offer.
      return s.processListHost === workspaceId ? { processListHost: null } : s;
    }),
  historyBumps: {},
  bumpHistory: (connectionId) => set((s) => ({ historyBumps: bump(s.historyBumps, connectionId) })),
  usersRequest: null,
  requestUsers: (workspaceId) =>
    set((s) => ({ usersRequest: { workspaceId, seq: (s.usersRequest?.seq ?? 0) + 1 } })),
  usersHost: null,
  setUsersHost: (workspaceId, hosting) =>
    set((s) => {
      if (hosting) return s.usersHost === workspaceId ? s : { usersHost: workspaceId };
      // Another view that took over since keeps its offer.
      return s.usersHost === workspaceId ? { usersHost: null } : s;
    }),
  backupRequest: null,
  requestBackup: (workspaceId) =>
    set((s) => ({ backupRequest: { workspaceId, seq: (s.backupRequest?.seq ?? 0) + 1 } })),
  runRequests: {},
  requestRun: (tabId) => set((s) => ({ runRequests: bump(s.runRequests, tabId) })),
  takeRun: (tabId) => {
    if (!get().runRequests[tabId]) return false;
    set((s) => ({ runRequests: omit(s.runRequests, tabId) }));
    return true;
  },
  editorInserts: {},
  requestInsert: (tabId, sql) => set((s) => ({ editorInserts: { ...s.editorInserts, [tabId]: sql } })),
  takeInsert: (tabId) => {
    const sql = get().editorInserts[tabId];
    if (sql === undefined) return null;
    set((s) => ({ editorInserts: omit(s.editorInserts, tabId) }));
    return sql;
  },
  tableViews: {},
  setTableView: (tabId, view) =>
    set((s) => (s.tableViews[tabId] === view ? s : { tableViews: { ...s.tableViews, [tabId]: view } })),
  forget: (id) =>
    set((s) =>
      [s.reloads, s.previews, s.exports, s.runRequests, s.editorInserts, s.tableViews].some((m) => id in m)
        ? {
            reloads: without(s.reloads, id),
            previews: without(s.previews, id),
            exports: without(s.exports, id),
            runRequests: without(s.runRequests, id),
            editorInserts: without(s.editorInserts, id),
            tableViews: without(s.tableViews, id),
          }
        : s,
    ),
}));

/**
 * Runs `fn` each time the counter `value` changes after mount (not for the value the
 * component mounted with).
 */
export function useOnRequest(value: number, fn: () => void): void {
  const seen = useRef(value);
  const fnRef = useRef(fn);
  useSyncRef(fnRef, fn);
  useEffect(() => {
    if (value === seen.current) return;
    seen.current = value;
    fnRef.current();
  }, [value]);
}
