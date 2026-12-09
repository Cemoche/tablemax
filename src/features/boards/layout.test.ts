import { expect, test } from "vitest";
import {
  cellFromPoint,
  clamp,
  collides,
  COLUMNS,
  compact,
  firstFree,
  MAX_H,
  MIN_H,
  MIN_W,
  moveBy,
  place,
  type Rect,
  resizeBy,
} from "./layout";
import shared from "../../lib/board-limits.json";
import * as limits from "./limits";

const r = (id: string, x: number, y: number, w: number, h: number): Rect => ({ id, x, y, w, h });
const byId = (rects: Rect[]) => Object.fromEntries(rects.map((x) => [x.id, x]));

function overlaps(rects: Rect[]): string[] {
  const out: string[] = [];
  for (let i = 0; i < rects.length; i++)
    for (let j = i + 1; j < rects.length; j++) if (collides(rects[i], rects[j])) out.push(`${rects[i].id}/${rects[j].id}`);
  return out;
}

/** No widget can move up: every one rests on the top edge or on another widget. */
function holes(rects: Rect[]): string[] {
  return rects
    .filter((a) => a.y > 0 && !rects.some((b) => b !== a && collides(b, { ...a, y: a.y - 1 })))
    .map((a) => a.id);
}

test("layout_constants_come_from_the_limits", () => {
  // No number of its own: the grid's bounds are those of `board-limits.json` (through
  // `limits.ts`), the file the backend checks its own against.
  expect({ COLUMNS, MIN_W, MIN_H, MAX_H }).toEqual({
    COLUMNS: limits.GRID_COLUMNS,
    MIN_W: limits.MIN_W,
    MIN_H: limits.MIN_H,
    MAX_H: limits.MAX_H,
  });
  expect({ COLUMNS, MIN_W, MIN_H, MAX_H }).toEqual({
    COLUMNS: shared.gridColumns,
    MIN_W: shared.minW,
    MIN_H: shared.minH,
    MAX_H: shared.maxH,
  });
  expect(clamp(r("a", 0, shared.maxY + 5, 2, 2)).y).toBe(shared.maxY);
});

test("collides only when two rectangles share a cell", () => {
  expect(collides(r("a", 0, 0, 3, 2), r("b", 2, 1, 3, 2))).toBe(true);
  // Edges touching: no shared cell.
  expect(collides(r("a", 0, 0, 3, 2), r("b", 3, 0, 3, 2))).toBe(false);
  expect(collides(r("a", 0, 0, 3, 2), r("b", 0, 2, 3, 2))).toBe(false);
});

test("move_pushes_overlapping_items_down", () => {
  // a | b side by side, c under a.
  const items = [r("a", 0, 0, 4, 2), r("b", 4, 0, 4, 3), r("c", 0, 2, 3, 2)];
  // a moves right onto b: b is pushed under a.
  const out = byId(place(items, "a", { x: 3, y: 0, w: 4, h: 2 }));
  expect(out.a).toEqual(r("a", 3, 0, 4, 2));
  expect(out.b).toEqual(r("b", 4, 2, 4, 3));
  // c floats up to the top: nothing above it any more.
  expect(out.c).toEqual(r("c", 0, 0, 3, 2));
  // In cascade: a tall item dropped over a stack pushes the whole stack down.
  const stack = [r("a", 0, 0, 6, 2), r("b", 0, 2, 6, 2), r("c", 0, 4, 6, 2), r("d", 6, 0, 6, 6)];
  const out2 = byId(place(stack, "d", { x: 0, y: 0, w: 6, h: 6 }));
  expect(out2.d).toEqual(r("d", 0, 0, 6, 6));
  expect([out2.a.y, out2.b.y, out2.c.y]).toEqual([6, 8, 10]);
  expect(overlaps(Object.values(out2))).toEqual([]);
});

test("place keeps the order of the items it was given", () => {
  const items = [r("z", 0, 4, 2, 2), r("a", 0, 0, 2, 2), r("m", 0, 2, 2, 2)];
  expect(place(items, "z", { x: 0, y: 0, w: 2, h: 2 }).map((x) => x.id)).toEqual(["z", "a", "m"]);
  expect(compact(items).map((x) => x.id)).toEqual(["z", "a", "m"]);
});

test("moving an item down past its neighbour swaps them", () => {
  const items = [r("a", 0, 0, 4, 2), r("b", 0, 2, 4, 2)];
  const out = byId(place(items, "a", { x: 0, y: 2, w: 4, h: 2 }));
  expect(out.b.y).toBe(0);
  expect(out.a.y).toBe(2);
});

test("compact_moves_items_up_without_overlap", () => {
  const items = [r("a", 0, 3, 4, 2), r("b", 2, 7, 4, 2), r("c", 8, 5, 4, 3), r("d", 0, 9, 12, 2)];
  const out = byId(compact(items));
  expect(out.a).toEqual(r("a", 0, 0, 4, 2));
  expect(out.b).toEqual(r("b", 2, 2, 4, 2));
  expect(out.c).toEqual(r("c", 8, 0, 4, 3));
  expect(out.d).toEqual(r("d", 0, 4, 12, 2));
  expect(overlaps(Object.values(out))).toEqual([]);
  expect(holes(Object.values(out))).toEqual([]);
  // Overlapping input (a hand-edited board) comes out without overlap too.
  const bad = compact([r("a", 0, 0, 6, 4), r("b", 2, 1, 6, 4), r("c", 4, 2, 6, 4)]);
  expect(overlaps(bad)).toEqual([]);
  expect(holes(bad)).toEqual([]);
});

test("clamps_to_the_grid", () => {
  expect(clamp(r("a", -3, -2, 4, 2))).toEqual(r("a", 0, 0, 4, 2));
  expect(clamp(r("a", 10, 0, 4, 2))).toEqual(r("a", 8, 0, 4, 2));
  expect(clamp(r("a", 0, 0, 1, 1))).toEqual(r("a", 0, 0, MIN_W, MIN_H));
  expect(clamp(r("a", 0, 0, 20, 30))).toEqual(r("a", 0, 0, COLUMNS, MAX_H));
  expect(clamp(r("a", 0, limits.MAX_Y + 5, 2, 2))).toEqual(r("a", 0, limits.MAX_Y, 2, 2));
  // Whole cells only; garbage falls back to the smallest valid value.
  expect(clamp(r("a", 2.4, 1.6, 3.5, Number.NaN))).toEqual(r("a", 2, 2, 4, MIN_H));
  // place bounds its target the same way.
  expect(byId(place([r("a", 0, 0, 4, 2)], "a", { x: 11, y: -1, w: 4, h: 40 })).a).toEqual(r("a", 8, 0, 4, MAX_H));
});

test("first_free_spot", () => {
  expect(firstFree([], 6, 4)).toEqual({ x: 0, y: 0 });
  const items = [r("a", 0, 0, 6, 4), r("b", 6, 0, 3, 2)];
  expect(firstFree(items, 3, 2)).toEqual({ x: 9, y: 0 });
  expect(firstFree(items, 6, 4)).toEqual({ x: 6, y: 2 });
  expect(firstFree([...items, r("c", 9, 0, 3, 2)], 6, 4)).toEqual({ x: 6, y: 2 });
  expect(firstFree([r("a", 0, 0, 12, 3)], 3, 2)).toEqual({ x: 0, y: 3 });
  // A size wider than the grid is bounded first.
  expect(firstFree([r("a", 0, 0, 12, 3)], 30, 2)).toEqual({ x: 0, y: 3 });
});

test("cellFromPoint gives the cell under a point, inside the grid", () => {
  // 1200 px wide: 100 px columns; 80 px rows.
  expect(cellFromPoint(0, 0, 1200, 80)).toEqual({ x: 0, y: 0 });
  expect(cellFromPoint(399, 159, 1200, 80)).toEqual({ x: 3, y: 1 });
  expect(cellFromPoint(400, 160, 1200, 80)).toEqual({ x: 4, y: 2 });
  expect(cellFromPoint(-50, -10, 1200, 80)).toEqual({ x: 0, y: 0 });
  expect(cellFromPoint(5000, 800, 1200, 80)).toEqual({ x: COLUMNS - 1, y: 10 });
});

/** Five widgets on the grid, compact. */
const FIVE = [r("a", 0, 0, 6, 4), r("b", 6, 0, 3, 2), r("c", 9, 0, 3, 2), r("d", 6, 2, 6, 3), r("e", 0, 4, 4, 2)];

test("no_overlap_after_any_move", () => {
  expect(overlaps(FIVE)).toEqual([]);
  for (const moving of FIVE) {
    for (let y = 0; y <= 12; y++) {
      for (let x = 0; x <= COLUMNS - moving.w; x++) {
        const out = place(FIVE, moving.id, { x, y, w: moving.w, h: moving.h });
        const where = `${moving.id} → ${x},${y}`;
        expect(overlaps(out), where).toEqual([]);
        expect(holes(out), where).toEqual([]);
        expect(out.map((o) => o.id), where).toEqual(FIVE.map((o) => o.id));
        expect(out.find((o) => o.id === moving.id)?.x, where).toBe(x);
      }
    }
  }
  // And for every size of every widget.
  for (const resizing of FIVE) {
    for (let w = MIN_W; w <= COLUMNS - resizing.x; w++) {
      for (let h = MIN_H; h <= MAX_H; h++) {
        const out = place(FIVE, resizing.id, { x: resizing.x, y: resizing.y, w, h });
        expect(overlaps(out), `${resizing.id} ${w}×${h}`).toEqual([]);
        expect(byId(out)[resizing.id], `${resizing.id} ${w}×${h}`).toMatchObject({ w, h });
      }
    }
  }
});

test("moveBy takes one step to the next place the widget can hold", () => {
  const items = [r("a", 0, 0, 4, 2), r("b", 0, 2, 4, 2), r("c", 4, 0, 4, 2)];
  // Down: the plain step would float back up, so the widget goes under its neighbour.
  let out = byId(moveBy(items, "a", 0, 1));
  expect([out.a.y, out.b.y]).toEqual([2, 0]);
  // Up: back over it.
  out = byId(moveBy(Object.values(out), "a", 0, -1));
  expect([out.a.y, out.b.y]).toEqual([0, 2]);
  // Right by one column: c is pushed under a.
  out = byId(moveBy(items, "a", 1, 0));
  expect(out.a).toEqual(r("a", 1, 0, 4, 2));
  expect(out.c.y).toBe(2);
  // Against an edge, or at the bottom with nothing to pass: nothing changes.
  expect(moveBy(items, "a", -1, 0)).toBe(items);
  expect(moveBy(items, "a", 0, -1)).toBe(items);
  expect(moveBy(items, "c", 0, 1)).toBe(items);
  expect(moveBy(items, "nope", 1, 0)).toBe(items);
});

test("resizeBy grows from the bottom-right corner, within the bounds", () => {
  const items = [r("a", 0, 0, 4, 2), r("b", 0, 2, 4, 2), r("c", 8, 0, 4, 2)];
  let out = byId(resizeBy(items, "a", 1, 0));
  expect(out.a).toEqual(r("a", 0, 0, 5, 2));
  // Taller: the widget under it is pushed down.
  out = byId(resizeBy(items, "a", 0, 1));
  expect(out.a).toEqual(r("a", 0, 0, 4, 3));
  expect(out.b.y).toBe(3);
  // The top-left corner never moves: at the right edge it cannot grow wider.
  expect(resizeBy(items, "c", 1, 0)).toBe(items);
  expect(resizeBy(items, "a", -1, 0)).toEqual(place(items, "a", { x: 0, y: 0, w: 3, h: 2 }));
  expect(resizeBy([r("a", 0, 0, MIN_W, MIN_H)], "a", -1, -1)).toEqual([r("a", 0, 0, MIN_W, MIN_H)]);
});
