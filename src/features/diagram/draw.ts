// Drawing of the diagram on a canvas 2D context: background, links, then tables, with levels
// of detail and culling. The same functions draw the screen and the PNG export.
//
// Every text drawn here is a name read from a database, so it is untrusted: it only ever
// reaches the canvas through `fillText` (no markup of any kind), cut to a bounded length
// before it is measured (`safeLabel`), with its invisible and direction-changing characters
// replaced by a visible mark.

import { strings } from "../../lib/strings";
import { drawFocusInnerBand } from "../grid/gridTheme";
import type { DiagramTheme } from "./diagramTheme";
import { HEADER_H, PAD_X, ROW_H } from "./metrics";
import {
  edgeGeometry,
  type EdgeGeometry,
  edgeMarks,
  type Lod,
  lodFor,
  type Scene,
  type SceneNode,
  visibleEdges,
  visibleNodes,
} from "./scene";
import type { DiagramEdge, DiagramNode, Rect, Size, Viewport } from "./types";
import { deviceLineWidth, type PixelGrid, pixelGrid, saneViewport, snapEdge, toScreen, visibleRect } from "./viewport";

export type Ctx2D = CanvasRenderingContext2D | OffscreenCanvasRenderingContext2D;

/**
 * Exactly what the drawing of tables and links uses of a 2D context: a canvas context
 * satisfies it, and the SVG export implements it (`svg.ts`). Anything new the drawing needs
 * goes here first, so the SVG export cannot miss it silently (tsc fails until it handles it).
 */
export interface DrawContext {
  fillStyle: string | CanvasGradient | CanvasPattern;
  strokeStyle: string | CanvasGradient | CanvasPattern;
  lineWidth: number;
  font: string;
  globalAlpha: number;
  textAlign: CanvasTextAlign;
  textBaseline: CanvasTextBaseline;
  direction: CanvasDirection;
  save(): void;
  restore(): void;
  translate(x: number, y: number): void;
  scale(x: number, y: number): void;
  setLineDash(segments: number[]): void;
  /** Only the width is read. */
  measureText(text: string): { width: number };
  fillRect(x: number, y: number, w: number, h: number): void;
  strokeRect(x: number, y: number, w: number, h: number): void;
  fillText(text: string, x: number, y: number): void;
  beginPath(): void;
  moveTo(x: number, y: number): void;
  lineTo(x: number, y: number): void;
  bezierCurveTo(c1x: number, c1y: number, c2x: number, c2y: number, x: number, y: number): void;
  rect(x: number, y: number, w: number, h: number): void;
  /** Clockwise only, nonzero fill rule only. */
  arc(x: number, y: number, r: number, from: number, to: number): void;
  stroke(): void;
  fill(): void;
  clip(): void;
}

export interface DrawState {
  selected: string | null;
  hovered: string | null;
  /** The table that has the keyboard focus inside the diagram. */
  focused: string | null;
  /** Whether the focus ring shows (the focus came from the keyboard). */
  focusVisible: boolean;
  /** Tables the search found. */
  matches: ReadonlySet<string>;
}

/** Nothing selected, hovered, focused or found. */
export const IDLE_STATE: DrawState = {
  selected: null,
  hovered: null,
  focused: null,
  focusVisible: false,
  matches: new Set<string>(),
};

// ---- Untrusted text ----

/** Characters of a name that are kept at most (code points); the rest is never looked at. */
export const MAX_LABEL_CHARS = 128;
/** What stands in for a character that would be invisible or would reorder the text. */
export const REPLACEMENT = "�";

/**
 * Control characters, format characters (bidirectional embeddings, overrides and isolates,
 * zero-width spaces and joiners, soft hyphen, byte order mark, tags), line and paragraph
 * separators, lone surrogates, and the blank Hangul fillers.
 */
const UNSAFE = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Cs}ᅟᅠㅤﾠ]/u;

/**
 * Whether `text` is already its own safe label: at most `max` UTF-16 units (so at most `max`
 * code points: nothing to cut) and no unsafe character. One precompiled test over the string,
 * no work per character: the common case of `safeLabel` without its cost.
 */
export function isPlainLabel(text: string, max: number = MAX_LABEL_CHARS): boolean {
  return text.length <= max && !UNSAFE.test(text);
}

/**
 * A database name made safe to draw: at most `max` code points (then an ellipsis), every
 * unsafe character shown as U+FFFD. Reads `2 × max` UTF-16 units of `text` at most, so a
 * name of any length costs the same.
 */
export function safeLabel(text: string, max: number = MAX_LABEL_CHARS): string {
  let out = "";
  let i = 0;
  for (let n = 0; i < text.length && n < max; n++) {
    const ch = String.fromCodePoint(text.codePointAt(i) as number);
    i += ch.length;
    out += UNSAFE.test(ch) ? REPLACEMENT : ch;
  }
  return i < text.length ? out + strings.diagram.scene.ellipsis : out;
}

interface NodeLabels {
  name: string;
  rows: { name: string; type: string }[];
}

const labelCache = new WeakMap<DiagramNode, NodeLabels>();

/** The safe texts of a node, made once per node (nodes are never mutated). */
function labelsOf(n: DiagramNode): NodeLabels {
  let labels = labelCache.get(n);
  if (!labels) {
    const name = safeLabel(n.name);
    labels = {
      // A table of another schema is named with its schema.
      name: n.kind === "external" ? `${safeLabel(n.schema, MAX_LABEL_CHARS / 2)}.${name}` : name,
      rows: n.rows.map((r) => ({ name: safeLabel(r.name), type: safeLabel(r.type, MAX_LABEL_CHARS / 2) })),
    };
    labelCache.set(n, labels);
  }
  return labels;
}

interface TextCache {
  widths: Map<string, number>;
  fits: Map<string, string>;
}

/** Entries a context's text cache holds before it starts again. */
const TEXT_CACHE_LIMIT = 20_000;
const textCaches = new WeakMap<object, TextCache>();

function cacheOf(ctx: DrawContext): TextCache {
  let cache = textCaches.get(ctx);
  if (!cache) {
    cache = { widths: new Map(), fits: new Map() };
    textCaches.set(ctx, cache);
  }
  return cache;
}

/** Width of a safe text in `font`, which must be the context's current font. Measured once. */
function textWidth(ctx: DrawContext, font: string, text: string): number {
  if (text === "") return 0;
  const { widths } = cacheOf(ctx);
  const key = `${font}\n${text}`;
  let w = widths.get(key);
  if (w === undefined) {
    const measured = ctx.measureText(text).width;
    w = Number.isFinite(measured) && measured > 0 ? measured : 0;
    if (widths.size >= TEXT_CACHE_LIMIT) widths.clear();
    widths.set(key, w);
  }
  return w;
}

/**
 * `text` cut to fit `maxWidth` with an ellipsis ("" when not even that fits), by a binary
 * search: a handful of measures of at most `MAX_LABEL_CHARS + 1` characters, then cached.
 */
function fitText(ctx: DrawContext, font: string, text: string, maxWidth: number): string {
  const max = Math.floor(maxWidth);
  if (max <= 0 || text === "") return "";
  if (textWidth(ctx, font, text) <= max) return text;
  const { fits } = cacheOf(ctx);
  const key = `${font}\n${max}\n${text}`;
  const known = fits.get(key);
  if (known !== undefined) return known;
  const ellipsis = strings.diagram.scene.ellipsis;
  const cut = (n: number) => {
    // Never half of a surrogate pair.
    const code = text.charCodeAt(n - 1);
    return text.slice(0, code >= 0xd800 && code <= 0xdbff ? n - 1 : n) + ellipsis;
  };
  let low = 0;
  let high = text.length - 1;
  while (low < high) {
    const mid = Math.ceil((low + high) / 2);
    if (textWidth(ctx, font, cut(mid)) <= max) low = mid;
    else high = mid - 1;
  }
  const fitted = low > 0 ? cut(low) : textWidth(ctx, font, ellipsis) <= max ? ellipsis : "";
  if (fits.size >= TEXT_CACHE_LIMIT) fits.clear();
  fits.set(key, fitted);
  return fitted;
}

// ---- Shapes ----

/**
 * How much of a link's colour is kept when another table is selected. The faded colour still
 * reads 3:1 on the background (tokens.test.ts, diagram_contrast); active links are also wider.
 */
export const FADED_ALPHA = 0.65;
/** Widths in CSS pixels. */
const BORDER = 1;
const BORDER_SELECTED = 2;
const LINK = 1;
const LINK_ACTIVE = 2;
/** The bar that marks a found table, beside its header fill. */
const MATCH_BAR = 3;
/** Dashes of a ghost table's border. */
const DASH: [number, number] = [4, 3];
/** The smallest scale a table name is drawn at when only names show: 80 % of its size. */
const NAME_MIN_SCALE = 0.8;
/** The narrowest column type worth drawing. */
const MIN_TYPE_W = 16;
/** World units around the view inside which a link is still drawn (its marks, its width). */
const EDGE_MARGIN = 8;
/** Name plates drawn over plain boxes in one frame, at most. */
export const MAX_PLATES = 200;
const PLATE = { maxText: 240, padX: 6, h: 20 } as const;

interface Pen {
  ctx: DrawContext;
  theme: DiagramTheme;
  /** Device pixels per world unit, and the world point at the canvas's corner. */
  grid: PixelGrid;
  /** Device pixels per CSS pixel. */
  ratio: number;
  state: DrawState;
}

const ratioOf = (n: number | undefined) => (typeof n === "number" && Number.isFinite(n) && n > 0 ? n : 1);

function prepare(ctx: DrawContext): void {
  ctx.textBaseline = "middle";
  ctx.textAlign = "left";
  // Names are drawn left to right whatever the document says.
  ctx.direction = "ltr";
  ctx.setLineDash([]);
  ctx.globalAlpha = 1;
}

/** A line width of `cssPx` CSS pixels, as whole device pixels, in world units. */
const lineWidth = (pen: Pen, cssPx: number) => deviceLineWidth(cssPx, pen.ratio) / pen.grid.scale;

/** One table. `clip` (world): rows outside it are skipped. */
function drawNode(pen: Pen, sn: SceneNode, lod: Lod, clip: Rect | null): void {
  const { ctx, theme, grid, state } = pen;
  const { node, rect } = sn;
  const x0 = snapEdge(rect.x, grid.x, grid.scale);
  const y0 = snapEdge(rect.y, grid.y, grid.scale);
  const x1 = snapEdge(rect.x + rect.w, grid.x, grid.scale);
  const y1 = snapEdge(rect.y + rect.h, grid.y, grid.scale);
  if (x1 <= x0 || y1 <= y0) return;
  const selected = state.selected === node.id;
  const active = selected || state.hovered === node.id;
  const match = state.matches.has(node.id);
  const headerFill = match ? theme.match : theme.headerBg;
  const headerBottom = lod === "detail" ? Math.min(y1, snapEdge(rect.y + HEADER_H, grid.y, grid.scale)) : y1;

  // Fills: the header (the whole box when rows are not drawn), then the rows.
  ctx.fillStyle = headerFill;
  ctx.fillRect(x0, y0, x1 - x0, headerBottom - y0);
  if (headerBottom < y1) {
    ctx.fillStyle = theme.bodyBg;
    ctx.fillRect(x0, headerBottom, x1 - x0, y1 - headerBottom);
    // The line under the header: one device pixel.
    ctx.fillStyle = theme.line;
    ctx.fillRect(x0, headerBottom, x1 - x0, lineWidth(pen, BORDER));
  }
  // A found table: a bar beside the fill, so the colour is not the only cue.
  if (match) {
    ctx.fillStyle = theme.text;
    ctx.fillRect(x0, y0, Math.min(x1 - x0, lineWidth(pen, MATCH_BAR)), headerBottom - y0);
  }

  // Border, inside the box, on whole device pixels: wider when selected, dashed for a ghost.
  const border = lineWidth(pen, selected ? BORDER_SELECTED : BORDER);
  ctx.strokeStyle = active ? theme.lineActive : theme.line;
  ctx.lineWidth = border;
  const unit = pen.ratio / grid.scale;
  if (node.kind !== "table") ctx.setLineDash([DASH[0] * unit, DASH[1] * unit]);
  ctx.strokeRect(x0 + border / 2, y0 + border / 2, x1 - x0 - border, y1 - y0 - border);
  if (node.kind !== "table") ctx.setLineDash([]);

  if (lod === "boxes") return;
  const labels = labelsOf(node);
  const avail = rect.w - 2 * PAD_X;
  if (avail <= 0) return;

  // Text never leaves its box (stacked combining marks, a font taller than the row).
  ctx.save();
  ctx.beginPath();
  ctx.rect(x0, y0, x1 - x0, y1 - y0);
  ctx.clip();
  ctx.font = theme.fontName;
  ctx.fillStyle = theme.text;

  if (lod === "names") {
    // The name alone, in the middle, as large as the box and the name allow.
    const natural = textWidth(ctx, theme.fontName, labels.name);
    const zoom = grid.scale / pen.ratio;
    const k = Math.max(1, Math.min(NAME_MIN_SCALE / zoom, rect.h / HEADER_H, natural > 0 ? avail / natural : 1));
    const text = k === 1 ? fitText(ctx, theme.fontName, labels.name, avail) : labels.name;
    ctx.textAlign = "center";
    ctx.translate(rect.x + rect.w / 2, rect.y + rect.h / 2);
    ctx.scale(k, k);
    ctx.fillText(text, 0, 0);
    ctx.restore();
    return;
  }

  // Header: the name; a table that does not exist says so after it.
  const headerY = rect.y + Math.min(HEADER_H, rect.h) / 2;
  let nameWidth = avail;
  if (node.kind === "missing") {
    const note = strings.diagram.scene.notFound;
    ctx.font = theme.fontRow;
    const noteWidth = textWidth(ctx, theme.fontRow, note);
    const gap = textWidth(ctx, theme.fontRow, "  ");
    if (noteWidth + gap < avail / 2) {
      ctx.fillStyle = match ? theme.text : theme.text2;
      ctx.fillText(note, rect.x + rect.w - PAD_X - noteWidth, headerY);
      nameWidth = avail - noteWidth - gap;
    }
    ctx.font = theme.fontName;
    ctx.fillStyle = theme.text;
  }
  ctx.fillText(fitText(ctx, theme.fontName, labels.name, nameWidth), rect.x + PAD_X, headerY);

  // Rows that touch the view: name, type, then the key badges on the right.
  const total = node.rows.length + (node.moreRows > 0 ? 1 : 0);
  let first = 0;
  let last = total - 1;
  const rowsTop = rect.y + HEADER_H;
  if (clip) {
    first = Math.max(0, Math.floor((clip.y - rowsTop) / ROW_H));
    last = Math.min(last, Math.floor((clip.y + clip.h - rowsTop) / ROW_H));
  }
  if (first <= last) {
    ctx.font = theme.fontRow;
    const font = theme.fontRow;
    const gap = textWidth(ctx, font, "  ");
    const left = rect.x + PAD_X;
    for (let i = first; i <= last; i++) {
      const y = rowsTop + ROW_H * (i + 0.5);
      if (i >= node.rows.length) {
        ctx.fillStyle = theme.text2;
        ctx.fillText(fitText(ctx, font, strings.diagram.scene.moreColumns(node.moreRows), avail), left, y);
        continue;
      }
      const row = node.rows[i];
      const label = labels.rows[i];
      // The Structure view's badges: text, never a colour alone.
      const { primaryKey, foreignKey } = strings.structure;
      const badges = row.pk && row.fk ? `${primaryKey} ${foreignKey}` : row.pk ? primaryKey : row.fk ? foreignKey : "";
      let room = avail;
      if (badges) {
        const badgesWidth = textWidth(ctx, font, badges);
        ctx.fillStyle = theme.text2;
        ctx.fillText(badges, rect.x + rect.w - PAD_X - badgesWidth, y);
        room -= badgesWidth + gap;
      }
      const name = fitText(ctx, font, label.name, room);
      ctx.fillStyle = theme.text;
      ctx.fillText(name, left, y);
      const used = textWidth(ctx, font, name) + gap;
      if (room - used >= MIN_TYPE_W) {
        ctx.fillStyle = theme.text2;
        ctx.fillText(fitText(ctx, font, label.type, room - used), left + used, y);
      }
    }
  }
  ctx.restore();
}

interface Curve {
  edge: DiagramEdge;
  geometry: EdgeGeometry;
}

/** A batch of links in one colour: curves and mark strokes in one path, then the circles. */
function strokeLinks(pen: Pen, curves: Curve[], lod: Lod, color: string, cssWidth: number, alpha: number): void {
  if (curves.length === 0) return;
  const { ctx, theme } = pen;
  ctx.strokeStyle = color;
  ctx.lineWidth = lineWidth(pen, cssWidth);
  ctx.globalAlpha = alpha;
  ctx.beginPath();
  for (const { edge, geometry: g } of curves) {
    ctx.moveTo(g.start.x, g.start.y);
    ctx.bezierCurveTo(g.c1.x, g.c1.y, g.c2.x, g.c2.y, g.end.x, g.end.y);
    if (lod === "boxes") continue;
    for (const [a, b] of edgeMarks(g, edge).lines) {
      ctx.moveTo(a.x, a.y);
      ctx.lineTo(b.x, b.y);
    }
  }
  ctx.stroke();
  if (lod !== "boxes") {
    // "Zero or one": a circle on the line, emptied with the background.
    ctx.fillStyle = theme.bg;
    for (const { edge, geometry } of curves) {
      const { circle } = edgeMarks(geometry, edge);
      if (!circle) continue;
      ctx.beginPath();
      ctx.arc(circle.centre.x, circle.centre.y, circle.r, 0, 2 * Math.PI);
      ctx.globalAlpha = 1;
      ctx.fill();
      ctx.globalAlpha = alpha;
      ctx.stroke();
    }
  }
  ctx.globalAlpha = 1;
}

/** Links: the others first (faded when a table is selected), then the selected or hovered table's. */
function drawCurves(pen: Pen, curves: Curve[], lod: Lod): void {
  const { state, theme } = pen;
  const isActive = ({ edge }: Curve) =>
    (state.selected !== null && (edge.from === state.selected || edge.to === state.selected)) ||
    (state.hovered !== null && (edge.from === state.hovered || edge.to === state.hovered));
  const active: Curve[] = [];
  const others: Curve[] = [];
  for (const c of curves) (isActive(c) ? active : others).push(c);
  strokeLinks(pen, others, lod, theme.line, LINK, state.selected !== null ? FADED_ALPHA : 1);
  strokeLinks(pen, active, lod, theme.lineActive, LINK_ACTIVE, 1);
}

export interface DrawOptions {
  /** Draw only what touches the view (the screen); false draws everything (the export). */
  cull: boolean;
  /** The level of detail; from the zoom when absent. */
  lod?: Lod;
  /** Device pixels per CSS pixel of the canvas (1 when absent): straight lines snap to them. */
  pixelRatio?: number;
}

/**
 * Draws the scene as the view shows it, on a context whose unit is the CSS pixel (the caller
 * has applied the device pixel ratio). Returns how many tables and links were drawn.
 * The zoom is kept inside its bounds (`saneViewport`); the export draws at another scale
 * through the context's transform and `drawNodes` / `drawEdges`.
 */
export function drawScene(
  ctx: Ctx2D,
  scene: Scene,
  viewport: Viewport,
  size: Size,
  theme: DiagramTheme,
  state: DrawState,
  opts: DrawOptions,
): { nodes: number; edges: number } {
  const ratio = ratioOf(opts.pixelRatio);
  // The same rule as the view's maths: a viewport that is not usable (NaN, a zoom of zero) is
  // read as the nearest usable one, so what is drawn and what a click hits always agree.
  const v = saneViewport(viewport);
  ctx.save();
  prepare(ctx);
  ctx.fillStyle = theme.bg;
  ctx.fillRect(0, 0, size.w, size.h);
  const lod = opts.lod ?? lodFor(v.zoom);
  const view = visibleRect(v, size);
  const pen: Pen = { ctx, theme, grid: pixelGrid(v, ratio), ratio, state };

  ctx.save();
  ctx.scale(v.zoom, v.zoom);
  ctx.translate(-v.x, -v.y);
  const curves: Curve[] = opts.cull ? visibleEdges(scene, view, lod, EDGE_MARGIN) : allCurves(scene, scene.model.edges, lod);
  drawCurves(pen, curves, lod);
  const nodes = opts.cull ? visibleNodes(scene, view) : scene.nodes;
  for (const sn of nodes) drawNode(pen, sn, lod, opts.cull ? view : null);
  ctx.restore();

  // Over the world, in CSS pixels: the names kept over plain boxes, then the focus ring.
  if (lod === "boxes") drawPlates(pen, scene, v, opts.cull ? view : null);
  if (state.focusVisible && state.focused !== null) {
    const focused = scene.byId.get(state.focused);
    if (focused) drawFocusRing(pen, focused, v);
  }
  ctx.restore();
  return { nodes: nodes.length, edges: curves.length };
}

function allCurves(scene: Scene, edges: readonly DiagramEdge[], lod: Lod): Curve[] {
  const out: Curve[] = [];
  for (const edge of edges) {
    const geometry = edgeGeometry(scene, edge, lod);
    if (geometry) out.push({ edge, geometry });
  }
  return out;
}

/** A node's rectangle on screen, on whole device pixels. */
function screenRect(pen: Pen, sn: SceneNode, v: Viewport): Rect {
  const a = toScreen(v, { x: sn.rect.x, y: sn.rect.y });
  const b = toScreen(v, { x: sn.rect.x + sn.rect.w, y: sn.rect.y + sn.rect.h });
  const x = snapEdge(a.x, 0, pen.ratio);
  const y = snapEdge(a.y, 0, pen.ratio);
  return { x, y, w: snapEdge(b.x, 0, pen.ratio) - x, h: snapEdge(b.y, 0, pen.ratio) - y };
}

/**
 * Under 20 % a table is a plain box; the selected, hovered and found ones keep their name, on
 * a plate drawn at reading size over the box (selected first, then hovered, then the found
 * ones in drawing order, `MAX_PLATES` at most).
 */
function drawPlates(pen: Pen, scene: Scene, v: Viewport, view: Rect | null): void {
  const { ctx, theme, state, ratio } = pen;
  const ids: string[] = [];
  const seen = new Set<string>();
  const add = (id: string | null) => {
    if (id === null || seen.has(id) || ids.length >= MAX_PLATES) return;
    seen.add(id);
    ids.push(id);
  };
  add(state.selected);
  add(state.hovered);
  if (state.matches.size > 0) {
    for (const sn of view ? visibleNodes(scene, view) : scene.nodes) {
      if (ids.length >= MAX_PLATES) break;
      if (state.matches.has(sn.node.id)) add(sn.node.id);
    }
  }
  if (ids.length === 0) return;
  ctx.font = theme.fontName;
  ctx.textAlign = "center";
  const border = deviceLineWidth(BORDER, ratio) / ratio;
  ctx.lineWidth = border;
  // The first ones are drawn last, on top.
  for (let i = ids.length - 1; i >= 0; i--) {
    const sn = scene.byId.get(ids[i]);
    if (!sn) continue;
    const box = screenRect(pen, sn, v);
    const text = fitText(ctx, theme.fontName, labelsOf(sn.node).name, PLATE.maxText);
    const w = Math.ceil(textWidth(ctx, theme.fontName, text)) + 2 * PLATE.padX;
    const x = snapEdge(box.x + box.w / 2 - w / 2, 0, ratio);
    const y = snapEdge(box.y + box.h / 2 - PLATE.h / 2, 0, ratio);
    const right = snapEdge(x + w, 0, ratio);
    const bottom = snapEdge(y + PLATE.h, 0, ratio);
    const match = state.matches.has(sn.node.id);
    ctx.fillStyle = match ? theme.match : theme.headerBg;
    ctx.fillRect(x, y, right - x, bottom - y);
    if (match) {
      ctx.fillStyle = theme.text;
      ctx.fillRect(x, y, deviceLineWidth(MATCH_BAR, ratio) / ratio, bottom - y);
    }
    ctx.strokeStyle = state.selected === sn.node.id || state.hovered === sn.node.id ? theme.lineActive : theme.line;
    ctx.strokeRect(x + border / 2, y + border / 2, right - x - border, bottom - y - border);
    ctx.fillStyle = theme.text;
    ctx.fillText(text, (x + right) / 2, (y + bottom) / 2);
  }
  ctx.textAlign = "left";
}

/** The two-tone focus ring of the table that has the keyboard focus (#135), in CSS pixels. */
function drawFocusRing(pen: Pen, sn: SceneNode, v: Viewport): void {
  const { ctx, theme } = pen;
  const r = screenRect(pen, sn, v);
  ctx.setLineDash([]);
  ctx.strokeStyle = theme.focus;
  ctx.lineWidth = 2;
  ctx.strokeRect(r.x, r.y, r.w, r.h);
  // The outer band covers one pixel on each side of the box's edge; the grid's helper (asked
  // for a last column and a last row) puts the inner band on the next pixel in, on all four sides.
  drawFocusInnerBand(
    ctx as CanvasRenderingContext2D,
    { x: r.x, y: r.y, width: r.w, height: r.h },
    theme.focusInner,
    true,
    true,
  );
}

export interface PartOptions {
  /** Selection, hover and search marks; none when absent (the export). */
  state?: DrawState;
  /** Device pixels per unit of the context (1 when absent). */
  pixelRatio?: number;
}

/**
 * Draws these tables as the scene has them, in the context's own coordinates taken as world
 * coordinates (the caller has set its transform). For the export, piece by piece.
 */
export function drawNodes(
  ctx: DrawContext,
  scene: Scene,
  nodes: readonly SceneNode[],
  theme: DiagramTheme,
  lod: Lod,
  opts: PartOptions = {},
): void {
  const ratio = ratioOf(opts.pixelRatio);
  const pen: Pen = { ctx, theme, grid: { scale: ratio, x: 0, y: 0 }, ratio, state: opts.state ?? IDLE_STATE };
  ctx.save();
  prepare(ctx);
  for (const sn of nodes) {
    const current = scene.byId.get(sn.node.id);
    if (current) drawNode(pen, current, lod, null);
  }
  ctx.restore();
}

/** Draws these links of the scene, like `drawNodes` (before the tables: they go under them). */
export function drawEdges(
  ctx: DrawContext,
  scene: Scene,
  edges: readonly DiagramEdge[],
  theme: DiagramTheme,
  lod: Lod,
  opts: PartOptions = {},
): number {
  const ratio = ratioOf(opts.pixelRatio);
  const pen: Pen = { ctx, theme, grid: { scale: ratio, x: 0, y: 0 }, ratio, state: opts.state ?? IDLE_STATE };
  const curves = allCurves(scene, edges, lod);
  ctx.save();
  prepare(ctx);
  drawCurves(pen, curves, lod);
  ctx.restore();
  return curves.length;
}
