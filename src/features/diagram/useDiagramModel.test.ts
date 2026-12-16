// The model built in slices (#800): the same model as `buildModel`, the work counted in
// pauses (never timed: the machine running the tests may be loaded), and a build given up
// (a newer read, Cancel, a closed tab) drops its result. The milliseconds at the caps are
// printed with DIAGRAM_BENCH=1, for information only.

import { act, renderHook } from "@testing-library/react";
import { expect, test } from "vitest";
import type { SchemaGraph } from "../../lib/types";
import { buildModel, MODEL_SLICE, modelSteps } from "./model";
import { buildModelSliced, type Pause, useDiagramModel } from "./useDiagramModel";
import type { DiagramEdge } from "./types";
import { MAX_GRAPH_LINKS } from "./useSchemaGraph";

/** A small deterministic generator (mulberry32). */
function random(seed: number) {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/**
 * A random graph with what a database may send: repeated table names, malformed entries,
 * links to missing tables and to other schemas, repeated links, composite and unique keys.
 */
function randomGraph(seed: number, maxTables: number, maxLinks: number): SchemaGraph {
  const next = random(seed);
  const pick = <T,>(xs: readonly T[]): T => xs[Math.floor(next() * xs.length)];
  const nTables = Math.floor(maxTables * (0.5 + next() / 2));
  const names = Array.from({ length: Math.max(1, Math.floor(nTables * 0.9)) }, (_, i) => `t${i}`);
  const cols = ["id", "a", "b", "c", "ref", "x"];
  const tables: unknown[] = [];
  for (let i = 0; i < nTables; i++) {
    const r = next();
    if (r < 0.03) {
      tables.push(pick([null, 7, "t", { columns: [] }]));
      continue;
    }
    const columns = cols
      .filter(() => next() < 0.7)
      .map((name) => ({ name, typeName: pick(["integer", "text", null]), nullable: next() < 0.5 }));
    if (next() < 0.05) columns.push({ name: "a", typeName: "dup", nullable: true });
    tables.push({
      name: pick(names),
      columns,
      primaryKey: next() < 0.8 ? ["id"] : next() < 0.5 ? ["id", "a"] : [],
      uniqueKeys: next() < 0.3 ? [[pick(cols)], ["a", "b"]] : [],
    });
  }
  const nLinks = Math.floor(maxLinks * (0.5 + next() / 2));
  const links: unknown[] = [];
  for (let i = 0; i < nLinks; i++) {
    if (next() < 0.02) {
      links.push(pick([null, { table: 3 }, "fk"]));
      continue;
    }
    links.push({
      name: next() < 0.1 ? null : `fk${Math.floor(next() * nLinks)}`,
      table: next() < 0.95 ? pick(names) : "nope",
      columns: next() < 0.3 ? [pick(cols), pick(cols)] : [pick(cols)],
      refSchema: next() < 0.8 ? null : pick(["public", "billing", "auth"]),
      refTable: next() < 0.9 ? pick(names) : pick(["ghost", "gone", ""]),
      refColumns: ["id"],
      onUpdate: pick(["NO ACTION", "CASCADE"]),
      onDelete: pick(["NO ACTION", "SET NULL", 3]),
    });
  }
  return { schema: "public", tables, links, notes: [] } as unknown as SchemaGraph;
}

const cmp = (a: string, b: string) => (a < b ? -1 : a > b ? 1 : 0);

/** The edges' documented order (`buildModel`): from, name, columns, to, ref columns, actions. */
const edgeOrder = (a: DiagramEdge, b: DiagramEdge) =>
  cmp(a.from, b.from) ||
  cmp(a.name, b.name) ||
  cmp(JSON.stringify(a.columns), JSON.stringify(b.columns)) ||
  cmp(a.to, b.to) ||
  cmp(JSON.stringify(a.refColumns), JSON.stringify(b.refColumns)) ||
  cmp(a.onUpdate, b.onUpdate) ||
  cmp(a.onDelete, b.onDelete);

/** Drains `modelSteps`, counting its pauses. */
function drain(g: SchemaGraph, keysOnly: boolean, slice: number) {
  const steps = modelSteps(g, { keysOnly }, slice);
  let pauses = 0;
  for (;;) {
    const r = steps.next();
    if (r.done) return { model: r.value, pauses };
    pauses++;
  }
}

/** A pause the test runs by hand: `queue` holds what is waiting. */
function manualPause() {
  const queue: { next: () => void; signal: AbortSignal }[] = [];
  const pause: Pause = (next, signal) => void queue.push({ next, signal });
  /** Runs the waiting slices until none is left (or `limit` of them ran); how many ran. */
  const runAll = (limit = Infinity) => {
    let ran = 0;
    while (queue.length > 0 && ran < limit) {
      const item = queue.shift();
      if (item && !item.signal.aborted) {
        item.next();
        ran++;
      }
    }
    return ran;
  };
  return { queue, pause, runAll };
}

test("sliced_builds_give_the_same_model_on_random_graphs", () => {
  for (let seed = 1; seed <= 200; seed++) {
    // Mostly small graphs, every tenth with enough links to merge several sorted runs.
    const big = seed % 10 === 0;
    const g = randomGraph(seed, big ? 400 : 40, big ? 6000 : 120);
    for (const keysOnly of [false, true]) {
      const expected = buildModel(g, { keysOnly });
      const slice = 1 + (seed % 37);
      const { model, pauses } = drain(g, keysOnly, slice);
      expect(model, `seed ${seed}`).toEqual(expected);
      if (expected.edges.length > 0) expect(pauses).toBeGreaterThan(0);
      // The sliced sort is the language's stable sort (the order of the synchronous build before #800).
      expect(expected.edges, `seed ${seed}`).toEqual([...expected.edges].sort(edgeOrder));
    }
  }
});

test("the_async_build_gives_the_same_model", async () => {
  const g = randomGraph(800, 300, 4000);
  const { pause, runAll } = manualPause();
  const done = buildModelSliced(g, { keysOnly: false }, new AbortController().signal, pause, 500);
  expect(runAll()).toBeGreaterThan(10);
  expect(await done).toEqual(buildModel(g, { keysOnly: false }));
});

/** The caps of #535: 2,000 tables of 49 columns, 50,000 links. */
function capGraph(): SchemaGraph {
  const next = random(800);
  const T = 2000;
  return {
    schema: "public",
    tables: Array.from({ length: T }, (_, i) => ({
      name: `t${i}`,
      columns: Array.from({ length: 49 }, (_, c) => ({
        name: c === 0 ? "id" : `c${c}`,
        typeName: "integer",
        nullable: c % 2 === 0,
      })),
      primaryKey: ["id"],
      uniqueKeys: [],
    })),
    links: Array.from({ length: MAX_GRAPH_LINKS }, (_, i) => ({
      name: `fk${i}`,
      table: `t${Math.floor(next() * T)}`,
      columns: [`c${1 + (i % 48)}`],
      refSchema: null,
      refTable: `t${Math.floor(next() * T)}`,
      refColumns: ["id"],
      onUpdate: "NO ACTION",
      onDelete: "NO ACTION",
    })),
    notes: [],
  };
}

test("the_caps_are_built_in_many_short_slices", () => {
  const g = capGraph();
  const t0 = performance.now();
  const expected = buildModel(g, { keysOnly: false });
  const whole = performance.now() - t0;
  // The steps of one slice each, counted; every pause comes after at most a slice of units
  // (plus one step: a table of many columns, a sorted run).
  const steps = modelSteps(g, { keysOnly: false });
  const ends: number[] = [];
  const times: number[] = [];
  let model;
  for (;;) {
    const a = performance.now();
    const r = steps.next();
    times.push(performance.now() - a);
    if (r.done) {
      model = r.value;
      break;
    }
    ends.push(r.value);
  }
  expect(model).toEqual(expected);
  expect(expected.nodes.length).toBe(2000);
  expect(expected.edges.length).toBe(MAX_GRAPH_LINKS);
  // Deterministic: the same count on every machine.
  expect(ends.length).toBeGreaterThan(100);
  const widest = Math.max(...ends.map((u, i) => u - (i === 0 ? 0 : ends[i - 1])));
  expect(widest).toBeLessThanOrEqual(MODEL_SLICE + 10 * 1024);
  if (process.env.DIAGRAM_BENCH) {
    console.log(
      `buildModel at the caps: ${whole.toFixed(0)} ms in one task; sliced: ${times.length} slices, ` +
        `longest ${Math.max(...times).toFixed(1)} ms`,
    );
  }
}, 120_000);

test("an_aborted_build_stops_and_rejects", async () => {
  const g = randomGraph(10, 400, 6000);
  const { queue, pause, runAll } = manualPause();
  const controller = new AbortController();
  const done = buildModelSliced(g, { keysOnly: false }, controller.signal, pause, 100);
  runAll(3);
  expect(queue.length).toBe(1);
  controller.abort();
  await expect(done).rejects.toMatchObject({ name: "AbortError" });
  // Nothing more is built: the waiting slice is skipped.
  expect(runAll()).toBe(0);
});

test("a_build_that_throws_rejects", async () => {
  const g = { schema: "public", tables: [{ name: "t", columns: [] }], links: [] } as unknown as SchemaGraph;
  Object.defineProperty(g.tables[0], "columns", {
    get() {
      throw new Error("boom");
    },
  });
  await expect(buildModelSliced(g, { keysOnly: false }, new AbortController().signal)).rejects.toThrow("boom");
});

test("the_hook_builds_a_big_graph_after_the_render_and_drops_older_builds", async () => {
  const first = randomGraph(20, 400, 6000);
  const second = randomGraph(30, 400, 6000);
  const { pause, runAll } = manualPause();
  const { result, rerender, unmount } = renderHook(({ g, k }) => useDiagramModel(g, k, pause), {
    initialProps: { g: first as SchemaGraph | null, k: false },
  });
  expect(result.current.model).toBeNull();
  expect(result.current.building).toBe(true);
  // A newer read while the first is built: the first build is given up, its result dropped.
  rerender({ g: second, k: false });
  expect(result.current.building).toBe(true);
  await act(async () => {
    runAll();
  });
  expect(result.current.building).toBe(false);
  expect(result.current.model).toEqual(buildModel(second, { keysOnly: false }));
  // Shown again: the same object at once, nothing built.
  const kept = result.current.model;
  rerender({ g: null, k: false });
  rerender({ g: second, k: false });
  expect(result.current.model).toBe(kept);
  // "Keys only" is built in its turn; the tab closing gives it up.
  rerender({ g: second, k: true });
  expect(result.current.building).toBe(true);
  unmount();
  expect(runAll()).toBe(0);
});

test("cancel_stops_the_build_and_retry_builds_again", async () => {
  const g = randomGraph(40, 400, 6000);
  const { pause, runAll } = manualPause();
  const { result } = renderHook(() => useDiagramModel(g, false, pause));
  expect(result.current.building).toBe(true);
  act(() => result.current.cancel());
  expect(result.current.cancelled).toBe(true);
  expect(result.current.building).toBe(false);
  expect(runAll()).toBe(0);
  act(() => result.current.retry());
  expect(result.current.building).toBe(true);
  await act(async () => {
    runAll();
  });
  expect(result.current.model).toEqual(buildModel(g, { keysOnly: false }));
});

test("a_small_graph_is_built_at_once", () => {
  const g = randomGraph(5, 30, 50);
  const { pause, queue } = manualPause();
  const { result } = renderHook(() => useDiagramModel(g, false, pause));
  expect(result.current.building).toBe(false);
  expect(result.current.model).toEqual(buildModel(g, { keysOnly: false }));
  expect(queue.length).toBe(0);
});
