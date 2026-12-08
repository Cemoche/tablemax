/// <reference types="node" />
import { readFileSync } from "node:fs";
import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import type { DiagramTheme } from "./diagramTheme";
import {
  type DrawState,
  drawEdges,
  drawNodes,
  drawScene,
  FADED_ALPHA,
  IDLE_STATE,
  MAX_LABEL_CHARS,
  MAX_PLATES,
  REPLACEMENT,
  safeLabel,
} from "./draw";
import { layoutGraph, placeBeside } from "./layout";
import { HEADER_H, ROW_H } from "./metrics";
import { type RecordedCall, recordingContext } from "./recordingContext";
import { buildScene, type Scene } from "./scene";
import type { DiagramEdge, DiagramModel, DiagramNode, Point, Size, Viewport } from "./types";

/** Token names stand for the colours: a test then says which token a call was drawn with. */
const THEME: DiagramTheme = {
  bg: "bg",
  headerBg: "headerBg",
  bodyBg: "bodyBg",
  text: "text",
  text2: "text2",
  line: "line",
  lineActive: "lineActive",
  match: "match",
  focus: "focus",
  focusInner: "focusInner",
  fontName: "600 13px ui",
  fontRow: "12px ui",
};

const state = (over: Partial<DrawState> = {}): DrawState => ({ ...IDLE_STATE, ...over });

function table(id: string, columns: string[] = ["id"], over: Partial<DiagramNode> = {}): DiagramNode {
  return {
    id,
    kind: "table",
    schema: "public",
    name: id,
    rows: columns.map((name) => ({
      name,
      type: "int4",
      pk: name === "id",
      fk: name.endsWith("_id"),
      nullable: false,
    })),
    moreRows: 0,
    ...over,
  };
}

function link(from: string, to: string, over: Partial<DiagramEdge> = {}): DiagramEdge {
  return {
    id: `${from}.${to}`,
    name: `${from}_${to}_fkey`,
    from,
    fromRow: `${to}_id`,
    to,
    toRow: "id",
    columns: [`${to}_id`],
    refColumns: ["id"],
    childOne: false,
    optional: false,
    self: from === to,
    onUpdate: "NO ACTION",
    onDelete: "NO ACTION",
    ...over,
  };
}

function sceneOf(nodes: DiagramNode[], edges: DiagramEdge[], positions: Record<string, Point>, width = 200): Scene {
  const model: DiagramModel = { schema: "public", nodes, edges };
  const sizes = new Map<string, Size>();
  for (const n of nodes) sizes.set(n.id, { w: width, h: HEADER_H + ROW_H * (n.rows.length + (n.moreRows > 0 ? 1 : 0)) });
  return buildScene(model, sizes, positions);
}

/** `count` one-column tables on a grid, 300 × 200 apart, `perRow` per line. */
function gridScene(count: number, perRow: number): Scene {
  const nodes: DiagramNode[] = [];
  const positions: Record<string, Point> = {};
  for (let i = 0; i < count; i++) {
    nodes.push(table(`t${i}`, ["id", "name"]));
    positions[`t${i}`] = { x: (i % perRow) * 300, y: Math.floor(i / perRow) * 200 };
  }
  return sceneOf(nodes, [], positions);
}

const AT_100: Viewport = { x: 0, y: 0, zoom: 1 };
const VIEW: Size = { w: 800, h: 600 };

/** The three tables of most tests: `orders` references `customers`; `products` is alone. */
function shop(over: { edge?: Partial<DiagramEdge> } = {}): Scene {
  return sceneOf(
    [table("customers", ["id", "name"]), table("orders", ["id", "customers_id"]), table("products", ["id", "sku"])],
    [link("orders", "customers", over.edge)],
    { customers: { x: 20, y: 20 }, orders: { x: 420, y: 20 }, products: { x: 20, y: 300 } },
  );
}

const withStyle = (calls: RecordedCall[], key: "fillStyle" | "strokeStyle", value: string) =>
  calls.filter((c) => c[key] === value);

test("offscreen_tables_are_not_drawn", () => {
  // 500 tables, 10 of them in the view (5 columns × 2 lines of the grid).
  const scene = gridScene(500, 25);
  const ctx = recordingContext();
  const view = { w: 5 * 300 - 50, h: 2 * 200 - 50 };
  const drawn = drawScene(ctx, scene, AT_100, view, THEME, IDLE_STATE, { cull: true });
  expect(drawn).toEqual({ nodes: 10, edges: 0 });
  const rec = ctx.recording;
  // One header fill and one border per table in the view, and nothing for the 490 others.
  expect(withStyle(rec.ops("fillRect"), "fillStyle", "headerBg")).toHaveLength(10);
  expect(rec.ops("strokeRect")).toHaveLength(10);
  expect(rec.texts().filter((t) => /^t\d+$/.test(t)).sort()).toEqual(
    ["t0", "t1", "t2", "t3", "t4", "t25", "t26", "t27", "t28", "t29"].sort(),
  );
});

test("draw_calls_are_bounded_by_the_view_not_by_the_schema", () => {
  // 5,000 tables; the view shows 20 (5 columns × 4 lines).
  const scene = gridScene(5000, 100);
  const view = { w: 5 * 300 - 50, h: 4 * 200 - 50 };
  const ctx = recordingContext();
  const drawn = drawScene(ctx, scene, { x: 3000, y: 2000, zoom: 1 }, view, THEME, IDLE_STATE, { cull: true });
  expect(drawn.nodes).toBe(20);
  expect(ctx.recording.ops("strokeRect")).toHaveLength(20);
  // Everything a frame does stays proportional to those 20 tables.
  const perTable = ctx.recording.calls.length / 20;
  expect(perTable).toBeLessThan(40);
  // Twice the schema, the same view: the same calls.
  const bigger = recordingContext();
  drawScene(bigger, gridScene(10000, 100), { x: 3000, y: 2000, zoom: 1 }, view, THEME, IDLE_STATE, { cull: true });
  expect(bigger.recording.calls.length).toBe(ctx.recording.calls.length);
});

test("rows_outside_the_view_are_not_drawn", () => {
  // One table of 40 columns; the view shows its header and its first five rows.
  const columns = Array.from({ length: 40 }, (_, i) => `c${i}`);
  const scene = sceneOf([table("wide", columns)], [], { wide: { x: 0, y: 0 } });
  const ctx = recordingContext();
  drawScene(ctx, scene, AT_100, { w: 400, h: HEADER_H + 5 * ROW_H - 2 }, THEME, IDLE_STATE, { cull: true });
  expect(ctx.recording.texts().filter((t) => /^c\d+$/.test(t))).toEqual(["c0", "c1", "c2", "c3", "c4"]);
  // Scrolled down inside the table: only the rows of the band.
  const lower = recordingContext();
  drawScene(lower, scene, { x: 0, y: HEADER_H + 30 * ROW_H + 1, zoom: 1 }, { w: 400, h: 2 * ROW_H - 2 }, THEME, IDLE_STATE, {
    cull: true,
  });
  expect(lower.recording.texts().filter((t) => /^c\d+$/.test(t))).toEqual(["c30", "c31"]);
});

test("offscreen_links_are_not_drawn", () => {
  const nodes: DiagramNode[] = [];
  const edges: DiagramEdge[] = [];
  const positions: Record<string, Point> = {};
  for (let i = 0; i < 1000; i++) {
    nodes.push(table(`p${i}`), table(`c${i}`, ["id", `p${i}_id`]));
    edges.push(link(`c${i}`, `p${i}`));
    positions[`p${i}`] = { x: 0, y: i * 400 };
    positions[`c${i}`] = { x: 400, y: i * 400 };
  }
  const scene = sceneOf(nodes, edges, positions);
  const ctx = recordingContext();
  const drawn = drawScene(ctx, scene, { x: 0, y: 4000 - 20, zoom: 1 }, { w: 700, h: 700 }, THEME, IDLE_STATE, { cull: true });
  expect(drawn.edges).toBe(2);
  expect(ctx.recording.ops("bezierCurveTo")).toHaveLength(2);
});

test("column_text_only_at_detail_lod", () => {
  const scene = shop();
  const detail = recordingContext();
  drawScene(detail, scene, AT_100, VIEW, THEME, IDLE_STATE, { cull: true });
  const texts = detail.recording.texts();
  for (const t of ["customers", "orders", "products", "name", "customers_id", "sku", "int4"]) expect(texts).toContain(t);
  // Key badges are text, in the secondary text colour, on the rows that have a key.
  const pk = detail.recording.ops("fillText").filter((c) => c.args[0] === strings.structure.primaryKey);
  expect(pk).toHaveLength(3);
  expect(pk.every((c) => c.fillStyle === "text2" && c.font === THEME.fontRow)).toBe(true);
  expect(texts.filter((t) => t === strings.structure.foreignKey)).toHaveLength(1);

  // Between 20 % and 50 %: the table names and nothing else.
  const names = recordingContext();
  drawScene(names, scene, { x: 0, y: 0, zoom: 0.4 }, VIEW, THEME, IDLE_STATE, { cull: true });
  expect(names.recording.texts().sort()).toEqual(["customers", "orders", "products"]);
  expect(names.recording.ops("fillText").every((c) => c.font === THEME.fontName && c.fillStyle === "text")).toBe(true);

  // Under 20 %: boxes, no text at all.
  const boxes = recordingContext();
  drawScene(boxes, scene, { x: 0, y: 0, zoom: 0.15 }, VIEW, THEME, IDLE_STATE, { cull: true });
  expect(boxes.recording.texts()).toEqual([]);
  expect(boxes.recording.ops("strokeRect")).toHaveLength(3);
  // The level can be forced (the export draws at full detail whatever the zoom).
  const forced = recordingContext();
  drawScene(forced, scene, { x: 0, y: 0, zoom: 0.15 }, VIEW, THEME, IDLE_STATE, { cull: true, lod: "detail" });
  expect(forced.recording.texts()).toContain("customers_id");
});

test("names_stay_readable_between_20_and_50_percent", () => {
  // A short name in a tall box is drawn larger than the zoom alone would make it.
  const scene = sceneOf([table("orders", ["id", "a", "b", "c", "d", "e"])], [], { orders: { x: 0, y: 0 } });
  const ctx = recordingContext();
  drawScene(ctx, scene, { x: 0, y: 0, zoom: 0.25 }, VIEW, THEME, IDLE_STATE, { cull: true });
  const [name] = ctx.recording.ops("fillText");
  expect(name.args[0]).toBe("orders");
  // The text's scale on screen (zoom × its own scale): at least 80 % of its size, and it fits.
  const scale = name.transform[0];
  expect(scale).toBeGreaterThanOrEqual(0.8 - 1e-9);
  expect("orders".length * 7 * scale).toBeLessThanOrEqual(200 * 0.25);
});

test("names_kept_for_selected_and_matches_when_zoomed_out", () => {
  const scene = shop();
  const far: Viewport = { x: 0, y: 0, zoom: 0.15 };
  const ctx = recordingContext();
  drawScene(ctx, scene, far, VIEW, THEME, state({ selected: "orders", matches: new Set(["products"]) }), { cull: true });
  expect(ctx.recording.texts().sort()).toEqual(["orders", "products"]);
  // At reading size: drawn outside the zoomed world (scale 1), in the name font.
  for (const c of ctx.recording.ops("fillText")) {
    expect(c.transform[0]).toBe(1);
    expect(c.font).toBe(THEME.fontName);
    expect(c.fillStyle).toBe("text");
  }
  // The found table's plate has the match fill; the selected one the header fill.
  expect(withStyle(ctx.recording.ops("fillRect"), "fillStyle", "match").length).toBeGreaterThanOrEqual(1);
  // Hovered too.
  const hover = recordingContext();
  drawScene(hover, scene, far, VIEW, THEME, state({ hovered: "customers" }), { cull: true });
  expect(hover.recording.texts()).toEqual(["customers"]);
});

test("name_plates_are_capped", () => {
  const scene = gridScene(1000, 40);
  const all = new Set(scene.nodes.map((n) => n.node.id));
  const ctx = recordingContext();
  drawScene(ctx, scene, { x: 0, y: 0, zoom: 0.1 }, { w: 2000, h: 1000 }, THEME, state({ matches: all }), { cull: true });
  expect(ctx.recording.texts()).toHaveLength(MAX_PLATES);
});

test("active_edges_use_the_active_colour", () => {
  const scene = sceneOf(
    [table("customers"), table("orders", ["id", "customers_id"]), table("items", ["id", "products_id"]), table("products")],
    [link("orders", "customers"), link("items", "products")],
    { customers: { x: 0, y: 0 }, orders: { x: 400, y: 0 }, products: { x: 0, y: 300 }, items: { x: 400, y: 300 } },
  );
  // Nothing selected: every link in the line colour, at full strength.
  const idle = recordingContext();
  drawScene(idle, scene, AT_100, VIEW, THEME, IDLE_STATE, { cull: true });
  expect(idle.recording.ops("bezierCurveTo").map((c) => [c.strokeStyle, c.globalAlpha])).toEqual([
    ["line", 1],
    ["line", 1],
  ]);

  // A table selected: its links in the active colour and wider, drawn last; the others faded.
  const selected = recordingContext();
  drawScene(selected, scene, AT_100, VIEW, THEME, state({ selected: "customers" }), { cull: true });
  const curves = selected.recording.ops("bezierCurveTo");
  expect(curves.map((c) => [c.strokeStyle, c.globalAlpha])).toEqual([
    ["line", FADED_ALPHA],
    ["lineActive", 1],
  ]);
  // Not by colour alone: the active link is twice as wide.
  expect(curves[1].lineWidth).toBe(2 * curves[0].lineWidth);
  // The selected table's border too: active colour, wider.
  const borders = selected.recording.ops("strokeRect");
  const customers = borders.filter((c) => c.strokeStyle === "lineActive");
  expect(customers).toHaveLength(1);
  expect(customers[0].lineWidth).toBe(2);
  expect(borders.filter((c) => c.strokeStyle === "line").every((c) => c.lineWidth === 1)).toBe(true);
  // The text is never faded.
  expect(selected.recording.ops("fillText").every((c) => c.globalAlpha === 1)).toBe(true);

  // Hover alone: the same links underlined, nothing faded. From either end of the link.
  const hovered = recordingContext();
  drawScene(hovered, scene, AT_100, VIEW, THEME, state({ hovered: "items" }), { cull: true });
  expect(hovered.recording.ops("bezierCurveTo").map((c) => [c.strokeStyle, c.globalAlpha])).toEqual([
    ["line", 1],
    ["lineActive", 1],
  ]);
});

test("crow_foot_per_cardinality", () => {
  const marks = (edge: Partial<DiagramEdge>, zoom = 1) => {
    const ctx = recordingContext();
    drawScene(ctx, shop({ edge }), { x: 0, y: 0, zoom }, VIEW, THEME, IDLE_STATE, { cull: true });
    return { strokes: ctx.recording.ops("lineTo"), circles: ctx.recording.ops("arc"), ctx };
  };
  // orders (x 420) references customers (right side at x 220).
  const many = marks({ childOne: false, optional: false });
  // Many: two strokes that meet the referencing table's side. One: a vertical bar.
  expect(many.strokes).toHaveLength(3);
  expect(many.strokes.filter((c) => c.args[0] === 420)).toHaveLength(2);
  expect(many.circles).toHaveLength(0);

  const oneToOne = marks({ childOne: true, optional: false });
  expect(oneToOne.strokes).toHaveLength(2);
  expect(oneToOne.strokes.filter((c) => c.args[0] === 420)).toHaveLength(0);

  // Zero or one: a circle on the referenced side, emptied with the background.
  const optional = marks({ childOne: false, optional: true });
  expect(optional.strokes).toHaveLength(3);
  expect(optional.circles).toHaveLength(1);
  expect(optional.circles[0].args[0] as number).toBeGreaterThan(220);
  expect(optional.circles[0].args[0] as number).toBeLessThan(260);
  const fill = optional.ctx.recording.ops("fill");
  expect(fill).toHaveLength(1);
  expect(fill[0].fillStyle).toBe("bg");

  // Marks from the names level up; plain lines under 20 %.
  expect(marks({ optional: true }, 0.3).circles).toHaveLength(1);
  const far = marks({ optional: true }, 0.15);
  expect(far.strokes).toHaveLength(0);
  expect(far.circles).toHaveLength(0);
  expect(far.ctx.recording.ops("bezierCurveTo")).toHaveLength(1);
});

test("ghost_nodes_are_dashed", () => {
  const scene = sceneOf(
    [
      table("orders", ["id", "users_id"]),
      table("ext:auth.users", [], { kind: "external", schema: "auth", name: "users" }),
      table("missing:audit", [], { kind: "missing", name: "audit" }),
    ],
    [link("orders", "ext:auth.users", { fromRow: "users_id" })],
    { orders: { x: 400, y: 0 }, "ext:auth.users": { x: 0, y: 0 }, "missing:audit": { x: 0, y: 200 } },
  );
  const ctx = recordingContext();
  drawScene(ctx, scene, AT_100, VIEW, THEME, IDLE_STATE, { cull: true });
  const borders = ctx.recording.ops("strokeRect");
  expect(borders).toHaveLength(3);
  // The real table: a plain border. The two ghosts: dashes.
  expect(borders.filter((c) => c.lineDash.length === 0)).toHaveLength(1);
  expect(borders.filter((c) => c.lineDash.length === 2 && c.lineDash[0] > 0)).toHaveLength(2);
  const texts = ctx.recording.texts();
  // A table of another schema is named with its schema; an absent one says so.
  expect(texts).toContain("auth.users");
  expect(texts).toContain("audit");
  expect(texts).toContain(strings.diagram.scene.notFound);
  // The link to the ghost is drawn.
  expect(ctx.recording.ops("bezierCurveTo")).toHaveLength(1);
});

test("more_columns_row", () => {
  const scene = sceneOf([table("wide", ["id", "a"], { moreRows: 21 })], [], { wide: { x: 0, y: 0 } });
  const ctx = recordingContext();
  drawScene(ctx, scene, AT_100, VIEW, THEME, IDLE_STATE, { cull: true });
  const more = ctx.recording.ops("fillText").filter((c) => c.args[0] === strings.diagram.scene.moreColumns(21));
  expect(more).toHaveLength(1);
  expect(more[0].args[2]).toBe(HEADER_H + ROW_H * 2.5);
  expect(strings.diagram.scene.moreColumns(21)).toBe("+ 21 more columns");
  expect(strings.diagram.scene.moreColumns(1)).toBe("+ 1 more column");
});

test("found_tables_get_the_match_fill_and_a_bar", () => {
  const scene = shop();
  const ctx = recordingContext();
  drawScene(ctx, scene, AT_100, VIEW, THEME, state({ matches: new Set(["orders"]) }), { cull: true });
  const fills = ctx.recording.ops("fillRect");
  const match = withStyle(fills, "fillStyle", "match");
  expect(match).toHaveLength(1);
  expect(match[0].args).toEqual([420, 20, 200, HEADER_H]);
  // Not the fill alone: a bar in the text colour at the header's left edge.
  const bars = withStyle(fills, "fillStyle", "text");
  expect(bars).toHaveLength(1);
  expect(bars[0].args).toEqual([420, 20, 3, HEADER_H]);
});

test("focus_ring_only_when_focus_visible", () => {
  const scene = shop();
  const ring = (s: Partial<DrawState>) => {
    const ctx = recordingContext();
    drawScene(ctx, scene, AT_100, VIEW, THEME, state(s), { cull: true });
    const strokes = ctx.recording.ops("strokeRect");
    return { outer: withStyle(strokes, "strokeStyle", "focus"), inner: withStyle(strokes, "strokeStyle", "focusInner") };
  };
  // The focus came from the pointer, or no table has it: no ring.
  expect(ring({ focused: "orders", focusVisible: false })).toEqual({ outer: [], inner: [] });
  expect(ring({ focused: null, focusVisible: true })).toEqual({ outer: [], inner: [] });
  expect(ring({ focused: "gone", focusVisible: true })).toEqual({ outer: [], inner: [] });
  // From the keyboard: the two bands, around the table (orders: 420, 20, 200 × 68).
  const shown = ring({ focused: "orders", focusVisible: true });
  expect(shown.outer).toHaveLength(1);
  expect(shown.outer[0].args).toEqual([420, 20, 200, HEADER_H + 2 * ROW_H]);
  expect(shown.outer[0].lineWidth).toBe(2);
  expect(shown.inner).toHaveLength(1);
  // The inner band: one pixel wide, on the next pixel inside the outer band, on the four sides.
  expect(shown.inner[0].lineWidth).toBe(1);
  expect(shown.inner[0].args).toEqual([421.5, 21.5, 197, HEADER_H + 2 * ROW_H - 3]);
});

test("export_mode_draws_everything", () => {
  const scene = gridScene(500, 25);
  const ctx = recordingContext();
  // A small view far from most tables: without culling they are all drawn, at the asked level.
  const drawn = drawScene(ctx, scene, { x: 0, y: 0, zoom: 0.1 }, { w: 300, h: 200 }, THEME, IDLE_STATE, {
    cull: false,
    lod: "detail",
  });
  expect(drawn.nodes).toBe(500);
  expect(ctx.recording.ops("strokeRect")).toHaveLength(500);
  expect(ctx.recording.texts().filter((t) => /^t\d+$/.test(t))).toHaveLength(500);
  expect(ctx.recording.texts().filter((t) => t === "name")).toHaveLength(500);
});

test("parts_are_drawn_in_world_coordinates_for_the_export", () => {
  const scene = shop();
  const ctx = recordingContext();
  expect(drawEdges(ctx, scene, scene.model.edges, THEME, "detail")).toBe(1);
  drawNodes(ctx, scene, scene.nodes.slice(0, 2), THEME, "detail");
  const rec = ctx.recording;
  expect(rec.ops("bezierCurveTo")).toHaveLength(1);
  expect(rec.ops("strokeRect").map((c) => c.args)).toEqual([
    [20.5, 20.5, 199, HEADER_H + 2 * ROW_H - 1],
    [420.5, 20.5, 199, HEADER_H + 2 * ROW_H - 1],
  ]);
  expect(rec.texts()).toContain("customers_id");
  expect(rec.texts()).not.toContain("products");
  // The caller's drawing state is left as it was.
  expect(rec.ops("save").length).toBe(rec.ops("restore").length);
});

test("borders_land_on_device_pixels_at_fractional_scales", () => {
  const scene = shop();
  for (const ratio of [1, 1.25, 1.5, 2]) {
    for (const v of [AT_100, { x: 13.37, y: -4.2, zoom: 0.73 }, { x: -7.5, y: 3.3, zoom: 1.31 }]) {
      const ctx = recordingContext();
      // The canvas surface applies the device pixel ratio before the scene is drawn.
      ctx.scale(ratio, ratio);
      drawScene(ctx, scene, v, VIEW, THEME, IDLE_STATE, { cull: true, pixelRatio: ratio });
      const borders = ctx.recording.ops("strokeRect");
      expect(borders).toHaveLength(3);
      for (const c of borders) {
        const [x, y, w, h] = c.args as number[];
        const widthPx = c.lineWidth * c.transform[0];
        // A whole number of device pixels wide…
        expect(Math.abs(widthPx - Math.round(widthPx))).toBeLessThan(1e-6);
        expect(Math.round(widthPx)).toBeGreaterThanOrEqual(1);
        // …and each side covers whole pixels: its two edges are on pixel boundaries.
        const a = ctx.recording.toDevice(c, x, y);
        const b = ctx.recording.toDevice(c, x + w, y + h);
        for (const centre of [a.x, a.y, b.x, b.y]) {
          const edge = centre - widthPx / 2;
          expect(Math.abs(edge - Math.round(edge))).toBeLessThan(1e-6);
        }
      }
      // Fills meet on pixel boundaries too (no seam between header and rows).
      for (const c of ctx.recording.ops("fillRect").filter((f) => f.fillStyle === "headerBg" || f.fillStyle === "bodyBg")) {
        const [x, y, w, h] = c.args as number[];
        const a = ctx.recording.toDevice(c, x, y);
        const b = ctx.recording.toDevice(c, x + w, y + h);
        for (const edge of [a.x, a.y, b.x, b.y]) expect(Math.abs(edge - Math.round(edge))).toBeLessThan(1e-6);
      }
    }
  }
});

test("a_megabyte_long_name_costs_no_more_than_a_short_one", () => {
  const huge = "n".repeat(1 << 20);
  const scene = sceneOf(
    [
      table(huge, ["id", huge], { name: huge }),
      table("ext", [], { kind: "external", schema: huge, name: huge }),
    ],
    [],
    { [huge]: { x: 0, y: 0 }, ext: { x: 0, y: 200 } },
  );
  scene.nodes[0].node.rows[1].type = huge;
  for (const zoom of [1, 0.3, 0.15]) {
    const ctx = recordingContext();
    drawScene(ctx, scene, { x: 0, y: 0, zoom }, VIEW, THEME, state({ selected: huge }), { cull: true });
    const measured = ctx.recording.measured();
    // Nothing longer than the cap (plus the ellipsis, plus a schema prefix) is ever measured or drawn.
    const longest = MAX_LABEL_CHARS + MAX_LABEL_CHARS / 2 + 3;
    expect(Math.max(0, ...measured.map((t) => t.length))).toBeLessThanOrEqual(longest);
    expect(Math.max(0, ...ctx.recording.texts().map((t) => t.length))).toBeLessThanOrEqual(longest);
    // A handful of measures per label (one, then a binary search to fit it), not one per character.
    expect(measured.length).toBeLessThan(80);
    // A second frame measures nothing: the widths and the fitted texts are kept.
    ctx.recording.clear();
    drawScene(ctx, scene, { x: 0, y: 0, zoom }, VIEW, THEME, state({ selected: huge }), { cull: true });
    expect(ctx.recording.measured()).toEqual([]);
  }
  // What is drawn fits its box: cut with an ellipsis.
  const ctx = recordingContext();
  drawScene(ctx, scene, AT_100, VIEW, THEME, IDLE_STATE, { cull: true });
  const cut = ctx.recording.texts().filter((t) => t.startsWith("nn"));
  expect(cut.length).toBeGreaterThan(0);
  for (const t of cut) {
    expect(t.endsWith(strings.diagram.scene.ellipsis)).toBe(true);
    expect(t.length * 7).toBeLessThanOrEqual(200);
  }
});

test("safe_label_bounds_and_cleans_untrusted_names", () => {
  expect(safeLabel("orders")).toBe("orders");
  expect(safeLabel("")).toBe("");
  // Bounded: 128 code points, then an ellipsis; the tail is never read.
  const long = safeLabel("x".repeat(5000));
  expect(long).toBe("x".repeat(MAX_LABEL_CHARS) + strings.diagram.scene.ellipsis);
  expect(safeLabel("x".repeat(MAX_LABEL_CHARS))).toBe("x".repeat(MAX_LABEL_CHARS));
  expect(safeLabel("abcdef", 3)).toBe(`abc${strings.diagram.scene.ellipsis}`);
  // Counted in code points: a pair is never cut in two.
  expect(safeLabel("😀😀😀", 2)).toBe(`😀😀${strings.diagram.scene.ellipsis}`);
  // Control characters, new lines and tabs are shown, not obeyed.
  expect(safeLabel("a\u0000b\nc\td\u007fe\u0085f")).toBe(`a${REPLACEMENT}b${REPLACEMENT}c${REPLACEMENT}d${REPLACEMENT}e${REPLACEMENT}f`);
  // Bidirectional overrides, embeddings, isolates and marks cannot reorder a name.
  for (const ch of ["‮", "‭", "‪", "‫", "‬", "⁦", "⁧", "⁨", "⁩", "‎", "‏", "؜"]) {
    expect(safeLabel(`user${ch}nimda`), ch.codePointAt(0)!.toString(16)).toBe(`user${REPLACEMENT}nimda`);
  }
  // Zero-width and invisible characters cannot hide a difference between two names.
  for (const ch of ["​", "‌", "‍", "⁠", "﻿", "­", "᠎", " ", " ", "ㅤ", "ᅟ", "\u{e0041}"]) {
    expect(safeLabel(`pay${ch}ments`), ch.codePointAt(0)!.toString(16)).toBe(`pay${REPLACEMENT}ments`);
  }
  // A lone surrogate is replaced; letters of any script, spaces and symbols are kept.
  expect(safeLabel("a\ud800b")).toBe(`a${REPLACEMENT}b`);
  expect(safeLabel("commandes_été 注文 заказы طلبات")).toBe("commandes_été 注文 заказы طلبات");
  // Markup is plain text (it only ever reaches fillText).
  expect(safeLabel('<img src=x onerror="alert(1)">')).toBe('<img src=x onerror="alert(1)">');
});

test("unsafe_characters_never_reach_the_canvas", () => {
  const evil = "users‮​\u0007<b>";
  const scene = sceneOf(
    [table("t", ["id", evil], { name: evil }), table("e", [], { kind: "external", schema: evil, name: evil })],
    [],
    { t: { x: 0, y: 0 }, e: { x: 0, y: 200 } },
    360,
  );
  scene.nodes[0].node.rows[1].type = evil;
  for (const zoom of [1, 0.3, 0.15]) {
    const ctx = recordingContext();
    drawScene(ctx, scene, { x: 0, y: 0, zoom }, VIEW, THEME, state({ selected: "t", hovered: "e" }), { cull: true });
    const texts = [...ctx.recording.texts(), ...ctx.recording.measured()];
    expect(texts.length).toBeGreaterThan(0);
    for (const t of texts) expect(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/u.test(t), JSON.stringify(t)).toBe(false);
    expect(ctx.recording.texts().some((t) => t.includes(`users${REPLACEMENT}${REPLACEMENT}${REPLACEMENT}<b>`))).toBe(true);
    // Text is drawn left to right whatever the name holds or the document says.
    expect(ctx.recording.ops("fillText").every((c) => c.direction === "ltr")).toBe(true);
  }
});

test("text_only_goes_through_fill_text", () => {
  // The drawing code has no way to interpret a name as markup, a URL or an image.
  const source = readFileSync("src/features/diagram/draw.ts", "utf8");
  for (const banned of ["innerHTML", "outerHTML", "insertAdjacentHTML", "foreignObject", "DOMParser", "strokeText", "drawImage", "createElement", "document.", "<svg"]) {
    expect(source.includes(banned), banned).toBe(false);
  }
  expect(source).toContain("fillText(");
});

test("text_is_clipped_to_its_box_and_the_state_is_restored", () => {
  const scene = shop();
  const ctx = recordingContext();
  ctx.fillStyle = "before";
  drawScene(ctx, scene, AT_100, VIEW, THEME, IDLE_STATE, { cull: true });
  const rec = ctx.recording;
  // One clip per table that draws text, around its own box.
  expect(rec.ops("clip")).toHaveLength(3);
  expect(rec.ops("rect").map((c) => c.args)).toContainEqual([420, 20, 200, HEADER_H + 2 * ROW_H]);
  expect(rec.ops("save").length).toBe(rec.ops("restore").length);
  expect(ctx.fillStyle).toBe("before");
  expect(ctx.getTransform().a).toBe(1);
});

test("a_view_that_is_not_usable_is_drawn_as_the_nearest_usable_one", () => {
  const scene = shop();
  // The same rule as the view's maths (saneViewport), so a click hits what is drawn.
  const cases: [Viewport, Viewport][] = [
    [{ x: 0, y: 0, zoom: 0 }, { x: 0, y: 0, zoom: 0.1 }],
    [{ x: Number.NaN, y: 0, zoom: 1 }, { x: 0, y: 0, zoom: 1 }],
    [{ x: 0, y: Number.NEGATIVE_INFINITY, zoom: Number.NaN }, { x: 0, y: 0, zoom: 1 }],
    [{ x: 0, y: 0, zoom: 50 }, { x: 0, y: 0, zoom: 2 }],
  ];
  for (const [bad, usable] of cases) {
    const ctx = recordingContext();
    const expected = recordingContext();
    const drawn = drawScene(ctx, scene, bad, VIEW, THEME, state({ focused: "orders", focusVisible: true }), { cull: true });
    drawScene(expected, scene, usable, VIEW, THEME, state({ focused: "orders", focusVisible: true }), { cull: true });
    expect(drawn.nodes).toBeGreaterThan(0);
    expect(ctx.recording.calls).toEqual(expected.recording.calls);
    // Nothing that is not a number reaches the canvas.
    for (const c of ctx.recording.calls) {
      for (const arg of c.args) if (typeof arg === "number") expect(Number.isFinite(arg), c.op).toBe(true);
      expect(c.transform.every(Number.isFinite), c.op).toBe(true);
      expect(Number.isFinite(c.lineWidth), c.op).toBe(true);
    }
  }
});

test("tables_named_like_object_members_are_laid_out_and_drawn", () => {
  // `__proto__` and `constructor` are legal table names; they must be placed and drawn like any other.
  const names = ["__proto__", "constructor", "toString", "hasOwnProperty", "orders"];
  const nodes = names.map((n) => table(n, ["id", "ref_id"]));
  const edges = [link("orders", "__proto__", { fromRow: "ref_id" }), link("constructor", "__proto__", { fromRow: "ref_id" })];
  const model: DiagramModel = { schema: "public", nodes, edges };
  const sizes = new Map<string, Size>();
  for (const n of nodes) sizes.set(n.id, { w: 200, h: HEADER_H + 2 * ROW_H });
  const { positions } = layoutGraph({
    nodes: nodes.map((n) => ({ id: n.id, w: 200, h: HEADER_H + 2 * ROW_H })),
    edges: edges.map((e) => ({ from: e.from, to: e.to })),
  });
  expect(Object.keys(positions).sort()).toEqual([...names].sort());
  const scene = buildScene(model, sizes, positions);
  expect(scene.nodes.map((n) => n.node.id).sort()).toEqual([...names].sort());
  // No two of them at the same place (a lost position would stack tables at the origin).
  expect(new Set(scene.nodes.map((n) => `${n.rect.x},${n.rect.y}`)).size).toBe(names.length);
  const ctx = recordingContext();
  const drawn = drawScene(ctx, scene, { x: scene.bounds.x, y: scene.bounds.y, zoom: 0.5 }, { w: 2000, h: 2000 }, THEME, IDLE_STATE, {
    cull: true,
  });
  expect(drawn).toEqual({ nodes: names.length, edges: 2 });
  for (const n of names) expect(ctx.recording.texts()).toContain(n);
  // The same after the positions crossed the worker boundary (a structured clone) or were saved as JSON.
  const cloned = structuredClone(positions);
  const parsed = JSON.parse(JSON.stringify(positions)) as typeof positions;
  for (const copy of [cloned, parsed]) {
    expect(buildScene(model, sizes, copy).nodes.map((n) => n.rect)).toEqual(scene.nodes.map((n) => n.rect));
  }
  // New tables placed beside a saved layout keep their names too.
  const beside = placeBeside({ orders: { x: 0, y: 0, w: 200, h: 68 } }, [
    { id: "__proto__", w: 200, h: 68 },
    { id: "constructor", w: 200, h: 68 },
  ]);
  expect(Object.keys(beside).sort()).toEqual(["__proto__", "constructor"]);
});

test("background_first_then_links_then_tables", () => {
  const scene = shop();
  const ctx = recordingContext();
  drawScene(ctx, scene, AT_100, VIEW, THEME, IDLE_STATE, { cull: true });
  const calls = ctx.recording.calls;
  const index = (pred: (c: RecordedCall) => boolean) => calls.findIndex(pred);
  const background = index((c) => c.op === "fillRect" && c.fillStyle === "bg");
  const firstLink = index((c) => c.op === "bezierCurveTo");
  const firstTable = index((c) => c.op === "fillRect" && c.fillStyle === "headerBg");
  expect(background).toBe(index((c) => c.op === "fillRect"));
  expect(background).toBeLessThan(firstLink);
  expect(firstLink).toBeLessThan(firstTable);
});
