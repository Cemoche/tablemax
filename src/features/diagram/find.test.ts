import { expect, test } from "vitest";
import type { SchemaGraph } from "../../lib/types";
import { nameMatches } from "../sidebar/SidebarSearch";
import { matchesOf, neighbourModel, relationsOf } from "./find";
import { buildModel, searchNodes } from "./model";
import { MAX_GRAPH_LINKS, MAX_GRAPH_TABLES } from "./useSchemaGraph";

const graph = (names: string[], links: [string, string, string][] = []): SchemaGraph => ({
  schema: "public",
  tables: names.map((name) => ({
    name,
    columns: [
      { name: "id", typeName: "int", nullable: false },
      { name: "ref_id", typeName: "int", nullable: true },
    ],
    primaryKey: ["id"],
    uniqueKeys: [],
  })),
  links: links.map(([name, table, refTable]) => ({
    name,
    table,
    columns: ["ref_id"],
    refSchema: null,
    refTable,
    refColumns: ["id"],
    onUpdate: "NO ACTION",
    onDelete: "NO ACTION",
  })),
  notes: [],
});

/** A schema at the caps of the graph readers (#570): 2,000 tables, 50,000 links. */
function atTheCaps() {
  const names = Array.from({ length: MAX_GRAPH_TABLES }, (_, i) => `t${i}`);
  const links: [string, string, string][] = Array.from({ length: MAX_GRAPH_LINKS }, (_, i) => [
    `fk${i}`,
    names[i % names.length],
    names[(i * 7 + 1) % names.length],
  ]);
  return buildModel(graph(names, links), { keysOnly: false });
}

test("search_matches_names_like_the_sidebar_filter", () => {
  const names = ["Users", "user_roles", "app_user", "orders", "Ünits", "units"];
  const m = buildModel(graph(names), { keysOnly: false });
  // The sidebar's rule (`nameMatches`, contains, trimmed and lowercased): the same tables.
  for (const query of ["user", "  USER ", "ünit", "UNIT", "s", "zz"]) {
    const q = query.trim().toLowerCase();
    const sidebar = names.filter((n) => nameMatches(n, q, "contains")).sort();
    expect([...searchNodes(m, query)].sort()).toEqual(sidebar);
  }
});

test("matches_are_made_once_per_model_and_query", () => {
  const m = buildModel(graph(["orders", "order_lines", "users"]), { keysOnly: false });
  const a = matchesOf(m, "order");
  expect([...a.ids]).toEqual(["order_lines", "orders"]);
  expect(a.set.has("orders")).toBe(true);
  // The same query (a render, a redraw) is the same object: nothing is searched again.
  expect(matchesOf(m, " order ")).toBe(a);
  // An empty query lists every table and marks none on the canvas.
  const all = matchesOf(m, "");
  expect(all.ids).toHaveLength(3);
  expect(all.set.size).toBe(0);
});

test("relations_list_both_ways_with_their_keys", () => {
  const m = buildModel(
    graph(["orders", "users", "lines"], [
      ["fk_user", "orders", "users"],
      ["fk_order", "lines", "orders"],
      ["fk_self", "orders", "orders"],
    ]),
    { keysOnly: false },
  );
  const r = relationsOf(m, "orders");
  expect(r.references.map((e) => [e.name, e.to])).toEqual([
    ["fk_self", "orders"],
    ["fk_user", "users"],
  ]);
  expect(r.referencedBy.map((e) => [e.name, e.from])).toEqual([
    ["fk_order", "lines"],
    ["fk_self", "orders"],
  ]);
  expect(relationsOf(m, "nope")).toEqual({ references: [], referencedBy: [] });
});

test("at_the_caps_the_links_are_indexed_once_and_views_are_memoised", () => {
  const m = atTheCaps();
  // The first look indexes the 50,000 links; later ones read the index (the same arrays).
  const first = relationsOf(m, "t5");
  expect(first.references.length + first.referencedBy.length).toBeGreaterThan(0);
  expect(relationsOf(m, "t5")).toBe(first);
  // One neighbours view per model, focus and depth: asking again builds nothing.
  const n = neighbourModel(m, "t5", 2)!;
  expect(neighbourModel(m, "t5", 2)).toBe(n);
  expect(n.nodes.some((x) => x.id === "t5")).toBe(true);
  expect(n.nodes.length).toBeLessThan(m.nodes.length);
  // A search per keystroke reads the table names only and is kept for the next render.
  const typed = ["t", "t1", "t12", "t123"].map((q) => matchesOf(m, q));
  expect(typed[3].ids[0]).toBe("t123");
  expect(typed[3].ids).toHaveLength(11);
  expect(matchesOf(m, "t123")).toBe(typed[3]);
});

test("a_focus_the_model_does_not_have_gives_no_neighbours_view", () => {
  const m = buildModel(graph(["a", "b"], [["fk", "a", "b"]]), { keysOnly: false });
  expect(neighbourModel(m, "zz", 1)).toBeNull();
  const one = neighbourModel(m, "a", 1);
  expect(one?.nodes.map((n) => n.id)).toEqual(["a", "b"]);
  expect(one?.edges).toHaveLength(1);
});

test("the_neighbours_view_is_the_models_neighbour_ids", async () => {
  const { neighbourIds } = await import("./model");
  const m = atTheCaps();
  for (const depth of [1, 2] as const) {
    const ids = new Set(neighbourModel(m, "t42", depth)!.nodes.map((n) => n.id));
    expect(ids).toEqual(neighbourIds(m, "t42", depth));
  }
});
