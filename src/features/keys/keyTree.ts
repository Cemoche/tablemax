import type { KeyEntry } from "../../lib/types";

/**
 * The namespace tree of the loaded keys (spec R7). Display only: a key name is split on the
 * connection's separator to group the rows, nothing is ever rebuilt from the pieces. Every
 * key row holds its `KeyEntry` from the scan, and that is what opening or copying it uses.
 *
 * Bounded whatever the names are: at most `MAX_TREE_DEPTH` namespace levels (the rest of
 * the name stays in the key row, "a:a:a:…" × 10,000 is not 10,000 levels) and at most
 * `MAX_TREE_FOLDERS` namespaces (past that, keys are listed under the deepest namespace
 * that exists). Building and flattening use no recursion.
 */

/** Namespace levels above a key, at most. */
export const MAX_TREE_DEPTH = 8;
/** Namespaces of one tree, at most (the keys are capped by the scan, `KEY_CAP`). */
export const MAX_TREE_FOLDERS = 100_000;

export interface KeyNode {
  /** The piece of the key name this node stands for, as it is in the name ("" possible). */
  name: string;
  /** A namespace: the start of its keys, separator included. A key: its whole name. */
  path: string;
  /** The key of the scan; null for a namespace. */
  key: KeyEntry | null;
  /** Namespaces first, then keys, each by name. Empty for a key. */
  children: KeyNode[];
  /** Loaded keys under a namespace; 1 for a key. */
  count: number;
}

export interface TreeLimits {
  maxDepth?: number;
  maxFolders?: number;
}

/**
 * Where the next `separator` of `key` starts at or after `from` (the start of the key or the
 * end of a separator), -1 when there is none. A separator found inside an escape of the
 * key's wire form (`\\`, `\xHH`: the "x" of "\x00" is not an "x" of the key) does not count.
 */
function nextSeparator(key: string, separator: string, from: number, escapes: boolean): number {
  for (;;) {
    const at = key.indexOf(separator, from);
    if (at < 0 || !escapes) return at;
    // The escapes between `from` and the match: is the match inside one?
    let inside = -1;
    for (let bs = key.indexOf("\\", from); bs >= 0 && bs < at; ) {
      const end = bs + (key[bs + 1] === "x" ? 4 : 2);
      if (end > at) {
        inside = end;
        break;
      }
      bs = key.indexOf("\\", end);
    }
    if (inside < 0) return at;
    from = inside;
  }
}

/** Can names be cut on `separator`? Not on an empty one, nor on one with a backslash. */
const cuts = (separator: string) => separator !== "" && !separator.includes("\\");

/**
 * `key` cut on `separator` into at most `max` leading pieces plus the rest (see
 * `nextSeparator`). A separator that cannot cut: the whole key.
 */
export function splitKey(key: string, separator: string, max: number): string[] {
  const parts: string[] = [];
  let start = 0;
  if (cuts(separator)) {
    const escapes = key.includes("\\");
    while (parts.length < max) {
      const at = nextSeparator(key, separator, start, escapes);
      if (at < 0) break;
      parts.push(key.slice(start, at));
      start = at + separator.length;
    }
  }
  parts.push(key.slice(start));
  return parts;
}

const byKey = (a: KeyEntry, b: KeyEntry) => (a.key < b.key ? -1 : a.key > b.key ? 1 : 0);
const order = (a: KeyNode, b: KeyNode) =>
  (a.key === null) !== (b.key === null) ? (a.key === null ? -1 : 1) : a.name < b.name ? -1 : a.name > b.name ? 1 : 0;

/**
 * The tree of `keys` under an unnamed root: namespaces first, then keys, each in name
 * order (code units). A key that is also a prefix ("a:b" next to "a:b:c") gives a namespace
 * and a key of the same name; an empty separator gives a flat list.
 *
 * One pass over the keys in name order: the keys of a namespace share its path as a prefix,
 * so they follow each other and the open namespaces are a stack. Keys already sorted (those
 * of the key browser) cost one comparison each to check.
 */
export function buildKeyTree(keys: KeyEntry[], separator: string, limits: TreeLimits = {}): KeyNode {
  const maxDepth = limits.maxDepth ?? MAX_TREE_DEPTH;
  const maxFolders = limits.maxFolders ?? MAX_TREE_FOLDERS;
  const root: KeyNode = { name: "", path: "", key: null, children: [], count: 0 };
  const split = cuts(separator);
  /** The namespaces the current key is in, the root first. */
  const open = [root];
  const folders: KeyNode[] = [root];
  let previous = "";
  for (const entry of keys.slice().sort(byKey)) {
    const key = entry.key;
    // Leave the namespaces this key is not in: those longer than what it shares with the
    // key before it.
    if (open.length > 1) {
      const limit = Math.min(open[open.length - 1].path.length, key.length);
      let shared = 0;
      while (shared < limit && previous.charCodeAt(shared) === key.charCodeAt(shared)) shared++;
      while (open.length > 1 && open[open.length - 1].path.length > shared) open.pop();
    }
    let node = open[open.length - 1];
    let offset = node.path.length;
    if (split) {
      const escapes = key.includes("\\");
      // Too deep, or too many namespaces: the rest of the name stays in the key's row.
      while (open.length <= maxDepth && folders.length <= maxFolders) {
        const at = nextSeparator(key, separator, offset, escapes);
        if (at < 0) break;
        const end = at + separator.length;
        const child: KeyNode = { name: key.slice(offset, at), path: key.slice(0, end), key: null, children: [], count: 0 };
        folders.push(child);
        node.children.push(child);
        open.push(child);
        node = child;
        offset = end;
      }
    }
    node.children.push({ name: key.slice(offset), path: key, key: entry, children: [], count: 1 });
    for (const folder of open) folder.count++;
    previous = key;
  }
  for (const folder of folders) folder.children.sort(order);
  return root;
}

/** A visible row of the tree. */
export interface TreeRow {
  node: KeyNode;
  /** 1 at the top. */
  level: number;
  /** Rows of its namespace, and its place among them (1-based). */
  setSize: number;
  posInSet: number;
  /** The row of its namespace; -1 at the top. */
  parent: number;
  /** A namespace shown open. */
  expanded: boolean;
}

/** The key of a row, unique in a tree: a namespace and a key may share a path ("a:"). */
export const rowId = (node: KeyNode) => (node.key === null ? `f:${node.path}` : `k:${node.path}`);

/** The rows to show: the root's children, and those of every namespace of `expanded` (paths). */
export function flattenTree(root: KeyNode, expanded: ReadonlySet<string>): TreeRow[] {
  const rows: TreeRow[] = [];
  // Depth first with an explicit stack: the children of `node` from `next` on.
  const stack: { node: KeyNode; next: number; row: number; level: number }[] = [
    { node: root, next: 0, row: -1, level: 1 },
  ];
  while (stack.length > 0) {
    const top = stack[stack.length - 1];
    if (top.next >= top.node.children.length) {
      stack.pop();
      continue;
    }
    const node = top.node.children[top.next++];
    const open = node.key === null && expanded.has(node.path);
    rows.push({
      node,
      level: top.level,
      setSize: top.node.children.length,
      posInSet: top.next,
      parent: top.row,
      expanded: open,
    });
    if (open) stack.push({ node, next: 0, row: rows.length - 1, level: top.level + 1 });
  }
  return rows;
}
