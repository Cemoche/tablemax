import { describe, expect, it } from "vitest";
import type { GraphColumn, GraphLink, GraphTable, SchemaGraph } from "../../lib/types";
import { HEADER_H, MAX_ROWS, MAX_W, MIN_W, PAD_X, ROW_H } from "./metrics";
import {
  buildModel,
  describeNode,
  neighbourIds,
  nodeSize,
  searchNodes,
  subModel,
  type DiagramFonts,
} from "./model";

const col = (name: string, nullable = false, typeName = "int"): GraphColumn => ({
  name,
  typeName,
  nullable,
});

function table(
  name: string,
  columns: (string | GraphColumn)[],
  primaryKey: string[] = [],
  uniqueKeys: string[][] = [],
): GraphTable {
  return {
    name,
    columns: columns.map((c) => (typeof c === "string" ? col(c) : c)),
    primaryKey,
    uniqueKeys,
  };
}

function link(
  table: string,
  columns: string[],
  refTable: string,
  refColumns: string[],
  extra: Partial<GraphLink> = {},
): GraphLink {
  return {
    name: `${table}_${columns.join("_")}_fkey`,
    table,
    columns,
    refSchema: null,
    refTable,
    refColumns,
    onUpdate: "NO ACTION",
    onDelete: "NO ACTION",
    ...extra,
  };
}

function graph(tables: GraphTable[], links: GraphLink[] = []): SchemaGraph {
  return { schema: "public", tables, links, notes: [] };
}

const build = (g: SchemaGraph, keysOnly = false) => buildModel(g, { keysOnly });

describe("buildModel", () => {
  it("rows_in_definition_order_with_pk_fk_badges", () => {
    const m = build(
      graph(
        [table("users", ["id"], ["id"]), table("posts", ["body", "id", "user_id"], ["id"])],
        [link("posts", ["user_id"], "users", ["id"])],
      ),
    );
    const posts = m.nodes.find((n) => n.id === "posts")!;
    expect(posts.kind).toBe("table");
    expect(posts.rows.map((r) => [r.name, r.pk, r.fk])).toEqual([
      ["body", false, false],
      ["id", true, false],
      ["user_id", false, true],
    ]);
    expect(posts.moreRows).toBe(0);
  });

  it("cap_shows_keys_beyond_the_cap_and_a_more_row", () => {
    const names = Array.from({ length: 60 }, (_, i) => `c${i + 1}`);
    const m = build(
      graph(
        [table("p", ["id"], ["id"]), table("big", names)],
        [link("big", ["c55"], "p", ["id"])],
      ),
    );
    const big = m.nodes.find((n) => n.id === "big")!;
    expect(big.rows).toHaveLength(MAX_ROWS + 1);
    expect(big.rows.slice(0, MAX_ROWS).map((r) => r.name)).toEqual(names.slice(0, MAX_ROWS));
    expect(big.rows[MAX_ROWS]).toMatchObject({ name: "c55", fk: true });
    expect(big.moreRows).toBe(60 - MAX_ROWS - 1);
    expect(m.edges[0].fromRow).toBe("c55");
  });

  it("keys_only_keeps_pk_and_fk_columns", () => {
    const g = graph(
      [table("p", ["id", "x"], ["id"]), table("c", ["a", "p_id", "b"])],
      [link("c", ["p_id"], "p", ["id"])],
    );
    const m = build(g, true);
    expect(m.nodes.find((n) => n.id === "p")!.rows.map((r) => r.name)).toEqual(["id"]);
    expect(m.nodes.find((n) => n.id === "c")!.rows.map((r) => r.name)).toEqual(["p_id"]);
    expect(m.nodes.every((n) => n.moreRows === 0)).toBe(true);
  });

  it("cardinality_from_unique_keys_and_nullability", () => {
    const g = graph(
      [
        table("p", ["id"], ["id"]),
        table("many", ["id", col("p_id")], ["id"]),
        table("maybe", ["id", col("p_id", true)], ["id"]),
        table("one", ["id", "p_id"], ["id"], [["p_id"]]),
        table("shared", ["p_id"], ["p_id"]),
        table("comp", ["a", "b"], [], [["b", "a"]]),
      ],
      [
        link("many", ["p_id"], "p", ["id"]),
        link("maybe", ["p_id"], "p", ["id"]),
        link("one", ["p_id"], "p", ["id"]),
        link("shared", ["p_id"], "p", ["id"]),
        link("comp", ["a", "b"], "p", ["id", "id"]),
      ],
    );
    const e = (from: string) => build(g).edges.find((x) => x.from === from)!;
    expect(e("many")).toMatchObject({ childOne: false, optional: false });
    expect(e("maybe")).toMatchObject({ childOne: false, optional: true });
    expect(e("one")).toMatchObject({ childOne: true, optional: false });
    expect(e("shared")).toMatchObject({ childOne: true, optional: false });
    expect(e("comp").childOne).toBe(true); // same columns as a set, in another order
  });

  it("external_and_missing_targets_become_ghost_nodes", () => {
    const m = build(
      graph(
        [table("a", ["x", "y"])],
        [
          link("a", ["x"], "other", ["id"], { refSchema: "audit" }),
          link("a", ["y"], "gone", ["id"]),
          link("a", ["y"], "Gone", ["id"], { name: "case" }),
        ],
      ),
    );
    expect(m.nodes.map((n) => [n.id, n.kind, n.schema, n.name])).toEqual([
      ["a", "table", "public", "a"],
      ["ext:audit.other", "external", "audit", "other"],
      ["missing:Gone", "missing", "public", "Gone"],
      ["missing:gone", "missing", "public", "gone"],
    ]);
    expect(m.nodes.slice(1).every((n) => n.rows.length === 0 && n.moreRows === 0)).toBe(true);
    expect(m.edges.map((e) => [e.to, e.toRow])).toEqual([
      ["ext:audit.other", null],
      ["missing:gone", null],
      ["missing:Gone", null],
    ]);
  });

  it("self_link_is_flagged", () => {
    const m = build(
      graph(
        [table("emp", ["id", col("boss", true)], ["id"])],
        [link("emp", ["boss"], "emp", ["id"])],
      ),
    );
    expect(m.edges).toHaveLength(1);
    expect(m.edges[0]).toMatchObject({ self: true, optional: true, toRow: "id" });
  });

  it("identity_is_the_exact_schema_and_name", () => {
    // A table of another schema with the same name is not the local one; case matters.
    const m = build(
      graph(
        [table("t", ["id"], ["id"]), table("T", ["id"], ["id"]), table("c", ["a", "b"])],
        [
          link("c", ["a"], "t", ["id"], { refSchema: "other" }),
          link("c", ["b"], "T", ["id"], { refSchema: "public" }),
        ],
      ),
    );
    expect(m.edges[0].to).toBe("ext:other.t");
    expect(m.edges[1]).toMatchObject({ to: "T", self: false });
  });

  it("ghost_ids_never_collide_with_real_tables", () => {
    const m = build(
      graph(
        [table("missing:x", ["id"]), table("c", ["a"])],
        [link("c", ["a"], "x", ["id"])],
      ),
    );
    const ids = m.nodes.map((n) => n.id);
    expect(new Set(ids).size).toBe(ids.length);
    expect(m.edges[0].to).not.toBe("missing:x");
    expect(m.nodes.find((n) => n.id === m.edges[0].to)).toMatchObject({ kind: "missing", name: "x" });
  });

  it("duplicates_orphans_and_malformed_input_are_survived", () => {
    const l = link("a", ["x"], "a", ["x"]);
    const m = build(
      graph(
        [table("a", ["x", "x"], ["x", "x"]), table("a", ["other"])],
        [l, { ...l }, link("nope", ["x"], "a", ["x"]), link("a", [], "a", [])],
      ),
    );
    expect(m.nodes.filter((n) => n.kind === "table")).toHaveLength(1);
    expect(m.edges.map((e) => e.columns)).toEqual([["x"], []]);
    expect(m.edges[1]).toMatchObject({ fromRow: null, toRow: null, childOne: false, optional: false });
    const ids = m.edges.map((e) => e.id);
    expect(new Set(ids).size).toBe(ids.length);
    expect(() => buildModel({} as SchemaGraph, { keysOnly: false })).not.toThrow();
    expect(buildModel({} as SchemaGraph, { keysOnly: false }).nodes).toEqual([]);
  });

  it("hostile_names_are_kept_verbatim", () => {
    const names = ["", "a\nb", "‮evil", "zero​width", "x".repeat(1_000_000), "__proto__", "constructor"];
    const g = graph(
      names.map((n) => table(n, [n, "id"], [n])),
      names.map((n) => link(n, [n], names[1], ["id"])),
    );
    const m = build(g);
    expect(m.nodes.map((n) => n.name)).toEqual(names);
    expect(m.nodes.map((n) => n.id)).toEqual(names);
    expect(m.edges).toHaveLength(names.length);
    expect(searchNodes(m, "EVIL")).toEqual(["‮evil"]);
    expect(describeNode(m, "__proto__").columns).toBe(2);
    expect(neighbourIds(m, "", 2).has("a\nb")).toBe(true);
  });

  it("is_deterministic_and_does_not_mutate_the_graph", () => {
    const g = graph(
      [table("b", ["id", "a_id"], ["id"]), table("a", ["id"], ["id"])],
      [link("b", ["a_id"], "a", ["id"]), link("b", ["a_id"], "z", ["id"], { refSchema: "s" })],
    );
    const before = JSON.stringify(g);
    expect(JSON.stringify(build(g))).toBe(JSON.stringify(build(JSON.parse(before))));
    expect(JSON.stringify(g)).toBe(before);
  });

  it("five_thousand_tables_and_twenty_thousand_edges_stay_fast", () => {
    const N = 5000;
    const tables = Array.from({ length: N }, (_, i) =>
      table(`t${i}`, ["id", "a", "b", "c", "d", "e"], ["id"]),
    );
    const links: GraphLink[] = [];
    for (let i = 0; i < 20000; i++) {
      const from = (i * 7919) % N;
      const to = (i * 104729 + 13) % N; // includes cycles and self links
      const col2 = ["a", "b", "c", "d", "e"][i % 5];
      links.push(link(`t${from}`, [col2], i % 11 === 0 ? `absent${i % 300}` : `t${to}`, ["id"], {
        name: `fk${i}`,
        refSchema: i % 13 === 0 ? "other" : null,
      }));
    }
    const g = graph(tables, links);
    // A busy machine slows everything alike: scale the 1 s budget by how slow a fixed loop is
    // (about 10 ms on an idle core), never below 1 s.
    const b0 = performance.now();
    let sink = 0;
    for (let i = 0; i < 1e7; i++) sink += i;
    const slowdown = Math.max(1, (performance.now() - b0 + (sink < 0 ? 1 : 0)) / 10);
    const t0 = performance.now();
    const m = build(g);
    const f = nodeSize(m.nodes[0], (t) => t.length * 7, { name: "b", row: "r" });
    const some = neighbourIds(m, "t0", 2);
    const sub = subModel(m, some);
    const found = searchNodes(m, "t49");
    const d = describeNode(m, "t0");
    const ms = performance.now() - t0;
    expect(m.edges.length).toBeGreaterThan(19000);
    expect(f.w).toBeGreaterThanOrEqual(MIN_W);
    expect(sub.nodes.length).toBe(some.size);
    expect(found.length).toBeGreaterThan(0);
    expect(d.columns).toBe(6);
    expect(ms).toBeLessThan(1000 * slowdown);
  });
});

describe("neighbours and sub models", () => {
  // a -> b -> c -> d, e -> b ; f alone
  const m = build(
    graph(
      ["a", "b", "c", "d", "e", "f"].map((n) => table(n, ["id", "r"], ["id"])),
      [
        link("a", ["r"], "b", ["id"]),
        link("b", ["r"], "c", ["id"]),
        link("c", ["r"], "d", ["id"]),
        link("e", ["r"], "b", ["id"]),
      ],
    ),
  );

  it("neighbours_depth_1_and_2_both_directions", () => {
    expect([...neighbourIds(m, "b", 1)].sort()).toEqual(["a", "b", "c", "e"]);
    expect([...neighbourIds(m, "b", 2)].sort()).toEqual(["a", "b", "c", "d", "e"]);
    expect([...neighbourIds(m, "f", 2)]).toEqual(["f"]);
    expect(neighbourIds(m, "unknown", 1).size).toBe(0);
  });

  it("sub_model_keeps_edges_between_kept_nodes", () => {
    const s = subModel(m, new Set(["a", "b", "d"]));
    expect(s.nodes.map((n) => n.id)).toEqual(["a", "b", "d"]);
    expect(s.edges.map((e) => [e.from, e.to])).toEqual([["a", "b"]]);
    expect(s.schema).toBe("public");
  });
});

describe("searchNodes", () => {
  it("search_ranks_prefix_then_substring_case_insensitive", () => {
    const m = build(
      graph(["user_roles", "Users", "app_user", "orders", "USER", "accounts"].map((n) => table(n, ["id"]))),
    );
    expect(searchNodes(m, "  user ")).toEqual(["USER", "Users", "user_roles", "app_user"]);
    expect(searchNodes(m, "zzz")).toEqual([]);
    expect(searchNodes(m, "")).toHaveLength(6);
  });
});

describe("nodeSize", () => {
  const fonts: DiagramFonts = { name: "bold", row: "row" };
  const measure = (t: string, f: string) => (f === "bold" ? t.length * 10 : t.length * 5);

  it("sizes_from_the_injected_measure", () => {
    const m = build(
      graph([
        table("tiny", ["a"]),
        table("wide", [col("a_very_long_column_name_here", false, "varchar(255)")], ["a_very_long_column_name_here"]),
        table("huge", [col("x".repeat(500))]),
        table("many", Array.from({ length: 50 }, (_, i) => `c${i}`)),
      ]),
    );
    const size = (id: string) => nodeSize(m.nodes.find((n) => n.id === id)!, measure, fonts);
    expect(size("tiny")).toEqual({ w: MIN_W, h: HEADER_H + ROW_H });
    expect(size("huge").w).toBe(MAX_W);
    const wideRow = "a_very_long_column_name_here  varchar(255)  PK";
    expect(size("wide").w).toBe(Math.min(MAX_W, Math.max(MIN_W, wideRow.length * 5 + 2 * PAD_X)));
    expect(size("many").h).toBe(HEADER_H + ROW_H * (MAX_ROWS + 1));
  });

  it("survives_a_bad_measure", () => {
    const m = build(graph([table("t", ["a"])]));
    for (const bad of [() => NaN, () => -5, () => Infinity, () => { throw new Error("x"); }]) {
      expect(nodeSize(m.nodes[0], bad, fonts)).toEqual({ w: MIN_W, h: HEADER_H + ROW_H });
    }
  });
});

describe("describeNode", () => {
  it("describe_lists_references_both_ways", () => {
    const m = build(
      graph(
        [table("a", ["id", "b1", "b2", "c1"], ["id"]), table("b", ["id", "a1"], ["id"]), table("c", ["id"], ["id"])],
        [
          link("a", ["b1"], "b", ["id"]),
          link("a", ["b2"], "b", ["id"]),
          link("a", ["c1"], "c", ["id"]),
          link("b", ["a1"], "a", ["id"]),
          link("a", ["c1"], "ghost", ["id"], { refSchema: "s" }),
        ],
      ),
    );
    expect(describeNode(m, "a")).toEqual({
      columns: 4,
      references: ["b", "c", "s.ghost"],
      referencedBy: ["b"],
    });
    expect(describeNode(m, "b").referencedBy).toEqual(["a"]);
    expect(describeNode(m, "nope")).toEqual({ columns: 0, references: [], referencedBy: [] });
  });
});
