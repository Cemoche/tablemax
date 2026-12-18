import { useCallback, useEffect, useRef, useState } from "react";
import { type DiagramLayoutEntry, useDiagramViews } from "../../stores/diagramViews";
import type { LayoutInput } from "./layout";
import { measure as appMeasure } from "./measureText";
import { type DiagramFonts, type Measure, nodeSize } from "./model";
import { placeBeside } from "./layout";
import { HEADER_H, MIN_W } from "./metrics";
import { runLayout } from "./runLayout";
import type { DiagramModel, Point, Size, Viewport } from "./types";
import { useSyncRef } from "../../lib/useSyncRef";

export interface DiagramLayout {
  /** Box sizes by table id (empty until laid out). */
  sizes: Map<string, Size>;
  /** Top left corners by table id (no prototype), or null while there is no layout. */
  positions: Record<string, Point> | null;
  /** A layout is being computed (in the worker). */
  laying: boolean;
  /** The last run failed: its worker, its request or its answer (shown with Retry). */
  failed: boolean;
  /** The user cancelled the last run (shown with Retry). */
  cancelled: boolean;
  /** Stops the run in flight (its worker is terminated). */
  cancel: () => void;
  /** Runs the layout again after a failure or a cancel. */
  retry: () => void;
}

/** What a saved layout gives a run (`stores/diagramLayouts`): positions, the view, and whether the boxes may differ. */
export interface SavedPlaces {
  /** By table id, on an object without a prototype. */
  positions: Record<string, Point>;
  /** Null: fit the diagram. */
  viewport: Viewport | null;
  /**
   * The boxes' sizes when the positions were saved: a box whose size changed since is checked
   * for overlaps. Null: unknown (every box is checked).
   */
  sizes: Record<string, Size> | null;
}

export interface MergedPositions {
  /** Every id of the model, on an object without a prototype. */
  positions: Record<string, Point>;
  /** Tables the saved layout did not know, placed beside it. */
  placed: string[];
  /** Saved tables that overlapped another with the boxes as they are now, placed beside it. */
  separated: string[];
  /** Saved tables the model no longer has (forgotten). */
  dropped: string[];
}

type Rect = { x: number; y: number; w: number; h: number };

/** Sizes this close are the same box (saved sizes are rounded). */
const SAME_SIZE = 1;

/**
 * The saved places for `ids`: saved tables keep theirs, new ones (and the ones whose box
 * changed size since it was saved and now collides) are placed in columns right of the rest
 * by `placeBeside`, tables gone are dropped. A box of the same size is where the user left it,
 * even over another (a deliberate overlap); a box that grew (columns added, another font, the
 * other "Keys only" mode) is trusted only where it collides with nothing. `savedSizes`:
 * undefined trusts every box, null (unknown) checks every box.
 */
export function mergePositions(
  saved: Readonly<Record<string, Point>>,
  sizes: ReadonlyMap<string, Size>,
  ids: readonly string[],
  savedSizes?: Readonly<Record<string, Size>> | null,
): MergedPositions {
  const known = new Set(Object.keys(saved));
  const wanted = new Set(ids);
  const sizeOf = (id: string): Size => sizes.get(id) ?? { w: MIN_W, h: HEADER_H };
  const dropped = [...known].filter((id) => !wanted.has(id));
  const placed = ids.filter((id) => !known.has(id));
  const fixedIds = ids.filter((id) => known.has(id));
  const changed = (id: string) => {
    if (savedSizes === undefined) return false;
    const was = savedSizes?.[id];
    const now = sizeOf(id);
    return !was || Math.abs(was.w - now.w) > SAME_SIZE || Math.abs(was.h - now.h) > SAME_SIZE;
  };
  const rect = (id: string): Rect => ({ ...saved[id], ...sizeOf(id) });
  const byPlace = (a: string, b: string) => saved[a].y - saved[b].y || saved[a].x - saved[b].x || (a < b ? -1 : 1);
  const accepted: Rect[] = [];
  const keptIds: string[] = [];
  const separated: string[] = [];
  // Boxes that did not change are where the user left them; the changed ones come after.
  for (const id of fixedIds.filter((i) => !changed(i))) {
    accepted.push(rect(id));
    keptIds.push(id);
  }
  for (const id of fixedIds.filter(changed).sort(byPlace)) {
    const r = rect(id);
    const hit = accepted.some((k) => r.x < k.x + k.w && k.x < r.x + r.w && r.y < k.y + k.h && k.y < r.y + r.h);
    if (hit) separated.push(id);
    else {
      accepted.push(r);
      keptIds.push(id);
    }
  }
  const out = Object.create(null) as Record<string, Point>;
  const fixed = Object.create(null) as Record<string, Rect>;
  for (const id of keptIds) {
    out[id] = { x: saved[id].x, y: saved[id].y };
    fixed[id] = { ...out[id], ...sizeOf(id) };
  }
  const extra = [...placed, ...separated].map((id) => ({ id, ...sizeOf(id) }));
  const beside = extra.length > 0 ? placeBeside(fixed, extra) : {};
  for (const e of extra) out[e.id] = { x: beside[e.id].x, y: beside[e.id].y };
  return { positions: out, placed, separated, dropped };
}

const NO_SIZES: Map<string, Size> = new Map();

/**
 * Tables measured in one task: the measuring runs on the main thread (a canvas measures text),
 * so a big schema is measured in slices with a task between them, where "Laying out…"
 * paints and Cancel is heard.
 */
export const MEASURE_SLICE = 200;

/** Adds the sizes of `model.nodes[start..end)` to `sizes`. */
function measureSlice(
  sizes: Map<string, Size>,
  model: DiagramModel,
  start: number,
  end: number,
  fonts: DiagramFonts,
  measure: Measure,
): void {
  for (let i = start; i < end; i++) {
    const n = model.nodes[i];
    if (!sizes.has(n.id)) sizes.set(n.id, nodeSize(n, measure, fonts));
  }
}

/** The size of every box of `model`, measured with `measure` in `fonts` (in one go). */
export function sizesOf(model: DiagramModel, fonts: DiagramFonts, measure: Measure = appMeasure): Map<string, Size> {
  const sizes = new Map<string, Size>();
  measureSlice(sizes, model, 0, model.nodes.length, fonts, measure);
  return sizes;
}

/** What the layout worker is sent: ids, sizes and links, nothing else of the schema. */
export function layoutInput(model: DiagramModel, sizes: Map<string, Size>): LayoutInput {
  return {
    nodes: model.nodes.map((n) => {
      const s = sizes.get(n.id);
      return { id: n.id, w: s?.w ?? 0, h: s?.h ?? 0 };
    }),
    edges: model.edges.map((e) => ({ from: e.from, to: e.to })),
  };
}

/**
 * Where a layout is kept in the tab's view: every table's (`layout`, `viewport`), or the
 * neighbours view's (`neighbourLayout`, `neighbourViewport`: memory only, Task 11).
 */
export type LayoutSlot = "all" | "neighbours";
const SLOTS = {
  all: { layout: "layout", viewport: "viewport" },
  neighbours: { layout: "neighbourLayout", viewport: "neighbourViewport" },
} as const;

const fontsKey = (fonts: DiagramFonts) => `${fonts.name}\n${fonts.row}`;

const isAbort = (e: unknown) => typeof e === "object" && e !== null && (e as { name?: unknown }).name === "AbortError";

/** How the last run for a model ended badly (kept until Retry or another model). */
interface Outcome {
  model: DiagramModel;
  fonts: string;
  kind: "failed" | "cancelled";
}

/**
 * The layout of `model` for the diagram tab `tabId`: box sizes from `nodeSize`, positions from
 * `runLayout` (a Web Worker: the UI never waits for it).
 *
 * The boxes are measured on the main thread (a canvas measures text) in slices of
 * `MEASURE_SLICE` tables, one task each: "Laying out…" paints and Cancel stops the run between
 * two slices, before any worker starts.
 *
 * The result is kept per tab (`useDiagramViews`), for this model object: a tab switch or
 * "Open Data" and back finds it and runs nothing. A new model (a reread, "Keys only") or other
 * fonts lay out again; the run before is aborted (its measuring stopped, its worker
 * terminated), and so is a run in flight at unmount. Every run has an id: a late answer of a run given up is dropped. A run
 * that fails (a dead worker, a request that cannot be sent) is `failed`, never an unhandled
 * rejection; `cancel` and `retry` are the user's.
 */
export function useDiagramLayout(
  model: DiagramModel | null,
  tabId: string,
  fonts: DiagramFonts,
  measure: Measure = appMeasure,
  savedAt?: () => SavedPlaces | null,
  slot: LayoutSlot = "all",
): DiagramLayout {
  const key = fontsKey(fonts);
  const fields = SLOTS[slot];
  const entry = useDiagramViews((s) => s.views.get(tabId)?.[fields.layout] ?? null);
  const kept: DiagramLayoutEntry | null = entry && model && entry.model === model && entry.fonts === key ? entry : null;
  const needed = model !== null && kept === null;
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  const [attempt, setAttempt] = useState(0);
  const running = useRef<{ id: number; controller: AbortController } | null>(null);
  const lastId = useRef(0);
  // Read by the effect at run time (not a reason to run again).
  const fontsRef = useRef(fonts);
  useSyncRef(fontsRef, fonts);
  const measureRef = useRef(measure);
  useSyncRef(measureRef, measure);
  // Read when a run needs it (not a reason to run again: another tab saving the same schema
  // leaves this tab's live layout alone).
  const savedRef = useRef(savedAt);
  useSyncRef(savedRef, savedAt);

  useEffect(() => {
    if (!model || !needed) return;
    const id = ++lastId.current;
    const controller = new AbortController();
    const { signal } = controller;
    running.current = { id, controller };
    const fontsNow = fontsRef.current;
    const measureNow = measureRef.current;
    const sizes = new Map<string, Size>();
    let timer: ReturnType<typeof setTimeout> | null = null;
    signal.addEventListener("abort", () => {
      if (timer !== null) clearTimeout(timer);
    });
    // The boxes first, a slice per task (Cancel and unmount stop it between two), then the worker.
    const measureFrom = (start: number) => {
      timer = null;
      if (signal.aborted || running.current?.id !== id) return;
      const end = Math.min(model.nodes.length, start + MEASURE_SLICE);
      measureSlice(sizes, model, start, end, fontsNow, measureNow);
      if (end < model.nodes.length) timer = setTimeout(() => measureFrom(end), 0);
      else if (!fromSaved()) layOut();
    };
    const finish = (positions: Record<string, Point>, viewport: Viewport | null, notice: DiagramLayoutEntry["notice"]) => {
      running.current = null;
      useDiagramViews
        .getState()
        .setView(tabId, { [fields.layout]: { model, fonts: key, sizes, positions, notice }, [fields.viewport]: viewport });
    };
    // Saved places skip the worker: nothing is left to cancel once the boxes are measured.
    const fromSaved = (): boolean => {
      const saved = savedRef.current?.() ?? null;
      if (!saved) return false;
      const ids = model.nodes.map((n) => n.id);
      const merged = mergePositions(saved.positions, sizes, ids, saved.sizes);
      // Nothing of it is in this diagram (another schema's tables under the same name): lay it out.
      if (merged.placed.length === ids.length && ids.length > 0) return false;
      const count = merged.placed.length + merged.separated.length;
      finish(
        merged.positions,
        saved.viewport,
        count > 0 ? { placed: merged.placed.length, separated: merged.separated.length } : null,
      );
      return true;
    };
    const layOut = () =>
      runLayout(layoutInput(model, sizes), signal).then(
        (result) => {
          if (running.current?.id !== id) return;
          running.current = null;
          // Own properties only, on an object without a prototype (a table may be `__proto__`).
          const positions = Object.assign(Object.create(null) as Record<string, Point>, result.positions);
          // A new layout: the view fits it when shown.
          useDiagramViews
            .getState()
            .setView(tabId, { [fields.layout]: { model, fonts: key, sizes, positions }, [fields.viewport]: null });
        },
        (e: unknown) => {
          // Given up (unmount, another model, cancel): nothing more to say.
          if (running.current?.id !== id) return;
          running.current = null;
          setOutcome({ model, fonts: key, kind: isAbort(e) ? "cancelled" : "failed" });
        },
      );
    measureFrom(0);
    return () => {
      if (running.current?.id !== id) return;
      running.current = null;
      controller.abort();
    };
  }, [model, needed, key, tabId, attempt, fields]);

  const cancel = useCallback(() => {
    const run = running.current;
    if (!run || !model) return;
    running.current = null;
    run.controller.abort();
    setOutcome({ model, fonts: key, kind: "cancelled" });
  }, [model, key]);

  const retry = useCallback(() => {
    setOutcome(null);
    setAttempt((n) => n + 1);
  }, []);

  const ended = needed && outcome !== null && outcome.model === model && outcome.fonts === key ? outcome.kind : null;
  return {
    sizes: kept?.sizes ?? NO_SIZES,
    positions: kept?.positions ?? null,
    laying: needed && ended === null,
    failed: ended === "failed",
    cancelled: ended === "cancelled",
    cancel,
    retry,
  };
}
