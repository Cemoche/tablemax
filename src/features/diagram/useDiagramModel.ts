import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { SchemaGraph } from "../../lib/types";
import { buildModel, MODEL_SLICE, modelSteps } from "./model";
import type { DiagramModel } from "./types";

/** Gives the UI a turn, then calls `next` (not at all once `signal` aborts). */
export type Pause = (next: () => void, signal: AbortSignal) => void;

/** The next task (`setTimeout(0)`): what the browser has queued (input, a paint) runs first. */
export const nextTask: Pause = (next, signal) => {
  const timer = setTimeout(next, 0);
  signal.addEventListener("abort", () => clearTimeout(timer), { once: true });
};

function aborted(): DOMException {
  return new DOMException("The model build was aborted.", "AbortError");
}

/**
 * `buildModel(g, opts)`, built a slice of `MODEL_SLICE` work units per task (#800): between
 * two slices `pause` gives the UI a turn, so a schema at the caps never holds the main thread
 * for long. The same model as `buildModel` (the same steps, `modelSteps`). Rejects with an
 * `AbortError` once `signal` aborts (the build stops at the next pause).
 */
export function buildModelSliced(
  g: SchemaGraph,
  opts: { keysOnly: boolean },
  signal: AbortSignal,
  pause: Pause = nextTask,
  slice: number = MODEL_SLICE,
): Promise<DiagramModel> {
  if (signal.aborted) return Promise.reject(aborted());
  const steps = modelSteps(g, opts, slice);
  return new Promise<DiagramModel>((resolve, reject) => {
    const onAbort = () => reject(aborted());
    signal.addEventListener("abort", onAbort, { once: true });
    const run = () => {
      if (signal.aborted) return;
      let r: IteratorResult<number, DiagramModel>;
      try {
        r = steps.next();
      } catch (e) {
        signal.removeEventListener("abort", onAbort);
        reject(e);
        return;
      }
      if (!r.done) {
        pause(run, signal);
        return;
      }
      signal.removeEventListener("abort", onAbort);
      resolve(r.value);
    };
    run();
  });
}

const models = new WeakMap<SchemaGraph, { all?: DiagramModel; keys?: DiagramModel }>();

/** The model of `graph` already made for this "Keys only" choice, if any. */
function cachedModel(graph: SchemaGraph, keysOnly: boolean): DiagramModel | null {
  const entry = models.get(graph);
  return (keysOnly ? entry?.keys : entry?.all) ?? null;
}

function keep(graph: SchemaGraph, keysOnly: boolean, model: DiagramModel): DiagramModel {
  let entry = models.get(graph);
  if (!entry) {
    entry = {};
    models.set(graph, entry);
  }
  if (keysOnly) entry.keys = model;
  else entry.all = model;
  return model;
}

/** A graph whose build fits in one slice: built at once, no "Laying out…" for it. */
function small(graph: SchemaGraph): boolean {
  const tables: unknown[] = Array.isArray(graph?.tables) ? graph.tables : [];
  const links: unknown[] = Array.isArray(graph?.links) ? graph.links : [];
  let units = tables.length * 2 + links.length * 10;
  for (const t of tables) {
    const cols = (t as { columns?: unknown } | null)?.columns;
    if (Array.isArray(cols)) units += cols.length * 2;
    if (units > MODEL_SLICE) return false;
  }
  return units <= MODEL_SLICE;
}

/**
 * The model of a graph read, made once per graph and "Keys only" choice: the same object when
 * the tab is shown again (the graph is kept per tab), so its layout is found again too.
 * Built at once (`buildModel`).
 */
export function modelOf(graph: SchemaGraph, keysOnly: boolean): DiagramModel {
  return cachedModel(graph, keysOnly) ?? keep(graph, keysOnly, buildModel(graph, { keysOnly }));
}

export interface DiagramModelState {
  /** The model, or null while it is built (or the build was cancelled or failed). */
  model: DiagramModel | null;
  /** The model is being built (in slices). */
  building: boolean;
  /** The user cancelled the build (shown with Retry). */
  cancelled: boolean;
  /** The build threw (shown with Retry). */
  failed: boolean;
  /** Stops the build in flight. */
  cancel: () => void;
  /** Builds again after a cancel or a failure. */
  retry: () => void;
}

interface Ended {
  graph: SchemaGraph;
  keysOnly: boolean;
  kind: "cancelled" | "failed";
}

/**
 * The model of `graph` (#800). A small graph's, or one already made, comes at once
 * (`modelOf`); a big one is built in slices (`buildModelSliced`) after the render, the tab
 * showing "Laying out…" meanwhile. One state update when the build ends, none per slice. A
 * newer graph, another "Keys only" choice, Cancel and the tab closing (unmount) abort the
 * build in flight: its result is dropped.
 */
export function useDiagramModel(graph: SchemaGraph | null, keysOnly: boolean, pause: Pause = nextTask): DiagramModelState {
  const now = useMemo(
    () => (graph ? (cachedModel(graph, keysOnly) ?? (small(graph) ? modelOf(graph, keysOnly) : null)) : null),
    [graph, keysOnly],
  );
  // Bumped when a build ends: the render then finds its model in the cache.
  const [, setBuilt] = useState(0);
  const [ended, setEnded] = useState<Ended | null>(null);
  const [attempt, setAttempt] = useState(0);
  const running = useRef<AbortController | null>(null);
  const pauseRef = useRef(pause);
  useEffect(() => {
    pauseRef.current = pause;
  }, [pause]);

  const model = graph ? (now ?? cachedModel(graph, keysOnly)) : null;
  const needed = graph !== null && model === null;

  useEffect(() => {
    if (!graph || !needed) return;
    const controller = new AbortController();
    running.current = controller;
    buildModelSliced(graph, { keysOnly }, controller.signal, pauseRef.current).then(
      (m) => {
        if (controller.signal.aborted) return;
        if (running.current === controller) running.current = null;
        keep(graph, keysOnly, m);
        setBuilt((n) => n + 1);
      },
      () => {
        // Given up (a newer graph, unmount, Cancel): nothing more to say.
        if (controller.signal.aborted) return;
        if (running.current === controller) running.current = null;
        setEnded({ graph, keysOnly, kind: "failed" });
      },
    );
    return () => {
      if (running.current === controller) running.current = null;
      controller.abort();
    };
  }, [graph, keysOnly, needed, attempt]);

  const cancel = useCallback(() => {
    const run = running.current;
    if (!run || !graph) return;
    running.current = null;
    run.abort();
    setEnded({ graph, keysOnly, kind: "cancelled" });
  }, [graph, keysOnly]);

  const retry = useCallback(() => {
    setEnded(null);
    setAttempt((n) => n + 1);
  }, []);

  const end = needed && ended !== null && ended.graph === graph && ended.keysOnly === keysOnly ? ended.kind : null;
  return {
    model,
    building: needed && end === null,
    cancelled: end === "cancelled",
    failed: end === "failed",
    cancel,
    retry,
  };
}
