// The SVG export (plan Task 14): the scene drawn by the same functions as the screen and the
// PNG (`drawEdges`, `drawNodes`), on a stand-in 2D context that writes SVG elements.
//
// The image must pass the backend's check (`check_svg` in src-tauri/src/transfer/image.rs,
// mirrored in svg.test.ts) by construction:
// - elements: svg, title, g, rect, path, text only; no style, script, link, foreign object,
//   marker, clip path or gradient (a circle mark is a path). The texts of a table are clipped
//   to its box by a nested `<svg overflow="hidden">` (see `svgContext`), which is allowed;
// - attributes: a fixed set of names written here, never a name from the database; their
//   values are numbers, keywords, or a theme token checked by `svgAttr` (no quote, no
//   backslash, no `<` or `&`, no `url(` or other way to fetch something);
// - every name from the database is TEXT content only, cut and cleaned like the screen's
//   (`safeLabel`), then escaped by `svgText` (the five predefined entities, every control
//   character and U+FFFE / U+FFFF / lone surrogates replaced by U+FFFD; no character reference).

import type { DiagramTheme } from "./diagramTheme";
import { type DrawContext, drawEdges, drawNodes, safeLabel } from "./draw";
import {
  aborted,
  animationFrame,
  type ExportOptions,
  type ExportStep,
  exportItems,
  exportSteps,
  MAX_EXPORT_BYTES,
  stepItems,
} from "./exportSteps";
import { measure } from "./measureText";
import { edgeBounds, edgeGeometry, type Lod, type Scene } from "./scene";
import type { Rect } from "./types";

/** World units of empty space around the diagram in an exported image. */
export const EXPORT_PADDING = 24;
/** The export draws every column it can: the screen's most detailed level. */
export const EXPORT_LOD: Lod = "detail";
/** Characters of the image's title kept (it names the schema or the table). */
const MAX_TITLE_CHARS = 256;

/**
 * The world rectangle an exported image shows: every table and every link (a link's curve and
 * a self-link's loop go out of the boxes), with `EXPORT_PADDING` around, on whole units.
 */
export function exportFrame(scene: Scene): Rect {
  let left = Infinity;
  let top = Infinity;
  let right = -Infinity;
  let bottom = -Infinity;
  const add = (r: Rect) => {
    left = Math.min(left, r.x);
    top = Math.min(top, r.y);
    right = Math.max(right, r.x + r.w);
    bottom = Math.max(bottom, r.y + r.h);
  };
  for (const { rect } of scene.nodes) add(rect);
  for (const edge of scene.model.edges) {
    const g = edgeGeometry(scene, edge, EXPORT_LOD);
    if (g) add(edgeBounds(g));
  }
  if (!Number.isFinite(left)) return { x: 0, y: 0, w: 2 * EXPORT_PADDING, h: 2 * EXPORT_PADDING };
  const x = Math.floor(left - EXPORT_PADDING);
  const y = Math.floor(top - EXPORT_PADDING);
  return { x, y, w: Math.ceil(right + EXPORT_PADDING) - x, h: Math.ceil(bottom + EXPORT_PADDING) - y };
}

// ---- Escaping ----

/** Characters that are not allowed or not safe in XML text: replaced by U+FFFD. */
const NOT_XML = /[\p{Cc}\p{Cs}\uFFFE\uFFFF]/gu;
const ENTITY: Record<string, string> = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&apos;" };

/** `text` as XML text content: control and non-characters replaced, `& < > " '` escaped. */
export function svgText(text: string): string {
  return text.replace(NOT_XML, "\uFFFD").replace(/[&<>"']/g, (c) => ENTITY[c]);
}

/** What the backend refuses in an attribute value (compared without spaces, ignoring case). */
const ACTIVE_PARTS = [
  "url(",
  "image-set(",
  "image(",
  "cross-fade(",
  "src(",
  "element(",
  "paint(",
  "javascript:",
  "vbscript:",
  "data:",
  "http:",
  "https:",
  "file:",
  "//",
  "@import",
  "expression(",
];

/**
 * A value from the theme (a colour, a font family) as an attribute value: kept when it holds
 * only `A-Z a-z 0-9 space # . , % ( ) / + - _` and nothing the backend refuses, else `fallback`.
 */
export function svgAttr(value: string, fallback: string): string {
  const v = value.trim();
  if (v === "" || !/^[A-Za-z0-9 #.,%()/+\-_]+$/.test(v)) return fallback;
  const compact = v.replace(/\s/g, "").toLowerCase();
  return ACTIVE_PARTS.some((p) => compact.includes(p)) ? fallback : v;
}

// ---- Fonts ----

interface Font {
  size: number;
  weight: string | null;
  family: string;
}

const FALLBACK_FAMILY = "sans-serif";

/** A CSS `font` shorthand as the theme writes it (`600 13px system-ui, sans-serif`). */
function parseFont(font: string): Font {
  const m = /^(.*?)(\d+(?:\.\d+)?)px(?:\s*\/\s*\S+)?\s+(.+)$/.exec(font.trim());
  if (!m) return { size: 13, weight: null, family: FALLBACK_FAMILY };
  const weight = /\b(bold|[1-9]00)\b/.exec(m[1])?.[1] ?? null;
  // Quotes are refused in an attribute: a family name is written bare (valid CSS for names
  // made of identifiers, which every family of the theme is).
  const family = svgAttr(m[3].replace(/["']/g, ""), FALLBACK_FAMILY);
  return { size: Number(m[2]), weight, family };
}

// ---- A 2D context that writes SVG ----

const num = (n: number) => {
  const r = Math.round(n * 100) / 100;
  return Object.is(r, -0) || !Number.isFinite(r) ? "0" : String(r);
};

type Matrix = [number, number, number, number, number, number];

interface State {
  fillStyle: string;
  strokeStyle: string;
  lineWidth: number;
  font: string;
  globalAlpha: number;
  textAlign: CanvasTextAlign;
  textBaseline: CanvasTextBaseline;
  direction: CanvasDirection;
  dash: number[];
  m: Matrix;
  /** Nested `<svg>` clips opened since the matching `save`, closed by `restore`. */
  clips: number;
}

/** A colour set on the context: only a CSS colour text draws in SVG (no gradient, no pattern). */
function styleText(v: string | CanvasGradient | CanvasPattern): string {
  if (typeof v !== "string") throw new TypeError("the SVG export draws plain colours only");
  return v;
}

const finite = (n: number) => (Number.isFinite(n) ? n : 0);

/**
 * The drawing context of the SVG export (`DrawContext`: what `drawEdges` and `drawNodes` use),
 * writing SVG elements into `out`. `measureText` is the app's measure, so texts are cut as on
 * screen, but a viewer that lacks the app's font may draw them wider. So a clip (the table's
 * box) opens a nested `<svg overflow="hidden">` whose `viewBox` is its own rectangle (the
 * coordinates inside stay the image's), closed by the `restore` that ends the clip: nothing
 * of a table spills out of its box, whatever the font. One element per table, no id, no
 * `clipPath` (the backend refuses it), no name in it.
 */
export function svgContext(
  out: string[],
  theme: DiagramTheme,
  origin: { x: number; y: number },
  family: string,
): DrawContext {
  let s: State = {
    fillStyle: "#000000",
    strokeStyle: "#000000",
    lineWidth: 1,
    font: theme.fontRow,
    globalAlpha: 1,
    textAlign: "start",
    textBaseline: "alphabetic",
    direction: "ltr",
    dash: [],
    m: [1, 0, 0, 1, -origin.x, -origin.y],
    clips: 0,
  };
  /** The last `rect`, in image units: what a `clip` keeps. */
  let lastRect: Rect | null = null;
  const stack: State[] = [];
  let path: string[] = [];
  const fonts = new Map<string, Font>();
  const fontOf = (f: string) => {
    let parsed = fonts.get(f);
    if (!parsed) {
      parsed = parseFont(f);
      fonts.set(f, parsed);
    }
    return parsed;
  };
  const px = (x: number, y: number) => `${num(s.m[0] * x + s.m[2] * y + s.m[4])} ${num(s.m[1] * x + s.m[3] * y + s.m[5])}`;
  const scale = () => Math.sqrt(Math.abs(s.m[0] * s.m[3] - s.m[1] * s.m[2])) || 1;
  const colour = (c: string) => svgAttr(c, "currentColor");
  const alpha = (kind: "fill" | "stroke") => (s.globalAlpha < 1 ? ` ${kind}-opacity="${num(s.globalAlpha)}"` : "");
  const strokeAttrs = () =>
    ` fill="none" stroke="${colour(s.strokeStyle)}" stroke-width="${num(s.lineWidth * scale())}"` +
    (s.dash.length > 0 ? ` stroke-dasharray="${s.dash.map((d) => num(d * scale())).join(" ")}"` : "") +
    alpha("stroke");
  const rectPath = (x: number, y: number, w: number, h: number) =>
    `M ${px(x, y)} L ${px(x + w, y)} L ${px(x + w, y + h)} L ${px(x, y + h)} Z`;

  return {
    get fillStyle() {
      return s.fillStyle;
    },
    set fillStyle(v) {
      s.fillStyle = styleText(v);
    },
    get strokeStyle() {
      return s.strokeStyle;
    },
    set strokeStyle(v) {
      s.strokeStyle = styleText(v);
    },
    get lineWidth() {
      return s.lineWidth;
    },
    set lineWidth(v) {
      if (Number.isFinite(v) && v > 0) s.lineWidth = v;
    },
    get font() {
      return s.font;
    },
    set font(v) {
      s.font = v;
    },
    get globalAlpha() {
      return s.globalAlpha;
    },
    set globalAlpha(v) {
      if (Number.isFinite(v) && v >= 0 && v <= 1) s.globalAlpha = v;
    },
    get textAlign() {
      return s.textAlign;
    },
    set textAlign(v) {
      s.textAlign = v;
    },
    get textBaseline() {
      return s.textBaseline;
    },
    set textBaseline(v) {
      s.textBaseline = v;
    },
    get direction() {
      return s.direction;
    },
    set direction(v) {
      s.direction = v;
    },
    save: () => {
      stack.push({ ...s, dash: [...s.dash], m: [...s.m] as Matrix });
    },
    restore: () => {
      const previous = stack.pop();
      if (!previous) return;
      for (let i = previous.clips; i < s.clips; i++) out.push("</svg>");
      s = previous;
    },
    translate: (x, y) => {
      s.m = [s.m[0], s.m[1], s.m[2], s.m[3], s.m[0] * x + s.m[2] * y + s.m[4], s.m[1] * x + s.m[3] * y + s.m[5]];
    },
    scale: (x, y) => {
      s.m = [s.m[0] * x, s.m[1] * x, s.m[2] * y, s.m[3] * y, s.m[4], s.m[5]];
    },
    setLineDash: (d) => {
      s.dash = d.filter((n) => Number.isFinite(n) && n >= 0);
    },
    measureText: (text) => ({ width: measure(text, s.font) }),
    fillRect: (x, y, w, h) => {
      if (!(w > 0 && h > 0)) return;
      const k = scale();
      const p = px(x, y).split(" ");
      out.push(
        `<rect x="${p[0]}" y="${p[1]}" width="${num(w * k)}" height="${num(h * k)}" fill="${colour(s.fillStyle)}"${alpha("fill")}/>`,
      );
    },
    strokeRect: (x, y, w, h) => {
      out.push(`<path d="${rectPath(x, y, w, h)}"${strokeAttrs()}/>`);
    },
    fillText: (text, x, y) => {
      const f = fontOf(s.font);
      const anchor =
        s.textAlign === "center"
          ? ' text-anchor="middle"'
          : s.textAlign === "right" || s.textAlign === "end"
            ? ' text-anchor="end"'
            : "";
      const baseline = s.textBaseline === "middle" ? ' dominant-baseline="central"' : "";
      const p = px(x, y).split(" ");
      out.push(
        `<text x="${p[0]}" y="${p[1]}"${f.family !== family ? ` font-family="${f.family}"` : ""}` +
          ` font-size="${num(f.size * scale())}"${f.weight ? ` font-weight="${f.weight}"` : ""}` +
          `${anchor}${baseline} fill="${colour(s.fillStyle)}"${alpha("fill")}>${svgText(text)}</text>`,
      );
    },
    beginPath: () => {
      path = [];
    },
    moveTo: (x, y) => {
      path.push(`M ${px(x, y)}`);
    },
    lineTo: (x, y) => {
      path.push(`L ${px(x, y)}`);
    },
    bezierCurveTo: (ax, ay, bx, by, x, y) => {
      path.push(`C ${px(ax, ay)} ${px(bx, by)} ${px(x, y)}`);
    },
    rect: (x, y, w, h) => {
      path.push(rectPath(x, y, w, h));
      const [x0, y0] = px(x, y).split(" ").map(Number);
      const [x1, y1] = px(x + w, y + h).split(" ").map(Number);
      lastRect = { x: Math.min(x0, x1), y: Math.min(y0, y1), w: Math.abs(x1 - x0), h: Math.abs(y1 - y0) };
    },
    arc: (cx, cy, r, from, to) => {
      // Clockwise (the drawing's only use is a whole circle): two arcs of half the sweep each.
      const k = scale();
      const at = (a: number) => px(cx + r * Math.cos(a), cy + r * Math.sin(a));
      const sweep = Math.min(Math.abs(finite(to) - finite(from)), 2 * Math.PI);
      const start = finite(from);
      path.push(`${path.length === 0 ? "M" : "L"} ${at(start)}`);
      path.push(`A ${num(r * k)} ${num(r * k)} 0 0 1 ${at(start + sweep / 2)}`);
      path.push(`A ${num(r * k)} ${num(r * k)} 0 0 1 ${at(start + sweep)}`);
    },
    stroke: () => {
      if (path.length > 0) out.push(`<path d="${path.join(" ")}"${strokeAttrs()}/>`);
    },
    fill: () => {
      if (path.length > 0) out.push(`<path d="${path.join(" ")}" fill="${colour(s.fillStyle)}"${alpha("fill")}/>`);
    },
    clip: () => {
      if (!lastRect || !(lastRect.w > 0 && lastRect.h > 0)) return;
      const { x, y, w, h } = lastRect;
      out.push(
        `<svg x="${num(x)}" y="${num(y)}" width="${num(w)}" height="${num(h)}" viewBox="${num(x)} ${num(y)} ${num(w)} ${num(h)}" overflow="hidden">`,
      );
      s.clips++;
    },
  };
}

/** The image is over what the backend takes (`MAX_EXPORT_BYTES`). */
export class ExportTooLargeError extends Error {
  constructor() {
    super("the image is too large");
    this.name = "ExportTooLargeError";
  }
}

export interface SvgOptions {
  /** Most bytes of the image (`MAX_EXPORT_BYTES` by default). */
  maxBytes?: number;
  /** Tests: wraps the drawing context (a strict proxy that refuses what it does not know). */
  wrapContext?: (ctx: DrawContext) => DrawContext;
}

/** The parts of an SVG image: its head, the SVG of each step, its tail. */
function svgWriter(scene: Scene, theme: DiagramTheme, title: string, opts: SvgOptions) {
  const frame = exportFrame(scene);
  const family = parseFont(theme.fontRow).family;
  const out: string[] = [];
  const own = svgContext(out, theme, frame, family);
  const ctx = opts.wrapContext ? opts.wrapContext(own) : own;
  const w = num(frame.w);
  const h = num(frame.h);
  return {
    head:
      `<?xml version="1.0" encoding="UTF-8"?>\n` +
      `<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}">` +
      `<title>${svgText(safeLabel(title, MAX_TITLE_CHARS))}</title>` +
      `<rect width="${w}" height="${h}" fill="${svgAttr(theme.bg, "white")}"/>` +
      `<g font-family="${family}" direction="ltr" xml:space="preserve">\n`,
    step(step: ExportStep): string {
      out.length = 0;
      if ("links" in step) drawEdges(ctx, scene, step.links, theme, EXPORT_LOD);
      else drawNodes(ctx, scene, step.tables, theme, EXPORT_LOD);
      return out.length > 0 ? `${out.join("\n")}\n` : "";
    },
    tail: `</g></svg>\n`,
  };
}

/**
 * The scene as an SVG image (UTF-8 text) in one call (tests, small scenes): every table and
 * link it has, at the most detailed level, in the neutral state (no selection, hover, search
 * or focus), in the theme's colours and fonts, `title` (cut and cleaned like a name) as its
 * `<title>`. The export uses `renderSvg`.
 */
export function toSvg(scene: Scene, theme: DiagramTheme, title: string, opts: SvgOptions = {}): string {
  const writer = svgWriter(scene, theme, title, opts);
  return writer.head + exportSteps(scene).map((s) => writer.step(s)).join("") + writer.tail;
}

/**
 * `toSvg`'s image as UTF-8 bytes, made step by step (`exportSteps`, a frame between two
 * steps, the progress after each one). Rejects with an `AbortError` once `signal` is
 * aborted, and with `ExportTooLargeError` as soon as the bytes made so far pass `maxBytes`
 * (before the rest is made or the whole is put together).
 */
export async function renderSvg(
  scene: Scene,
  theme: DiagramTheme,
  title: string,
  opts: ExportOptions & SvgOptions,
): Promise<Uint8Array> {
  const max = opts.maxBytes ?? MAX_EXPORT_BYTES;
  const nextFrame = opts.nextFrame ?? animationFrame;
  const encoder = new TextEncoder();
  const pieces: Uint8Array[] = [];
  let bytes = 0;
  const add = (text: string) => {
    if (text === "") return;
    // A UTF-8 byte per UTF-16 unit at least, 3 at most: refused before encoding when sure.
    if (bytes + text.length > max) throw new ExportTooLargeError();
    const piece = encoder.encode(text);
    bytes += piece.length;
    if (bytes > max) throw new ExportTooLargeError();
    pieces.push(piece);
  };
  if (opts.signal.aborted) throw aborted();
  const writer = svgWriter(scene, theme, title, opts);
  add(writer.head);
  const steps = exportSteps(scene);
  const total = exportItems(scene);
  let done = 0;
  for (let i = 0; i < steps.length; i++) {
    if (opts.signal.aborted) throw aborted();
    add(writer.step(steps[i]));
    done += stepItems(steps[i]);
    opts.onProgress(done, total);
    if (opts.signal.aborted) throw aborted();
    if (i < steps.length - 1) await nextFrame();
  }
  if (opts.signal.aborted) throw aborted();
  add(writer.tail);
  const image = new Uint8Array(bytes);
  let at = 0;
  for (const piece of pieces) {
    image.set(piece, at);
    at += piece.length;
  }
  return image;
}
