// The work the canvas does per frame at the caps (2,000 tables, 50,000 links), counted, not
// timed (issue #535): links looked at by `visibleEdges` while panning, dragging a table,
// hovering tables and moving the keyboard focus. The milliseconds are printed with
// DIAGRAM_BENCH=1, for information only: the machine running the tests may be loaded.

import { act, fireEvent, render, screen } from "@testing-library/react";
import { createRef } from "react";
import { afterAll, beforeAll, beforeEach, expect, onTestFinished, test, vi } from "vitest";
import { strings } from "../../lib/strings";
import type { SchemaGraph } from "../../lib/types";
import { type CanvasTestEnv, installCanvasEnv } from "./canvasTestEnv";
import { DiagramCanvas, type DiagramCanvasHandle } from "./DiagramCanvas";
import { buildDiagramTheme } from "./diagramTheme";
import { IDLE_STATE } from "./draw";
import { buildModel } from "./model";
import { buildScene, edgeWork, type Scene } from "./scene";
import type { Point, Viewport } from "./types";
import { MAX_GRAPH_LINKS } from "./useSchemaGraph";
import { toScreen } from "./viewport";

const TABLES = 2000;
const LINKS = MAX_GRAPH_LINKS;
const COLS = 50;
const STEP = { x: 320, y: 240 };
const AREA = strings.diagram.keyboard.area("public", TABLES, LINKS);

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
 * The caps on a grid of 50 × 40 tables: most links go to a table a few places away (a laid
 * out diagram keeps linked tables close), one in twenty anywhere.
 */
function capScene(): Scene {
  const next = random(535);
  const name = (i: number) => `t${i}`;
  const links: [string, string][] = [];
  for (let i = 0; i < LINKS; i++) {
    const from = Math.floor(next() * TABLES);
    let to: number;
    if (next() < 0.05) to = Math.floor(next() * TABLES);
    else {
      const col = Math.min(COLS - 1, Math.max(0, (from % COLS) + Math.floor(next() * 7) - 3));
      const row = Math.min(TABLES / COLS - 1, Math.max(0, Math.floor(from / COLS) + Math.floor(next() * 7) - 3));
      to = row * COLS + col;
    }
    links.push([name(from), name(to)]);
  }
  const graph: SchemaGraph = {
    schema: "public",
    tables: Array.from({ length: TABLES }, (_, i) => ({
      name: name(i),
      columns: [
        { name: "id", typeName: "integer", nullable: false },
        { name: "ref", typeName: "integer", nullable: true },
      ],
      primaryKey: ["id"],
      uniqueKeys: [],
    })),
    links: links.map(([from, to], i) => ({
      name: `fk${i}`,
      table: from,
      columns: ["ref"],
      refSchema: null,
      refTable: to,
      refColumns: ["id"],
      onUpdate: "NO ACTION",
      onDelete: "NO ACTION",
    })),
    notes: [],
  };
  const model = buildModel(graph, { keysOnly: false });
  const positions: Record<string, Point> = Object.create(null);
  for (let i = 0; i < TABLES; i++) positions[name(i)] = { x: (i % COLS) * STEP.x, y: Math.floor(i / COLS) * STEP.y };
  return buildScene(model, new Map(), positions);
}

const THEME = buildDiagramTheme(() => "c");
// In the middle of the diagram, at 100 % (column text and row anchors: the costliest level).
const START: Viewport = { x: 25 * STEP.x, y: 20 * STEP.y, zoom: 1 };

let scene: Scene;
let env: CanvasTestEnv;
const rows: string[] = [];

beforeAll(() => {
  scene = capScene();
  expect(scene.nodes).toHaveLength(TABLES);
  expect(scene.model.edges).toHaveLength(LINKS);
});

afterAll(() => {
  if (process.env.DIAGRAM_BENCH) console.info(`scenario | frames | links visited | per frame | ms\n${rows.join("\n")}`);
});

beforeEach(() => {
  env = installCanvasEnv();
  onTestFinished(() => env.restore());
  // One frame per keyboard move: the centring is a jump, so the count does not depend on time.
  window.matchMedia = vi.fn(
    (query: string) =>
      ({
        matches: query.includes("reduce"),
        media: query,
        addEventListener: () => {},
        removeEventListener: () => {},
      }) as unknown as MediaQueryList,
  );
  onTestFinished(() => void delete (window as { matchMedia?: unknown }).matchMedia);
});

function setup() {
  const ref = createRef<DiagramCanvasHandle>();
  render(
    <DiagramCanvas
      ref={ref}
      scene={scene}
      theme={THEME}
      state={IDLE_STATE}
      label={AREA}
      initialViewport={START}
      onSelect={() => {}}
      onOpen={() => {}}
      onMove={() => {}}
      onMoveEnd={() => {}}
      onViewport={() => {}}
    />,
  );
  const host = screen.getByRole("listbox", { name: AREA });
  // The first frame (and whatever it builds once per scene) is not part of a scenario.
  act(() => void env.flush());
  return host;
}

/** Runs `steps`, one frame after each, and returns the links visited per frame. */
function measure(label: string, steps: number, step: (i: number) => void): number {
  const before = edgeWork.visited;
  let frames = 0;
  const t0 = performance.now();
  for (let i = 0; i < steps; i++) {
    step(i);
    act(() => void (frames += env.flush()));
  }
  const ms = performance.now() - t0;
  const visited = edgeWork.visited - before;
  expect(frames).toBe(steps);
  rows.push(`${label} | ${frames} | ${visited} | ${Math.round(visited / frames)} | ${ms.toFixed(0)}`);
  return visited / frames;
}

const pointer = (at: Point, more: Record<string, number> = {}) => ({
  clientX: at.x,
  clientY: at.y,
  pointerId: 1,
  button: 0,
  buttons: 1,
  ...more,
});

// A frame looks at a small part of the links: at most a tenth of them (it was all of them).
const BOUND = LINKS / 10;

test("pan_60_frames", () => {
  const host = setup();
  fireEvent.pointerDown(host, pointer({ x: 400, y: 300 }, { button: 1, buttons: 4 }));
  const perFrame = measure("pan (60 frames)", 60, (i) =>
    fireEvent.pointerMove(host, pointer({ x: 400 - (i + 1) * 12, y: 300 - (i + 1) * 6 }, { button: 1, buttons: 4 })),
  );
  fireEvent.pointerUp(host, pointer({ x: 0, y: 0 }, { button: 1, buttons: 0 }));
  expect(perFrame).toBeLessThan(BOUND);
});

test("drag_a_table_60_frames", () => {
  const host = setup();
  const node = scene.byId.get("t1026")!;
  const start = toScreen(START, { x: node.rect.x + 20, y: node.rect.y + 10 });
  fireEvent.pointerDown(host, pointer(start));
  const perFrame = measure("drag (60 frames)", 60, (i) =>
    fireEvent.pointerMove(host, pointer({ x: start.x + (i + 1) * 9, y: start.y + (i + 1) * 4 })),
  );
  fireEvent.pointerUp(host, pointer(start, { buttons: 0 }));
  expect(perFrame).toBeLessThan(BOUND);
});

test("hover_20_tables", () => {
  const host = setup();
  const inView = scene.nodes
    .filter((n) => n.rect.x >= START.x && n.rect.x + n.rect.w <= START.x + 800 && n.rect.y >= START.y && n.rect.y + n.rect.h <= START.y + 600)
    .slice(0, 20);
  expect(inView.length).toBeGreaterThanOrEqual(4);
  const targets = Array.from({ length: 20 }, (_, i) => inView[i % inView.length]);
  const perFrame = measure("hover (20 tables)", 20, (i) => {
    const r = targets[i].rect;
    // Every other one on the background between tables, so the hovered table changes each time.
    const at = i % 2 === 0 ? { x: r.x + r.w / 2, y: r.y + r.h / 2 } : { x: r.x - 40, y: r.y - 40 };
    fireEvent.pointerMove(host, pointer(toScreen(START, at), { buttons: 0 }));
  });
  expect(perFrame).toBeLessThan(BOUND);
});

test("keyboard_20_moves", () => {
  const host = setup();
  act(() => host.focus());
  act(() => void env.flush());
  const keys = ["ArrowRight", "ArrowDown", "ArrowLeft", "ArrowDown"];
  const perFrame = measure("keyboard (20 moves)", 20, (i) => fireEvent.keyDown(host, { key: keys[i % keys.length] }));
  expect(perFrame).toBeLessThan(BOUND);
});
