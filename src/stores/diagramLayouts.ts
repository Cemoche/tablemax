import { create } from "zustand";
import { MAX_ZOOM, MIN_ZOOM } from "../features/diagram/metrics";
import type { Point, Viewport } from "../features/diagram/types";

/**
 * Where the ER diagrams' table positions are kept between sessions (per machine, like the
 * column layouts of `gridViews`): `{ v: 1, layouts: [[key, layout], …] }`, least recently
 * changed first.
 *
 * What lands here is table names (the structure of the user's databases) keyed by connection
 * id, written outside the owner-only application data files: the same rules as the column
 * layouts (bounded, defensive on load, a storage that fails means "not saved"), and a deleted
 * connection's layouts go with it (`forgetConnection`).
 */
export const DIAGRAM_LAYOUTS_KEY = "tablemax.diagramLayouts";
/** At most this many diagrams keep a layout; past it the least recently changed are forgotten. */
export const MAX_DIAGRAM_LAYOUTS = 50;
/** A change is written this long after the last one (a drag ends with one, a wheel with one). */
export const DIAGRAM_LAYOUT_SAVE_MS = 400;
/** Positions kept for one diagram: a schema holds 2,000 tables at most, plus the ghosts of other schemas. */
export const MAX_SAVED_POSITIONS = 4000;
/** A table name longer than this (UTF-16 units) is not kept: it is placed afresh at the next load. */
export const MAX_SAVED_NAME = 256;
/** A coordinate is within this of the origin (a 2,000-table layout is a few hundred thousand wide). */
export const MAX_COORD = 1e7;
/** A key (connection id, database, schema) longer than this is not a key of ours. */
export const MAX_KEY_CHARS = 2048;
/**
 * One layout written is at most this many characters: 4,000 positions of 256-character names
 * come to about 1.1 million (measured in the tests), a real schema (2,000 names of 30
 * characters) to about 80 thousand. A bigger one stays in memory for the session, unsaved.
 */
export const MAX_ENTRY_CHARS = 512 * 1024;
/**
 * All the layouts written are at most this many characters (a quota is counted in UTF-16
 * units, 5 million characters at the least in the webviews): the least recently changed go
 * first. The column layouts and the other settings share the quota.
 */
export const MAX_TOTAL_CHARS = 1_000_000;

/** The positions of one diagram: `[x, y]` by table id, on an object without a prototype. */
export type SavedPositions = Record<string, [number, number]>;

export interface DiagramLayout {
  /** Written only once the user moved a table (`nothing_saved_before_a_move`). */
  positions?: SavedPositions;
  /** Where the view was, when the positions were last changed or the view settled. */
  viewport: Viewport | null;
  /**
   * The "Keys only" choice the positions were made for: the boxes differ in the other mode,
   * so positions read in the other mode are checked for overlaps (`mergePositions`).
   */
  keysOnly?: boolean;
}

/**
 * The key of a diagram's layout: connection, database, schema. `variant` is for a layout of
 * the same schema that must not overwrite the full diagram's (Task 11's "Neighbours" view
 * would pass its own); without it the key is the full diagram's.
 */
export function diagramLayoutKey(
  connectionId: string,
  database: string | null,
  schema: string,
  variant?: string,
): string {
  return JSON.stringify(variant === undefined ? [connectionId, database, schema] : [connectionId, database, schema, variant]);
}

const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const coordinate = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v) && Math.abs(v) <= MAX_COORD;

/** A viewport of the right shape within the canvas' bounds, or null. */
function viewportOf(v: unknown): Viewport | null {
  if (!isRecord(v)) return null;
  const { x, y, zoom } = v;
  if (!coordinate(x) || !coordinate(y)) return null;
  if (typeof zoom !== "number" || !Number.isFinite(zoom) || zoom < MIN_ZOOM || zoom > MAX_ZOOM) return null;
  return { x, y, zoom };
}

/** A stored layout of the right shape, or null (the entry is dropped). Unknown keys are ignored. */
function layoutOf(v: unknown): DiagramLayout | null {
  if (!isRecord(v)) return null;
  let viewport: Viewport | null = null;
  if (v.viewport !== undefined && v.viewport !== null) {
    viewport = viewportOf(v.viewport);
    if (!viewport) return null;
  }
  if (v.keysOnly !== undefined && typeof v.keysOnly !== "boolean") return null;
  let positions: SavedPositions | undefined;
  if (v.positions !== undefined) {
    if (!isRecord(v.positions)) return null;
    // `Object.entries`: a table named `__proto__` is an own key of the parsed JSON.
    const entries = Object.entries(v.positions);
    if (entries.length > MAX_SAVED_POSITIONS) return null;
    positions = Object.create(null) as SavedPositions;
    for (const [name, p] of entries) {
      if (name.length > MAX_SAVED_NAME) return null;
      if (!Array.isArray(p) || p.length !== 2 || !coordinate(p[0]) || !coordinate(p[1])) return null;
      positions[name] = [p[0], p[1]];
    }
  }
  if (!positions && !viewport) return null;
  return { ...(positions ? { positions } : {}), viewport, ...(v.keysOnly !== undefined ? { keysOnly: v.keysOnly } : {}) };
}

/** The last `MAX_DIAGRAM_LAYOUTS` layouts (insertion order: least recently changed first). */
function trimmed(layouts: Map<string, DiagramLayout>): Map<string, DiagramLayout> {
  if (layouts.size <= MAX_DIAGRAM_LAYOUTS) return layouts;
  return new Map([...layouts].slice(-MAX_DIAGRAM_LAYOUTS));
}

/** The layouts saved by the last sessions; nothing when the value is missing, foreign or broken. */
export function loadDiagramLayouts(): Map<string, DiagramLayout> {
  const out = new Map<string, DiagramLayout>();
  try {
    const raw = JSON.parse(localStorage.getItem(DIAGRAM_LAYOUTS_KEY) ?? "null") as unknown;
    if (!isRecord(raw) || raw.v !== 1 || !Array.isArray(raw.layouts)) return out;
    for (const entry of raw.layouts) {
      if (!Array.isArray(entry) || typeof entry[0] !== "string" || entry[0].length > MAX_KEY_CHARS) continue;
      const layout = layoutOf(entry[1]);
      if (!layout) continue;
      // A key met twice: the later one is the more recent.
      out.delete(entry[0]);
      out.set(entry[0], layout);
    }
    return trimmed(out);
  } catch {
    return new Map();
  }
}

/** What is written for `layouts`: each layout within `MAX_ENTRY_CHARS`, all within `MAX_TOTAL_CHARS`. */
export function serializeDiagramLayouts(layouts: Map<string, DiagramLayout>): string {
  const parts: string[] = [];
  let total = 0;
  // Most recent first: it is the older ones that do not fit.
  for (const entry of [...layouts].reverse()) {
    const text = JSON.stringify(entry);
    if (text.length > MAX_ENTRY_CHARS) continue;
    if (total + text.length > MAX_TOTAL_CHARS) break;
    total += text.length;
    parts.push(text);
  }
  return `{"v":1,"layouts":[${parts.reverse().join(",")}]}`;
}

let writeFailed = false;
/** The last write to `localStorage` failed (quota, blocked storage): the layouts last for this session only. */
export const diagramLayoutsSaveFailed = () => writeFailed;

function save(layouts: Map<string, DiagramLayout>) {
  try {
    localStorage.setItem(DIAGRAM_LAYOUTS_KEY, serializeDiagramLayouts(layouts));
    writeFailed = false;
  } catch {
    // Storage unavailable or full: the layouts only last for this session.
    writeFailed = true;
  }
}

/** The positions of a saved layout as points on an object without a prototype, or null. */
export function pointsOf(layout: DiagramLayout | undefined): Record<string, Point> | null {
  if (!layout?.positions) return null;
  const out = Object.create(null) as Record<string, Point>;
  for (const [name, [x, y]] of Object.entries(layout.positions)) out[name] = { x, y };
  return out;
}

/** `layouts` with `key` as the most recently changed one, within the cap. */
function touched(layouts: Map<string, DiagramLayout>, key: string, layout: DiagramLayout) {
  const next = new Map(layouts);
  next.delete(key);
  next.set(key, layout);
  return trimmed(next);
}

const sameViewport = (a: Viewport | null, b: Viewport | null) =>
  a === b || (a !== null && b !== null && a.x === b.x && a.y === b.y && a.zoom === b.zoom);

interface DiagramLayoutsState {
  /** By key (`diagramLayoutKey`), least recently changed first. */
  layouts: Map<string, DiagramLayout>;
  get: (key: string) => DiagramLayout | undefined;
  /**
   * The user moved a table: all the positions as they now are (what is out of range, too
   * many or too long is left out; a diagram that cannot be kept forgets its old layout).
   * `viewport`: where the view is now (absent: as it was saved).
   */
  setPositions: (
    key: string,
    positions: Readonly<Record<string, Point>>,
    opts?: { viewport?: Viewport | null; keysOnly?: boolean },
  ) => void;
  /** The view settled. Nothing is kept for a diagram whose tables were never moved. */
  setViewport: (key: string, viewport: Viewport) => void;
  /** Forgets the diagram's layout (Reset layout). */
  reset: (key: string) => void;
  /** The connection was deleted: its layouts go with it. */
  forgetConnection: (connectionId: string) => void;
}

/** The connection id a key was made for, or null for a key that is not ours. */
function connectionOf(key: string): string | null {
  try {
    const parts = JSON.parse(key) as unknown;
    return Array.isArray(parts) && typeof parts[0] === "string" ? parts[0] : null;
  } catch {
    return null;
  }
}

export const useDiagramLayouts = create<DiagramLayoutsState>((set, get) => ({
  layouts: loadDiagramLayouts(),
  get: (key) => get().layouts.get(key),
  setPositions: (key, positions, opts = {}) =>
    set((s) => {
      const saved: SavedPositions = Object.create(null);
      let count = 0;
      for (const [name, p] of Object.entries(positions)) {
        if (name.length > MAX_SAVED_NAME || !coordinate(p.x) || !coordinate(p.y)) continue;
        saved[name] = [Math.round(p.x), Math.round(p.y)];
        count++;
      }
      if (count === 0 || count > MAX_SAVED_POSITIONS) {
        // Cannot be kept: the old layout would be wrong for what the user sees now.
        if (!s.layouts.has(key)) return s;
        const layouts = new Map(s.layouts);
        layouts.delete(key);
        return { layouts };
      }
      const before = s.layouts.get(key);
      const viewport = opts.viewport !== undefined ? opts.viewport : (before?.viewport ?? null);
      const keysOnly = opts.keysOnly ?? before?.keysOnly;
      const layout: DiagramLayout = {
        positions: saved,
        viewport: viewport && viewportOf(viewport),
        ...(keysOnly !== undefined ? { keysOnly } : {}),
      };
      return { layouts: touched(s.layouts, key, layout) };
    }),
  setViewport: (key, viewport) =>
    set((s) => {
      const before = s.layouts.get(key);
      const next = viewportOf(viewport);
      if (!before || !next || sameViewport(before.viewport, next)) return s;
      return { layouts: touched(s.layouts, key, { ...before, viewport: next }) };
    }),
  reset: (key) =>
    set((s) => {
      if (!s.layouts.has(key)) return s;
      const layouts = new Map(s.layouts);
      layouts.delete(key);
      return { layouts };
    }),
  forgetConnection: (connectionId) =>
    set((s) => {
      const gone = [...s.layouts.keys()].filter((k) => connectionOf(k) === connectionId);
      if (gone.length === 0) return s;
      const layouts = new Map(s.layouts);
      for (const k of gone) layouts.delete(k);
      return { layouts };
    }),
}));

// The layouts outlive the session: written a moment after they change, and right away when
// the page goes away (the window closes) with a write still waiting. The state is what the
// tabs committed while they were open: a closed tab changes nothing here (the tab checks
// that its view is still there before it reports), and what it committed before is kept.
let saveTimer: ReturnType<typeof setTimeout> | null = null;
/** Writes a waiting change now (the page goes away; tests). */
export const flushDiagramLayouts = () => {
  if (saveTimer === null) return;
  clearTimeout(saveTimer);
  saveTimer = null;
  save(useDiagramLayouts.getState().layouts);
};
useDiagramLayouts.subscribe((s, prev) => {
  if (s.layouts === prev.layouts) return;
  if (saveTimer !== null) clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    saveTimer = null;
    save(useDiagramLayouts.getState().layouts);
  }, DIAGRAM_LAYOUT_SAVE_MS);
});
if (typeof window !== "undefined") window.addEventListener("pagehide", flushDiagramLayouts);
