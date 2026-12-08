/**
 * Automatic layout of the ER diagram (spec §5.3): a small, deterministic layered layout.
 *
 * Self-contained on purpose: it runs inside the layout Web Worker (`layout.worker.ts`), so it
 * imports nothing from the rest of the diagram folder and works on its own structural types.
 *
 * Steps, per group of linked tables (connected component):
 * 1. self-links, duplicate links and links to unknown tables are ignored;
 * 2. cycles are broken by a depth-first walk in name order (back links are reversed);
 * 3. layers by longest path: a table that references nothing is in layer 0 (left), a table
 *    that references others sits right of all of them;
 * 4. a link that skips layers gets one intermediate node per skipped layer, but only when it
 *    skips at most `maxSpan` layers (bounds the work on large schemas);
 * 5. order inside each layer by barycentres, `sweeps` round trips, ties broken by name; the
 *    order with the fewest crossings is kept;
 * 6. x per layer (widest table of the layer + `layerGap`); y stacked (`nodeGap`), then pulled
 *    towards the mean of the neighbours without any overlap.
 * Groups are then packed on shelves towards the `aspect` width / height ratio, biggest first,
 * and tables without links go last, in a grid in name order.
 *
 * Same input, same output: everything is sorted by id first (code unit order), so the order of
 * the input arrays changes nothing. Positions are integers, top-left corners.
 */

export interface LayoutInput {
  nodes: { id: string; w: number; h: number }[];
  /** `from` references `to` (the referencing table, then the referenced one). */
  edges: { from: string; to: string }[];
}

export interface LayoutOptions {
  /** Vertical space between two tables of a layer, and between grid cells. */
  nodeGap: number;
  /** Horizontal space between the widest table of a layer and the next layer. */
  layerGap: number;
  /** Space between two groups of linked tables. */
  componentGap: number;
  /** Target width / height ratio of the whole diagram. */
  aspect: number;
  /** Longest link (in layers) that still gets intermediate nodes. */
  maxSpan: number;
  /** Barycentre round trips (left to right, then right to left). */
  sweeps: number;
}

export const DEFAULT_LAYOUT: LayoutOptions = {
  nodeGap: 32,
  layerGap: 96,
  componentGap: 96,
  aspect: 1.6,
  maxSpan: 8,
  sweeps: 4,
};

export interface LayoutResult {
  positions: Record<string, { x: number; y: number }>;
  /**
   * `components`: groups of two or more linked tables (tables without links are not counted);
   * `layers`: layers of the deepest group; `dummies`: intermediate nodes, all groups together.
   */
  stats: { components: number; layers: number; dummies: number };
}

type XY = { x: number; y: number };
type Sized = { id: string; w: number; h: number };

/** Passes that pull each layer towards its neighbours (y only). */
const ALIGN_PASSES = 4;
/** Weight of a table without neighbours on that side: it follows the others. */
const FREE_WEIGHT = 1e-3;

/** Code unit order: the same everywhere, whatever the locale. */
function byName(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

function length(v: number): number {
  return Number.isFinite(v) && v > 0 ? Math.ceil(v) : 0;
}

function spacing(v: number | undefined, fallback: number): number {
  return v !== undefined && Number.isFinite(v) && v >= 0 ? Math.round(v) : fallback;
}

function resolve(opts?: Partial<LayoutOptions>): LayoutOptions {
  const o = opts ?? {};
  const d = DEFAULT_LAYOUT;
  const finite = (v: number | undefined): v is number => v !== undefined && Number.isFinite(v);
  return {
    nodeGap: spacing(o.nodeGap, d.nodeGap),
    layerGap: spacing(o.layerGap, d.layerGap),
    componentGap: spacing(o.componentGap, d.componentGap),
    aspect: finite(o.aspect) && o.aspect > 0 ? o.aspect : d.aspect,
    maxSpan: finite(o.maxSpan) ? Math.max(1, Math.floor(o.maxSpan)) : d.maxSpan,
    sweeps: finite(o.sweeps) ? Math.max(0, Math.floor(o.sweeps)) : d.sweeps,
  };
}

interface Group {
  members: string[];
  positions: Map<string, XY>;
  w: number;
  h: number;
  layers: number;
  dummies: number;
}

export function layoutGraph(input: LayoutInput, opts?: Partial<LayoutOptions>): LayoutResult {
  const o = resolve(opts);

  // Tables by id; a repeated id keeps its largest size (order independent).
  const sizes = new Map<string, Sized>();
  for (const n of input.nodes) {
    const prev = sizes.get(n.id);
    const w = length(n.w);
    const h = length(n.h);
    sizes.set(n.id, prev ? { id: n.id, w: Math.max(prev.w, w), h: Math.max(prev.h, h) } : { id: n.id, w, h });
  }
  const ids = [...sizes.keys()].sort(byName);

  // Links: referencing -> referenced, without self-links, unknown ends or duplicates.
  const targetSets = new Map<string, Set<string>>();
  const linked = new Map<string, Set<string>>();
  const touch = (a: string, b: string) => {
    let s = linked.get(a);
    if (!s) linked.set(a, (s = new Set()));
    s.add(b);
  };
  for (const e of input.edges) {
    if (e.from === e.to || !sizes.has(e.from) || !sizes.has(e.to)) continue;
    let s = targetSets.get(e.from);
    if (!s) targetSets.set(e.from, (s = new Set()));
    s.add(e.to);
    touch(e.from, e.to);
    touch(e.to, e.from);
  }
  const targets = new Map<string, string[]>();
  for (const [from, set] of targetSets) targets.set(from, [...set].sort(byName));

  // Connected components, found in name order; a table without links is isolated.
  const seen = new Set<string>();
  const groups: string[][] = [];
  const isolated: string[] = [];
  for (const id of ids) {
    if (seen.has(id)) continue;
    if (!linked.has(id)) {
      seen.add(id);
      isolated.push(id);
      continue;
    }
    const members: string[] = [];
    const queue = [id];
    seen.add(id);
    for (let head = 0; head < queue.length; head++) {
      const cur = queue[head];
      members.push(cur);
      for (const next of linked.get(cur) ?? []) {
        if (!seen.has(next)) {
          seen.add(next);
          queue.push(next);
        }
      }
    }
    groups.push(members.sort(byName));
  }

  const laid = groups.map((members) => layoutGroup(members, targets, sizes, o));
  laid.sort(
    (a, b) =>
      b.members.length - a.members.length ||
      b.w * b.h - a.w * a.h ||
      byName(a.members[0], b.members[0]),
  );

  // No prototype: a table may be named `__proto__` or `constructor`, and an assignment to
  // `{}["__proto__"]` sets the prototype instead of a property.
  const positions: Record<string, XY> = Object.create(null);
  const cg = o.componentGap;
  const gap = o.nodeGap;
  // How far a width x height box is from the target ratio (1 = on target).
  const offTarget = (w: number, h: number) => {
    const r = w / h;
    return Math.max(r / o.aspect, o.aspect / r);
  };

  // Groups on shelves, biggest first: a group goes right of the previous one, or starts a new
  // shelf when that keeps the whole closer to the target ratio.
  let groupsW = 0;
  let groupsH = 0;
  let x = 0;
  let shelfY = 0;
  let shelfH = 0;
  laid.forEach((g, i) => {
    if (i > 0) {
      const below = shelfY + shelfH + cg;
      const right = offTarget(Math.max(groupsW, x + g.w), Math.max(groupsH, shelfY + g.h));
      if (offTarget(Math.max(groupsW, g.w), below + g.h) < right) {
        shelfY = below;
        x = 0;
        shelfH = 0;
      }
    }
    for (const [id, p] of g.positions) positions[id] = { x: p.x + x, y: p.y + shelfY };
    groupsW = Math.max(groupsW, x + g.w);
    groupsH = Math.max(groupsH, shelfY + g.h);
    x += g.w + cg;
    shelfH = Math.max(shelfH, g.h);
  });

  // Isolated tables: a grid in name order under the groups, at least as wide as they are and
  // shaped towards the target ratio on its own.
  const isoSizes = isolated.map((id) => sizes.get(id)!);
  const cell = isoSizes.reduce((m, s) => Math.max(m, s.w), 0) + gap;
  const isoArea = isoSizes.reduce((sum, s) => sum + cell * (s.h + gap), 0);
  const columns =
    cell > 0
      ? Math.max(1, Math.floor((groupsW + gap) / cell), Math.round(Math.sqrt(isoArea * o.aspect) / cell))
      : Math.max(1, isolated.length);
  let top = laid.length > 0 ? groupsH + cg : 0;
  let rowH = 0;
  isoSizes.forEach((s, i) => {
    const col = i % columns;
    if (col === 0 && i > 0) {
      top += rowH + gap;
      rowH = 0;
    }
    positions[s.id] = { x: col * cell, y: top };
    rowH = Math.max(rowH, s.h);
  });

  return {
    positions,
    stats: {
      components: laid.length,
      layers: laid.reduce((m, g) => Math.max(m, g.layers), 0),
      dummies: laid.reduce((n, g) => n + g.dummies, 0),
    },
  };
}

/** A table, or an intermediate node of a long link (`id` null, no size). */
interface LNode {
  key: string;
  id: string | null;
  layer: number;
  w: number;
  h: number;
}

function layoutGroup(
  members: string[],
  targets: Map<string, string[]>,
  sizes: Map<string, Sized>,
  o: LayoutOptions,
): Group {
  // 1. Break cycles: depth-first walk in name order, back links reversed.
  const arcs = new Map<string, Set<string>>();
  const arc = (from: string, to: string) => {
    let s = arcs.get(from);
    if (!s) arcs.set(from, (s = new Set()));
    s.add(to);
  };
  const state = new Map<string, 1 | 2>(); // 1: on the walk, 2: done
  for (const root of members) {
    if (state.has(root)) continue;
    state.set(root, 1);
    const stack = [{ id: root, next: 0 }];
    while (stack.length > 0) {
      const top = stack[stack.length - 1];
      const outs = targets.get(top.id) ?? [];
      if (top.next < outs.length) {
        const to = outs[top.next++];
        const s = state.get(to);
        if (s === 1) {
          arc(to, top.id);
        } else {
          arc(top.id, to);
          if (s === undefined) {
            state.set(to, 1);
            stack.push({ id: to, next: 0 });
          }
        }
      } else {
        state.set(top.id, 2);
        stack.pop();
      }
    }
  }

  // 2. Layers by longest path, referenced tables first (Kahn from the tables that reference nothing).
  const layer = new Map<string, number>(members.map((id) => [id, 0]));
  const outCount = new Map<string, number>(members.map((id) => [id, 0]));
  const referencedBy = new Map<string, string[]>();
  for (const from of members) {
    for (const to of arcs.get(from) ?? []) {
      outCount.set(from, outCount.get(from)! + 1);
      let list = referencedBy.get(to);
      if (!list) referencedBy.set(to, (list = []));
      list.push(from);
    }
  }
  const ready = members.filter((id) => outCount.get(id) === 0);
  for (let head = 0; head < ready.length; head++) {
    const cur = ready[head];
    for (const from of referencedBy.get(cur) ?? []) {
      layer.set(from, Math.max(layer.get(from)!, layer.get(cur)! + 1));
      const left = outCount.get(from)! - 1;
      outCount.set(from, left);
      if (left === 0) ready.push(from);
    }
  }

  // 3. Layer graph: tables, then intermediate nodes for links that skip up to maxSpan layers.
  const nodes: LNode[] = members.map((id) => {
    const s = sizes.get(id)!;
    return { key: id, id, layer: layer.get(id)!, w: s.w, h: s.h };
  });
  const index = new Map(members.map((id, i) => [id, i]));
  const prev: number[][] = nodes.map(() => []);
  const next: number[][] = nodes.map(() => []);
  const join = (left: number, right: number) => {
    next[left].push(right);
    prev[right].push(left);
  };
  let dummies = 0;
  for (const from of members) {
    for (const to of [...(arcs.get(from) ?? [])].sort(byName)) {
      const span = layer.get(from)! - layer.get(to)!;
      if (span === 1) {
        join(index.get(to)!, index.get(from)!);
      } else if (span <= o.maxSpan) {
        let last = index.get(to)!;
        for (let l = layer.get(to)! + 1; l < layer.get(from)!; l++) {
          const d = nodes.length;
          nodes.push({ key: `${from}\u0000${to}`, id: null, layer: l, w: 0, h: 0 });
          prev.push([]);
          next.push([]);
          join(last, d);
          last = d;
          dummies++;
        }
        join(last, index.get(from)!);
      }
    }
  }

  const layerCount = nodes.reduce((m, n) => Math.max(m, n.layer), 0) + 1;
  let order: number[][] = Array.from({ length: layerCount }, () => []);
  nodes.forEach((n, i) => order[n.layer].push(i));
  for (const row of order) row.sort((a, b) => byName(nodes[a].key, nodes[b].key));
  const pos = new Array<number>(nodes.length);
  const place = () => order.forEach((row) => row.forEach((v, i) => (pos[v] = i)));
  place();

  // 4. Order by barycentres; keep the order with the fewest crossings.
  const reorder = (l: number, side: number[][]) => {
    const bary = new Map<number, number>();
    for (const v of order[l]) {
      const ns = side[v];
      bary.set(v, ns.length > 0 ? ns.reduce((sum, n) => sum + pos[n], 0) / ns.length : pos[v]);
    }
    order[l].sort((a, b) => bary.get(a)! - bary.get(b)! || byName(nodes[a].key, nodes[b].key));
    order[l].forEach((v, i) => (pos[v] = i));
  };
  const crossings = (): number => {
    let total = 0;
    for (let l = 0; l + 1 < layerCount; l++) {
      const seq: number[] = [];
      for (const u of order[l]) seq.push(...next[u].map((v) => pos[v]).sort((a, b) => a - b));
      total += inversions(seq, order[l + 1].length);
    }
    return total;
  };
  let best = order.map((row) => [...row]);
  let fewest = crossings();
  const keep = () => {
    const c = crossings();
    if (c < fewest) {
      fewest = c;
      best = order.map((row) => [...row]);
    }
  };
  for (let i = 0; i < o.sweeps && fewest > 0; i++) {
    for (let l = 1; l < layerCount; l++) reorder(l, prev);
    keep();
    for (let l = layerCount - 2; l >= 0; l--) reorder(l, next);
    keep();
  }
  order = best;
  place();

  // 5. x per layer; y stacked, then pulled towards the neighbours without overlap.
  const layerW = new Array<number>(layerCount).fill(0);
  for (const n of nodes) layerW[n.layer] = Math.max(layerW[n.layer], n.w);
  const layerX = new Array<number>(layerCount).fill(0);
  for (let l = 1; l < layerCount; l++) layerX[l] = layerX[l - 1] + layerW[l - 1] + o.layerGap;

  const ys = new Array<number>(nodes.length).fill(0);
  for (const row of order) {
    let y = 0;
    for (const v of row) {
      ys[v] = y;
      y += nodes[v].h + o.nodeGap;
    }
  }
  const align = (l: number, side: number[][]) => {
    const row = order[l];
    const wanted = row.map((v) => {
      const ns = side[v];
      if (ns.length === 0) return ys[v];
      const centre = ns.reduce((sum, n) => sum + ys[n] + nodes[n].h / 2, 0) / ns.length;
      return centre - nodes[v].h / 2;
    });
    const weights = row.map((v) => (side[v].length > 0 ? 1 : FREE_WEIGHT));
    const settled = settle(
      wanted,
      weights,
      row.map((v) => nodes[v].h),
      o.nodeGap,
    );
    row.forEach((v, i) => (ys[v] = settled[i]));
  };
  for (let pass = 0; pass < ALIGN_PASSES; pass++) {
    for (let l = 1; l < layerCount; l++) align(l, prev);
    for (let l = layerCount - 2; l >= 0; l--) align(l, next);
  }
  // Integers, still without overlap.
  for (const row of order) {
    let floor = -Infinity;
    for (const v of row) {
      ys[v] = Math.max(Math.round(ys[v]), floor);
      floor = ys[v] + nodes[v].h + o.nodeGap;
    }
  }

  let minY = Infinity;
  let maxY = -Infinity;
  for (const n of nodes.keys()) {
    if (nodes[n].id === null) continue;
    minY = Math.min(minY, ys[n]);
    maxY = Math.max(maxY, ys[n] + nodes[n].h);
  }
  const positions = new Map<string, XY>();
  nodes.forEach((n, i) => {
    if (n.id !== null) positions.set(n.id, { x: layerX[n.layer], y: ys[i] - minY });
  });
  return {
    members,
    positions,
    w: layerX[layerCount - 1] + layerW[layerCount - 1],
    h: maxY - minY,
    layers: layerCount,
    dummies,
  };
}

/** Pairs i < j with seq[i] > seq[j], values in [0, size) (Fenwick tree). */
function inversions(seq: number[], size: number): number {
  const tree = new Array<number>(size + 1).fill(0);
  let count = 0;
  seq.forEach((v, j) => {
    let atMost = 0;
    for (let i = v + 1; i > 0; i -= i & -i) atMost += tree[i];
    count += j - atMost;
    for (let i = v + 1; i <= size; i += i & -i) tree[i]++;
  });
  return count;
}

/**
 * Tops as close as possible to `wanted` (weighted least squares) while each box stays at least
 * `gap` below the previous one: pool-adjacent-violators on the tops minus their stacking offset.
 */
function settle(wanted: number[], weights: number[], heights: number[], gap: number): number[] {
  const offsets: number[] = [];
  let offset = 0;
  for (let i = 0; i < wanted.length; i++) {
    offsets.push(offset);
    offset += heights[i] + gap;
  }
  const blocks: { sum: number; weight: number; size: number }[] = [];
  wanted.forEach((t, i) => {
    blocks.push({ sum: (t - offsets[i]) * weights[i], weight: weights[i], size: 1 });
    while (blocks.length > 1) {
      const last = blocks[blocks.length - 1];
      const before = blocks[blocks.length - 2];
      if (before.sum / before.weight <= last.sum / last.weight) break;
      blocks.pop();
      before.sum += last.sum;
      before.weight += last.weight;
      before.size += last.size;
    }
  });
  const out: number[] = [];
  for (const b of blocks) {
    const value = b.sum / b.weight;
    for (let k = 0; k < b.size; k++) out.push(value + offsets[out.length]);
  }
  return out;
}

/**
 * Places `extra` tables in columns right of the `fixed` ones, in name order, top to bottom then
 * left to right, without overlapping anything (new tables of a saved layout, Task 10).
 */
export function placeBeside(
  fixed: Record<string, { x: number; y: number; w: number; h: number }>,
  extra: { id: string; w: number; h: number }[],
  gap = 96,
): Record<string, XY> {
  const g = spacing(gap, DEFAULT_LAYOUT.layerGap);
  const rowGap = DEFAULT_LAYOUT.nodeGap;
  const rects = Object.values(fixed).filter((r) =>
    [r.x, r.y, r.w, r.h].every((v) => Number.isFinite(v)),
  );
  const items = new Map<string, Sized>();
  for (const e of extra) {
    const prev = items.get(e.id);
    const w = length(e.w);
    const h = length(e.h);
    items.set(e.id, prev ? { id: e.id, w: Math.max(prev.w, w), h: Math.max(prev.h, h) } : { id: e.id, w, h });
  }
  const sorted = [...items.values()].sort((a, b) => byName(a.id, b.id));
  const tallest = sorted.reduce((m, s) => Math.max(m, s.h), 0);

  let x0 = 0;
  let y0 = 0;
  let limit: number;
  if (rects.length > 0) {
    x0 = Math.ceil(rects.reduce((m, r) => Math.max(m, r.x + Math.max(0, r.w)), -Infinity)) + g;
    y0 = Math.floor(rects.reduce((m, r) => Math.min(m, r.y), Infinity));
    limit = Math.ceil(rects.reduce((m, r) => Math.max(m, r.y + Math.max(0, r.h)), -Infinity)) - y0;
  } else {
    const area = sorted.reduce((sum, s) => sum + (s.w + g) * (s.h + rowGap), 0);
    limit = Math.sqrt(area / DEFAULT_LAYOUT.aspect);
  }
  limit = Math.max(limit, tallest);

  // No prototype, as in `layoutGraph`: any table name is a plain key.
  const out: Record<string, XY> = Object.create(null);
  let x = x0;
  let y = y0;
  let columnW = 0;
  for (const s of sorted) {
    if (y > y0 && y + s.h > y0 + limit) {
      x += columnW + g;
      y = y0;
      columnW = 0;
    }
    out[s.id] = { x, y };
    y += s.h + rowGap;
    columnW = Math.max(columnW, s.w);
  }
  return out;
}
