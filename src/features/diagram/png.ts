// The PNG export (plan Task 14): the scene drawn on a canvas of its own by the screen's
// functions (`drawEdges` by chunks of 1,000 links, then `drawNodes` by chunks of 100 tables,
// one animation frame between two chunks so the window never freezes), then encoded by
// `toBlob`.
//
// Scale: `PNG_SCALE` (2) image pixels per world unit, whatever the screen's device pixel ratio
// (the same file on a HiDPI or a standard screen). A large diagram gets a smaller scale, so
// that the canvas stays inside what WebKit and Chromium can allocate (`MAX_PNG_SIDE` per side,
// `MAX_PNG_PIXELS` in all); under `MIN_PNG_SCALE` the text would not be readable, and the PNG
// is refused (`PngTooLargeError`): the SVG has no such limit.

import type { DiagramTheme } from "./diagramTheme";
import { drawEdges, drawNodes } from "./draw";
import {
  aborted,
  animationFrame,
  type ExportOptions,
  exportItems,
  exportSteps,
  MAX_EXPORT_BYTES,
  stepItems,
  TABLE_CHUNK,
} from "./exportSteps";
import type { Scene } from "./scene";
import { EXPORT_LOD, ExportTooLargeError, exportFrame } from "./svg";
import type { Size } from "./types";

/** Longest side of the image, in pixels. */
export const MAX_PNG_SIDE = 16384;
/** Most pixels of the image (64 megapixels: 256 MB of RGBA while it is drawn). */
export const MAX_PNG_PIXELS = 64_000_000;
/** Image pixels per world unit (CSS pixel at 100 %). */
export const PNG_SCALE = 2;
/** The smallest scale worth an image: under it, refused. */
export const MIN_PNG_SCALE = 0.5;
/** Tables drawn between two animation frames (links: `LINK_CHUNK`). */
export const PNG_CHUNK = TABLE_CHUNK;

/** The diagram is too large for a PNG at a readable scale. */
export class PngTooLargeError extends Error {
  constructor() {
    super("too large for PNG");
    this.name = "PngTooLargeError";
  }
}

/**
 * The scale of a PNG of a diagram of `bounds` world units: `PNG_SCALE`, less when a side or
 * the area would pass the limits; null under `MIN_PNG_SCALE` (or for an empty size).
 */
export function pngScale(bounds: Size): number | null {
  const { w, h } = bounds;
  if (!(Number.isFinite(w) && Number.isFinite(h) && w > 0 && h > 0)) return null;
  // Slightly under the bounds: the canvas is rounded up to whole pixels.
  const s = Math.min(PNG_SCALE, (MAX_PNG_SIDE - 1) / Math.max(w, h), Math.sqrt((MAX_PNG_PIXELS * 0.999) / (w * h)));
  return s >= MIN_PNG_SCALE ? s : null;
}

export interface RenderPngOptions extends ExportOptions {
  /** A canvas of `w × h` pixels (a canvas element by default). */
  createCanvas?: (w: number, h: number) => HTMLCanvasElement;
  /** Most bytes of the image (`MAX_EXPORT_BYTES` by default). */
  maxBytes?: number;
}

function defaultCanvas(w: number, h: number): HTMLCanvasElement {
  const canvas = document.createElement("canvas");
  canvas.width = w;
  canvas.height = h;
  return canvas;
}

/**
 * The scene as PNG bytes: every table and link, at the most detailed level, in the neutral
 * state, on the theme's background. Rejects with `PngTooLargeError` before drawing anything
 * when the diagram is too large, with an `AbortError` once `signal` is aborted, with an
 * `Error` when the canvas cannot be made or encoded (WebKit returns no context or no blob for
 * a canvas it cannot allocate).
 */
export async function renderPng(scene: Scene, theme: DiagramTheme, opts: RenderPngOptions): Promise<Uint8Array> {
  const frame = exportFrame(scene);
  const scale = pngScale(frame);
  if (scale === null) throw new PngTooLargeError();
  if (opts.signal.aborted) throw aborted();
  const w = Math.ceil(frame.w * scale);
  const h = Math.ceil(frame.h * scale);
  const canvas = (opts.createCanvas ?? defaultCanvas)(w, h);
  const nextFrame = opts.nextFrame ?? animationFrame;
  try {
    const ctx = canvas.getContext("2d");
    if (!ctx) throw new Error("no 2D context for the image");
    // World units to image pixels, the origin on a whole pixel (straight lines stay sharp).
    ctx.setTransform(scale, 0, 0, scale, Math.round(-frame.x * scale), Math.round(-frame.y * scale));
    ctx.fillStyle = theme.bg;
    ctx.fillRect(frame.x, frame.y, frame.w, frame.h);
    const draw = { pixelRatio: scale };
    // Links (under), then tables, a bounded number per step, a frame between two steps.
    const steps = exportSteps(scene);
    const total = exportItems(scene);
    let done = 0;
    for (let i = 0; i < steps.length; i++) {
      if (opts.signal.aborted) throw aborted();
      const step = steps[i];
      if ("links" in step) drawEdges(ctx, scene, step.links, theme, EXPORT_LOD, draw);
      else drawNodes(ctx, scene, step.tables, theme, EXPORT_LOD, draw);
      done += stepItems(step);
      opts.onProgress(done, total);
      if (opts.signal.aborted) throw aborted();
      if (i < steps.length - 1) await nextFrame();
    }
    if (opts.signal.aborted) throw aborted();
    // A context lost while drawing (GPU reset, memory pressure) would encode a blank image.
    if ((ctx as { isContextLost?: () => boolean }).isContextLost?.()) throw new Error("the image's canvas was lost");
    const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/png"));
    if (opts.signal.aborted) throw aborted();
    if (!blob) throw new Error("the image could not be encoded");
    if (blob.size > (opts.maxBytes ?? MAX_EXPORT_BYTES)) throw new ExportTooLargeError();
    return new Uint8Array(await blob.arrayBuffer());
  } finally {
    // Gives the canvas's memory back at once (up to 256 MB).
    canvas.width = 0;
    canvas.height = 0;
  }
}
