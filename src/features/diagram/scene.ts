// The scene: the diagram's model with a rectangle per table, and the geometry of its links.
// Pure functions shared by the screen, the PNG export and the SVG export.

import { HEADER_H, MIN_W, ROW_H } from "./metrics";
import type { DiagramEdge, DiagramModel, DiagramNode, Point, Rect, Size } from "./types";
import { inflate, intersects } from "./viewport";

/** How much of a table is drawn, from the zoom. */
export type Lod = "detail" | "names" | "boxes";

/** Column text from 50 %, table names from 20 %, plain boxes under that. */
export function lodFor(zoom: number): Lod {
  // A zoom that is not a number is read as 100 %, like the view does (`clampZoom`).
  const z = Number.isFinite(zoom) ? zoom : 1;
  return z >= 0.5 ? "detail" : z >= 0.2 ? "names" : "boxes";
}

export interface SceneNode {
  node: DiagramNode;
  rect: Rect;
}

export interface Scene {
  model: DiagramModel;
  /** In drawing order: the last one is on top. */
  nodes: SceneNode[];
  byId: Map<string, SceneNode>;
  /** The smallest rectangle around every table (all zeros for an empty scene). */
  bounds: Rect;
}

const EMPTY: Rect = { x: 0, y: 0, w: 0, h: 0 };

function boundsOf(nodes: SceneNode[]): Rect {
  if (nodes.length === 0) return EMPTY;
  let left = Infinity;
  let top = Infinity;
  let right = -Infinity;
  let bottom = -Infinity;
  for (const { rect } of nodes) {
    if (rect.x < left) left = rect.x;
    if (rect.y < top) top = rect.y;
    if (rect.x + rect.w > right) right = rect.x + rect.w;
    if (rect.y + rect.h > bottom) bottom = rect.y + rect.h;
  }
  return { x: left, y: top, w: right - left, h: bottom - top };
}

/** Rows a box draws under its header: its column rows, plus the "more columns" row. */
export function rowCount(n: DiagramNode): number {
  return n.rows.length + (n.moreRows > 0 ? 1 : 0);
}

const usable = (n: number | undefined): n is number => typeof n === "number" && Number.isFinite(n);

/**
 * One rectangle per node of the model, in the model's order. A node without a usable position
 * is left out (it is not laid out yet), with the links that touch it; a node without a usable
 * size gets the smallest box that holds its rows.
 */
export function buildScene(model: DiagramModel, sizes: Map<string, Size>, positions: Record<string, Point>): Scene {
  const nodes: SceneNode[] = [];
  const byId = new Map<string, SceneNode>();
  for (const node of model.nodes) {
    if (byId.has(node.id)) continue;
    const p = Object.prototype.hasOwnProperty.call(positions, node.id) ? positions[node.id] : undefined;
    if (!p || !usable(p.x) || !usable(p.y)) continue;
    const s = sizes.get(node.id);
    const w = s && usable(s.w) && s.w > 0 ? s.w : MIN_W;
    const h = s && usable(s.h) && s.h > 0 ? s.h : HEADER_H + ROW_H * rowCount(node);
    const sn: SceneNode = { node, rect: { x: p.x, y: p.y, w, h } };
    nodes.push(sn);
    byId.set(node.id, sn);
  }
  return { model, nodes, byId, bounds: boundsOf(nodes) };
}

/** The scene with table `id` moved so that its top left corner is at `p` (same drawing order). */
export function moveNode(scene: Scene, id: string, p: Point): Scene {
  const old = scene.byId.get(id);
  if (!old || !usable(p.x) || !usable(p.y)) return scene;
  if (old.rect.x === p.x && old.rect.y === p.y) return scene;
  const moved: SceneNode = { node: old.node, rect: { ...old.rect, x: p.x, y: p.y } };
  const nodes = scene.nodes.map((n) => (n === old ? moved : n));
  const byId = new Map(scene.byId);
  byId.set(id, moved);
  // The links' index of `scene` stays good for every link but this table's (see `edgeIndexOf`).
  // Only the base's `byId` is kept (not its `Scene`: no nodes array, no bounds), and only up to
  // `MAX_MOVE_CHAIN` moves without a query between them: past that the next query builds a grid.
  const from = movedFrom.get(scene.byId);
  const depth = from ? from.depth + 1 : 1;
  if (depth <= MAX_MOVE_CHAIN) movedFrom.set(byId, { base: scene.byId, model: scene.model, id, depth });
  return { model: scene.model, nodes, byId, bounds: boundsOf(nodes) };
}

/** The tables that touch `r`, in drawing order. */
export function visibleNodes(scene: Scene, r: Rect): SceneNode[] {
  return scene.nodes.filter((n) => intersects(n.rect, r));
}

/** Index of the row drawn at world height `y` in a box: null on the header and under the rows. */
function rowIndexAt(sn: SceneNode, y: number): number | null {
  const i = Math.floor((y - sn.rect.y - HEADER_H) / ROW_H);
  return i >= 0 && i < sn.node.rows.length ? i : null;
}

export interface Hit {
  id: string;
  part: "header" | "body";
  /** Index in the node's `rows` of the column row under the point (body only). */
  row?: number;
}

/** The table under a world point: the last one drawn wins. */
export function hitTest(scene: Scene, world: Point): Hit | null {
  // A point that is not one (NaN compares false with everything) is on no table.
  if (!usable(world.x) || !usable(world.y)) return null;
  for (let i = scene.nodes.length - 1; i >= 0; i--) {
    const sn = scene.nodes[i];
    const { rect } = sn;
    if (world.x < rect.x || world.x > rect.x + rect.w || world.y < rect.y || world.y > rect.y + rect.h) continue;
    if (world.y < rect.y + HEADER_H) return { id: sn.node.id, part: "header" };
    const row = rowIndexAt(sn, world.y);
    return row === null ? { id: sn.node.id, part: "body" } : { id: sn.node.id, part: "body", row };
  }
  return null;
}

/** A link's curve: a cubic Bézier that leaves and arrives horizontally. */
export interface EdgeGeometry {
  /** On the referencing table. */
  start: Point;
  c1: Point;
  c2: Point;
  /** On the referenced table. */
  end: Point;
  /** The side of the box the curve leaves from, as its horizontal direction (1 = right). */
  startDir: -1 | 1;
  endDir: -1 | 1;
}

/** How far a self-link's loop goes out of the right side of its table. */
const LOOP_OUT = 48;
/** The shortest and longest horizontal pull of a link's control points. */
const MIN_PULL = 24;
const MAX_PULL = 240;

const rowIndexes = new WeakMap<DiagramNode, Map<string, number>>();

/** Index of the row named `name` in a node (first one wins), cached per node. */
function rowIndex(n: DiagramNode, name: string): number | undefined {
  let index = rowIndexes.get(n);
  if (!index) {
    index = new Map();
    for (let i = 0; i < n.rows.length; i++) if (!index.has(n.rows[i].name)) index.set(n.rows[i].name, i);
    rowIndexes.set(n, index);
  }
  return index.get(name);
}

/** The height a link meets a box at: its row at `detail` (the header without one), else the middle. */
function anchorY(sn: SceneNode, row: string | null, lod: Lod): number {
  if (lod !== "detail") return sn.rect.y + sn.rect.h / 2;
  const i = row === null ? undefined : rowIndex(sn.node, row);
  if (i === undefined) return sn.rect.y + Math.min(HEADER_H, sn.rect.h) / 2;
  return Math.min(sn.rect.y + sn.rect.h, sn.rect.y + HEADER_H + ROW_H * (i + 0.5));
}

/**
 * The curve of a link, or null when one of its tables is not in the scene. At `detail` it goes
 * from the middle of row `fromRow` to the middle of row `toRow`, each on the side that faces
 * the other table; at the other levels from the middle of one side to the middle of the other.
 * Tables above one another are linked on their right sides; a self-link loops on the right.
 */
export function edgeGeometry(scene: Scene, e: DiagramEdge, lod: Lod): EdgeGeometry | null {
  const a = scene.byId.get(e.from);
  const b = scene.byId.get(e.to);
  if (!a || !b) return null;
  if (a === b || e.self) {
    const r = a.rect;
    const right = r.x + r.w;
    let y1: number;
    let y2: number;
    if (lod === "detail") {
      y1 = anchorY(a, e.fromRow, lod);
      y2 = anchorY(a, e.toRow, lod);
      if (Math.abs(y1 - y2) < ROW_H / 2) {
        // The column references itself, or both ends are on the header: open the loop.
        const mid = (y1 + y2) / 2;
        y1 = mid - ROW_H / 4;
        y2 = mid + ROW_H / 4;
      }
    } else {
      y1 = r.y + r.h / 3;
      y2 = r.y + (2 * r.h) / 3;
    }
    return {
      start: { x: right, y: y1 },
      c1: { x: right + LOOP_OUT, y: y1 },
      c2: { x: right + LOOP_OUT, y: y2 },
      end: { x: right, y: y2 },
      startDir: 1,
      endDir: 1,
    };
  }
  const ra = a.rect;
  const rb = b.rect;
  let startDir: -1 | 1 = 1;
  let endDir: -1 | 1 = 1;
  if (ra.x + ra.w <= rb.x) endDir = -1;
  else if (rb.x + rb.w <= ra.x) startDir = -1;
  const start = { x: startDir === 1 ? ra.x + ra.w : ra.x, y: anchorY(a, e.fromRow, lod) };
  const end = { x: endDir === 1 ? rb.x + rb.w : rb.x, y: anchorY(b, e.toRow, lod) };
  const pull = Math.min(MAX_PULL, Math.max(MIN_PULL, Math.abs(end.x - start.x) / 2));
  return {
    start,
    c1: { x: start.x + startDir * pull, y: start.y },
    c2: { x: end.x + endDir * pull, y: end.y },
    end,
    startDir,
    endDir,
  };
}

/** A rectangle that holds the whole curve (the box of its four points). */
export function edgeBounds(g: EdgeGeometry): Rect {
  const left = Math.min(g.start.x, g.c1.x, g.c2.x, g.end.x);
  const top = Math.min(g.start.y, g.c1.y, g.c2.y, g.end.y);
  return {
    x: left,
    y: top,
    w: Math.max(g.start.x, g.c1.x, g.c2.x, g.end.x) - left,
    h: Math.max(g.start.y, g.c1.y, g.c2.y, g.end.y) - top,
  };
}

/**
 * A rectangle that holds a link whatever the level of detail, from its two boxes alone (no
 * row lookup): the cheap test that drops the links far from the view. Null: a table is absent.
 */
export function edgeReach(scene: Scene, e: DiagramEdge): Rect | null {
  const a = scene.byId.get(e.from);
  const b = scene.byId.get(e.to);
  if (!a || !b) return null;
  const left = Math.min(a.rect.x, b.rect.x);
  const top = Math.min(a.rect.y, b.rect.y);
  const right = Math.max(a.rect.x + a.rect.w, b.rect.x + b.rect.w);
  const bottom = Math.max(a.rect.y + a.rect.h, b.rect.y + b.rect.h);
  return { x: left - MAX_PULL, y: top, w: right - left + 2 * MAX_PULL, h: bottom - top };
}

/**
 * Links looked at by `visibleEdges` since the program started: the work a frame does, counted
 * so that tests can check it without a clock. Never read by the app (a plain number: it would
 * take 2^53 links to lose precision).
 */
export const edgeWork = { visited: 0 };

/**
 * A grid over the links' reaches (`edgeReach`), so that a frame looks only at the links near
 * the view instead of all of them (#535). Built once per scene; a scene made by `moveNode`
 * reuses its base's grid, with the moved table's links looked at on every query (`loose`).
 */
interface EdgeIndex {
  /** Top left corner of cell (0, 0), and the side of a cell (world units). */
  x: number;
  y: number;
  cell: number;
  cols: number;
  rows: number;
  /** Per cell (row by row), the positions in `model.edges` of the links whose reach touches it. */
  cells: number[][];
  /** Links whose reach covers too many cells to be listed in each: looked at on every query. */
  wide: number[];
  /** Links whose ends moved since the grid was built: looked at on every query. */
  loose: number[];
  /** The model the grid was made for: a scene of another model never uses it. */
  model: DiagramModel;
  /** One mark per link, to take each candidate once per query. */
  marks: Uint32Array;
  stamp: { n: number };
}

/** At most this many cells across the larger side of the diagram, and never smaller cells. */
const GRID_CELLS = 64;
const MIN_CELL = 256;
/** A link over more cells than this is a `wide` one. */
const WIDE_CELLS = 64;

/**
 * Per `byId` (shared by a scene and its copies with other nodes, as `hitAt` makes: same model,
 * same positions, only the list `nodes` differs): the index, used only for its own model.
 */
const edgeIndexes = new WeakMap<Map<string, SceneNode>, EdgeIndex>();
/** Per `byId` made by `moveNode`: the scene it was made from and the table it moved. */
const movedFrom = new WeakMap<
  Map<string, SceneNode>,
  { base: Map<string, SceneNode>; model: DiagramModel; id: string; depth: number }
>();
/** Moves between two queries that keep their chain; more, and the query rebuilds the grid. */
const MAX_MOVE_CHAIN = 16;

/** Test only: the moves a query on `scene` would still have to walk back through. */
export function pendingMoveChain(scene: Scene): number {
  let n = 0;
  for (let e = movedFrom.get(scene.byId); e; e = movedFrom.get(e.base)) n++;
  return n;
}
/** Per model: the positions in `edges` of the links of each table. */
const edgesByNode = new WeakMap<DiagramModel, Map<string, number[]>>();

function linksOf(model: DiagramModel, id: string): number[] {
  let byNode = edgesByNode.get(model);
  if (!byNode) {
    byNode = new Map();
    const add = (node: string, i: number) => {
      const list = byNode!.get(node);
      if (list) list.push(i);
      else byNode!.set(node, [i]);
    };
    model.edges.forEach((e, i) => {
      add(e.from, i);
      if (e.to !== e.from) add(e.to, i);
    });
    edgesByNode.set(model, byNode);
  }
  return byNode.get(id) ?? [];
}

function buildEdgeIndex(scene: Scene): EdgeIndex {
  const edges = scene.model.edges;
  const b = scene.bounds;
  // Every reach is within the tables' bounds, widened by the pull on both sides.
  const x = b.x - MAX_PULL;
  const y = b.y;
  const cell = Math.max(MIN_CELL, Math.ceil(Math.max(b.w + 2 * MAX_PULL, b.h) / GRID_CELLS));
  const cols = Math.max(1, Math.ceil((b.w + 2 * MAX_PULL) / cell) + 1);
  const rows = Math.max(1, Math.ceil(b.h / cell) + 1);
  const cells: number[][] = Array.from({ length: cols * rows }, () => []);
  const wide: number[] = [];
  for (let i = 0; i < edges.length; i++) {
    const reach = edgeReach(scene, edges[i]);
    if (!reach) continue;
    const c0 = clampCell(Math.floor((reach.x - x) / cell), cols);
    const c1 = clampCell(Math.floor((reach.x + reach.w - x) / cell), cols);
    const r0 = clampCell(Math.floor((reach.y - y) / cell), rows);
    const r1 = clampCell(Math.floor((reach.y + reach.h - y) / cell), rows);
    if ((c1 - c0 + 1) * (r1 - r0 + 1) > WIDE_CELLS) {
      wide.push(i);
      continue;
    }
    for (let r = r0; r <= r1; r++) for (let c = c0; c <= c1; c++) cells[r * cols + c].push(i);
  }
  return { x, y, cell, cols, rows, cells, wide, loose: [], model: scene.model, marks: new Uint32Array(edges.length), stamp: { n: 0 } };
}

function clampCell(i: number, n: number): number {
  return i < 0 ? 0 : i >= n ? n - 1 : i;
}

/**
 * The index of a scene's links: built once per scene; for a scene made by `moveNode`, the
 * index of the scene it was made from, with the moved table's links loose (their reach is the
 * only one that changed). Rebuilt when a quarter of the links are loose.
 */
function edgeIndexOf(scene: Scene): EdgeIndex {
  const usableIndex = (i: EdgeIndex | undefined): i is EdgeIndex =>
    i !== undefined && i.model === scene.model && i.marks.length === scene.model.edges.length;
  const known = edgeIndexes.get(scene.byId);
  if (usableIndex(known)) return known;
  // Walk back (at most MAX_MOVE_CHAIN steps, no recursion) to the first scene with an index.
  const walked: { byId: Map<string, SceneNode>; id: string }[] = [];
  let base: EdgeIndex | undefined;
  let at = scene.byId;
  for (let e = movedFrom.get(at); e && e.model === scene.model; e = movedFrom.get(at)) {
    walked.push({ byId: at, id: e.id });
    at = e.base;
    const found = edgeIndexes.get(at);
    if (usableIndex(found)) {
      base = found;
      break;
    }
  }
  const limit = scene.model.edges.length / 4;
  let index: EdgeIndex | undefined;
  if (base && base.loose.length < limit) {
    const loose = new Set(base.loose);
    for (const w of walked) for (const i of linksOf(scene.model, w.id)) loose.add(i);
    if (loose.size < limit) index = { ...base, loose: [...loose] };
  }
  index ??= buildEdgeIndex(scene);
  edgeIndexes.set(scene.byId, index);
  // Resolved: the chain is no longer needed, nothing keeps the earlier scenes' maps.
  for (const w of walked) movedFrom.delete(w.byId);
  movedFrom.delete(scene.byId);
  return index;
}

/** The positions in `model.edges` of the links whose reach may touch `view`, in model order. */
function candidates(index: EdgeIndex, view: Rect): number[] {
  const out: number[] = [];
  const stamp = ++index.stamp.n;
  const take = (i: number) => {
    if (index.marks[i] === stamp) return;
    index.marks[i] = stamp;
    out.push(i);
  };
  // A view past the grid on one side touches no listed link (the clamps would pick the border
  // cells: a superset, never fewer).
  const c0 = clampCell(Math.floor((view.x - index.x) / index.cell), index.cols);
  const c1 = clampCell(Math.floor((view.x + view.w - index.x) / index.cell), index.cols);
  const r0 = clampCell(Math.floor((view.y - index.y) / index.cell), index.rows);
  const r1 = clampCell(Math.floor((view.y + view.h - index.y) / index.cell), index.rows);
  for (let r = r0; r <= r1; r++) for (let c = c0; c <= c1; c++) for (const i of index.cells[r * index.cols + c]) take(i);
  for (const i of index.wide) take(i);
  for (const i of index.loose) take(i);
  return out.sort((a, b) => a - b);
}

/** The links whose curve may touch `r` (`margin` world units around it), with their curve. */
export function visibleEdges(
  scene: Scene,
  r: Rect,
  lod: Lod,
  margin = 0,
): { edge: DiagramEdge; geometry: EdgeGeometry }[] {
  const out: { edge: DiagramEdge; geometry: EdgeGeometry }[] = [];
  const view = inflate(r, margin);
  const edges = scene.model.edges;
  const look = (edge: DiagramEdge) => {
    const reach = edgeReach(scene, edge);
    if (!reach || !intersects(reach, view)) return;
    const geometry = edgeGeometry(scene, edge, lod);
    if (geometry && intersects(edgeBounds(geometry), view)) out.push({ edge, geometry });
  };
  // `inflate` makes any rectangle finite; the grid is for scenes with enough links to pay for it.
  if (edges.length < MIN_INDEXED_EDGES) {
    edgeWork.visited += edges.length;
    for (const edge of edges) look(edge);
    return out;
  }
  const near = candidates(edgeIndexOf(scene), view);
  edgeWork.visited += near.length;
  for (const i of near) look(edges[i]);
  return out;
}

/** Under this many links, a frame looks at them all: cheaper than building a grid. */
const MIN_INDEXED_EDGES = 256;

/** The point of a curve at `t`, kept in [0, 1] (the start for a `t` that is not a number). */
export function edgePoint(g: EdgeGeometry, at: number): Point {
  const t = Number.isFinite(at) ? Math.min(1, Math.max(0, at)) : 0;
  const u = 1 - t;
  const a = u * u * u;
  const b = 3 * u * u * t;
  const c = 3 * u * t * t;
  const d = t * t * t;
  return {
    x: a * g.start.x + b * g.c1.x + c * g.c2.x + d * g.end.x,
    y: a * g.start.y + b * g.c1.y + c * g.c2.y + d * g.end.y,
  };
}

/** Straight pieces a curve is cut into to measure a distance to it. */
const HIT_STEPS = 24;

function distanceToSegment(p: Point, a: Point, b: Point): number {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const length2 = dx * dx + dy * dy;
  const t = length2 === 0 ? 0 : Math.min(1, Math.max(0, ((p.x - a.x) * dx + (p.y - a.y) * dy) / length2));
  return Math.hypot(p.x - (a.x + t * dx), p.y - (a.y + t * dy));
}

/** Distance from a world point to a link's curve (to its 24-piece outline). */
export function distanceToEdge(g: EdgeGeometry, world: Point): number {
  if (!usable(world.x) || !usable(world.y)) return Infinity;
  let best = Infinity;
  let previous = g.start;
  for (let i = 1; i <= HIT_STEPS; i++) {
    const next = edgePoint(g, i / HIT_STEPS);
    const d = distanceToSegment(world, previous, next);
    if (d < best) best = d;
    previous = next;
  }
  return best;
}

/**
 * The link under a world point, within `tolerance` world units: the closest one, the last of
 * the model on a tie (it is drawn last). Tables hide links: ask `hitTest` first.
 */
export function hitTestEdge(scene: Scene, world: Point, lod: Lod, tolerance = 4): DiagramEdge | null {
  if (!usable(world.x) || !usable(world.y) || !usable(tolerance) || tolerance < 0) return null;
  let best: DiagramEdge | null = null;
  let bestDistance = tolerance;
  const around: Rect = { x: world.x - tolerance, y: world.y - tolerance, w: 2 * tolerance, h: 2 * tolerance };
  for (const { edge, geometry } of visibleEdges(scene, around, lod)) {
    const d = distanceToEdge(geometry, world);
    if (d <= bestDistance) {
      best = edge;
      bestDistance = d;
    }
  }
  return best;
}

/** One end of a link, as shapes: straight strokes and, for "zero or one", a circle. */
export interface EdgeMarks {
  lines: [Point, Point][];
  circle: { centre: Point; r: number } | null;
}

/** Sizes of the crow's foot notation (world units). */
export const MARK = { foot: 10, spread: 5, bar: 8, barHalf: 5, circleAt: 15, circleR: 3.5 } as const;

/**
 * The crow's foot marks of a link (spec D15), all shapes, no colour:
 * - on the referencing table: a crow's foot ("many"), or a bar ("one") when `childOne`;
 * - on the referenced table: a bar ("one"), with a circle ("zero or one") when `optional`.
 */
export function edgeMarks(g: EdgeGeometry, e: Pick<DiagramEdge, "childOne" | "optional">): EdgeMarks {
  const lines: [Point, Point][] = [];
  const bar = (at: Point, dir: -1 | 1): [Point, Point] => [
    { x: at.x + dir * MARK.bar, y: at.y - MARK.barHalf },
    { x: at.x + dir * MARK.bar, y: at.y + MARK.barHalf },
  ];
  if (e.childOne) lines.push(bar(g.start, g.startDir));
  else {
    const tip = { x: g.start.x + g.startDir * MARK.foot, y: g.start.y };
    lines.push([tip, { x: g.start.x, y: g.start.y - MARK.spread }], [tip, { x: g.start.x, y: g.start.y + MARK.spread }]);
  }
  lines.push(bar(g.end, g.endDir));
  const circle = e.optional
    ? { centre: { x: g.end.x + g.endDir * MARK.circleAt, y: g.end.y }, r: MARK.circleR }
    : null;
  return { lines, circle };
}
