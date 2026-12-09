// Text widths for the size of the table boxes (`nodeSize`): measured on a 2D context of its
// own, with the same rule as the drawing. Names come from the database: each is cut to a
// bounded length (`safeLabel`) BEFORE it is measured, and each width is measured once.

import { isPlainLabel, safeLabel } from "./draw";
import type { Measure } from "./model";

/** What the measure needs of a 2D context (a canvas, an offscreen canvas, a test context). */
export interface MeasureContext {
  font: string;
  measureText(text: string): { width: number };
}

/** Widths kept before the cache starts again (a schema of 2,000 tables of 40 columns fits). */
const CACHE_LIMIT = 100_000;
/** Font size assumed when the font gives none (px). */
const DEFAULT_FONT_PX = 13;
/** Without a canvas: a character is this share of the font size wide. */
const CHAR_WIDTH = 0.6;

function fontPx(font: string): number {
  const match = /(\d+(?:\.\d+)?)px/.exec(font);
  const px = match ? Number(match[1]) : Number.NaN;
  return Number.isFinite(px) && px > 0 ? px : DEFAULT_FONT_PX;
}

/**
 * A `Measure` on `ctx`, or the estimate `0.6 × font size × characters` without one (no canvas,
 * as in jsdom). A text longer than 128 code points or with an unsafe character is cut by
 * `safeLabel` first (what the drawing shows of a name), so a name of any length costs one
 * bounded `measureText`; a plain short text (nearly every row) is its own safe label and
 * skips it (`isPlainLabel`: one regex test, no work per character). A width already measured
 * in the same font costs none (cached by font, then by that text).
 */
export function createMeasure(ctx: MeasureContext | null): Measure {
  const byFont = new Map<string, Map<string, number>>();
  let cached = 0;
  return (text, font) => {
    const safe = isPlainLabel(text) ? text : safeLabel(text);
    if (safe === "") return 0;
    let widths = byFont.get(font);
    const known = widths?.get(safe);
    if (known !== undefined) return known;
    let w: number;
    if (ctx) {
      if (ctx.font !== font) ctx.font = font;
      const measured = ctx.measureText(safe).width;
      w = Number.isFinite(measured) && measured > 0 ? measured : 0;
    } else {
      w = CHAR_WIDTH * fontPx(font) * Array.from(safe).length;
    }
    if (cached >= CACHE_LIMIT) {
      byFont.clear();
      cached = 0;
      widths = undefined;
    }
    if (!widths) {
      widths = new Map();
      byFont.set(font, widths);
    }
    widths.set(safe, w);
    cached++;
    return w;
  };
}

/** A context to measure with, or null: an offscreen canvas, else a detached canvas element. */
function measureContext(): MeasureContext | null {
  try {
    if (typeof OffscreenCanvas !== "undefined") {
      const ctx = new OffscreenCanvas(1, 1).getContext("2d");
      if (ctx) return ctx;
    }
    if (typeof document !== "undefined") return document.createElement("canvas").getContext("2d");
  } catch {
    // No canvas: the estimate.
  }
  return null;
}

let shared: Measure | null = null;

/** The app's measure (its context made on first use). */
export const measure: Measure = (text, font) => {
  shared ??= createMeasure(measureContext());
  return shared(text, font);
};
