// A window for the tests of the diagram's canvas (jsdom has no layout and no canvas): frames
// run when the test says so, every element measures `w × h` CSS pixels, each canvas gets its
// own recording context, and the device pixel ratio can change. Test code only.

import { type RecordingContext, recordingContext } from "./recordingContext";

export interface CanvasTestEnv {
  /** Frames asked for and not run yet. */
  pending(): number;
  /** Runs the frames asked for so far (not the ones they ask for); returns how many ran. */
  flush(): number;
  /** The recording context of a canvas (made on its first `getContext`). */
  context(canvas: HTMLCanvasElement): RecordingContext;
  /** A new device pixel ratio, announced as the window does (a `resize` event). */
  setRatio(dpr: number): void;
  /** Puts the window back as it was. */
  restore(): void;
}

export function installCanvasEnv(size: { w: number; h: number } = { w: 800, h: 600 }, dpr = 1): CanvasTestEnv {
  const frames = new Map<number, FrameRequestCallback>();
  let next = 1;
  let ratio = dpr;
  const contexts = new WeakMap<HTMLCanvasElement, RecordingContext>();
  const saved = {
    raf: window.requestAnimationFrame,
    caf: window.cancelAnimationFrame,
    rect: HTMLElement.prototype.getBoundingClientRect,
    getContext: HTMLCanvasElement.prototype.getContext,
    ratio: Object.getOwnPropertyDescriptor(window, "devicePixelRatio"),
  };
  const contextOf = (canvas: HTMLCanvasElement) => {
    let ctx = contexts.get(canvas);
    if (!ctx) {
      ctx = recordingContext();
      contexts.set(canvas, ctx);
    }
    return ctx;
  };

  window.requestAnimationFrame = (callback) => {
    const id = next++;
    frames.set(id, callback);
    return id;
  };
  window.cancelAnimationFrame = (id) => {
    frames.delete(id);
  };
  HTMLElement.prototype.getBoundingClientRect = () =>
    ({ x: 0, y: 0, left: 0, top: 0, width: size.w, height: size.h, right: size.w, bottom: size.h }) as DOMRect;
  HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement) {
    return contextOf(this);
  } as unknown as typeof HTMLCanvasElement.prototype.getContext;
  Object.defineProperty(window, "devicePixelRatio", { configurable: true, get: () => ratio });

  return {
    pending: () => frames.size,
    flush: () => {
      const due = [...frames.entries()];
      frames.clear();
      for (const [, callback] of due) callback(performance.now());
      return due.length;
    },
    context: (canvas) => contextOf(canvas),
    setRatio: (value) => {
      ratio = value;
      window.dispatchEvent(new Event("resize"));
    },
    restore: () => {
      window.requestAnimationFrame = saved.raf;
      window.cancelAnimationFrame = saved.caf;
      HTMLElement.prototype.getBoundingClientRect = saved.rect;
      HTMLCanvasElement.prototype.getContext = saved.getContext;
      if (saved.ratio) Object.defineProperty(window, "devicePixelRatio", saved.ratio);
      else delete (window as { devicePixelRatio?: number }).devicePixelRatio;
    },
  };
}
