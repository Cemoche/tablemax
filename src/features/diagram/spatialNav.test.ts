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
function sceneOf(at: Record<string, [number, number]>, nodes?: DiagramNode[]): Scene {
  const list = nodes ?? Object.keys(at).map((id) => node(id));
  const model: DiagramModel = { schema: "public", nodes: list, edges: [] };
  const sizes = new Map<string, Size>(list.map((n) => [n.id, { w: 100, h: 50 }]));
  const positions: Record<string, Point> = Object.create(null);
  for (const [id, [x, y]] of Object.entries(at)) positions[id] = { x, y };
  return buildScene(model, sizes, positions);
}

test("arrow_picks_the_nearest_in_the_cone", () => {
  // From c at (0,0): right has r1 at axis 300 / perp 0 (score 300) and r2 at axis 200 /
  // perp 60 (score 200 + 120 = 320): r1 wins although r2 is closer on the axis.
  const s = sceneOf({ c: [0, 0], r1: [300, 0], r2: [200, 60], l: [-250, 10], u: [20, -200], d: [-30, 180] });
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
    [{ c: [0, 0], same: [0, 0] }, "c", "right", null],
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
