import { expect, test, vi } from "vitest";
import { attachCanvasSurface, BACKING_LIMITS, backingStore, type SurfaceEnv } from "./canvasSurface";
import { recordingContext } from "./recordingContext";

test("backing_store_follows_the_device_pixel_ratio", () => {
  expect(backingStore({ w: 800, h: 600 }, 1)).toEqual({ width: 800, height: 600, scale: 1, cssWidth: 800, cssHeight: 600 });
  expect(backingStore({ w: 800, h: 600 }, 2)).toEqual({ width: 1600, height: 1200, scale: 2, cssWidth: 800, cssHeight: 600 });
  // Fractional scaling (Linux / Wayland at 125 % and 150 %), a size that is not a whole number
  // of device pixels: whole backing pixels, and a CSS size that makes each of them exactly
  // one device pixel.
  for (const dpr of [1.25, 1.5, 1.75]) {
    const b = backingStore({ w: 1001.3, h: 667.7 }, dpr)!;
    expect(Number.isInteger(b.width) && Number.isInteger(b.height)).toBe(true);
    expect(b.scale).toBe(dpr);
    expect(b.cssWidth * dpr).toBeCloseTo(b.width, 9);
    expect(b.cssHeight * dpr).toBeCloseTo(b.height, 9);
    // Within half a device pixel of the size asked.
    expect(Math.abs(b.width - 1001.3 * dpr)).toBeLessThanOrEqual(0.5);
    expect(Math.abs(b.height - 667.7 * dpr)).toBeLessThanOrEqual(0.5);
  }
});

test("backing_store_is_capped", () => {
  const { maxSide, maxPixels } = BACKING_LIMITS;
  // 64 MiB of RGBA at most, whatever is asked.
  expect(maxPixels * 4).toBe(64 * 1024 * 1024);
  const cases: [number, number, number][] = [
    [3840, 2160, 2], // a 4K window at 200 %: 33 million pixels asked
    [7680, 4320, 1], // an 8K window
    [1920, 1080, 8], // a 500 %+ zoom
    [100_000, 50, 1], // absurdly wide
    [50, 100_000, 3], // absurdly tall
    [1e9, 1e9, 4], // a size no window has
    [5000, 5000, 1.25],
  ];
  for (const [w, h, dpr] of cases) {
    const b = backingStore({ w, h }, dpr)!;
    const what = `${w}×${h}@${dpr}`;
    expect(b.width, what).toBeLessThanOrEqual(maxSide);
    expect(b.height, what).toBeLessThanOrEqual(maxSide);
    expect(b.width * b.height, what).toBeLessThanOrEqual(maxPixels);
    expect(b.width >= 1 && b.height >= 1 && Number.isInteger(b.width) && Number.isInteger(b.height), what).toBe(true);
    // Lowered, never raised, and the same on both axes: nothing is stretched.
    expect(b.scale, what).toBeLessThan(dpr);
    expect(b.scale, what).toBeGreaterThan(0);
  }
  // The cap keeps the shape of the window and uses the room it has.
  const wide = backingStore({ w: 3840, h: 2160 }, 2)!;
  expect(wide.width / wide.height).toBeCloseTo(3840 / 2160, 2);
  expect(wide.width * wide.height).toBeGreaterThan(maxPixels * 0.99);
  expect(wide.cssWidth).toBeCloseTo(3840, 0);
  // Under the limits nothing changes: a 4K screen at 100 %, a laptop at 200 %.
  expect(backingStore({ w: 3840, h: 2160 }, 1)!.scale).toBe(1);
  expect(backingStore({ w: 1440, h: 900 }, 2)!.scale).toBe(2);
  // Custom limits (the export uses its own).
  expect(backingStore({ w: 1000, h: 1000 }, 1, { maxSide: 100, maxPixels: 1e9 })).toMatchObject({ width: 100, height: 100 });
});

test("backing_store_with_values_that_are_not_usable", () => {
  // No size yet (a hidden tab): nothing to allocate.
  expect(backingStore({ w: 0, h: 600 }, 1)).toBeNull();
  expect(backingStore({ w: 800, h: -1 }, 1)).toBeNull();
  expect(backingStore({ w: Number.NaN, h: 600 }, 1)).toBeNull();
  // A ratio that is not a positive number counts as 1.
  for (const dpr of [0, -2, Number.NaN, Number.POSITIVE_INFINITY]) {
    expect(backingStore({ w: 800, h: 600 }, dpr), String(dpr)).toMatchObject({ width: 800, height: 600, scale: 1 });
  }
  // A very small canvas still has a pixel.
  expect(backingStore({ w: 0.2, h: 0.2 }, 1)).toMatchObject({ width: 1, height: 1 });
});

/** A window the test drives by hand. */
function fakeEnv(dpr = 1) {
  const frames = new Map<number, () => void>();
  let nextId = 1;
  const state = { dpr, sizeStops: 0, ratioStops: 0, cancelled: 0, requested: 0 };
  let onSize = () => {};
  let onRatio = () => {};
  const env: SurfaceEnv = {
    requestFrame: (callback) => {
      state.requested++;
      frames.set(nextId, callback);
      return nextId++;
    },
    cancelFrame: (id) => {
      if (frames.delete(id)) state.cancelled++;
    },
    devicePixelRatio: () => state.dpr,
    observeSize: (_, callback) => {
      onSize = callback;
      return () => {
        state.sizeStops++;
      };
    },
    observeRatio: (callback) => {
      onRatio = callback;
      return () => {
        state.ratioStops++;
      };
    },
  };
  return {
    env,
    state,
    pending: () => frames.size,
    /** Runs the frames that are due, like the browser before a paint. */
    paint: () => {
      const due = [...frames.values()];
      frames.clear();
      for (const f of due) f();
    },
    resize: () => onSize(),
    ratioChanged: () => onRatio(),
  };
}

function mount(width: number, height: number, dpr = 1) {
  const host = document.createElement("div");
  const canvas = document.createElement("canvas");
  host.append(canvas);
  const box = { width, height };
  host.getBoundingClientRect = () => ({ width: box.width, height: box.height }) as DOMRect;
  const ctx = recordingContext();
  const getContext = vi.fn(() => ctx);
  canvas.getContext = getContext as unknown as HTMLCanvasElement["getContext"];
  const win = fakeEnv(dpr);
  const draw = vi.fn();
  const surface = attachCanvasSurface(canvas, host, draw, win.env);
  return { host, canvas, box, ctx, getContext, win, draw, surface };
}

test("surface_sizes_the_canvas_and_draws_on_the_next_frame", () => {
  const m = mount(640.4, 480, 1.5);
  // Sized at once, drawn at the next frame only.
  expect([m.canvas.width, m.canvas.height]).toEqual([961, 720]);
  expect(m.canvas.style.width).toBe(`${961 / 1.5}px`);
  expect(m.canvas.style.height).toBe("480px");
  expect(m.draw).not.toHaveBeenCalled();
  m.win.paint();
  expect(m.draw).toHaveBeenCalledTimes(1);
  // The frame gets CSS pixels and the ratio; the context is already scaled by it.
  expect(m.draw.mock.calls[0][1]).toEqual({ w: 961 / 1.5, h: 480 });
  expect(m.draw.mock.calls[0][2]).toBe(1.5);
  expect(m.ctx.getTransform()).toMatchObject({ a: 1.5, d: 1.5, e: 0, f: 0 });
  expect(m.surface.size()).toEqual({ w: 961 / 1.5, h: 480 });
  expect(m.surface.pixelRatio()).toBe(1.5);
  // An opaque context, asked once.
  expect(m.getContext).toHaveBeenCalledWith("2d", { alpha: false });
  m.surface.invalidate();
  m.win.paint();
  expect(m.getContext).toHaveBeenCalledTimes(1);
});

test("redraws_are_coalesced_into_one_frame", () => {
  const m = mount(800, 600);
  m.win.paint();
  m.draw.mockClear();
  const before = m.win.state.requested;
  for (let i = 0; i < 50; i++) m.surface.invalidate();
  expect(m.win.state.requested).toBe(before + 1);
  expect(m.win.pending()).toBe(1);
  m.win.paint();
  expect(m.draw).toHaveBeenCalledTimes(1);
  // Nothing asked, nothing drawn.
  m.win.paint();
  expect(m.draw).toHaveBeenCalledTimes(1);
  expect(m.win.pending()).toBe(0);
  // A frame may ask for the next one (an animation): one more, not a loop of its own.
  m.draw.mockImplementationOnce(() => m.surface.invalidate());
  m.surface.invalidate();
  m.win.paint();
  expect(m.win.pending()).toBe(1);
});

test("resize_and_ratio_changes_resize_the_backing_store_once", () => {
  const m = mount(800, 600, 1);
  m.win.paint();
  m.draw.mockClear();
  // The observer fires without a change: the canvas is not touched (setting a size clears it).
  const widthSet = vi.spyOn(m.canvas, "width", "set");
  m.win.resize();
  expect(widthSet).not.toHaveBeenCalled();
  expect(m.win.pending()).toBe(0);
  // A new size.
  m.box.width = 1000;
  m.win.resize();
  expect(widthSet).toHaveBeenCalledTimes(1);
  expect(m.canvas.width).toBe(1000);
  m.win.paint();
  expect(m.draw).toHaveBeenCalledTimes(1);
  // The window moves to a 150 % screen: same CSS size, more pixels.
  m.win.state.dpr = 1.5;
  m.win.ratioChanged();
  expect([m.canvas.width, m.canvas.height]).toEqual([1500, 900]);
  m.win.paint();
  expect(m.draw).toHaveBeenCalledTimes(2);
  expect(m.draw.mock.calls[1][2]).toBe(1.5);
  // A window nobody has: the backing store stays under the cap.
  m.box.width = 20_000;
  m.box.height = 12_000;
  m.win.state.dpr = 3;
  m.win.resize();
  expect(m.canvas.width * m.canvas.height).toBeLessThanOrEqual(BACKING_LIMITS.maxPixels);
  expect(m.surface.pixelRatio()).toBeLessThan(1);
});

test("a_hidden_canvas_is_not_drawn", () => {
  const m = mount(0, 0);
  expect(m.win.pending()).toBe(0);
  m.surface.invalidate();
  m.win.paint();
  expect(m.draw).not.toHaveBeenCalled();
  expect(m.surface.size()).toEqual({ w: 0, h: 0 });
  // Shown: sized and drawn.
  m.box.width = 300;
  m.box.height = 200;
  m.win.resize();
  m.win.paint();
  expect(m.draw).toHaveBeenCalledTimes(1);
  // Hidden again (its tab is not the active one): frames asked meanwhile draw nothing.
  m.box.width = 0;
  m.win.resize();
  m.surface.invalidate();
  m.win.paint();
  expect(m.draw).toHaveBeenCalledTimes(1);
});

test("nothing_is_drawn_after_dispose_and_the_observers_are_disconnected", () => {
  const m = mount(800, 600);
  // A frame is pending (the first one) when the component unmounts.
  expect(m.win.pending()).toBe(1);
  m.surface.dispose();
  expect(m.win.state.cancelled).toBe(1);
  expect(m.win.state.sizeStops).toBe(1);
  expect(m.win.state.ratioStops).toBe(1);
  m.win.paint();
  expect(m.draw).not.toHaveBeenCalled();
  // Late calls (a store update that lands after the unmount) do nothing.
  m.surface.invalidate();
  m.box.width = 1200;
  m.win.resize();
  m.win.ratioChanged();
  expect(m.win.pending()).toBe(0);
  expect(m.canvas.width).toBe(800);
  m.win.paint();
  expect(m.draw).not.toHaveBeenCalled();
  // Disposing twice disconnects once.
  m.surface.dispose();
  expect(m.win.state.sizeStops).toBe(1);
});

test("a_frame_that_was_already_due_draws_nothing_after_dispose", () => {
  // The browser may run a frame callback that cancelFrame could not stop any more.
  const m = mount(800, 600);
  const late: (() => void)[] = [];
  const env: SurfaceEnv = { ...m.win.env, requestFrame: (cb) => late.push(cb), cancelFrame: () => {} };
  const draw = vi.fn();
  const surface = attachCanvasSurface(m.canvas, m.host, draw, env);
  expect(late).toHaveLength(1);
  surface.dispose();
  late[0]();
  expect(draw).not.toHaveBeenCalled();
});

test("browser_surface_disconnects_its_resize_observer", () => {
  const observed: Element[] = [];
  let disconnected = 0;
  class FakeObserver {
    constructor(readonly callback: () => void) {}
    observe(el: Element) {
      observed.push(el);
    }
    unobserve() {}
    disconnect() {
      disconnected++;
    }
  }
  vi.stubGlobal("ResizeObserver", FakeObserver);
  const raf = vi.spyOn(window, "requestAnimationFrame").mockReturnValue(7);
  const caf = vi.spyOn(window, "cancelAnimationFrame").mockImplementation(() => {});
  const removed = vi.spyOn(window, "removeEventListener");
  try {
    const host = document.createElement("div");
    const canvas = document.createElement("canvas");
    host.getBoundingClientRect = () => ({ width: 400, height: 300 }) as DOMRect;
    const surface = attachCanvasSurface(canvas, host, () => {});
    expect(observed).toEqual([host]);
    expect(raf).toHaveBeenCalledTimes(1);
    surface.dispose();
    expect(disconnected).toBe(1);
    expect(caf).toHaveBeenCalledWith(7);
    expect(removed.mock.calls.some(([type]) => type === "resize")).toBe(true);
  } finally {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  }
});

test("describe_names_the_canvas_with_text_only", () => {
  const m = mount(800, 600);
  const label = 'Diagram: 2 tables, 1 relationship <img src=x onerror="alert(1)">';
  m.surface.describe(label);
  expect(m.canvas.getAttribute("role")).toBe("img");
  expect(m.canvas.getAttribute("aria-label")).toBe(label);
  // Fallback content is a text node: markup in a name is never parsed.
  expect(m.canvas.textContent).toBe(label);
  expect(m.canvas.children).toHaveLength(0);
  // Hidden from assistive technology later (the keyboard zone describes the diagram): all gone.
  m.surface.describe(null);
  expect(m.canvas.hasAttribute("role")).toBe(false);
  expect(m.canvas.hasAttribute("aria-label")).toBe(false);
  expect(m.canvas.textContent).toBe("");
});
