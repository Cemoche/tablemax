import { expect, test, vi } from "vitest";
import type { DiagramTheme } from "./diagramTheme";
import {
  MAX_PNG_PIXELS,
  MAX_PNG_SIDE,
  MIN_PNG_SCALE,
  PNG_SCALE,
  PngTooLargeError,
  pngScale,
  renderPng,
} from "./png";
import { recordingContext, type RecordingContext } from "./recordingContext";
import { buildScene, type Scene } from "./scene";
import { exportFrame } from "./svg";
import type { DiagramModel, DiagramNode, Point } from "./types";

const THEME: DiagramTheme = {
  bg: "bg",
  headerBg: "headerBg",
  bodyBg: "bodyBg",
  text: "text",
  text2: "text2",
  line: "line",
  lineActive: "lineActive",
  match: "match",
  focus: "focus",
  focusInner: "focusInner",
  fontName: "600 13px ui",
  fontRow: "12px ui",
};

function sceneOf(n: number): Scene {
  const nodes: DiagramNode[] = Array.from({ length: n }, (_, i) => ({
    id: `t${i}`,
    kind: "table",
    schema: "public",
    name: `t${i}`,
    rows: [{ name: "id", type: "int4", pk: true, fk: false, nullable: false }],
    moreRows: 0,
  }));
  const model: DiagramModel = { schema: "public", nodes, edges: [] };
  const positions: Record<string, Point> = {};
  nodes.forEach((node, i) => (positions[node.id] = { x: (i % 20) * 200, y: Math.floor(i / 20) * 80 }));
  return buildScene(model, new Map(), positions);
}

/** A canvas of the given size on a recording context, whose `toBlob` gives a few PNG bytes. */
function fakeCanvas() {
  const made: { w: number; h: number; ctx: RecordingContext }[] = [];
  const createCanvas = (w: number, h: number) => {
    const ctx = recordingContext();
    made.push({ w, h, ctx });
    return {
      width: w,
      height: h,
      getContext: () => ctx,
      toBlob: (done: (b: Blob | null) => void, type: string) =>
        done(type === "image/png" ? new Blob([new Uint8Array([0x89, 0x50, 0x4e, 0x47])]) : null),
    } as unknown as HTMLCanvasElement;
  };
  return { made, createCanvas };
}

test("scale_respects_side_and_area_limits", () => {
  expect(pngScale({ w: 1000, h: 800 })).toBe(PNG_SCALE);
  // A long side: cut so that it fits MAX_PNG_SIDE.
  expect(pngScale({ w: 16384, h: 100 })).toBeCloseTo(1);
  // A large area: cut so that it fits MAX_PNG_PIXELS.
  const s = pngScale({ w: 8000, h: 8000 }) as number;
  expect(s * 8000 * s * 8000).toBeLessThanOrEqual(MAX_PNG_PIXELS + 1);
  expect(s * 8000).toBeLessThanOrEqual(MAX_PNG_SIDE);
  expect(s).toBeLessThan(PNG_SCALE);
  expect(s).toBeGreaterThanOrEqual(MIN_PNG_SCALE);
  // Nothing to draw, or nonsense: no image.
  expect(pngScale({ w: 0, h: 10 })).toBeNull();
  expect(pngScale({ w: Number.NaN, h: 10 })).toBeNull();
});

test("too_large_suggests_svg", async () => {
  expect(pngScale({ w: MAX_PNG_SIDE / MIN_PNG_SCALE + 10, h: 10 })).toBeNull();
  expect(pngScale({ w: 20_000, h: 20_000 })).toBeNull();
  const scene = sceneOf(1);
  // A table far away makes the diagram 100,000 units wide.
  const wide = buildScene(
    { ...scene.model, nodes: [...scene.model.nodes, { ...scene.model.nodes[0], id: "far", name: "far" }] },
    new Map(),
    { t0: { x: 0, y: 0 }, far: { x: 100_000, y: 0 } },
  );
  const canvas = fakeCanvas();
  await expect(
    renderPng(wide, THEME, { signal: new AbortController().signal, onProgress: () => {}, createCanvas: canvas.createCanvas }),
  ).rejects.toBeInstanceOf(PngTooLargeError);
  // Refused before a canvas is made.
  expect(canvas.made).toHaveLength(0);
});

test("draws_in_chunks_and_reports_progress", async () => {
  const scene = sceneOf(350);
  const canvas = fakeCanvas();
  const progress: [number, number][] = [];
  const frames = vi.fn(() => Promise.resolve());
  const bytes = await renderPng(scene, THEME, {
    signal: new AbortController().signal,
    onProgress: (done, total) => progress.push([done, total]),
    createCanvas: canvas.createCanvas,
    nextFrame: frames,
  });
  expect(Array.from(bytes)).toEqual([0x89, 0x50, 0x4e, 0x47]);
  expect(progress).toEqual([
    [100, 350],
    [200, 350],
    [300, 350],
    [350, 350],
  ]);
  // One frame between two chunks of tables.
  expect(frames).toHaveBeenCalledTimes(3);
  // The canvas: the whole diagram at the stated scale; every table drawn once, its name once.
  const frame = exportFrame(scene);
  expect(canvas.made[0].w).toBe(Math.ceil(frame.w * PNG_SCALE));
  expect(canvas.made[0].h).toBe(Math.ceil(frame.h * PNG_SCALE));
  const texts = canvas.made[0].ctx.recording.texts();
  for (let i = 0; i < 350; i++) expect(texts.filter((t) => t === `t${i}`)).toHaveLength(1);
  // The background first, over the whole canvas.
  const first = canvas.made[0].ctx.recording.ops("fillRect")[0];
  expect(first.fillStyle).toBe("bg");
  const corner = canvas.made[0].ctx.recording.toDevice(first, first.args[0] as number, first.args[1] as number);
  expect(corner).toEqual({ x: 0, y: 0 });
});

test("abort_stops_rendering", async () => {
  const scene = sceneOf(350);
  const canvas = fakeCanvas();
  const controller = new AbortController();
  const progress: number[] = [];
  const done = renderPng(scene, THEME, {
    signal: controller.signal,
    onProgress: (n) => {
      progress.push(n);
      if (n === 100) controller.abort();
    },
    createCanvas: canvas.createCanvas,
    nextFrame: () => Promise.resolve(),
  });
  await expect(done).rejects.toMatchObject({ name: "AbortError" });
  expect(progress).toEqual([100]);
});

test("a_canvas_that_cannot_be_made_is_an_error", async () => {
  const createCanvas = () => ({ width: 1, height: 1, getContext: () => null }) as unknown as HTMLCanvasElement;
  await expect(
    renderPng(sceneOf(2), THEME, { signal: new AbortController().signal, onProgress: () => {}, createCanvas }),
  ).rejects.toBeInstanceOf(Error);
});

test("a_png_that_cannot_be_encoded_is_an_error", async () => {
  const ctx = recordingContext();
  const createCanvas = () =>
    ({
      width: 1,
      height: 1,
      getContext: () => ctx,
      toBlob: (done: (b: Blob | null) => void) => done(null),
    }) as unknown as HTMLCanvasElement;
  await expect(
    renderPng(sceneOf(2), THEME, { signal: new AbortController().signal, onProgress: () => {}, createCanvas }),
  ).rejects.toThrow("the image could not be encoded");
});

test("a_lost_context_is_an_error_not_a_blank_image", async () => {
  const ctx = recordingContext();
  const toBlob = vi.fn();
  const lost = new Proxy(ctx, {
    get: (target, key) => (key === "isContextLost" ? () => true : Reflect.get(target, key)),
  });
  const createCanvas = () => ({ width: 1, height: 1, getContext: () => lost, toBlob }) as unknown as HTMLCanvasElement;
  await expect(
    renderPng(sceneOf(2), THEME, { signal: new AbortController().signal, onProgress: () => {}, createCanvas }),
  ).rejects.toThrow("the image's canvas was lost");
  expect(toBlob).not.toHaveBeenCalled();
});

test("links_are_drawn_by_chunks_too", async () => {
  const base = sceneOf(30);
  const edges = Array.from({ length: 2500 }, (_, i) => ({
    id: `e${i}`,
    name: `fk${i}`,
    from: `t${(i % 29) + 1}`,
    fromRow: "id",
    to: "t0",
    toRow: "id",
    columns: ["id"],
    refColumns: ["id"],
    childOne: false,
    optional: false,
    self: false,
    onUpdate: "NO ACTION",
    onDelete: "NO ACTION",
  }));
  const positions = Object.fromEntries(base.nodes.map((n) => [n.node.id, { x: n.rect.x, y: n.rect.y }]));
  const scene = buildScene({ ...base.model, edges }, new Map(), positions);
  const canvas = fakeCanvas();
  const progress: number[] = [];
  await renderPng(scene, THEME, {
    signal: new AbortController().signal,
    onProgress: (done) => progress.push(done),
    createCanvas: canvas.createCanvas,
    nextFrame: () => Promise.resolve(),
  });
  // Links 1,000 at a time (one stroke each), then the tables.
  expect(progress).toEqual([1000, 2000, 2500, 2530]);
  expect(canvas.made[0].ctx.recording.ops("bezierCurveTo")).toHaveLength(2500);
});
