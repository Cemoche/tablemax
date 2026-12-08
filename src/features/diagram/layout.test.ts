import { describe, expect, it } from "vitest";
import {
  DEFAULT_LAYOUT,
  layoutGraph,
  placeBeside,
  type LayoutInput,
  type LayoutResult,
} from "./layout";

type Box = { x: number; y: number; w: number; h: number };

/** Small deterministic PRNG (mulberry32) so the random graphs are the same on every run. */
function rng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function int(r: () => number, min: number, max: number): number {
  return min + Math.floor(r() * (max - min + 1));
}

function shuffled<T>(items: T[], r: () => number): T[] {
  const out = [...items];
  for (let i = out.length - 1; i > 0; i--) {
    const j = Math.floor(r() * (i + 1));
    [out[i], out[j]] = [out[j], out[i]];
  }
  return out;
}

function randomGraph(seed: number, maxNodes = 60): LayoutInput {
  const r = rng(seed);
  const n = int(r, 1, maxNodes);
  const nodes = Array.from({ length: n }, (_, i) => ({
    id: `t${String(i).padStart(3, "0")}`,
    w: int(r, 160, 360) + (r() < 0.3 ? 0.4 : 0),
    h: 28 + 20 * int(r, 0, 41),
  }));
  const edges: LayoutInput["edges"] = [];
  const m = int(r, 0, n * 2);
  for (let i = 0; i < m; i++) {
    edges.push({ from: nodes[int(r, 0, n - 1)].id, to: nodes[int(r, 0, n - 1)].id });
  }
  return { nodes, edges };
}

function boxes(input: LayoutInput, result: LayoutResult): Map<string, Box> {
  const out = new Map<string, Box>();
  for (const n of input.nodes) {
    const p = result.positions[n.id];
    out.set(n.id, { x: p.x, y: p.y, w: n.w, h: n.h });
  }
  return out;
}

function overlaps(a: Box, b: Box): boolean {
  return a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
}

function expectNoOverlap(all: Box[], label = ""): void {
  for (let i = 0; i < all.length; i++) {
    for (let j = i + 1; j < all.length; j++) {
      if (overlaps(all[i], all[j])) {
        throw new Error(`${label} boxes ${i} and ${j} overlap: ${JSON.stringify([all[i], all[j]])}`);
      }
    }
  }
}

function bbox(list: Box[]): Box {
  const x = Math.min(...list.map((b) => b.x));
  const y = Math.min(...list.map((b) => b.y));
  const right = Math.max(...list.map((b) => b.x + b.w));
  const bottom = Math.max(...list.map((b) => b.y + b.h));
  return { x, y, w: right - x, h: bottom - y };
}

const node = (id: string, w = 200, h = 108) => ({ id, w, h });

describe("layoutGraph", () => {
  it("referenced_tables_are_left_of_referencing_ones", () => {
    const input: LayoutInput = {
      nodes: ["categories", "products", "customers", "orders", "order_items", "reviews"].map((id) =>
        node(id),
      ),
      edges: [
        { from: "products", to: "categories" },
        { from: "orders", to: "customers" },
        { from: "order_items", to: "orders" },
        { from: "order_items", to: "products" },
        { from: "reviews", to: "products" },
        { from: "reviews", to: "customers" },
      ],
    };
    const result = layoutGraph(input);
    const b = boxes(input, result);
    for (const e of input.edges) {
      const to = b.get(e.to)!;
      const from = b.get(e.from)!;
      expect(to.x + to.w).toBeLessThan(from.x);
    }
    // Tables that reference nothing sit in the first column.
    expect(b.get("categories")!.x).toBe(0);
    expect(b.get("customers")!.x).toBe(0);
    // Column gap: widest table of the column plus layerGap.
    expect(b.get("products")!.x).toBe(200 + DEFAULT_LAYOUT.layerGap);
    // reviews (layer 2) -> customers (layer 0) skips a layer: one intermediate node.
    expect(result.stats).toEqual({ components: 1, layers: 3, dummies: 1 });
  });

  it("no_two_tables_overlap", () => {
    for (let seed = 1; seed <= 50; seed++) {
      const input = randomGraph(seed);
      const result = layoutGraph(input);
      expect(Object.keys(result.positions).sort()).toEqual(input.nodes.map((n) => n.id).sort());
      for (const p of Object.values(result.positions)) {
        expect(Number.isInteger(p.x) && Number.isInteger(p.y)).toBe(true);
        expect(p.x).toBeGreaterThanOrEqual(0);
        expect(p.y).toBeGreaterThanOrEqual(0);
      }
      expectNoOverlap([...boxes(input, result).values()], `seed ${seed}:`);
    }
  });

  it("same_input_same_output_whatever_the_order", () => {
    for (let seed = 100; seed < 110; seed++) {
      const input = randomGraph(seed);
      const r = rng(seed * 7);
      const reordered: LayoutInput = {
        nodes: shuffled(input.nodes, r),
        // Duplicates are ignored too.
        edges: shuffled([...input.edges, ...input.edges.slice(0, 3)], r),
      };
      expect(layoutGraph(reordered)).toEqual(layoutGraph(input));
    }
  });

  it("cycles_and_self_links_are_laid_out", () => {
    const input: LayoutInput = {
      nodes: ["a", "b", "c", "d", "e", "lonely"].map((id) => node(id)),
      edges: [
        { from: "a", to: "b" },
        { from: "b", to: "c" },
        { from: "c", to: "a" },
        { from: "d", to: "e" },
        { from: "e", to: "d" },
        { from: "d", to: "a" },
        { from: "a", to: "a" },
        { from: "lonely", to: "lonely" },
        { from: "a", to: "not-a-node" },
      ],
    };
    const result = layoutGraph(input);
    const b = boxes(input, result);
    expectNoOverlap([...b.values()]);
    // The cycle is broken by a name-ordered walk: a -> b -> c, c -> a is reversed.
    expect(b.get("c")!.x).toBeLessThan(b.get("b")!.x);
    expect(b.get("b")!.x).toBeLessThan(b.get("a")!.x);
    // A table whose only link is to itself is an isolated table.
    expect(result.stats.components).toBe(1);
    const group = bbox(["a", "b", "c", "d", "e"].map((id) => b.get(id)!));
    expect(b.get("lonely")!.y).toBeGreaterThanOrEqual(group.y + group.h);
  });

  it("isolated_tables_in_a_name_ordered_grid_after_the_groups", () => {
    const isolated = ["zeta", "alpha", "mu", "beta", "kappa", "omega", "delta", "eta", "iota", "nu", "pi", "rho"];
    const input: LayoutInput = {
      nodes: [
        ...isolated.map((id, i) => node(id, 160 + i * 10, 48 + (i % 3) * 20)),
        node("orders"),
        node("customers"),
        node("items"),
      ],
      edges: [
        { from: "orders", to: "customers" },
        { from: "items", to: "orders" },
      ],
    };
    const result = layoutGraph(input);
    const b = boxes(input, result);
    expectNoOverlap([...b.values()]);
    const group = bbox(["orders", "customers", "items"].map((id) => b.get(id)!));
    for (const id of isolated) expect(b.get(id)!.y).toBeGreaterThanOrEqual(group.y + group.h);
    // Reading order (rows top to bottom, left to right) is the name order.
    const reading = [...isolated].sort((p, q) => {
      const a = b.get(p)!;
      const c = b.get(q)!;
      return a.y - c.y || a.x - c.x;
    });
    expect(reading).toEqual([...isolated].sort());
    // A grid, not a single row or column.
    const rows = new Set(isolated.map((id) => b.get(id)!.y));
    const columns = new Set(isolated.map((id) => b.get(id)!.x));
    expect(rows.size).toBeGreaterThan(1);
    expect(columns.size).toBeGreaterThan(1);
    // The first row starts at the left edge.
    expect(b.get("alpha")!.x).toBe(0);
  });

  it("components_do_not_overlap", () => {
    const nodes: LayoutInput["nodes"] = [];
    const edges: LayoutInput["edges"] = [];
    const groups: string[][] = [];
    const r = rng(42);
    for (let g = 0; g < 8; g++) {
      const ids = Array.from({ length: 2 + g * 2 }, (_, i) => `g${g}_${i}`);
      groups.push(ids);
      for (const id of ids) nodes.push(node(id, int(r, 160, 360), 28 + 20 * int(r, 1, 12)));
      for (let i = 1; i < ids.length; i++) edges.push({ from: ids[i], to: ids[int(r, 0, i - 1)] });
    }
    const input = { nodes, edges };
    const result = layoutGraph(input);
    const b = boxes(input, result);
    expect(result.stats.components).toBe(8);
    const frames = groups.map((ids) => bbox(ids.map((id) => b.get(id)!)));
    expectNoOverlap(frames, "components");
    // Biggest group first, at the origin.
    expect(frames[7].x).toBe(0);
    expect(frames[7].y).toBe(0);
    // Shelves aim at a landscape aspect: neither one long row nor one long column.
    const all = bbox(frames);
    expect(all.w / all.h).toBeGreaterThan(0.5);
    expect(all.w / all.h).toBeLessThan(4);
  });

  it("large_schema_layout_is_bounded", () => {
    const r = rng(2026);
    const nodes = Array.from({ length: 1000 }, (_, i) => ({
      id: `table_${String(i).padStart(4, "0")}`,
      w: int(r, 160, 360),
      h: 28 + 20 * int(r, 1, 41),
    }));
    const edges = Array.from({ length: 1500 }, () => ({
      from: nodes[int(r, 0, 999)].id,
      to: nodes[int(r, 0, 999)].id,
    }));
    const input = { nodes, edges };
    const started = performance.now();
    const result = layoutGraph(input);
    const elapsed = performance.now() - started;
    expect(elapsed).toBeLessThan(5000);
    expect(result.stats.dummies).toBeLessThanOrEqual(1500 * (DEFAULT_LAYOUT.maxSpan - 1));
    expect(Object.keys(result.positions)).toHaveLength(1000);
    expectNoOverlap([...boxes(input, result).values()]);
  });

  it("empty_input_gives_an_empty_layout", () => {
    expect(layoutGraph({ nodes: [], edges: [] })).toEqual({
      positions: {},
      stats: { components: 0, layers: 0, dummies: 0 },
    });
  });

  it("links_longer_than_max_span_get_no_intermediate_nodes", () => {
    const chain = ["a", "b", "c", "d", "e"];
    const input: LayoutInput = {
      nodes: chain.map((id) => node(id)),
      edges: [
        { from: "b", to: "a" },
        { from: "c", to: "b" },
        { from: "d", to: "c" },
        { from: "e", to: "d" },
        { from: "e", to: "a" },
      ],
    };
    expect(layoutGraph(input).stats).toEqual({ components: 1, layers: 5, dummies: 3 });
    expect(layoutGraph(input, { maxSpan: 3 }).stats.dummies).toBe(0);
  });
});

describe("placeBeside", () => {
  it("place_beside_never_overlaps", () => {
    for (let seed = 1; seed <= 20; seed++) {
      const input = randomGraph(seed, 40);
      const result = layoutGraph(input);
      const fixed: Record<string, Box> = Object.fromEntries(boxes(input, result));
      const r = rng(seed + 500);
      const extra = Array.from({ length: int(r, 1, 30) }, (_, i) => ({
        id: `new_${String.fromCharCode(122 - i)}`,
        w: int(r, 160, 360) + 0.5,
        h: 28 + 20 * int(r, 0, 41),
      }));
      const placed = placeBeside(fixed, extra);
      expect(Object.keys(placed).sort()).toEqual(extra.map((e) => e.id).sort());
      const right = Math.max(...Object.values(fixed).map((f) => f.x + f.w));
      const added = extra.map((e) => ({ ...placed[e.id], w: e.w, h: e.h }));
      for (const a of added) {
        expect(Number.isInteger(a.x) && Number.isInteger(a.y)).toBe(true);
        expect(a.x).toBeGreaterThanOrEqual(right + 96);
      }
      expectNoOverlap([...Object.values(fixed), ...added], `seed ${seed}:`);
    }
  });

  it("places_new_tables_in_name_order_down_then_across", () => {
    const fixed = { a: { x: 0, y: 0, w: 200, h: 300 } };
    const extra = [node("n3", 180, 200), node("n1", 220, 200), node("n2", 160, 60)];
    const placed = placeBeside(fixed, extra, 50);
    // Column 1: n1 then n2 (both fit in the fixed height), column 2: n3.
    expect(placed).toEqual({
      n1: { x: 250, y: 0 },
      n2: { x: 250, y: 200 + DEFAULT_LAYOUT.nodeGap },
      n3: { x: 250 + 220 + 50, y: 0 },
    });
  });

  it("without_fixed_tables_starts_at_the_origin", () => {
    const placed = placeBeside({}, [node("b"), node("a")]);
    expect(placed.a).toEqual({ x: 0, y: 0 });
    expectNoOverlap([
      { ...placed.a, w: 200, h: 108 },
      { ...placed.b, w: 200, h: 108 },
    ]);
  });
});
