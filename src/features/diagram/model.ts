// The diagram's model: pure, total and deterministic functions over a `SchemaGraph`.
//
// The graph comes from a database and is untrusted: tables and links may be absent, repeated,
// self-referencing, composite, cyclic; names may be empty, huge, contain newlines, RTL or
// zero-width characters. Nothing here throws, nothing loops without bound, every pass is
// linear or n log n, and the same input always gives the same output in the same order.
// Names are never truncated or normalised (display is the scene's job); a table's identity is
// its exact (schema, name), never a label.

import type { GraphLink, GraphTable, SchemaGraph } from "../../lib/types";
import { HEADER_H, MAX_ROWS, MAX_W, MIN_W, PAD_X, ROW_H } from "./metrics";
import type { DiagramEdge, DiagramModel, DiagramNode, DiagramRow, Size } from "./types";

/** Code unit order: the same on every machine and locale (never `localeCompare`). */
function compare(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

/** Key sets as canonical strings: the sorted, duplicate-free columns of a key. */
function keySignature(columns: readonly string[]): string {
  return JSON.stringify(Array.from(new Set(columns)).sort(compare));
}

interface TableInfo {
  table: GraphTable;
  pk: Set<string>;
  fk: Set<string>;
  /** Column name -> nullable (the first column of that name wins). */
  nullable: Map<string, boolean>;
  /** Signatures of the primary key and of the unique keys. */
  unique: Set<string>;
}

/** Ghost nodes are collected while the edges resolve, then ordered. */
interface Ghost {
  node: DiagramNode;
}

/**
 * One `table` node per table (the first of a repeated name), one `external` node per table of
 * another schema that is referenced, one `missing` node per absent target of the same schema,
 * one edge per distinct link whose referencing table is in the graph.
 *
 * Rows: the columns in definition order, `pk` / `fk` flagged. Past `MAX_ROWS` columns, the first
 * `MAX_ROWS` then the following key columns; `moreRows` counts the others. With `keysOnly`, only
 * the `pk` / `fk` columns (so `moreRows` is 0: nothing is "more", the rest is filtered out).
 */
export function buildModel(g: SchemaGraph, opts: { keysOnly: boolean }): DiagramModel {
  const tables = Array.isArray(g?.tables) ? g.tables : [];
  const links = Array.isArray(g?.links) ? g.links : [];
  const schema = typeof g?.schema === "string" ? g.schema : "";
  const keysOnly = opts?.keysOnly === true;

  const infos = new Map<string, TableInfo>();
  for (const table of tables) {
    if (!table || typeof table.name !== "string" || infos.has(table.name)) continue;
    const columns = Array.isArray(table.columns) ? table.columns : [];
    const nullable = new Map<string, boolean>();
    for (const c of columns) if (!nullable.has(c.name)) nullable.set(c.name, c.nullable === true);
    const primaryKey = Array.isArray(table.primaryKey) ? table.primaryKey : [];
    const unique = new Set<string>();
    if (primaryKey.length > 0) unique.add(keySignature(primaryKey));
    for (const key of Array.isArray(table.uniqueKeys) ? table.uniqueKeys : []) {
      if (Array.isArray(key) && key.length > 0) unique.add(keySignature(key));
    }
    infos.set(table.name, { table, pk: new Set(primaryKey), fk: new Set(), nullable, unique });
  }

  // Foreign key columns, per referencing table.
  const usable: GraphLink[] = [];
  for (const link of links) {
    const info = link && typeof link.table === "string" ? infos.get(link.table) : undefined;
    if (!info) continue;
    usable.push(link);
    for (const c of Array.isArray(link.columns) ? link.columns : []) info.fk.add(c);
  }

  // Nodes: the tables, in the graph's order.
  const nodes: DiagramNode[] = [];
  const shown = new Map<string, Set<string>>(); // node id -> names of the rows it shows
  const usedIds = new Set<string>();
  for (const [name, info] of infos) {
    const rows: DiagramRow[] = [];
    let more = 0;
    const columns = Array.isArray(info.table.columns) ? info.table.columns : [];
    for (let i = 0; i < columns.length; i++) {
      const c = columns[i];
      const pk = info.pk.has(c.name);
      const fk = info.fk.has(c.name);
      const key = pk || fk;
      if (keysOnly && !key) continue;
      if (i >= MAX_ROWS && !key) {
        more++;
        continue;
      }
      rows.push({ name: c.name, type: c.typeName, pk, fk, nullable: c.nullable === true });
    }
    nodes.push({ id: name, kind: "table", schema, name, rows, moreRows: more });
    shown.set(name, new Set(rows.map((r) => r.name)));
    usedIds.add(name);
  }

  // Ghost nodes, created the first time a link needs them.
  const ghosts: Ghost[] = [];
  const missingIds = new Map<string, string>();
  const externalIds = new Map<string, Map<string, string>>();
  const freeId = (wanted: string): string => {
    let id = wanted;
    for (let n = 2; usedIds.has(id); n++) id = `${wanted}#${n}`;
    usedIds.add(id);
    return id;
  };
  const missingNode = (name: string): string => {
    let id = missingIds.get(name);
    if (id === undefined) {
      id = freeId(`missing:${name}`);
      missingIds.set(name, id);
      ghosts.push({ node: { id, kind: "missing", schema, name, rows: [], moreRows: 0 } });
    }
    return id;
  };
  const externalNode = (refSchema: string, name: string): string => {
    let bySchema = externalIds.get(refSchema);
    if (!bySchema) externalIds.set(refSchema, (bySchema = new Map()));
    let id = bySchema.get(name);
    if (id === undefined) {
      id = freeId(`ext:${refSchema}.${name}`);
      bySchema.set(name, id);
      ghosts.push({ node: { id, kind: "external", schema: refSchema, name, rows: [], moreRows: 0 } });
    }
    return id;
  };

  const edges: DiagramEdge[] = [];
  const seen = new Set<string>();
  usable.forEach((link) => {
    const columns = Array.isArray(link.columns) ? link.columns : [];
    const refColumns = Array.isArray(link.refColumns) ? link.refColumns : [];
    const refTable = typeof link.refTable === "string" ? link.refTable : "";
    const sameSchema = link.refSchema == null || link.refSchema === schema;
    let to: string;
    if (sameSchema) to = infos.has(refTable) ? refTable : missingNode(refTable);
    else to = externalNode(link.refSchema as string, refTable);

    const dupKey = JSON.stringify([link.table, link.name, columns, to, refColumns]);
    if (seen.has(dupKey)) return;
    seen.add(dupKey);

    const info = infos.get(link.table) as TableInfo;
    const first = columns.length > 0 ? columns[0] : undefined;
    const firstRef = refColumns.length > 0 ? refColumns[0] : undefined;
    edges.push({
      id: `edge:${edges.length}`,
      name: link.name,
      from: link.table,
      fromRow: first !== undefined && shown.get(link.table)?.has(first) ? first : null,
      to,
      toRow: firstRef !== undefined && shown.get(to)?.has(firstRef) ? firstRef : null,
      columns,
      refColumns,
      childOne: columns.length > 0 && info.unique.has(keySignature(columns)),
      optional: columns.some((c) => info.nullable.get(c) === true),
      self: to === link.table,
      onUpdate: link.onUpdate,
      onDelete: link.onDelete,
    });
  });

  ghosts.sort(
    (a, b) =>
      compare(a.node.kind, b.node.kind) ||
      compare(a.node.schema, b.node.schema) ||
      compare(a.node.name, b.node.name),
  );
  for (const g2 of ghosts) nodes.push(g2.node);

  return { schema, nodes, edges };
}

/** The node itself and what it touches, in both directions, up to `depth` links away. */
export function neighbourIds(m: DiagramModel, focus: string, depth: 1 | 2): Set<string> {
  const known = new Set<string>();
  for (const n of m.nodes) known.add(n.id);
  const out = new Set<string>();
  if (!known.has(focus)) return out;
  const adjacent = new Map<string, string[]>();
  const link = (a: string, b: string) => {
    const list = adjacent.get(a);
    if (list) list.push(b);
    else adjacent.set(a, [b]);
  };
  for (const e of m.edges) {
    link(e.from, e.to);
    link(e.to, e.from);
  }
  out.add(focus);
  let frontier = [focus];
  const rounds = depth >= 2 ? 2 : 1;
  for (let d = 0; d < rounds && frontier.length > 0; d++) {
    const next: string[] = [];
    for (const id of frontier) {
      for (const other of adjacent.get(id) ?? []) {
        if (!out.has(other) && known.has(other)) {
          out.add(other);
          next.push(other);
        }
      }
    }
    frontier = next;
  }
  return out;
}

/** The nodes in `ids` (in their order) and the edges whose two ends are both kept. */
export function subModel(m: DiagramModel, ids: ReadonlySet<string>): DiagramModel {
  return {
    schema: m.schema,
    nodes: m.nodes.filter((n) => ids.has(n.id)),
    edges: m.edges.filter((e) => ids.has(e.from) && ids.has(e.to)),
  };
}

/**
 * Node ids matching `query` (case-insensitive, trimmed): first the names that start with it, then
 * the names that contain it; each group by name (then id). An empty query matches every node.
 */
export function searchNodes(m: DiagramModel, query: string): string[] {
  const q = String(query ?? "").trim().toLowerCase();
  const starts: DiagramNode[] = [];
  const contains: DiagramNode[] = [];
  for (const n of m.nodes) {
    const name = n.name.toLowerCase();
    if (name.startsWith(q)) starts.push(n);
    else if (name.includes(q)) contains.push(n);
  }
  const byName = (a: DiagramNode, b: DiagramNode) => compare(a.name, b.name) || compare(a.id, b.id);
  return [...starts.sort(byName), ...contains.sort(byName)].map((n) => n.id);
}

export type Measure = (text: string, font: string) => number;

export interface DiagramFonts {
  name: string;
  row: string;
}

/** Longest text handed to `measure`: a box never gets wider than `MAX_W` anyway. */
const MEASURE_LIMIT = 2048;

function measured(measure: Measure, text: string, font: string): number {
  try {
    const w = measure(text.length > MEASURE_LIMIT ? text.slice(0, MEASURE_LIMIT) : text, font);
    return Number.isFinite(w) && w > 0 ? w : 0;
  } catch {
    return 0;
  }
}

/** The header text: a table of another schema is qualified. */
function displayName(n: DiagramNode): string {
  return n.kind === "external" ? `${n.schema}.${n.name}` : n.name;
}

/**
 * Width: the widest of the header and of the "name type badges" rows, plus `2 * PAD_X`, within
 * `[MIN_W, MAX_W]`. Height: the header plus one row per row, plus one for the "more" row.
 */
export function nodeSize(n: DiagramNode, measure: Measure, fonts: DiagramFonts): Size {
  let widest = measured(measure, displayName(n), fonts.name);
  for (const r of n.rows) {
    const text = `${r.name}  ${r.type}${r.pk ? "  PK" : ""}${r.fk ? "  FK" : ""}`;
    const w = measured(measure, text, fonts.row);
    if (w > widest) widest = w;
  }
  const w = Math.min(MAX_W, Math.max(MIN_W, Math.ceil(widest + 2 * PAD_X)));
  return { w, h: HEADER_H + ROW_H * (n.rows.length + (n.moreRows > 0 ? 1 : 0)) };
}

/** What a table holds and links to, in words: names sorted, without repeats. */
export function describeNode(
  m: DiagramModel,
  id: string,
): { columns: number; references: string[]; referencedBy: string[] } {
  const byId = new Map<string, DiagramNode>();
  for (const n of m.nodes) byId.set(n.id, n);
  const node = byId.get(id);
  const references = new Set<string>();
  const referencedBy = new Set<string>();
  for (const e of m.edges) {
    if (e.from === id) {
      const other = byId.get(e.to);
      if (other) references.add(displayName(other));
    }
    if (e.to === id) {
      const other = byId.get(e.from);
      if (other) referencedBy.add(displayName(other));
    }
  }
  return {
    columns: node ? node.rows.length + node.moreRows : 0,
    references: Array.from(references).sort(compare),
    referencedBy: Array.from(referencedBy).sort(compare),
  };
}
