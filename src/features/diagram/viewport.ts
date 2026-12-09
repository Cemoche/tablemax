// The view of the diagram: pure maths between world coordinates (the layout's positions, at
// zoom 1) and screen coordinates (CSS pixels of the canvas, origin at its top left corner).

import { MAX_ZOOM, MIN_ZOOM } from "./metrics";
import type { Point, Rect, Size, Viewport } from "./types";

// Every function here is total: whatever it is given (NaN, an infinity, a zoom of zero, a view
// without a size yet), it returns finite numbers. A coordinate that is not a finite number
// counts as 0, a zoom is brought inside its bounds, a length is never negative.

/** Coordinates are kept within this distance of the origin, so that no product overflows. */
const FAR = 1e12;

const finite = (n: number, fallback: number) => (Number.isFinite(n) ? Math.min(FAR, Math.max(-FAR, n)) : fallback);
const length = (n: number) => Math.max(0, finite(n, 0));

/** A zoom inside `[MIN_ZOOM, MAX_ZOOM]` (an infinity is the nearest bound); NaN becomes 1. */
export function clampZoom(zoom: number): number {
  return Number.isNaN(zoom) ? 1 : Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, zoom));
}

/** `v` with finite coordinates and a zoom inside its bounds: the same object when it already is. */
export function saneViewport(v: Viewport): Viewport {
  const x = finite(v.x, 0);
  const y = finite(v.y, 0);
  const zoom = clampZoom(v.zoom);
  return x === v.x && y === v.y && zoom === v.zoom ? v : { x, y, zoom };
}

const sanePoint = (p: Point): Point => ({ x: finite(p.x, 0), y: finite(p.y, 0) });
const saneSize = (s: Size): Size => ({ w: length(s.w), h: length(s.h) });
const saneRect = (r: Rect): Rect => ({ x: finite(r.x, 0), y: finite(r.y, 0), w: length(r.w), h: length(r.h) });

/** World point → screen point. */
export function toScreen(view: Viewport, point: Point): Point {
  const v = saneViewport(view);
  const p = sanePoint(point);
  return { x: (p.x - v.x) * v.zoom, y: (p.y - v.y) * v.zoom };
}

/** Screen point → world point. */
export function toWorld(view: Viewport, point: Point): Point {
  const v = saneViewport(view);
  const p = sanePoint(point);
  return { x: p.x / v.zoom + v.x, y: p.y / v.zoom + v.y };
}

/**
 * Zooms by `factor` around a screen point: the world point under it stays under it. The zoom
 * stays inside `[MIN_ZOOM, MAX_ZOOM]`.
 */
export function zoomAt(view: Viewport, screen: Point, factor: number): Viewport {
  const v = saneViewport(view);
  const zoom = clampZoom(v.zoom * (Number.isFinite(factor) ? factor : 1));
  if (zoom === v.zoom) return v;
  const at = sanePoint(screen);
  const world = toWorld(v, at);
  return { x: world.x - at.x / zoom, y: world.y - at.y / zoom, zoom };
}

/** Sets the zoom (kept inside its bounds) around a screen point, like `zoomAt`. */
export function zoomTo(view: Viewport, screen: Point, zoom: number): Viewport {
  const v = saneViewport(view);
  return zoomAt(v, screen, clampZoom(Number.isFinite(zoom) ? zoom : v.zoom) / v.zoom);
}

/**
 * The view moved by `delta` screen pixels: `panBy(v, { x: 10, y: 0 })` shows what was 10 px to
 * the right (a scroll); a drag that follows the pointer pans by the opposite of its movement.
 */
export function panBy(view: Viewport, delta: Point): Viewport {
  const v = saneViewport(view);
  const d = sanePoint(delta);
  if (d.x === 0 && d.y === 0) return v;
  return saneViewport({ x: v.x + d.x / v.zoom, y: v.y + d.y / v.zoom, zoom: v.zoom });
}

/** CSS pixels of one wheel "line" (`deltaMode` 1, Firefox and some mice). */
const WHEEL_LINE = 16;
/** How fast a wheel or pinch zooms: the factor is `exp(-pixels × WHEEL_ZOOM)`. */
const WHEEL_ZOOM = 0.002;
/** One wheel event zooms by this factor at most (or its inverse): a fast flick stays usable. */
const WHEEL_MAX_FACTOR = 2;

/**
 * A wheel delta in CSS pixels, whatever its `deltaMode` (0: pixels, 1: lines, 2: pages of
 * `page` pixels). Not a number: 0.
 */
export function wheelPixels(delta: number, mode: number, page: number): number {
  const d = finite(delta, 0);
  if (mode === 1) return d * WHEEL_LINE;
  if (mode === 2) return d * length(page);
  return d;
}

/**
 * The zoom factor of a vertical wheel delta of `pixels` (Ctrl / ⌘ + wheel, or a pinch, which
 * the browser reports as a wheel with `ctrlKey`): up zooms in, down zooms out, within
 * `[1 / WHEEL_MAX_FACTOR, WHEEL_MAX_FACTOR]` per event; 1 for a value that is not a number.
 */
export function wheelZoomFactor(pixels: number): number {
  // The exponent is bounded first (exp of a huge delta is Infinity), the factor then exactly.
  const limit = Math.log(WHEEL_MAX_FACTOR);
  const f = Math.exp(Math.min(limit, Math.max(-limit, -finite(pixels, 0) * WHEEL_ZOOM)));
  return Math.min(WHEEL_MAX_FACTOR, Math.max(1 / WHEEL_MAX_FACTOR, f));
}

/** The viewport whose centre shows the centre of `r` at `zoom` (all three already sane). */
function centred(r: Rect, view: Size, zoom: number): Viewport {
  return { x: r.x + r.w / 2 - view.w / zoom / 2, y: r.y + r.h / 2 - view.h / zoom / 2, zoom };
}

/**
 * The whole of `bounds` inside the view, centred, with `margin` screen pixels around it. Never
 * zooms in past 100 %; a diagram too big for the smallest zoom is centred at that zoom.
 */
export function fit(bounds: Rect, view: Size, margin = 40): Viewport {
  const b = saneRect(bounds);
  const size = saneSize(view);
  const m = length(margin);
  const availW = Math.max(1, size.w - 2 * m);
  const availH = Math.max(1, size.h - 2 * m);
  const zoom = Math.min(1, b.w > 0 ? availW / b.w : 1, b.h > 0 ? availH / b.h : 1);
  return centred(b, size, Math.max(MIN_ZOOM, zoom));
}

/** `r` in the middle of the view, at the current zoom or at `minZoom` when that is closer. */
export function centerOn(view: Viewport, r: Rect, size: Size, minZoom?: number): Viewport {
  const v = saneViewport(view);
  const zoom = minZoom !== undefined && Number.isFinite(minZoom) ? clampZoom(Math.max(v.zoom, minZoom)) : v.zoom;
  return centred(saneRect(r), saneSize(size), zoom);
}

/** The part of the world the view shows. */
export function visibleRect(view: Viewport, size: Size): Rect {
  const v = saneViewport(view);
  const s = saneSize(size);
  return { x: v.x, y: v.y, w: s.w / v.zoom, h: s.h / v.zoom };
}

/**
 * `v` moved as little as needed so that at least `keep` screen pixels of `bounds` stay inside
 * the view on each axis: the diagram can be pushed aside, never lost. Values that are not
 * numbers (a view of size zero) are replaced first.
 */
export function clampPan(v: Viewport, bounds: Rect, view: Size, keep = 40): Viewport {
  const zoom = clampZoom(v.zoom);
  const b = saneRect(bounds);
  const size = saneSize(view);
  const kept = length(keep);
  const axis = (pos: number, start: number, span: number, viewLength: number) => {
    const k = Math.min(kept, viewLength / 2) / zoom;
    // The view's world span is [pos, pos + viewLength / zoom]; the bounds' is [start, start + span].
    const min = start + k - viewLength / zoom;
    const max = start + span - k;
    return min > max ? (min + max) / 2 : Math.min(max, Math.max(min, finite(pos, start)));
  };
  const x = axis(v.x, b.x, b.w, size.w);
  const y = axis(v.y, b.y, b.h, size.h);
  return x === v.x && y === v.y && zoom === v.zoom ? v : { x, y, zoom };
}

/**
 * Whether two rectangles share at least one point (edges included). A rectangle with a
 * coordinate that is not a finite number touches nothing.
 */
export function intersects(a: Rect, b: Rect): boolean {
  return a.x <= b.x + b.w && b.x <= a.x + a.w && a.y <= b.y + b.h && b.y <= a.y + a.h;
}

/** `r` grown by `by` on every side (shrunk by a negative `by`, never under an empty rectangle). */
export function inflate(rect: Rect, by: number): Rect {
  const r = saneRect(rect);
  const d = finite(by, 0);
  return { x: r.x - d, y: r.y - d, w: Math.max(0, r.w + 2 * d), h: Math.max(0, r.h + 2 * d) };
}

/**
 * The grid of device pixels under the canvas: `scale` device pixels per world unit, and the
 * world point at the canvas's top left corner. Drawing snaps its straight lines to it so they
 * stay sharp at any zoom and any display scale (125 %, 150 %…).
 */
export interface PixelGrid {
  scale: number;
  x: number;
  y: number;
}

/** The largest device pixel ratio taken as it is. */
const MAX_RATIO = 16;
/** A usable number of device pixels per unit: 1 for anything that is not a positive number. */
const saneRatio = (n: number) => (Number.isFinite(n) && n > 0 ? Math.min(MAX_RATIO * MAX_ZOOM, n) : 1);

/** The pixel grid of a view shown at `pixelRatio` device pixels per CSS pixel. */
export function pixelGrid(view: Viewport, pixelRatio = 1): PixelGrid {
  const v = saneViewport(view);
  return { scale: v.zoom * saneRatio(pixelRatio), x: v.x, y: v.y };
}

/** A world coordinate moved onto the nearest boundary between two device pixels. */
export function snapEdge(world: number, origin: number, scale: number): number {
  const o = finite(origin, 0);
  const s = saneRatio(scale);
  return Math.round((finite(world, 0) - o) * s) / s + o;
}

/**
 * Where to centre a straight line of `devicePx` device pixels (a whole number) so that it
 * covers whole pixels: on a pixel boundary when the width is even, on a pixel centre when odd.
 * `inward` (+1 or -1) says on which side of the boundary an odd line goes.
 */
export function snapLine(world: number, origin: number, scale: number, devicePx: number, inward: 1 | -1 = 1): number {
  const o = finite(origin, 0);
  const s = saneRatio(scale);
  const edge = Math.round((finite(world, 0) - o) * s);
  const odd = Math.abs(Math.round(finite(devicePx, 1))) % 2 === 1;
  return (odd ? edge + (inward === -1 ? -0.5 : 0.5) : edge) / s + o;
}

/** Whole device pixels for a line asked `cssPx` CSS pixels wide (at least one). */
export function deviceLineWidth(cssPx: number, pixelRatio: number): number {
  return Math.max(1, Math.round(length(cssPx) * saneRatio(pixelRatio)));
}
