// The board's layout engine (spec §4 "Disposition", decision M10): a twelve-column grid of
// whole cells. A widget dropped on others pushes them down, in cascade, then every widget
// floats up as far as it can: no widget is ever lost under another and no hole stays.
// Pure functions over plain rectangles, so the grid component and the board share them.
import { GRID_COLUMNS, MAX_H as LIMIT_MAX_H, MAX_Y, MIN_H as LIMIT_MIN_H, MIN_W as LIMIT_MIN_W } from "./limits";

/** A widget's place on the grid, in cells: column `x`, row `y`, `w` columns by `h` rows. */
export interface Rect {
  id: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

export const COLUMNS = GRID_COLUMNS;
export const MIN_W = LIMIT_MIN_W;
export const MIN_H = LIMIT_MIN_H;
export const MAX_H = LIMIT_MAX_H;

/** `v` rounded to a whole cell and kept in `lo..=hi` (anything not a number gives `lo`). */
function bound(v: number, lo: number, hi: number): number {
  return Number.isFinite(v) ? Math.min(Math.max(Math.round(v), lo), hi) : lo;
}

/** Do two rectangles share at least one cell? (Touching edges do not.) */
export function collides(a: Omit<Rect, "id">, b: Omit<Rect, "id">): boolean {
  return a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
}

/** `r` inside the grid: whole cells, sizes within the bounds, never past the right edge. */
export function clamp(r: Rect): Rect {
  const w = bound(r.w, MIN_W, COLUMNS);
  const h = bound(r.h, MIN_H, MAX_H);
  return { id: r.id, x: bound(r.x, 0, COLUMNS - w), y: bound(r.y, 0, MAX_Y), w, h };
}

const byPosition = (a: Rect, b: Rect) => a.y - b.y || a.x - b.x;

/**
 * Every widget moved up until it touches another one or the top edge, in the order of their
 * rows then columns. Widgets that overlap on the way in (a hand-edited board) are moved down
 * first. The result keeps the order of `rects`.
 */
export function compact(rects: Rect[]): Rect[] {
  const order = rects.map((r, i) => ({ r, i })).sort((a, b) => byPosition(a.r, b.r) || a.i - b.i);
  const placed: Rect[] = [];
  const out: Rect[] = new Array(rects.length);
  for (const { r, i } of order) {
    const next = { ...r };
    for (let hits = placed.filter((p) => collides(p, next)); hits.length; hits = placed.filter((p) => collides(p, next)))
      next.y = Math.max(...hits.map((p) => p.y + p.h));
    const sideBySide = placed.filter((p) => p.x < next.x + next.w && next.x < p.x + p.w && p.y + p.h <= next.y);
    next.y = Math.max(0, ...sideBySide.map((p) => p.y + p.h));
    placed.push(next);
    out[i] = next;
  }
  return out;
}

/**
 * The layout with widget `id` put at `target` (bounded by `clamp`): the widgets it covers are
 * pushed down, those in turn push the ones they cover, then everything is compacted. When the
 * widget moves (not a resize), a covered widget that fits whole above it goes there instead:
 * that is how a widget passes below its neighbour. The result keeps the order of `rects`.
 */
export function place(rects: Rect[], id: string, target: Omit<Rect, "id">): Rect[] {
  const at = rects.findIndex((r) => r.id === id);
  if (at < 0) return rects;
  const before = rects[at];
  const items = rects.map((r) => ({ ...r }));
  const moved = clamp({ ...target, id });
  items[at] = moved;
  const swap = moved.x !== before.x || moved.y !== before.y;
  const queue: Rect[] = [moved];
  while (queue.length) {
    const mover = queue.shift() as Rect;
    const hits = items.filter((o) => o !== mover && o !== moved && collides(o, mover)).sort(byPosition);
    for (const o of hits) {
      if (!collides(o, mover)) continue;
      if (swap && mover === moved) {
        const above = { ...o, y: moved.y - o.h };
        if (above.y >= 0 && !items.some((p) => p !== o && collides(p, above))) {
          o.y = above.y;
          continue;
        }
      }
      o.y = mover.y + mover.h;
      queue.push(o);
    }
  }
  return compact(items);
}

/**
 * One keyboard step of widget `id` (`dx`, `dy` = −1, 0 or 1): the nearest position in that
 * direction where it actually lands. A plain one-row step down would float back up, so the
 * step goes on until the widget passes its neighbour. `rects` itself when it cannot move.
 */
export function moveBy(rects: Rect[], id: string, dx: number, dy: number): Rect[] {
  const start = rects.find((r) => r.id === id);
  if (!start || (dx === 0 && dy === 0)) return rects;
  const bottom = Math.max(0, ...rects.filter((r) => r !== start).map((r) => r.y + r.h));
  const steps = dy > 0 ? bottom - start.y + 1 : COLUMNS + MAX_Y;
  let prev: Rect = start;
  for (let i = 1; i <= steps; i++) {
    const t = clamp({ ...start, x: start.x + dx * i, y: start.y + dy * i });
    if (t.x === prev.x && t.y === prev.y) break;
    prev = t;
    const next = place(rects, id, t);
    const landed = next.find((r) => r.id === id) as Rect;
    if (landed.x !== start.x || landed.y !== start.y) return next;
  }
  return rects;
}

/**
 * Widget `id` one cell wider or narrower (`dw`), taller or shorter (`dh`), from its
 * bottom-right corner: the top-left corner stays. `rects` itself at a bound.
 */
export function resizeBy(rects: Rect[], id: string, dw: number, dh: number): Rect[] {
  const r = rects.find((x) => x.id === id);
  if (!r) return rects;
  const w = bound(r.w + dw, MIN_W, COLUMNS - r.x);
  const h = bound(r.h + dh, MIN_H, MAX_H);
  if (w === r.w && h === r.h) return rects;
  return place(rects, id, { x: r.x, y: r.y, w, h });
}

/** The first place, row by row then column by column, where a `w` × `h` widget fits. */
export function firstFree(rects: Rect[], w: number, h: number): { x: number; y: number } {
  const size = clamp({ id: "", x: 0, y: 0, w, h });
  for (let y = 0; ; y++) {
    for (let x = 0; x <= COLUMNS - size.w; x++) {
      const spot = { ...size, x, y };
      if (!rects.some((r) => collides(r, spot))) return { x, y };
    }
  }
}

/**
 * The cell under a point of the grid (`px`, `py` from its top-left corner), the grid being
 * `width` pixels wide with rows of `rowPx`; a point outside gives the nearest cell.
 */
export function cellFromPoint(px: number, py: number, width: number, rowPx: number): { x: number; y: number } {
  const col = width > 0 ? Math.floor((px * COLUMNS) / width) : 0;
  const row = rowPx > 0 ? Math.floor(py / rowPx) : 0;
  return { x: Math.min(Math.max(col, 0), COLUMNS - 1), y: Math.max(row, 0) };
}
