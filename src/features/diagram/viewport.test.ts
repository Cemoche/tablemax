import { expect, test } from "vitest";
import { MAX_ZOOM, MIN_ZOOM } from "./metrics";
import type { Viewport } from "./types";
import {
  centerOn,
  clampPan,
  clampZoom,
  deviceLineWidth,
  fit,
  inflate,
  intersects,
  pixelGrid,
  snapEdge,
  snapLine,
  toScreen,
  toWorld,
  visibleRect,
  zoomAt,
} from "./viewport";

const close = (a: number, b: number) => expect(Math.abs(a - b)).toBeLessThan(1e-9);

test("world_and_screen_round_trip", () => {
  const v: Viewport = { x: -120, y: 35.5, zoom: 0.73 };
  for (const p of [
    { x: 0, y: 0 },
    { x: 412.25, y: -90 },
  ]) {
    const back = toWorld(v, toScreen(v, p));
    close(back.x, p.x);
    close(back.y, p.y);
  }
  expect(toScreen(v, { x: v.x, y: v.y })).toEqual({ x: 0, y: 0 });
});

test("zoom_at_keeps_the_point_under_the_pointer", () => {
  const v: Viewport = { x: 100, y: -50, zoom: 0.8 };
  const pointer = { x: 317, y: 204 };
  const before = toWorld(v, pointer);
  for (const factor of [1.25, 0.5, 1 / 1.25]) {
    const next = zoomAt(v, pointer, factor);
    close(next.zoom, 0.8 * factor);
    const after = toWorld(next, pointer);
    close(after.x, before.x);
    close(after.y, before.y);
  }
});

test("zoom_is_clamped", () => {
  const v: Viewport = { x: 0, y: 0, zoom: 1 };
  expect(zoomAt(v, { x: 10, y: 10 }, 1000).zoom).toBe(MAX_ZOOM);
  expect(zoomAt(v, { x: 10, y: 10 }, 0.0001).zoom).toBe(MIN_ZOOM);
  // At a bound, zooming further changes nothing: the same object, so nothing redraws.
  const max: Viewport = { x: 5, y: 6, zoom: MAX_ZOOM };
  expect(zoomAt(max, { x: 10, y: 10 }, 2)).toBe(max);
  // A factor that is not a number leaves the view alone.
  expect(zoomAt(v, { x: 10, y: 10 }, Number.NaN)).toBe(v);
  expect(clampZoom(Number.NaN)).toBe(1);
  expect(clampZoom(Number.POSITIVE_INFINITY)).toBe(1);
  // The pointer still holds its world point when the zoom was clamped.
  const before = toWorld(v, { x: 40, y: 70 });
  const after = toWorld(zoomAt(v, { x: 40, y: 70 }, 1000), { x: 40, y: 70 });
  close(after.x, before.x);
  close(after.y, before.y);
});

test("fit_contains_the_bounds_with_margin", () => {
  const view = { w: 800, h: 600 };
  const bounds = { x: -500, y: 200, w: 3000, h: 1000 };
  const v = fit(bounds, view);
  const topLeft = toScreen(v, { x: bounds.x, y: bounds.y });
  const bottomRight = toScreen(v, { x: bounds.x + bounds.w, y: bounds.y + bounds.h });
  expect(topLeft.x).toBeGreaterThanOrEqual(40 - 1e-9);
  expect(topLeft.y).toBeGreaterThanOrEqual(40 - 1e-9);
  expect(bottomRight.x).toBeLessThanOrEqual(view.w - 40 + 1e-9);
  expect(bottomRight.y).toBeLessThanOrEqual(view.h - 40 + 1e-9);
  // Centred: the same space on both sides.
  close(topLeft.x, view.w - bottomRight.x);
  close(topLeft.y, view.h - bottomRight.y);
  // A small diagram is not blown up past 100 %.
  expect(fit({ x: 0, y: 0, w: 100, h: 50 }, view).zoom).toBe(1);
  // A huge one stops at the smallest zoom, still centred.
  const huge = fit({ x: 0, y: 0, w: 1e7, h: 1e7 }, view);
  expect(huge.zoom).toBe(MIN_ZOOM);
  close(toScreen(huge, { x: 5e6, y: 5e6 }).x, view.w / 2);
  // Nothing to show, or no room yet: a usable view, never NaN.
  for (const v0 of [fit({ x: 0, y: 0, w: 0, h: 0 }, view), fit(bounds, { w: 0, h: 0 })]) {
    expect(Number.isFinite(v0.x) && Number.isFinite(v0.y) && v0.zoom >= MIN_ZOOM && v0.zoom <= 1).toBe(true);
  }
});

test("center_on_puts_the_rect_in_the_middle", () => {
  const view = { w: 640, h: 480 };
  const r = { x: 1000, y: 2000, w: 200, h: 100 };
  const v = centerOn({ x: 0, y: 0, zoom: 0.5 }, r, view);
  expect(v.zoom).toBe(0.5);
  const centre = toScreen(v, { x: r.x + r.w / 2, y: r.y + r.h / 2 });
  close(centre.x, view.w / 2);
  close(centre.y, view.h / 2);
  // A minimum zoom pulls a far view in, and never pushes a closer one out.
  expect(centerOn({ x: 0, y: 0, zoom: 0.1 }, r, view, 0.5).zoom).toBe(0.5);
  expect(centerOn({ x: 0, y: 0, zoom: 1.5 }, r, view, 0.5).zoom).toBe(1.5);
  expect(centerOn({ x: 0, y: 0, zoom: 1 }, r, view, 50).zoom).toBe(MAX_ZOOM);
});

test("visible_rect_is_the_view_in_world_units", () => {
  expect(visibleRect({ x: 10, y: 20, zoom: 0.5 }, { w: 800, h: 600 })).toEqual({ x: 10, y: 20, w: 1600, h: 1200 });
});

test("pan_is_clamped_so_the_diagram_is_never_lost", () => {
  const view = { w: 800, h: 600 };
  const bounds = { x: 0, y: 0, w: 1000, h: 500 };
  // Inside the limits: the same object.
  const ok: Viewport = { x: 100, y: 50, zoom: 1 };
  expect(clampPan(ok, bounds, view)).toBe(ok);
  // Pushed far away on every side: 40 px of the diagram stay in the view.
  const farRight = clampPan({ x: 1e6, y: 0, zoom: 1 }, bounds, view);
  close(toScreen(farRight, { x: bounds.w, y: 0 }).x, 40);
  const farLeft = clampPan({ x: -1e6, y: -1e6, zoom: 0.5 }, bounds, view);
  close(toScreen(farLeft, { x: 0, y: 0 }).x, view.w - 40);
  close(toScreen(farLeft, { x: 0, y: 0 }).y, view.h - 40);
  // Garbage in, a finite view out.
  const fixed = clampPan({ x: Number.NaN, y: Number.POSITIVE_INFINITY, zoom: Number.NaN }, bounds, view);
  expect([fixed.x, fixed.y, fixed.zoom].every(Number.isFinite)).toBe(true);
});

test("rect_helpers", () => {
  expect(intersects({ x: 0, y: 0, w: 10, h: 10 }, { x: 10, y: 10, w: 5, h: 5 })).toBe(true);
  expect(intersects({ x: 0, y: 0, w: 10, h: 10 }, { x: 11, y: 0, w: 5, h: 5 })).toBe(false);
  expect(intersects({ x: 0, y: 0, w: 10, h: 10 }, { x: 0, y: -6, w: 5, h: 5 })).toBe(false);
  expect(inflate({ x: 0, y: 0, w: 10, h: 10 }, 2)).toEqual({ x: -2, y: -2, w: 14, h: 14 });
});

test("lines_snap_to_device_pixels_at_fractional_scales", () => {
  // Linux / Wayland at 125 % and 150 %, a zoom that is not a round number, a view off the origin.
  for (const ratio of [1, 1.25, 1.5, 2]) {
    for (const zoom of [0.37, 0.73, 1, 1.9]) {
      const g = pixelGrid({ x: -13.37, y: 4.2, zoom }, ratio);
      expect(g.scale).toBeCloseTo(zoom * ratio, 12);
      for (const world of [0, 17, 160.5, -42.42]) {
        const device = (w: number) => (w - g.x) * g.scale;
        const offGrid = (d: number) => Math.abs(d - Math.round(d));
        // A fill edge lands on a pixel boundary.
        expect(offGrid(device(snapEdge(world, g.x, g.scale)))).toBeCloseTo(0, 6);
        // A one pixel line is centred on a pixel, inside or outside the edge.
        const inside = device(snapLine(world, g.x, g.scale, 1, 1));
        const outside = device(snapLine(world, g.x, g.scale, 1, -1));
        expect(inside - Math.floor(inside)).toBeCloseTo(0.5, 6);
        expect(inside - outside).toBeCloseTo(1, 6);
        // A two pixel line is centred on a boundary.
        expect(offGrid(device(snapLine(world, g.x, g.scale, 2)))).toBeCloseTo(0, 6);
        // Snapping moves a line by half a device pixel at most.
        expect(Math.abs(device(snapEdge(world, g.x, g.scale)) - device(world))).toBeLessThanOrEqual(0.5 + 1e-9);
      }
    }
  }
  // A ratio that is not a usable number counts as 1.
  expect(pixelGrid({ x: 0, y: 0, zoom: 0.5 }, Number.NaN).scale).toBe(0.5);
  expect(pixelGrid({ x: 0, y: 0, zoom: 0.5 }, 0).scale).toBe(0.5);
});

test("line_widths_are_whole_device_pixels", () => {
  expect(deviceLineWidth(1, 1)).toBe(1);
  expect(deviceLineWidth(1, 1.25)).toBe(1);
  expect(deviceLineWidth(1, 1.5)).toBe(2);
  expect(deviceLineWidth(2, 1.25)).toBe(3);
  expect(deviceLineWidth(1, 0.3)).toBe(1);
});
