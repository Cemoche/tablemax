// Find, relationships and the neighbours view (plan 2026-12-08 ER diagrams, Task 11): what the
// toolbar's find field, the "Tables" panel and the neighbours view ask of a model, memoised on
// the model object. A keystroke reads the table names (never the links) and builds no model;
// the links are indexed once per model; a neighbours view is built once per focus and depth.

import { searchNodes, subModel } from "./model";
import type { GraphTable, SchemaGraph } from "../../lib/types";
import type { DiagramEdge, DiagramModel, DiagramNode } from "./types";

export interface Matches {
  /** Ids in the find order (every node for an empty query). */
  ids: string[];
  /** What the canvas marks: the matches, none for an empty query. */
  set: ReadonlySet<string>;
}

const NONE: ReadonlySet<string> = new Set();
const lastMatches = new WeakMap<DiagramModel, { query: string; matches: Matches }>();

/** `searchNodes` for the find field, kept for the model's last query. */
export function matchesOf(model: DiagramModel, query: string): Matches {
  const q = query.trim().toLowerCase();
  const last = lastMatches.get(model);
  if (last && last.query === q) return last.matches;
  const ids = searchNodes(model, q);
  const matches: Matches = { ids, set: q === "" ? NONE : new Set(ids) };
  lastMatches.set(model, { query: q, matches });
  return matches;
}

export interface Relations {
  /** The links this table holds, in the model's order (deterministic). */
  references: DiagramEdge[];
  /** The links that point at it. */
  referencedBy: DiagramEdge[];
}

const EMPTY: Relations = { references: [], referencedBy: [] };
const relationIndex = new WeakMap<DiagramModel, Map<string, Relations>>();

/** A table's links both ways: the model's links are indexed once, on the first look. */
export function relationsOf(model: DiagramModel, id: string): Relations {
  let index = relationIndex.get(model);
  if (!index) {
    index = new Map();
    const of = (key: string) => {
      let r = index!.get(key);
      if (!r) {
        r = { references: [], referencedBy: [] };
        index!.set(key, r);
      }
      return r;
    };
    for (const e of model.edges) {
      of(e.from).references.push(e);
      of(e.to).referencedBy.push(e);
    }
    relationIndex.set(model, index);
  }
  return index.get(id) ?? EMPTY;
}

/** Neighbours views kept per model: a few, the last ones asked for. */
const MAX_KEPT = 8;
const neighbourViews = new WeakMap<DiagramModel, Map<string, DiagramModel>>();

/**
 * `focus` and the tables `depth` links away from it, as a model of their own (the same object
 * for the same model, focus and depth, so its layout is found again); null when the model
 * does not have `focus`.
 */
export function neighbourModel(model: DiagramModel, focus: string, depth: 1 | 2): DiagramModel | null {
  let kept = neighbourViews.get(model);
  const key = `${depth}\n${focus}`;
  const hit = kept?.get(key);
  if (hit) return hit;
  // Walked on the links' index (made once per model), both ways.
  if (!model.nodes.some((n) => n.id === focus)) return null;
  const ids = new Set([focus]);
  let frontier = [focus];
  for (let d = 0; d < depth && frontier.length > 0; d++) {
    const next: string[] = [];
    for (const id of frontier) {
      const r = relationsOf(model, id);
      for (const e of r.references) if (!ids.has(e.to)) (ids.add(e.to), next.push(e.to));
      for (const e of r.referencedBy) if (!ids.has(e.from)) (ids.add(e.from), next.push(e.from));
    }
    frontier = next;
  }
  const sub = subModel(model, ids);
  if (!kept) {
    kept = new Map();
    neighbourViews.set(model, kept);
  }
  if (kept.size >= MAX_KEPT) kept.delete(kept.keys().next().value as string);
  kept.set(key, sub);
  return sub;
}

const nodeMaps = new WeakMap<DiagramModel, Map<string, DiagramNode>>();

/** The model's nodes by id (made once per model). */
export function nodesById(model: DiagramModel): Map<string, DiagramNode> {
  let map = nodeMaps.get(model);
  if (!map) {
    map = new Map(model.nodes.map((n) => [n.id, n]));
    nodeMaps.set(model, map);
  }
  return map;
}

export interface TableColumns {
  table: GraphTable;
  /** Columns of the primary key, and of a foreign key. */
  pk: ReadonlySet<string>;
  fk: ReadonlySet<string>;
}

const graphTables = new WeakMap<SchemaGraph, Map<string, TableColumns>>();

/**
 * A table of the read as the graph has it: every column (not only those a box draws: no cap,
 * whatever "Keys only" says), with its key columns. Undefined for a table the read does not have.
 */
export function tableColumns(graph: SchemaGraph, name: string): TableColumns | undefined {
  let map = graphTables.get(graph);
  if (!map) {
    map = new Map();
    const fks = new Map<string, Set<string>>();
    for (const l of graph.links) {
      let set = fks.get(l.table);
      if (!set) fks.set(l.table, (set = new Set()));
      for (const c of l.columns) set.add(c);
    }
    for (const t of graph.tables) {
      if (!map.has(t.name)) map.set(t.name, { table: t, pk: new Set(t.primaryKey), fk: fks.get(t.name) ?? new Set() });
    }
    graphTables.set(graph, map);
  }
  return map.get(name);
}
