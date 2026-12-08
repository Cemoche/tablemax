import { create } from "zustand";
import type { DbKeyspace, KeyEntry, KeyScanPage } from "../lib/types";
import { useWorkspaces } from "./workspaces";

/** Keys kept for one workspace, at most (spec R6): past that the search must be narrowed. */
export const KEY_CAP = 100_000;

/** What a scan asks the server for: the text typed and a Redis type (null = every type). */
export interface KeyFilter {
  search: string;
  kind: string | null;
}

/**
 * The keys loaded for one workspace: those of one logical database under one filter.
 * Another database, another search or another type starts from zero, so a workspace never
 * holds more than `KEY_CAP` keys.
 */
export interface KeyScanState {
  /** The database browsed ("db<n>"). */
  schema: string;
  /** Names this scan: a page asked under another id arrives late and is dropped. */
  scanId: number;
  /**
   * The loaded keys, sorted by (escaped) name in code unit order, without the duplicates
   * SCAN may return. Never changed in place: a page gives a new array (one merge).
   */
  keys: KeyEntry[];
  /** Where the next page starts ("0" before the first one). */
  cursor: string;
  /** The server's cursor came back to "0": nothing more to load. */
  done: boolean;
  /** `KEY_CAP` keys are held: nothing more is loaded. */
  capped: boolean;
  search: string;
  kind: string | null;
  /** The open namespaces of the tree, by path. */
  expanded: ReadonlySet<string>;
}

interface KeyBrowserState {
  /** Workspace id -> its scan. */
  scans: Record<string, KeyScanState>;
  /** Workspace id -> its databases and their key counts, once loaded. */
  keyspaces: Record<string, DbKeyspace[]>;
  /**
   * Starts a scan of `schema` from zero and returns its id. Without `filter`, the one of
   * the workspace's scan is kept; the open namespaces are kept for the same database.
   */
  begin: (wsId: string, schema: string, filter?: KeyFilter) => number;
  /**
   * Adds a page to scan `scanId`: new keys only, up to `KEY_CAP` keys held. False when that
   * scan is not the workspace's any more (the page is dropped).
   */
  addPage: (wsId: string, scanId: number, page: KeyScanPage) => boolean;
  setKeyspace: (wsId: string, keyspace: DbKeyspace[]) => void;
  setExpanded: (wsId: string, schema: string, path: string, open: boolean) => void;
  /** A key was deleted: out of the loaded keys, one less in its database's count. */
  removeKey: (wsId: string, schema: string, key: string) => void;
  /** Forgets everything of a workspace (closed, disconnected); its late pages are dropped. */
  dropWorkspace: (wsId: string) => void;
}

let lastScanId = 0;

const byKey = (a: KeyEntry, b: KeyEntry) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0);

/** Where `key` is in `keys` (sorted), or -1. */
export function indexOfKey(keys: KeyEntry[], key: string): number {
  let low = 0;
  let high = keys.length - 1;
  while (low <= high) {
    const mid = (low + high) >> 1;
    const at = keys[mid].key;
    if (at === key) return mid;
    if (at < key) low = mid + 1;
    else high = mid - 1;
  }
  return -1;
}

/**
 * `keys` (sorted) with the keys of `page` it does not hold yet, at most `room` of them in
 * the order of the page. `refused`: a new key was left out.
 */
function merged(keys: KeyEntry[], page: KeyEntry[], room: number): { keys: KeyEntry[]; refused: boolean } {
  const fresh: KeyEntry[] = [];
  const seen = new Set<string>();
  let refused = false;
  for (const entry of page) {
    if (seen.has(entry.key) || indexOfKey(keys, entry.key) >= 0) continue;
    if (fresh.length >= room) {
      refused = true;
      break;
    }
    seen.add(entry.key);
    fresh.push(entry);
  }
  if (fresh.length === 0) return { keys, refused };
  fresh.sort(byKey);
  const out: KeyEntry[] = new Array(keys.length + fresh.length);
  let i = 0;
  let j = 0;
  for (let n = 0; n < out.length; n++) {
    out[n] = j >= fresh.length || (i < keys.length && keys[i].key < fresh[j].key) ? keys[i++] : fresh[j++];
  }
  return { keys: out, refused };
}

export const useKeyBrowser = create<KeyBrowserState>((set, get) => ({
  scans: {},
  keyspaces: {},

  begin: (wsId, schema, filter) => {
    const old = get().scans[wsId];
    const scan: KeyScanState = {
      schema,
      scanId: ++lastScanId,
      keys: [],
      cursor: "0",
      done: false,
      capped: false,
      search: filter?.search ?? old?.search ?? "",
      kind: filter ? filter.kind : (old?.kind ?? null),
      expanded: old?.schema === schema ? old.expanded : new Set(),
    };
    set((s) => ({ scans: { ...s.scans, [wsId]: scan } }));
    return scan.scanId;
  },

  addPage: (wsId, scanId, page) => {
    const scan = get().scans[wsId];
    if (!scan || scan.scanId !== scanId) return false;
    const { keys, refused } = merged(scan.keys, page.keys, KEY_CAP - scan.keys.length);
    const done = page.cursor === "0";
    // A key was left out, or the scan goes on with no room left: the rest is not loaded.
    const capped = refused || (!done && keys.length >= KEY_CAP);
    const next: KeyScanState = { ...scan, keys, cursor: page.cursor, done, capped };
    set((s) => ({ scans: { ...s.scans, [wsId]: next } }));
    return true;
  },

  setKeyspace: (wsId, keyspace) => set((s) => ({ keyspaces: { ...s.keyspaces, [wsId]: keyspace } })),

  setExpanded: (wsId, schema, path, open) => {
    const scan = get().scans[wsId];
    if (!scan || scan.schema !== schema || scan.expanded.has(path) === open) return;
    const expanded = new Set(scan.expanded);
    if (open) expanded.add(path);
    else expanded.delete(path);
    set((s) => ({ scans: { ...s.scans, [wsId]: { ...scan, expanded } } }));
  },

  removeKey: (wsId, schema, key) =>
    set((s) => {
      const scan = s.scans[wsId];
      const at = scan && scan.schema === schema ? indexOfKey(scan.keys, key) : -1;
      const scans =
        scan && at >= 0
          ? { ...s.scans, [wsId]: { ...scan, keys: [...scan.keys.slice(0, at), ...scan.keys.slice(at + 1)] } }
          : s.scans;
      const keyspace = s.keyspaces[wsId];
      const keyspaces = keyspace?.some((db) => db.schema === schema && db.keys > 0)
        ? {
            ...s.keyspaces,
            [wsId]: keyspace.map((db) => (db.schema === schema && db.keys > 0 ? { ...db, keys: db.keys - 1 } : db)),
          }
        : s.keyspaces;
      return { scans, keyspaces };
    }),

  dropWorkspace: (wsId) =>
    set((s) => {
      if (!(wsId in s.scans) && !(wsId in s.keyspaces)) return s;
      const { [wsId]: _scan, ...scans } = s.scans;
      const { [wsId]: _keyspace, ...keyspaces } = s.keyspaces;
      return { scans, keyspaces };
    }),
}));

// The keys belong to a connected workspace: forget them when it closes or disconnects (a
// reconnect gives the workspace another id).
useWorkspaces.subscribe((state, prev) => {
  if (state.workspaces === prev.workspaces) return;
  const connected = new Set(state.workspaces.filter((w) => w.status === "connected").map((w) => w.id));
  const held = useKeyBrowser.getState();
  for (const wsId of new Set([...Object.keys(held.scans), ...Object.keys(held.keyspaces)])) {
    if (!connected.has(wsId)) held.dropWorkspace(wsId);
  }
});
