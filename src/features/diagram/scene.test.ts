import { expect, test } from "vitest";
import { HEADER_H, MIN_W, ROW_H } from "./metrics";
import {
  buildScene,
  distanceToEdge,
  edgeBounds,
  edgeGeometry,
  edgeMarks,
  edgePoint,
  edgeReach,
  hitTest,
  hitTestEdge,
  lodFor,
  MARK,
  moveNode,
  pendingMoveChain,
  visibleEdges,
  visibleNodes,
} from "./scene";
import type { DiagramEdge, DiagramModel, DiagramNode, Point, Size } from "./types";
import { visibleEdgesLinear } from "./visibleEdgesReference";

function table(id: string, columns: string[] = ["id"], kind: DiagramNode["kind"] = "table"): DiagramNode {
  return {
    id,
    kind,
    schema: "public",
    name: id,
    rows: columns.map((name) => ({ name, type: "int4", pk: name === "id", fk: name.endsWith("_id"), nullable: false })),
    moreRows: 0,
  };
}

function link(from: string, to: string, over: Partial<DiagramEdge> = {}): DiagramEdge {
  return {
    id: `${from}.${to}`,
    name: `${from}_${to}_fkey`,
    from,
    fromRow: `${to}_id`,
    to,
    toRow: "id",
    columns: [`${to}_id`],
    refColumns: ["id"],
    childOne: false,
    optional: false,
    self: from === to,
    onUpdate: "NO ACTION",
    onDelete: "NO ACTION",
    ...over,
  };
}

function sceneOf(nodes: DiagramNode[], edges: DiagramEdge[], positions: Record<string, Point>, size?: Size) {
  const model: DiagramModel = { schema: "public", nodes, edges };
  const sizes = new Map<string, Size>();
  for (const n of nodes) sizes.set(n.id, size ?? { w: 200, h: HEADER_H + ROW_H * n.rows.length });
  return buildScene(model, sizes, positions);
}

test("lod_thresholds", () => {
  expect(lodFor(2)).toBe("detail");
  expect(lodFor(0.5)).toBe("detail");
  expect(lodFor(0.49)).toBe("names");
  expect(lodFor(0.2)).toBe("names");
  expect(lodFor(0.19)).toBe("boxes");
});

test("bounds_cover_every_node", () => {
  const scene = sceneOf(
    [table("a"), table("b"), table("c")],
    [],
    { a: { x: -300, y: 40 }, b: { x: 500, y: -120 }, c: { x: 0, y: 900 } },
    { w: 200, h: 100 },
  );
  expect(scene.bounds).toEqual({ x: -300, y: -120, w: 1000, h: 1120 });
  for (const { rect } of scene.nodes) {
    expect(rect.x).toBeGreaterThanOrEqual(scene.bounds.x);
    expect(rect.y).toBeGreaterThanOrEqual(scene.bounds.y);
    expect(rect.x + rect.w).toBeLessThanOrEqual(scene.bounds.x + scene.bounds.w);
    expect(rect.y + rect.h).toBeLessThanOrEqual(scene.bounds.y + scene.bounds.h);
  }
  expect(sceneOf([], [], {}).bounds).toEqual({ x: 0, y: 0, w: 0, h: 0 });
});

test("build_scene_is_deterministic_and_skips_what_it_cannot_place", () => {
  const nodes = [table("a", ["id", "b_id"]), table("b"), table("ghost"), table("__proto__")];
  const model: DiagramModel = { schema: "public", nodes, edges: [link("a", "b"), link("a", "ghost")] };
  const sizes = new Map<string, Size>([["b", { w: Number.NaN, h: -4 }]]);
  const positions = { a: { x: 0, y: 0 }, b: { x: 400, y: 0 }, ghost: { x: Number.NaN, y: 0 } };
  const scene = buildScene(model, sizes, positions);
  // No position, or a position that is not a number (and no inherited property): left out.
  expect(scene.nodes.map((n) => n.node.id)).toEqual(["a", "b"]);
  // No usable size: the smallest box that holds the rows.
  expect(scene.byId.get("a")!.rect).toEqual({ x: 0, y: 0, w: MIN_W, h: HEADER_H + 2 * ROW_H });
  expect(scene.byId.get("b")!.rect).toEqual({ x: 400, y: 0, w: MIN_W, h: HEADER_H + ROW_H });
  // A link to a table that is not in the scene has no curve.
  expect(edgeGeometry(scene, model.edges[1], "detail")).toBeNull();
  expect(edgeReach(scene, model.edges[1])).toBeNull();
  expect(buildScene(model, sizes, positions)).toEqual(scene);
});

test("move_node_updates_bounds", () => {
  const scene = sceneOf([table("a"), table("b")], [], { a: { x: 0, y: 0 }, b: { x: 300, y: 0 } }, { w: 200, h: 100 });
  const moved = moveNode(scene, "b", { x: 1000, y: 500 });
  expect(moved.bounds).toEqual({ x: 0, y: 0, w: 1200, h: 600 });
  expect(moved.byId.get("b")!.rect).toEqual({ x: 1000, y: 500, w: 200, h: 100 });
  expect(moved.nodes.map((n) => n.node.id)).toEqual(["a", "b"]);
  // The scene it came from is untouched; the other table is the same object.
  expect(scene.byId.get("b")!.rect.x).toBe(300);
  expect(moved.byId.get("a")).toBe(scene.byId.get("a"));
  // Nothing to move: the same scene (nothing redraws).
  expect(moveNode(scene, "nope", { x: 1, y: 1 })).toBe(scene);
  expect(moveNode(scene, "b", { x: 300, y: 0 })).toBe(scene);
  expect(moveNode(scene, "b", { x: Number.NaN, y: 0 })).toBe(scene);
});

test("visible_nodes_are_culled", () => {
  const nodes: DiagramNode[] = [];
  const positions: Record<string, Point> = {};
  for (let i = 0; i < 100; i++) {
    nodes.push(table(`t${i}`));
    positions[`t${i}`] = { x: (i % 10) * 300, y: Math.floor(i / 10) * 200 };
  }
  const scene = sceneOf(nodes, [], positions, { w: 200, h: 100 });
  // A view over the first two columns and the first two rows.
  expect(visibleNodes(scene, { x: 0, y: 0, w: 550, h: 350 }).map((n) => n.node.id)).toEqual(["t0", "t1", "t10", "t11"]);
  // Touching an edge counts; a gap between tables shows none.
  expect(visibleNodes(scene, { x: 200, y: 0, w: 0, h: 0 }).map((n) => n.node.id)).toEqual(["t0"]);
  expect(visibleNodes(scene, { x: 210, y: 110, w: 80, h: 80 })).toEqual([]);
});

test("hit_test_prefers_the_topmost", () => {
  const scene = sceneOf(
    [table("under", ["id", "x"]), table("over", ["id", "x", "y"])],
    [],
    { under: { x: 0, y: 0 }, over: { x: 100, y: 20 } },
  );
  // Where both are: the last one drawn.
  expect(hitTest(scene, { x: 150, y: 30 })).toEqual({ id: "over", part: "header" });
  expect(hitTest(scene, { x: 50, y: 10 })).toEqual({ id: "under", part: "header" });
  // Header, then rows by index.
  expect(hitTest(scene, { x: 150, y: 20 + HEADER_H + 1 })).toEqual({ id: "over", part: "body", row: 0 });
  expect(hitTest(scene, { x: 150, y: 20 + HEADER_H + 2 * ROW_H + 5 })).toEqual({ id: "over", part: "body", row: 2 });
  expect(hitTest(scene, { x: 50, y: HEADER_H + ROW_H + 5 })).toEqual({ id: "under", part: "body", row: 1 });
  expect(hitTest(scene, { x: 900, y: 900 })).toBeNull();
});

test("hit_test_on_the_more_row_names_no_column", () => {
  const big: DiagramNode = { ...table("big", ["id"]), moreRows: 12 };
  const scene = sceneOf([big], [], { big: { x: 0, y: 0 } }, { w: 200, h: HEADER_H + 2 * ROW_H });
  expect(hitTest(scene, { x: 10, y: HEADER_H + ROW_H + 5 })).toEqual({ id: "big", part: "body" });
});

test("edges_anchor_on_rows_at_detail_and_on_sides_otherwise", () => {
  const scene = sceneOf(
    [table("orders", ["id", "note", "customers_id"]), table("customers", ["id", "name"])],
    [link("orders", "customers")],
    // The referenced table is on the left, as the layout puts it.
    { customers: { x: 0, y: 0 }, orders: { x: 500, y: 300 } },
  );
  const e = scene.model.edges[0];
  const detail = edgeGeometry(scene, e, "detail")!;
  // From the middle of row `customers_id` (third row), left side: it faces `customers`.
  expect(detail.start).toEqual({ x: 500, y: 300 + HEADER_H + ROW_H * 2.5 });
  expect(detail.startDir).toBe(-1);
  // To the middle of row `id` (first row) of `customers`, right side.
  expect(detail.end).toEqual({ x: 200, y: HEADER_H + ROW_H * 0.5 });
  expect(detail.endDir).toBe(1);
  // The curve leaves and arrives horizontally.
  expect(detail.c1.y).toBe(detail.start.y);
  expect(detail.c2.y).toBe(detail.end.y);
  expect(detail.c1.x).toBeLessThan(detail.start.x);
  expect(detail.c2.x).toBeGreaterThan(detail.end.x);
  for (const lod of ["names", "boxes"] as const) {
    const g = edgeGeometry(scene, e, lod)!;
    expect(g.start).toEqual({ x: 500, y: 300 + (HEADER_H + 3 * ROW_H) / 2 });
    expect(g.end).toEqual({ x: 200, y: (HEADER_H + 2 * ROW_H) / 2 });
  }
  // A row that is not shown (past the cap, or keys only): the header.
  const hidden = edgeGeometry(scene, { ...e, fromRow: null, toRow: "nope" }, "detail")!;
  expect(hidden.start.y).toBe(300 + HEADER_H / 2);
  expect(hidden.end.y).toBe(HEADER_H / 2);
  // The other way round, and one above the other (both on the right).
  const flipped = moveNode(scene, "orders", { x: -600, y: 0 });
  const g2 = edgeGeometry(flipped, e, "detail")!;
  expect([g2.startDir, g2.endDir]).toEqual([1, -1]);
  expect(g2.start.x).toBe(-400);
  expect(g2.end.x).toBe(0);
  const stacked = moveNode(scene, "orders", { x: 50, y: 400 });
  const g3 = edgeGeometry(stacked, e, "detail")!;
  expect([g3.startDir, g3.endDir]).toEqual([1, 1]);
  expect(g3.start.x).toBe(250);
  expect(g3.end.x).toBe(200);
});

test("self_link_loops_on_the_right", () => {
  const scene = sceneOf(
    [table("employees", ["id", "name", "manager_id"])],
    [link("employees", "employees", { fromRow: "manager_id", toRow: "id" })],
    { employees: { x: 100, y: 100 } },
  );
  const e = scene.model.edges[0];
  for (const lod of ["detail", "names", "boxes"] as const) {
    const g = edgeGeometry(scene, e, lod)!;
    expect(g.start.x).toBe(300);
    expect(g.end.x).toBe(300);
    expect([g.startDir, g.endDir]).toEqual([1, 1]);
    expect(g.c1.x).toBeGreaterThan(300);
    expect(g.c2.x).toBeGreaterThan(300);
    // An open loop: the two ends are apart.
    expect(Math.abs(g.start.y - g.end.y)).toBeGreaterThanOrEqual(ROW_H / 2);
    // The loop bulges out of the right side.
    expect(edgePoint(g, 0.5).x).toBeGreaterThan(300 + 20);
  }
  const detail = edgeGeometry(scene, e, "detail")!;
  expect(detail.start.y).toBe(100 + HEADER_H + ROW_H * 2.5);
  expect(detail.end.y).toBe(100 + HEADER_H + ROW_H * 0.5);
  // A column that references itself still draws a loop.
  const same = edgeGeometry(scene, { ...e, fromRow: "id", toRow: "id" }, "detail")!;
  expect(same.end.y - same.start.y).toBe(ROW_H / 2);
});

test("edge_bounds_hold_the_curve", () => {
  const scene = sceneOf([table("a", ["id", "b_id"]), table("b")], [link("a", "b")], {
    a: { x: 0, y: 0 },
    b: { x: 700, y: 400 },
  });
  const g = edgeGeometry(scene, scene.model.edges[0], "detail")!;
  const r = edgeBounds(g);
  const reach = edgeReach(scene, scene.model.edges[0])!;
  for (let i = 0; i <= 20; i++) {
    const p = edgePoint(g, i / 20);
    for (const box of [r, reach]) {
      expect(p.x).toBeGreaterThanOrEqual(box.x - 1e-9);
      expect(p.x).toBeLessThanOrEqual(box.x + box.w + 1e-9);
      expect(p.y).toBeGreaterThanOrEqual(box.y - 1e-9);
      expect(p.y).toBeLessThanOrEqual(box.y + box.h + 1e-9);
    }
  }
  expect(edgePoint(g, 0)).toEqual(g.start);
  expect(edgePoint(g, 1)).toEqual(g.end);
});

test("visible_edges_are_culled", () => {
  const nodes: DiagramNode[] = [];
  const edges: DiagramEdge[] = [];
  const positions: Record<string, Point> = {};
  // 200 pairs far apart from each other: each link stays near its own pair.
  for (let i = 0; i < 200; i++) {
    nodes.push(table(`p${i}`), table(`c${i}`, ["id", `p${i}_id`]));
    edges.push(link(`c${i}`, `p${i}`));
    positions[`p${i}`] = { x: 0, y: i * 1000 };
    positions[`c${i}`] = { x: 400, y: i * 1000 };
  }
  const scene = sceneOf(nodes, edges, positions);
  const seen = visibleEdges(scene, { x: 0, y: 2900, w: 800, h: 1300 }, "detail");
  expect(seen.map((s) => s.edge.id)).toEqual(["c3.p3", "c4.p4"]);
});

test("hit_test_edge_finds_the_closest_link", () => {
  const scene = sceneOf(
    [table("a", ["id", "b_id", "c_id"]), table("b"), table("c")],
    [link("a", "b"), link("a", "c")],
    { b: { x: 0, y: 0 }, c: { x: 0, y: 400 }, a: { x: 600, y: 200 } },
  );
  const [ab, ac] = scene.model.edges;
  const onAb = edgePoint(edgeGeometry(scene, ab, "detail")!, 0.4);
  const onAc = edgePoint(edgeGeometry(scene, ac, "detail")!, 0.6);
  expect(distanceToEdge(edgeGeometry(scene, ab, "detail")!, onAb)).toBeLessThan(0.5);
  expect(hitTestEdge(scene, onAb, "detail")?.id).toBe("a.b");
  expect(hitTestEdge(scene, { x: onAc.x, y: onAc.y + 2 }, "detail")?.id).toBe("a.c");
  // Too far from both, and far away from everything.
  expect(hitTestEdge(scene, { x: onAb.x, y: onAb.y - 30 }, "detail")).toBeNull();
  expect(hitTestEdge(scene, { x: 5000, y: 5000 }, "detail")).toBeNull();
  // A wider tolerance (a touch, a zoomed-out view) reaches it.
  expect(hitTestEdge(scene, { x: onAb.x, y: onAb.y - 30 }, "detail", 40)?.id).toBe("a.b");
});

test("marks_are_shapes_per_cardinality", () => {
  const scene = sceneOf([table("a", ["id", "b_id"]), table("b")], [link("a", "b")], {
    b: { x: 0, y: 0 },
    a: { x: 500, y: 0 },
  });
  const g = edgeGeometry(scene, scene.model.edges[0], "detail")!;
  // Many to one, mandatory: a two-stroke crow's foot on the referencing side, a bar on the other.
  const many = edgeMarks(g, { childOne: false, optional: false });
  expect(many.circle).toBeNull();
  expect(many.lines).toHaveLength(3);
  // The foot opens onto the referencing table's side (x = 500), its tip away from it.
  expect(many.lines[0][0]).toEqual({ x: 500 - MARK.foot, y: g.start.y });
  expect(many.lines[0][1]).toEqual({ x: 500, y: g.start.y - MARK.spread });
  expect(many.lines[1][1]).toEqual({ x: 500, y: g.start.y + MARK.spread });
  // The bar is vertical, a little off the referenced table's side (x = 200).
  expect(many.lines[2][0].x).toBe(200 + MARK.bar);
  expect(many.lines[2][1].x).toBe(200 + MARK.bar);
  expect(many.lines[2][1].y - many.lines[2][0].y).toBe(2 * MARK.barHalf);
  // One to one: a bar on each side, no foot.
  const one = edgeMarks(g, { childOne: true, optional: false });
  expect(one.lines).toHaveLength(2);
  expect(one.lines[0][0].x).toBe(500 - MARK.bar);
  expect(one.lines[0][0].x).toBe(one.lines[0][1].x);
  // Optional: a circle past the bar on the referenced side.
  const optional = edgeMarks(g, { childOne: false, optional: true });
  expect(optional.circle).toEqual({ centre: { x: 200 + MARK.circleAt, y: g.end.y }, r: MARK.circleR });
  expect(optional.circle!.centre.x - optional.circle!.r).toBeGreaterThan(200 + MARK.bar);
});

test("points_that_are_not_points_hit_nothing", () => {
  const scene = sceneOf([table("a", ["id", "b_id"]), table("b")], [link("a", "b")], {
    b: { x: 0, y: 0 },
    a: { x: 500, y: 0 },
  });
  const g = edgeGeometry(scene, scene.model.edges[0], "detail")!;
  const bad = [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY];
  for (const x of [...bad, 10]) {
    for (const y of [...bad, 10]) {
      if (x === 10 && y === 10) continue;
      const what = `(${x}, ${y})`;
      // NaN compares false with everything: without a guard the topmost table would be "hit".
      expect(hitTest(scene, { x, y }), what).toBeNull();
      expect(hitTestEdge(scene, { x, y }, "detail"), what).toBeNull();
      expect(distanceToEdge(g, { x, y }), what).toBe(Infinity);
    }
  }
  // A tolerance that is not one reaches nothing either.
  const on = edgePoint(g, 0.5);
  for (const tolerance of [...bad, -1]) expect(hitTestEdge(scene, on, "detail", tolerance), String(tolerance)).toBeNull();
  expect(hitTestEdge(scene, on, "detail", 0)?.id).toBe("a.b");
  // The origin is a point like any other.
  expect(hitTest(scene, { x: 0, y: 0 })).toEqual({ id: "b", part: "header" });
  // A place on the curve that is not a number is its start; past the ends, the ends.
  for (const t of bad) expect(Object.values(edgePoint(g, t)).every(Number.isFinite), String(t)).toBe(true);
  expect(edgePoint(g, Number.NaN)).toEqual(g.start);
  expect(edgePoint(g, 7)).toEqual(g.end);
  // A zoom that is not a number is 100 %, as for the view.
  expect(lodFor(Number.NaN)).toBe("detail");
  expect(lodFor(0)).toBe("boxes");
});

// ---- #535: the grid of links gives exactly what looking at every link gave ----

/** A small deterministic generator (mulberry32). */
function random(seed: number) {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

test("indexed_visible_edges_match_the_full_walk_on_random_scenes_views_and_moves", () => {
  const next = random(535);
  const int = (lo: number, hi: number) => lo + Math.floor(next() * (hi - lo + 1));
  const pick = <T,>(xs: readonly T[]): T => xs[Math.floor(next() * xs.length)];
  const lods = ["detail", "names", "boxes"] as const;
  let compared = 0;
  let crossing = 0;
  let ofMoved = 0;
  for (let round = 0; round < 120; round++) {
    const count = int(2, 160);
    const spread = pick([500, 3000, 20000]);
    const nodes = Array.from({ length: count }, (_, i) => table(`t${i}`, ["id", ...Array.from({ length: int(0, 6) }, (_, k) => `t${k}_id`)]));
    const positions: Record<string, Point> = Object.create(null);
    // A few tables are not laid out: their links are never drawn.
    for (const n of nodes) if (next() > 0.05) positions[n.id] = { x: int(-spread, spread), y: int(-spread, spread) };
    const sizes = new Map<string, Size>();
    for (const n of nodes) sizes.set(n.id, { w: int(60, 400), h: int(30, 300) });
    const edges: DiagramEdge[] = [];
    const links = pick([10, 300, 1500]);
    for (let i = 0; i < links; i++) {
      const from = pick(nodes).id;
      // Mostly real tables; some self-links and some to a table that is not in the model.
      const to = next() < 0.05 ? from : next() < 0.03 ? "gone" : pick(nodes).id;
      edges.push(link(from, to, { id: `e${i}`, fromRow: next() < 0.2 ? null : `t${int(0, 6)}_id` }));
    }
    const model: DiagramModel = { schema: "public", nodes, edges };
    let scene = buildScene(model, sizes, positions);
    const check = (view: { x: number; y: number; w: number; h: number }, moved: string | null) => {
      const lod = pick(lods);
      const margin = pick([0, 0, 40, 200]);
      const want = visibleEdgesLinear(scene, view, lod, margin);
      const got = visibleEdges(scene, view, lod, margin);
      // The same links, in the same (drawing) order, with the same curves; the slow deep
      // comparison only when the quick one finds a difference, to show it.
      const same =
        got.length === want.length &&
        got.every((g, i) => g.edge === want[i].edge && JSON.stringify(g.geometry) === JSON.stringify(want[i].geometry));
      if (!same) expect({ view, lod, margin, got }).toEqual({ view, lod, margin, got: want });
      compared++;
      for (const { edge } of got) {
        const a = scene.byId.get(edge.from)!.rect;
        const b = scene.byId.get(edge.to)!.rect;
        const seen = { x: view.x - margin, y: view.y - margin, w: view.w + 2 * margin, h: view.h + 2 * margin };
        const touches = (r: typeof a) => r.x <= seen.x + seen.w && seen.x <= r.x + r.w && r.y <= seen.y + seen.h && seen.y <= r.y + r.h;
        if (!touches(a) && !touches(b)) crossing++;
        if (moved !== null && (edge.from === moved || edge.to === moved)) ofMoved++;
      }
    };
    for (let move = 0; move <= 4; move++) {
      let moved: string | null = null;
      if (move > 0 && scene.nodes.length > 0) {
        // A drag step: one table moved, sometimes far out of the diagram's first bounds.
        moved = pick(scene.nodes).node.id;
        const far = next() < 0.3 ? 4 * spread : spread;
        scene = moveNode(scene, moved, { x: int(-far, far), y: int(-far, far) });
      }
      for (let v = 0; v < 6; v++) {
        const zoom = pick([0.05, 0.3, 1, 3]);
        check({ x: int(-2 * spread, 2 * spread), y: int(-2 * spread, 2 * spread), w: 800 / zoom, h: 600 / zoom }, moved);
      }
      // A thin view across a link's middle, far from both of its tables.
      const e = scene.model.edges.length > 0 ? pick(scene.model.edges) : null;
      const g = e ? edgeGeometry(scene, e, "detail") : null;
      if (g) {
        const mid = edgePoint(g, 0.5);
        check({ x: mid.x - 1, y: mid.y - 1, w: 2, h: 2 }, moved);
      }
      // Around the moved table, and degenerate views (empty, the whole world).
      const m = moved !== null ? scene.byId.get(moved) : undefined;
      if (m) check({ x: m.rect.x - 50, y: m.rect.y - 50, w: 100, h: 100 }, moved);
      check({ x: int(-spread, spread), y: int(-spread, spread), w: 0, h: 0 }, moved);
      check({ x: -1e7, y: -1e7, w: 2e7, h: 2e7 }, moved);
    }
  }
  // The cases that matter were met: links seen with both tables off the view, a moved table's links.
  expect(compared).toBeGreaterThan(4_000);
  expect(crossing).toBeGreaterThan(100);
  expect(ofMoved).toBeGreaterThan(100);
});

// ---- #535 review: what the grid keeps, and which scenes may use it ----

/** A scene with enough links (more than the grid's threshold) for `visibleEdges` to use the grid. */
function gridScene(links = 300, salt = 0) {
  const nodes = Array.from({ length: 40 }, (_, i) => table(`t${i}`, ["id", "a_id"]));
  const positions: Record<string, Point> = {};
  nodes.forEach((n, i) => (positions[n.id] = { x: (i % 8) * 700, y: Math.floor(i / 8) * 500 }));
  const edges = Array.from({ length: links }, (_, i) =>
    link(`t${(i * 7 + salt) % 40}`, `t${(i * 13 + 3 + salt) % 40}`, { id: `e${salt}-${i}` }),
  );
  return sceneOf(nodes, edges, positions);
}

const WORLD = { x: -1e6, y: -1e6, w: 2e6, h: 2e6 };
const AROUND = { x: 0, y: 0, w: 1500, h: 900 };

function sameAsReference(scene: ReturnType<typeof gridScene>, view = AROUND) {
  const want = visibleEdgesLinear(scene, view, "detail");
  const got = visibleEdges(scene, view, "detail");
  expect(got.map((g) => g.edge.id)).toEqual(want.map((w) => w.edge.id));
  expect(got.map((g) => g.geometry)).toEqual(want.map((w) => w.geometry));
  return got.length;
}

test("a_long_run_of_moves_with_a_query_after_each_keeps_no_chain_of_earlier_scenes", () => {
  let scene = gridScene();
  sameAsReference(scene);
  for (let i = 0; i < 5_000; i++) {
    scene = moveNode(scene, `t${i % 40}`, { x: 1 + ((i * 37) % 6000), y: 1 + ((i * 91) % 4000) });
    // Before the query the scene knows the one it came from, and only that one...
    expect(pendingMoveChain(scene)).toBe(1);
    visibleEdges(scene, AROUND, "detail");
    // ...after it, nothing: the scene stands alone.
    expect(pendingMoveChain(scene)).toBe(0);
  }
  sameAsReference(scene);
});

test("many_moves_without_a_query_neither_overflow_the_stack_nor_keep_a_long_chain", () => {
  let scene = gridScene();
  sameAsReference(scene);
  for (let i = 0; i < 10_000; i++) {
    scene = moveNode(scene, `t${i % 40}`, { x: 1 + ((i * 37) % 6000), y: 1 + ((i * 91) % 4000) });
    expect(pendingMoveChain(scene)).toBeLessThanOrEqual(16);
  }
  sameAsReference(scene);
  expect(sameAsReference(scene, WORLD)).toBeGreaterThan(0);
  expect(pendingMoveChain(scene)).toBe(0);
});

test("a_few_moves_between_two_queries_still_give_the_reference_links", () => {
  let scene = gridScene();
  sameAsReference(scene);
  for (let round = 0; round < 40; round++) {
    for (let k = 0; k < 1 + (round % 6); k++) scene = moveNode(scene, `t${(round * 5 + k) % 40}`, { x: round * 90 + k * 300, y: k * 700 });
    sameAsReference(scene);
    sameAsReference(scene, WORLD);
  }
});

test("a_scene_with_the_same_byId_and_another_model_gets_its_own_index", () => {
  const a = gridScene(300, 0);
  sameAsReference(a);
  // Same tables and positions (the very same `byId`), a longer list of other links.
  const other = gridScene(500, 5);
  const b = { ...a, model: { ...a.model, edges: other.model.edges } };
  expect(b.byId).toBe(a.byId);
  expect(sameAsReference(b, WORLD)).toBe(visibleEdgesLinear(b, WORLD, "detail").length);
  sameAsReference(b);
  // And the other way: a shorter list than the grid that was built first.
  const c = { ...a, model: { ...a.model, edges: a.model.edges.slice(0, 260) } };
  sameAsReference(c, WORLD);
  sameAsReference(a, WORLD);
});

test("a_copy_with_other_nodes_as_hitAt_makes_uses_the_same_grid_and_stays_right", () => {
  const scene = gridScene();
  sameAsReference(scene, WORLD);
  // `hitAt` copies the scene with only the visible tables in `nodes`: same model, same `byId`, so
  // the same positions and reaches (a reach reads `byId`, never `nodes`).
  const copy = { ...scene, nodes: scene.nodes.slice(0, 5) };
  expect(copy.byId).toBe(scene.byId);
  sameAsReference(copy, WORLD);
  sameAsReference(copy);
});
