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
 * window writes later; a deleted item (Reset layout, a deleted connection) stays deleted.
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
  for (const [key, value] of local) if (pending.keys.has(key)) out.set(key, value);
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
