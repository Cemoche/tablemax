// The grid's canvases at a fractional device pixel ratio (#853). The interface size is the
// webview's native zoom, and zoom moves `window.devicePixelRatio` (1.3 at 130 %). Glide used to
// round the ratio UP (`Math.ceil`): drawn at 2× and shrunk by the compositor to 1.3×, the text of
// the cells and headers was resampled and looked pixelated. Our patch of Glide
// (`patches/glide-data-grid-exact-pixel-ratio.patch`) draws at the exact ratio, in whole device
// pixels; these tests pin its two helpers, which the grid's renderer and header icons use.
import { canvasBackingSize, canvasPixelRatio } from "@glideapps/glide-data-grid";
import { afterEach, describe, expect, it } from "vitest";

const saved = Object.getOwnPropertyDescriptor(window, "devicePixelRatio");
const setRatio = (ratio: number) =>
  Object.defineProperty(window, "devicePixelRatio", { configurable: true, get: () => ratio });

afterEach(() => {
  if (saved) Object.defineProperty(window, "devicePixelRatio", saved);
  else delete (window as { devicePixelRatio?: number }).devicePixelRatio;
});

describe("canvasPixelRatio", () => {
  it.each([0.9, 1, 1.1, 1.25, 1.3, 2, 2.6])("is the window's exact ratio at %s, never rounded up", (ratio) => {
    setRatio(ratio);
    expect(canvasPixelRatio(4)).toBe(ratio);
  });

  it("holds to the grid's largest scale factor", () => {
    setRatio(5);
    expect(canvasPixelRatio(4)).toBe(4);
  });

  it("is 1 when the window reports no usable ratio", () => {
    for (const bad of [0, -1, Number.NaN, Number.POSITIVE_INFINITY]) {
      setRatio(bad);
      expect(canvasPixelRatio(4)).toBe(1);
    }
  });
});

describe("canvasBackingSize", () => {
  it("is in whole device pixels, and its CSS size shows them one to one", () => {
    // 801 CSS px at 130 % = 1041.3 device px: 1041 pixels, shown on 1041 / 1.3 CSS px.
    const size = canvasBackingSize(801, 1.3);
    expect(size.device).toBe(1041);
    expect(size.css * 1.3).toBeCloseTo(1041, 9);
  });

  it("is the CSS size times the ratio when that is whole", () => {
    expect(canvasBackingSize(800, 1.3)).toEqual({ device: 1040, css: 800 });
    expect(canvasBackingSize(37, 2)).toEqual({ device: 74, css: 37 });
    expect(canvasBackingSize(37, 1)).toEqual({ device: 37, css: 37 });
  });

  it("keeps at least one pixel for a visible size, and none for an empty one", () => {
    expect(canvasBackingSize(0.3, 0.9).device).toBe(1);
    expect(canvasBackingSize(0, 1.3)).toEqual({ device: 0, css: 0 });
  });
});
