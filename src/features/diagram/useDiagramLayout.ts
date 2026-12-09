import { useCallback, useEffect, useRef, useState } from "react";
import { type DiagramLayoutEntry, useDiagramViews } from "../../stores/diagramViews";
import type { LayoutInput } from "./layout";
import { measure as appMeasure } from "./measureText";
import { type DiagramFonts, type Measure, nodeSize } from "./model";
import { runLayout } from "./runLayout";
import type { DiagramModel, Point, Size } from "./types";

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
): DiagramLayout {
  const key = fontsKey(fonts);
  const entry = useDiagramViews((s) => s.views.get(tabId)?.layout ?? null);
  const kept: DiagramLayoutEntry | null = entry && model && entry.model === model && entry.fonts === key ? entry : null;
  const needed = model !== null && kept === null;
  const [outcome, setOutcome] = useState<Outcome | null>(null);
  const [attempt, setAttempt] = useState(0);
  const running = useRef<{ id: number; controller: AbortController } | null>(null);
  const lastId = useRef(0);
  // Read by the effect at run time (not a reason to run again).
  const fontsRef = useRef(fonts);
  fontsRef.current = fonts;
  const measureRef = useRef(measure);
  measureRef.current = measure;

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
      else layOut();
    };
    const layOut = () =>
      runLayout(layoutInput(model, sizes), signal).then(
        (result) => {
          if (running.current?.id !== id) return;
          running.current = null;
          // Own properties only, on an object without a prototype (a table may be `__proto__`).
          const positions = Object.assign(Object.create(null) as Record<string, Point>, result.positions);
          // A new layout: the view fits it when shown.
          useDiagramViews.getState().setView(tabId, { layout: { model, fonts: key, sizes, positions }, viewport: null });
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
  }, [model, needed, key, tabId, attempt]);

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
