// What the PNG and SVG exports share: the size of their steps, the wait between two steps,
// and the error of a cancelled export. Every step draws a bounded number of tables or links,
// so a diagram at the graph's limits (2,000 tables, 50,000 links) never holds the window.

import type { Scene, SceneNode } from "./scene";
import type { DiagramEdge } from "./types";

/**
 * Largest image the backend takes, in bytes: `MAX_IMAGE_BYTES` of
 * src-tauri/src/transfer/image.rs (exportSteps.test.ts reads that file and compares).
 */
export const MAX_EXPORT_BYTES = 256 * 1024 * 1024;

/** Tables drawn in one step. */
export const TABLE_CHUNK = 100;
/** Links drawn in one step (a link is a curve and a few marks: much less work than a table). */
export const LINK_CHUNK = 1000;

/** One step of an export: some links, or some tables, of the scene. */
export type ExportStep = { links: readonly DiagramEdge[] } | { tables: readonly SceneNode[] };

/** The steps of a scene: its links by `LINK_CHUNK` (drawn under), then its tables by `TABLE_CHUNK`. */
export function exportSteps(scene: Scene): ExportStep[] {
  const steps: ExportStep[] = [];
  const { edges } = scene.model;
  for (let i = 0; i < edges.length; i += LINK_CHUNK) steps.push({ links: edges.slice(i, i + LINK_CHUNK) });
  for (let i = 0; i < scene.nodes.length; i += TABLE_CHUNK) steps.push({ tables: scene.nodes.slice(i, i + TABLE_CHUNK) });
  return steps;
}

/** Tables and links an export draws: the `total` of its progress. */
export const exportItems = (scene: Scene) => scene.model.edges.length + scene.nodes.length;

/** Items of a step. */
export const stepItems = (step: ExportStep) => ("links" in step ? step.links.length : step.tables.length);

/** The error of a cancelled export (`name` is `AbortError`). */
export const aborted = () => new DOMException("The export was cancelled.", "AbortError");

/** Resolves at the next animation frame; a hidden window has none, so after 50 ms at most. */
export function animationFrame(): Promise<void> {
  return new Promise((resolve) => {
    const timer = setTimeout(() => resolve(), 50);
    if (typeof requestAnimationFrame === "function") {
      requestAnimationFrame(() => {
        clearTimeout(timer);
        resolve();
      });
    }
  });
}

/** What both exports take besides the scene. */
export interface ExportOptions {
  signal: AbortSignal;
  /** Tables and links drawn so far, of `total`. */
  onProgress(done: number, total: number): void;
  /** Resolves when the next step may run (`animationFrame` by default). */
  nextFrame?: () => Promise<void>;
}
