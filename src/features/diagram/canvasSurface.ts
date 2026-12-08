// The canvas under the diagram: the size of its backing store (device pixels, capped), and
// when it is drawn (once per animation frame at most, never after it is released). No React:
// the canvas component mounts it in an effect and releases it on unmount.

import type { Ctx2D } from "./draw";
import type { Size } from "./types";

/** Limits of a canvas's backing store: 16.7 million pixels is 64 MiB of RGBA. */
export interface BackingLimits {
  maxSide: number;
  maxPixels: number;
}

export const BACKING_LIMITS: BackingLimits = { maxSide: 8192, maxPixels: 4096 * 4096 };

/** The largest device pixel ratio taken as it is (a browser zoom of 500 % is 5). */
const MAX_RATIO = 8;

export interface BackingStore {
  /** The canvas's `width` and `height` attributes: whole device pixels. */
  width: number;
  height: number;
  /** Backing pixels per CSS pixel: the device pixel ratio, or less when a limit applies. */
  scale: number;
  /** The CSS size to give the canvas so that one backing pixel is exactly `1 / scale` wide. */
  cssWidth: number;
  cssHeight: number;
}

const positive = (n: number) => (Number.isFinite(n) && n > 0 ? n : 0);

/**
 * The backing store for a canvas shown `css` CSS pixels large at `dpr` device pixels per CSS
 * pixel. Within the limits: `css × dpr` rounded to whole pixels, so lines can be sharp at
 * 125 % or 150 %. Past them (a huge window, a high zoom): the scale is lowered, the same on
 * both axes, so that neither side nor the pixel count goes over; the picture is a little
 * softer and the memory stays bounded. Null when there is nothing to show (no size yet).
 */
export function backingStore(css: Size, dpr: number, limits: BackingLimits = BACKING_LIMITS): BackingStore | null {
  const w = positive(css.w);
  const h = positive(css.h);
  if (w === 0 || h === 0) return null;
  const ratio = Math.min(MAX_RATIO, positive(dpr) || 1);
  const scale = Math.min(ratio, limits.maxSide / w, limits.maxSide / h, Math.sqrt(limits.maxPixels / (w * h)));
  // Rounded when nothing limits it; rounded down under a limit, so the limit holds exactly.
  const whole = scale === ratio ? Math.round : Math.floor;
  const width = Math.max(1, Math.min(limits.maxSide, whole(w * scale)));
  let height = Math.max(1, Math.min(limits.maxSide, whole(h * scale)));
  if (width * height > limits.maxPixels) height = Math.max(1, Math.floor(limits.maxPixels / width));
  return { width, height, scale, cssWidth: width / scale, cssHeight: height / scale };
}

/** What a surface needs from the window; replaced in tests. */
export interface SurfaceEnv {
  requestFrame(callback: () => void): number;
  cancelFrame(id: number): void;
  devicePixelRatio(): number;
  /** Calls `callback` when the element's size changes; returns how to stop. */
  observeSize(element: Element, callback: () => void): () => void;
  /** Calls `callback` when the device pixel ratio may have changed; returns how to stop. */
  observeRatio(callback: () => void): () => void;
}

const browserEnv: SurfaceEnv = {
  requestFrame: (callback) => window.requestAnimationFrame(callback),
  cancelFrame: (id) => window.cancelAnimationFrame(id),
  devicePixelRatio: () => window.devicePixelRatio,
  observeSize: (element, callback) => {
    if (typeof ResizeObserver === "undefined") return () => {};
    const observer = new ResizeObserver(callback);
    observer.observe(element);
    return () => observer.disconnect();
  },
  // Another screen, or a new interface size (the webview's zoom): both resize the window's
  // viewport in CSS pixels, or change the resolution media feature.
  observeRatio: (callback) => {
    window.addEventListener("resize", callback);
    let stopMedia = () => {};
    const watch = () => {
      if (typeof window.matchMedia !== "function") return;
      const query = window.matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`);
      const onChange = () => {
        stopMedia();
        watch();
        callback();
      };
      query.addEventListener("change", onChange);
      stopMedia = () => query.removeEventListener("change", onChange);
    };
    watch();
    return () => {
      window.removeEventListener("resize", callback);
      stopMedia();
    };
  },
};

/** Draws one frame: `size` in CSS pixels, on a context already scaled by `pixelRatio`. */
export type DrawFrame = (ctx: Ctx2D, size: Size, pixelRatio: number) => void;

export interface CanvasSurface {
  /** Asks for a redraw at the next animation frame; any number of calls make one frame. */
  invalidate(): void;
  /** The canvas's size in CSS pixels (zeros before it has one). */
  size(): Size;
  /** Backing pixels per CSS pixel. */
  pixelRatio(): number;
  /**
   * Names the canvas for assistive technology (`role="img"`, its label, and the same words
   * as its fallback content); null takes all three away, for a canvas that is hidden from
   * assistive technology and described by its container instead.
   */
  describe(label: string | null): void;
  /** Stops everything: no frame is drawn after this, the observers are disconnected. */
  dispose(): void;
}

/**
 * Sizes `canvas` to fill `host` (which must clip its overflow: the canvas may be a fraction
 * of a pixel larger, to stay on the device pixel grid) and draws it on demand.
 */
export function attachCanvasSurface(
  canvas: HTMLCanvasElement,
  host: HTMLElement,
  draw: DrawFrame,
  env: SurfaceEnv = browserEnv,
): CanvasSurface {
  let disposed = false;
  let frame: number | null = null;
  let store: BackingStore | null = null;
  let ctx: Ctx2D | null = null;

  const invalidate = () => {
    if (disposed || frame !== null) return;
    frame = env.requestFrame(() => {
      frame = null;
      if (disposed || !store) return;
      // Opaque: the scene paints its own background, and text is sharper without alpha.
      ctx ??= canvas.getContext("2d", { alpha: false });
      if (!ctx) return;
      ctx.setTransform(store.scale, 0, 0, store.scale, 0, 0);
      draw(ctx, { w: store.cssWidth, h: store.cssHeight }, store.scale);
    });
  };

  const measure = () => {
    if (disposed) return;
    const box = host.getBoundingClientRect();
    const next = backingStore({ w: box.width, h: box.height }, env.devicePixelRatio());
    if (next && store && next.width === store.width && next.height === store.height && next.scale === store.scale) return;
    if (!next && !store) return;
    store = next;
    if (next) {
      // Setting a size clears the canvas: only when it changed.
      canvas.width = next.width;
      canvas.height = next.height;
      canvas.style.width = `${next.cssWidth}px`;
      canvas.style.height = `${next.cssHeight}px`;
      invalidate();
    }
  };

  const stopSize = env.observeSize(host, measure);
  const stopRatio = env.observeRatio(measure);
  measure();

  return {
    invalidate,
    size: () => (store ? { w: store.cssWidth, h: store.cssHeight } : { w: 0, h: 0 }),
    pixelRatio: () => store?.scale ?? 1,
    describe: (label) => {
      if (label === null) {
        canvas.removeAttribute("role");
        canvas.removeAttribute("aria-label");
        canvas.textContent = "";
      } else {
        canvas.setAttribute("role", "img");
        canvas.setAttribute("aria-label", label);
        // Fallback content, as text: never parsed as markup.
        canvas.textContent = label;
      }
    },
    dispose: () => {
      if (disposed) return;
      disposed = true;
      if (frame !== null) env.cancelFrame(frame);
      frame = null;
      stopSize();
      stopRatio();
    },
  };
}
