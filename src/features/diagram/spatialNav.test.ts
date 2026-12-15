import { expect, test } from "vitest";
import { buildScene, type Scene } from "./scene";
import { type Dir, byName, firstByName, lastByName, nextInDirection } from "./spatialNav";
import type { DiagramModel, DiagramNode, Point, Size } from "./types";

const node = (id: string, kind: DiagramNode["kind"] = "table", schema = "public"): DiagramNode => ({
  id,
  kind,
  schema,
  name: kind === "external" ? id.slice(id.lastIndexOf(".") + 1) : id.replace(/^missing:/, ""),
  rows: [],
  moreRows: 0,
});

/** Boxes of 100 × 50 placed by their top left corner (centre = corner + (50, 25)). */
function sceneOf(at: Record<string, [number, number]>, nodes?: DiagramNode[], big: Record<string, Size> = {}): Scene {
  const list = nodes ?? Object.keys(at).map((id) => node(id));
  const model: DiagramModel = { schema: "public", nodes: list, edges: [] };
  const sizes = new Map<string, Size>(list.map((n) => [n.id, big[n.id] ?? { w: 100, h: 50 }]));
  const positions: Record<string, Point> = Object.create(null);
  for (const [id, [x, y]] of Object.entries(at)) positions[id] = { x, y };
  return buildScene(model, sizes, positions);
}

test("arrow_picks_the_nearest_in_the_cone", () => {
  // From c at (0,0): right has r1 at gap 200 / side 0 (score 200) and r2 at gap 100 / side 70
  // (score 100 + 140 = 240): r1 wins although r2 is closer on the axis.
  const s = sceneOf({ c: [0, 0], r1: [300, 0], r2: [200, 120], l: [-250, 10], u: [20, -200], d: [-30, 180] });
  expect(nextInDirection(s, "c", "right")).toBe("r1");
  expect(nextInDirection(s, "c", "left")).toBe("l");
  expect(nextInDirection(s, "c", "up")).toBe("u");
  expect(nextInDirection(s, "c", "down")).toBe("d");
});

test("geometry_table", () => {
  // Each row: the scene, where from, the direction, the table expected (null: none).
  const rows: [Record<string, [number, number]>, string, Dir, string | null][] = [
    // Outside the 90° cone (perp > axis) is never a candidate, however close.
    [{ c: [0, 0], far: [500, 0], steep: [100, 150] }, "c", "right", "far"],
    [{ c: [0, 0], steep: [100, 150] }, "c", "right", null],
    // On the cone's edge (perp = axis) counts.
    [{ c: [0, 0], edge: [100, 100] }, "c", "right", "edge"],
    [{ c: [0, 0], edge: [100, 100] }, "c", "down", "edge"],
    // A centre level with the start on the axis (axis distance 0) is in no direction.
    [{ c: [0, 0], level: [0, 200] }, "c", "right", null],
    // Exactly the same centre: stepped through by name (see tables_with_identical_centres...).
    [{ c: [0, 0], same: [0, 0] }, "c", "right", "same"],
    [{ c: [0, 0], same: [0, 0] }, "c", "left", null],
    [{ c: [0, 0], above: [0, 0], b: [0, 400] }, "c", "down", "b"],
    // Behind is never picked.
    [{ c: [0, 0], back: [-200, 0] }, "c", "right", null],
    // Overlapping boxes: centres decide, not the edges.
    [{ c: [0, 0], over: [40, 10] }, "c", "right", "over"],
    // Far off any screen: the geometry is the world's, not the view's.
    [{ c: [0, 0], away: [90_000, 500] }, "c", "right", "away"],
    // Negative coordinates.
    [{ c: [-1000, -1000], n: [-1000, -1400] }, "c", "up", "n"],
  ];
  for (const [at, from, dir, want] of rows) expect([at, dir, nextInDirection(sceneOf(at), from, dir)]).toEqual([at, dir, want]);
});

test("no_candidate_keeps_the_focus", () => {
  const s = sceneOf({ only: [0, 0] });
  for (const dir of ["left", "right", "up", "down"] as Dir[]) expect(nextInDirection(s, "only", dir)).toBeNull();
  // An id the scene does not have (dropped by a refresh): nothing either.
  expect(nextInDirection(s, "gone", "right")).toBeNull();
});

test("ties_broken_by_name", () => {
  // b and a mirror each other around the axis: same score, a comes first by name.
  const s = sceneOf({ c: [0, 0], b: [200, -40], a: [200, 40] });
  expect(nextInDirection(s, "c", "right")).toBe("a");
  // The order the scene lists them in does not matter.
  const t = sceneOf({ c: [0, 0], a: [200, 40], b: [200, -40] });
  expect(nextInDirection(t, "c", "right")).toBe("a");
});

test("ties_of_names_are_broken_by_id", () => {
  // A table and a table of another schema both called "t": the ids decide.
  const nodes = [node("c"), node("t"), node("ext:other.t", "external", "other")];
  const s = sceneOf({ c: [0, 0], t: [200, 30], "ext:other.t": [200, -30] }, nodes);
  // The external's spoken name is "other.t" < "t".
  expect(nextInDirection(s, "c", "right")).toBe("ext:other.t");
});

test("first_and_last_by_name", () => {
  const s = sceneOf({ m: [0, 0], b: [500, 500], z: [-500, 0], a2: [10, 10] });
  expect(firstByName(s)).toBe("a2");
  expect(lastByName(s)).toBe("z");
  expect(byName(s).ids).toEqual(["a2", "b", "m", "z"]);
  expect(byName(s).index.get("m")).toBe(2);
  // Kept per model.
  expect(byName(s)).toBe(byName(s));
  const empty = sceneOf({});
  expect(firstByName(empty)).toBeNull();
  expect(lastByName(empty)).toBeNull();
});

test("a_wide_table_is_reached_from_below_its_ends", () => {
  // A 1200-px-wide table with small ones under its left and right ends: the centres are far
  // apart sideways, the boxes are not.
  const big = { wide: { w: 1200, h: 50 } };
  const s = sceneOf({ wide: [0, 0], left: [0, 300], right: [1100, 300] }, undefined, big);
  expect(nextInDirection(s, "left", "up")).toBe("wide");
  expect(nextInDirection(s, "right", "up")).toBe("wide");
  // And back down from the wide one: the nearest by name among the two equally near.
  expect(nextInDirection(s, "wide", "down")).toBe("left");
  expect(nextInDirection(s, "left", "down")).toBeNull();
});

test("a_tall_table_is_reached_from_beside_its_ends", () => {
  const big = { tall: { w: 100, h: 1500 } };
  const s = sceneOf({ tall: [0, 0], top: [400, 0], bottom: [400, 1450] }, undefined, big);
  expect(nextInDirection(s, "top", "left")).toBe("tall");
  expect(nextInDirection(s, "bottom", "left")).toBe("tall");
  expect(nextInDirection(s, "tall", "right")).toBe("bottom");
});

test("tables_with_identical_centres_are_all_reachable", () => {
  // A stack of three at the same place, one neighbour to the right of it.
  const s = sceneOf({ a: [0, 0], b: [0, 0], c: [0, 0], n: [400, 0] });
  // Right and down step through the stack by name, left and up step back.
  expect(nextInDirection(s, "a", "right")).toBe("b");
  expect(nextInDirection(s, "b", "right")).toBe("c");
  expect(nextInDirection(s, "c", "right")).toBe("n");
  expect(nextInDirection(s, "c", "left")).toBe("b");
  expect(nextInDirection(s, "b", "up")).toBe("a");
  expect(nextInDirection(s, "a", "down")).toBe("b");
  expect(nextInDirection(s, "a", "left")).toBeNull();
  // Walking right from the first reaches every table.
  const seen = ["a"];
  for (let at: string | null = "a"; (at = nextInDirection(s, at, "right")); ) seen.push(at);
  expect(seen).toEqual(["a", "b", "c", "n"]);
});

test("a_staircase_is_walked_both_ways", () => {
  const at: Record<string, [number, number]> = {};
  for (let i = 0; i < 5; i++) at[`s${i}`] = [i * 90, i * 70];
  const s = sceneOf(at);
  for (let i = 0; i < 4; i++) {
    expect(nextInDirection(s, `s${i}`, "right")).toBe(`s${i + 1}`);
    expect(nextInDirection(s, `s${i}`, "down")).toBe(`s${i + 1}`);
    expect(nextInDirection(s, `s${i + 1}`, "left")).toBe(`s${i}`);
    expect(nextInDirection(s, `s${i + 1}`, "up")).toBe(`s${i}`);
  }
  expect(nextInDirection(s, "s0", "left")).toBeNull();
  expect(nextInDirection(s, "s4", "down")).toBeNull();
});

test("a_grid_reaches_the_adjacent_table_and_reversing_returns", () => {
  const at: Record<string, [number, number]> = {};
  const id = (r: number, c: number) => `g${r}${c}`;
  for (let r = 0; r < 5; r++) for (let c = 0; c < 5; c++) at[id(r, c)] = [c * 200, r * 120];
  const s = sceneOf(at);
  const back: Record<Dir, Dir> = { left: "right", right: "left", up: "down", down: "up" };
  const step: Record<Dir, [number, number]> = { left: [0, -1], right: [0, 1], up: [-1, 0], down: [1, 0] };
  for (let r = 0; r < 5; r++)
    for (let c = 0; c < 5; c++)
      for (const dir of ["left", "right", "up", "down"] as Dir[]) {
        const rr = r + step[dir][0];
        const cc = c + step[dir][1];
        const inside = rr >= 0 && rr < 5 && cc >= 0 && cc < 5;
        const got = nextInDirection(s, id(r, c), dir);
        expect(got).toBe(inside ? id(rr, cc) : null);
        if (got) expect(nextInDirection(s, got, back[dir])).toBe(id(r, c));
      }
});

test("the_answer_does_not_depend_on_the_order_of_the_scene", () => {
  const at: Record<string, [number, number]> = { a: [0, 0], b: [0, 0], c: [150, 20], d: [150, -20], e: [-300, 5] };
  const ids = Object.keys(at);
  const rev = Object.fromEntries([...ids].reverse().map((k) => [k, at[k]!] as [string, [number, number]]));
  for (const from of ids)
    for (const dir of ["left", "right", "up", "down"] as Dir[])
      expect(nextInDirection(sceneOf(rev), from, dir)).toBe(nextInDirection(sceneOf(at), from, dir));
});
