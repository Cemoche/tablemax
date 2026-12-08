// The view of the diagram: pure maths between world coordinates (the layout's positions, at
// zoom 1) and screen coordinates (CSS pixels of the canvas, origin at its top left corner).

import { MAX_ZOOM, MIN_ZOOM } from "./metrics";
import type { Point, Rect, Size, Viewport } from "./types";

const finite = (n: number, fallback: number) => (Number.isFinite(n) ? n : fallback);

/** A zoom inside `[MIN_ZOOM, MAX_ZOOM]`; anything that is not a number becomes 1. */
export function clampZoom(zoom: number): number {
  return Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, finite(zoom, 1)));
}

/** World point → screen point. */
export function toScreen(v: Viewport, p: Point): Point {
  return { x: (p.x - v.x) * v.zoom, y: (p.y - v.y) * v.zoom };
}

/** Screen point → world point. */
export function toWorld(v: Viewport, p: Point): Point {
  return { x: p.x / v.zoom + v.x, y: p.y / v.zoom + v.y };
}

/**
 * Zooms by `factor` around a screen point: the world point under it stays under it. The zoom
 * stays inside `[MIN_ZOOM, MAX_ZOOM]`.
 */
export function zoomAt(v: Viewport, screen: Point, factor: number): Viewport {
  const zoom = clampZoom(v.zoom * finite(factor, 1));
  if (zoom === v.zoom) return v;
  const world = toWorld(v, screen);
  return { x: world.x - screen.x / zoom, y: world.y - screen.y / zoom, zoom };
}

/** The viewport whose centre shows the centre of `r` at `zoom`. */
function centred(r: Rect, view: Size, zoom: number): Viewport {
  return { x: r.x + r.w / 2 - view.w / zoom / 2, y: r.y + r.h / 2 - view.h / zoom / 2, zoom };
}

/**
 * The whole of `bounds` inside the view, centred, with `margin` screen pixels around it. Never
 * zooms in past 100 %; a diagram too big for the smallest zoom is centred at that zoom.
 */
export function fit(bounds: Rect, view: Size, margin = 40): Viewport {
  const availW = Math.max(1, view.w - 2 * margin);
  const availH = Math.max(1, view.h - 2 * margin);
  const zoom = Math.min(
    1,
    bounds.w > 0 ? availW / bounds.w : 1,
    bounds.h > 0 ? availH / bounds.h : 1,
  );
  return centred(bounds, view, Math.max(MIN_ZOOM, finite(zoom, 1)));
}

/** `r` in the middle of the view, at the current zoom or at `minZoom` when that is closer. */
export function centerOn(v: Viewport, r: Rect, view: Size, minZoom?: number): Viewport {
  return centred(r, view, clampZoom(minZoom === undefined ? v.zoom : Math.max(v.zoom, minZoom)));
}

/** The part of the world the view shows. */
export function visibleRect(v: Viewport, view: Size): Rect {
  return { x: v.x, y: v.y, w: view.w / v.zoom, h: view.h / v.zoom };
}

/**
 * `v` moved as little as needed so that at least `keep` screen pixels of `bounds` stay inside
 * the view on each axis: the diagram can be pushed aside, never lost. Values that are not
 * numbers (a view of size zero) are replaced first.
 */
export function clampPan(v: Viewport, bounds: Rect, view: Size, keep = 40): Viewport {
  const zoom = clampZoom(v.zoom);
  const axis = (pos: number, start: number, length: number, viewLength: number) => {
    const k = Math.min(keep, viewLength / 2) / zoom;
    // The view's world span is [pos, pos + viewLength / zoom]; the bounds' is [start, start + length].
    const min = start + k - viewLength / zoom;
    const max = start + length - k;
    return min > max ? (min + max) / 2 : Math.min(max, Math.max(min, finite(pos, start)));
  };
  const x = axis(v.x, bounds.x, bounds.w, view.w);
  const y = axis(v.y, bounds.y, bounds.h, view.h);
  return x === v.x && y === v.y && zoom === v.zoom ? v : { x, y, zoom };
}

/** Whether two rectangles share at least one point (edges included). */
export function intersects(a: Rect, b: Rect): boolean {
  return a.x <= b.x + b.w && b.x <= a.x + a.w && a.y <= b.y + b.h && b.y <= a.y + a.h;
}

/** `r` grown by `by` on every side. */
export function inflate(r: Rect, by: number): Rect {
  return { x: r.x - by, y: r.y - by, w: r.w + 2 * by, h: r.h + 2 * by };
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

/** The pixel grid of a view shown at `pixelRatio` device pixels per CSS pixel. */
export function pixelGrid(v: Viewport, pixelRatio = 1): PixelGrid {
  const ratio = Number.isFinite(pixelRatio) && pixelRatio > 0 ? pixelRatio : 1;
  return { scale: v.zoom * ratio, x: v.x, y: v.y };
}

/** A world coordinate moved onto the nearest boundary between two device pixels. */
export function snapEdge(world: number, origin: number, scale: number): number {
  return Math.round((world - origin) * scale) / scale + origin;
}

/**
 * Where to centre a straight line of `devicePx` device pixels (a whole number) so that it
 * covers whole pixels: on a pixel boundary when the width is even, on a pixel centre when odd.
 * `inward` (+1 or -1) says on which side of the boundary an odd line goes.
 */
export function snapLine(world: number, origin: number, scale: number, devicePx: number, inward: 1 | -1 = 1): number {
  const edge = Math.round((world - origin) * scale);
  return (devicePx % 2 === 1 ? edge + 0.5 * inward : edge) / scale + origin;
}

/** Whole device pixels for a line asked `cssPx` CSS pixels wide (at least one). */
export function deviceLineWidth(cssPx: number, pixelRatio: number): number {
  return Math.max(1, Math.round(cssPx * pixelRatio));
}
