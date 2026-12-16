/**
 * Saved layouts kept whole under one `localStorage` key (the column layouts of `gridViews`,
 * the diagram layouts of `diagramLayouts`) while several windows of the app share that
 * storage (#575). Each window keeps its own copy of the map in memory, so writing that copy
 * whole would erase what another window wrote meanwhile, and bring back what it deleted.
 *
 * So a window writes only what IT changed: just before a write it reads the stored map
 * again and applies its own pending changes on top (merge on write), keyed by item (one
 * table's column layout, one diagram's layout). It also takes in another window's write
 * when the `storage` event tells it, which the browser fires only in the OTHER documents
 * sharing the storage, never in the one that wrote.
 *
 * Conflict rule: an item changed in two windows keeps the LAST write, as a whole (no merge
 * inside an item); an item changed in one window only keeps that change, whatever the other
 * window writes later. A Reset layout is such a change: an edit of the same item in another
 * window, written after it, brings the item back with that window's whole copy (the last
 * write wins, a deletion is not remembered). A DELETED CONNECTION is the exception, and the
 * only deletion that sticks (#747): its id is recorded in a small list of its own
 * (`DELETED_CONNECTIONS_KEY`, bounded in number and in age), and every write drops the items
 * of the connections on that list, those stored by any window and those of this window's own
 * pending changes. A window that still shows a table of it cannot write it back, and the
 * stale items already stored go at the next write of any window. A connection created again
 * under the same id (`markConnectionsPresent`: a save, or an id in the list the backend
 * returns, as after an import) leaves the list; its old layouts are gone and it starts
 * with none.
 *
 * Accepted limit (#747): `localStorage` has no lock and no compare-and-swap, and the layouts
 * live only there (the Rust side never sees them). A write reads the stored map, merges, and
 * writes; it reads the raw value once more right before the write and merges again when it
 * changed (`commitMerged`), which leaves one gap: another window's `setItem` landing between
 * that last read and this window's `setItem` (microseconds, in two webview processes)
 * loses that window's items; the `storage` event then makes the loser drop them from memory
 * too. Closing it needs a store with a version check in the backend: not done here, see the
 * follow-up issue.
 */

/** What this window changed since its last successful write. */
export interface PendingLayoutChanges {
  /** Items set or deleted here: their value here (or their absence) wins at the next write. */
  keys: Set<string>;
  /** Deleted connections: every stored item of theirs goes, even one this window never saw. */
  connections: Set<string>;
}

export const noPendingChanges = (): PendingLayoutChanges => ({ keys: new Set(), connections: new Set() });

export const hasPendingChanges = (p: PendingLayoutChanges) => p.keys.size > 0 || p.connections.size > 0;

export function clearPendingChanges(p: PendingLayoutChanges) {
  p.keys.clear();
  p.connections.clear();
}

/** The connection id an item key was made for (a JSON array led by it), or null. */
export function connectionOfKey(key: string): string | null {
  try {
    const parts = JSON.parse(key) as unknown;
    return Array.isArray(parts) && typeof parts[0] === "string" ? parts[0] : null;
  } catch {
    return null;
  }
}

/** Where the ids of the deleted connections are kept: `{ v: 1, ids: [[id, deletedAtMs], …] }`. */
export const DELETED_CONNECTIONS_KEY = "tablemax.deletedConnections";
/** At most this many ids are kept; past it the oldest are forgotten. */
export const MAX_DELETED_CONNECTIONS = 200;
/** An id is forgotten this long after the deletion (a window open that long on a deleted connection is not a case). */
export const DELETED_CONNECTION_TTL_MS = 30 * 24 * 3600 * 1000;

/** The recorded deletions, oldest first, those of the last `DELETED_CONNECTION_TTL_MS` only. */
function readDeleted(): [string, number][] {
  const text = readStored(DELETED_CONNECTIONS_KEY);
  if (!text) return [];
  try {
    const raw = JSON.parse(text) as { v?: unknown; ids?: unknown } | null;
    if (raw?.v !== 1 || !Array.isArray(raw.ids)) return [];
    const since = Date.now() - DELETED_CONNECTION_TTL_MS;
    return raw.ids
      .filter((e): e is [string, number] => Array.isArray(e) && typeof e[0] === "string" && typeof e[1] === "number")
      .filter(([, at]) => at > since)
      .slice(-MAX_DELETED_CONNECTIONS);
  } catch {
    return [];
  }
}

function writeDeleted(list: [string, number][]) {
  try {
    localStorage.setItem(DELETED_CONNECTIONS_KEY, JSON.stringify({ v: 1, ids: list.slice(-MAX_DELETED_CONNECTIONS) }));
  } catch {
    // Storage unavailable or full: this window still drops the layouts through its own pending list.
  }
}

/** The ids of the connections deleted (by any window) whose layouts must never be written. */
export const deletedConnections = (): Set<string> => new Set(readDeleted().map(([id]) => id));

/** A connection was deleted: recorded at once, so that every window's next write drops its layouts. */
export function markConnectionDeleted(id: string) {
  writeDeleted([...readDeleted().filter(([x]) => x !== id), [id, Date.now()]]);
}

/** These connections exist (saved, or listed by the backend): they are no longer deleted ones. */
export function markConnectionsPresent(ids: readonly string[]) {
  const list = readDeleted();
  const rest = list.filter(([id]) => !ids.includes(id));
  if (rest.length !== list.length) writeDeleted(rest);
}

/** `pending` with the connections deleted by any window added to its own. */
export function withDeletedConnections(pending: PendingLayoutChanges): PendingLayoutChanges {
  const deleted = deletedConnections();
  if (deleted.size === 0) return pending;
  return { keys: pending.keys, connections: new Set([...pending.connections, ...deleted]) };
}

/**
 * Reads the stored value of `key`, lets `build` merge this window's changes into it, and
 * writes the result: when the stored value changed between the read and the write (another
 * window wrote meanwhile), it merges again, up to a few times. Throws what `setItem` throws.
 */
export function commitMerged<R>(
  key: string,
  build: (stored: string | null | undefined) => { text: string; result: R },
): R {
  let stored = readStored(key);
  for (let attempt = 0; ; attempt++) {
    const { text, result } = build(stored);
    const now = readStored(key);
    if (stored !== undefined && now !== stored && attempt < 3) {
      stored = now;
      continue;
    }
    localStorage.setItem(key, text);
    return result;
  }
}

const same = (a: unknown, b: unknown) => a === b || JSON.stringify(a) === JSON.stringify(b);

/**
 * `stored` (least recently changed first) with this window's pending changes applied: an
 * item changed here takes its value here and becomes the most recent, an item deleted here
 * (or of a deleted connection) goes, every other item is the stored one. An item equal to
 * this window's copy keeps that copy (the same object); when nothing differs from `local`
 * at all, `local` itself is returned, so the caller can tell nothing changed.
 */
export function withPendingChanges<T>(
  stored: ReadonlyMap<string, T>,
  local: ReadonlyMap<string, T>,
  pending: PendingLayoutChanges,
): Map<string, T> {
  const dropped = (key: string) => {
    if (pending.connections.size === 0) return false;
    const connection = connectionOfKey(key);
    return connection !== null && pending.connections.has(connection);
  };
  const out = new Map<string, T>();
  for (const [key, value] of stored) {
    if (pending.keys.has(key) || dropped(key)) continue;
    const mine = local.get(key);
    out.set(key, mine !== undefined && same(mine, value) ? mine : value);
  }
  // A deleted connection wins over this window's own change of one of its items.
  for (const [key, value] of local) if (pending.keys.has(key) && !dropped(key)) out.set(key, value);
  if (out.size !== local.size) return out;
  const a = [...out];
  const b = [...local];
  return a.every(([k, v], i) => b[i][0] === k && b[i][1] === v) ? (local as Map<string, T>) : out;
}

/**
 * The value stored under `key` now: `null` when there is none, `undefined` when the storage
 * cannot be read (the caller then writes its own copy, as before #575, rather than nothing).
 */
export function readStored(key: string): string | null | undefined {
  try {
    return localStorage.getItem(key);
  } catch {
    return undefined;
  }
}

/**
 * Calls `apply` with the new stored value when another window changes `key` in
 * `localStorage` (or clears it: `null`). Ignores the other keys and `sessionStorage`.
 */
export function onOtherWindowWrite(key: string, apply: (value: string | null) => void) {
  if (typeof window === "undefined") return;
  window.addEventListener("storage", (e) => {
    if (e.key !== null && e.key !== key) return;
    try {
      if (e.storageArea !== localStorage) return;
      apply(e.newValue);
    } catch {
      // A blocked storage or a value we cannot take in: this window keeps its copy.
    }
  });
}
