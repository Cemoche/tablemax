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
 * Rule, with `ahead` the distance between the two box CENTRES along the direction, `gap` the
 * distance between the facing EDGES along it (0 when the boxes overlap on that axis) and `side`
 * the distance between the two boxes' INTERVALS on the perpendicular axis (0 when their spans
 * overlap, so a wide or tall table is "above" or "beside" everything under or next to any part
 * of it). A candidate needs `ahead > 0` (strictly ahead: a centre level with the start is in no
 * direction) and to be inside the 90° cone, edges included: the centres' distance across the
 * direction is at most `ahead`, OR the spans overlap (`side` = 0), so a big table is never cut
 * off by where its centre is. The one with the smallest `gap + 2 × side` wins, then the first by name, then by id.
 *
 * Tables with exactly the same centre as the start are in no direction by that rule, which
 * would hide them: they are stepped through in name order instead (then id), to the next one
 * with right / down and back to the previous one with left / up, ahead of everything else.
 * With heavily overlapping tables some may still be out of reach of the arrows; Home / End
 * and typing a name (Find) reach any. O(tables) per key press, no allocation per table.
 */
export function nextInDirection(scene: Scene, fromId: string, dir: Dir): string | null {
  const from = scene.byId.get(fromId);
  if (!from) return null;
  const horizontal = dir === "left" || dir === "right";
  const sign = dir === "right" || dir === "down" ? 1 : -1;
  const fa0 = horizontal ? from.rect.x : from.rect.y;
  const fa1 = fa0 + (horizontal ? from.rect.w : from.rect.h);
  const fp0 = horizontal ? from.rect.y : from.rect.x;
  const fp1 = fp0 + (horizontal ? from.rect.h : from.rect.w);
  const fcx = from.rect.x + from.rect.w / 2;
  const fcy = from.rect.y + from.rect.h / 2;
  let best: DiagramNode | null = null;
  let bestScore = Infinity;
  // The stack at the start's own centre: the neighbour in name order that way.
  let stacked: DiagramNode | null = null;
  for (const { node, rect } of scene.nodes) {
    if (node.id === fromId) continue;
    const dx = rect.x + rect.w / 2 - fcx;
    const dy = rect.y + rect.h / 2 - fcy;
    if (dx === 0 && dy === 0) {
      const order = compareNodes(node, from.node);
      if (order * sign > 0 && (stacked === null || compareNodes(node, stacked) * sign < 0)) stacked = node;
      continue;
    }
    const ahead = sign * (horizontal ? dx : dy);
    if (!(ahead > 0)) continue;
    const a0 = horizontal ? rect.x : rect.y;
    const a1 = a0 + (horizontal ? rect.w : rect.h);
    const p0 = horizontal ? rect.y : rect.x;
    const p1 = p0 + (horizontal ? rect.h : rect.w);
    const side = Math.max(0, p0 - fp1, fp0 - p1);
    if (side > 0 && Math.abs(horizontal ? dy : dx) > ahead) continue;
    const gap = sign > 0 ? Math.max(0, a0 - fa1) : Math.max(0, fa0 - a1);
    const score = gap + PERP_WEIGHT * side;
    if (score < bestScore || (score === bestScore && best !== null && compareNodes(node, best) < 0)) {
      best = node;
      bestScore = score;
    }
  }
  return (stacked ?? best)?.id ?? null;
}
