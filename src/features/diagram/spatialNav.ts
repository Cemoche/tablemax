// Spatial navigation between the tables of the diagram (plan 2026-12-08 ER diagrams, Task 12):
// the arrow keys move the keyboard focus to the nearest table in the direction pressed.
// Pure functions on the scene, in world coordinates: what the view shows plays no part, so a
// table partly or wholly off-screen is reached like any other (the view then follows it).

import type { Scene } from "./scene";
import type { DiagramModel, DiagramNode } from "./types";

export type Dir = "left" | "right" | "up" | "down";

/** How much a step off the axis costs against a step along it. */
const PERP_WEIGHT = 2;

/** A table's name as the diagram says it: `schema.name` for a table of another schema. */
export function nameOf(n: DiagramNode): string {
  return n.kind === "external" ? `${n.schema}.${n.name}` : n.name;
}

/** Code unit order: the same on every machine and locale (no `localeCompare`). */
function compare(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

/** By name, then by id (two tables may say the same name: a table and a ghost). */
function compareNodes(a: DiagramNode, b: DiagramNode): number {
  return compare(nameOf(a), nameOf(b)) || compare(a.id, b.id);
}

export interface NameOrder {
  /** The ids by name. */
  ids: string[];
  /** Each id's place in `ids`. */
  index: Map<string, number>;
}

const orders = new WeakMap<DiagramModel, NameOrder>();

/** The tables of the scene by name (sorted once per model). */
export function byName(scene: Scene): NameOrder {
  let order = orders.get(scene.model);
  if (!order) {
    const ids = [...scene.model.nodes].sort(compareNodes).map((n) => n.id);
    order = { ids, index: new Map(ids.map((id, i) => [id, i])) };
    orders.set(scene.model, order);
  }
  return order;
}

export function firstByName(scene: Scene): string | null {
  return byName(scene).ids[0] ?? null;
}

export function lastByName(scene: Scene): string | null {
  const ids = byName(scene).ids;
  return ids[ids.length - 1] ?? null;
}

/**
 * The table to go to from `fromId` in direction `dir`, or null (no table that way, or
 * `fromId` is not in the scene): the focus then stays where it is.
 *
 * Between box centres, with `axis` the distance along the direction and `perp` the distance
 * across it: a candidate has `axis > 0` (strictly ahead: a centre level with the start is in
 * no direction) and `perp <= axis` (the 90° cone around the direction, edges included); the
 * one with the smallest `axis + 2 × perp` wins, then the first by name, then by id. O(tables)
 * per key press, no allocation per table.
 */
export function nextInDirection(scene: Scene, fromId: string, dir: Dir): string | null {
  const from = scene.byId.get(fromId);
  if (!from) return null;
  const fx = from.rect.x + from.rect.w / 2;
  const fy = from.rect.y + from.rect.h / 2;
  let best: DiagramNode | null = null;
  let bestScore = Infinity;
  for (const { node, rect } of scene.nodes) {
    if (node.id === fromId) continue;
    const dx = rect.x + rect.w / 2 - fx;
    const dy = rect.y + rect.h / 2 - fy;
    const axis = dir === "right" ? dx : dir === "left" ? -dx : dir === "down" ? dy : -dy;
    const perp = Math.abs(dir === "left" || dir === "right" ? dy : dx);
    if (!(axis > 0) || perp > axis) continue;
    const score = axis + PERP_WEIGHT * perp;
    if (score < bestScore || (score === bestScore && best !== null && compareNodes(node, best) < 0)) {
      best = node;
      bestScore = score;
    }
  }
  return best?.id ?? null;
}
