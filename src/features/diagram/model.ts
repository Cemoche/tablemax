// The diagram's model: pure, total and deterministic functions over a `SchemaGraph`.
//
// The graph comes from a database and is untrusted: tables and links may be absent, repeated,
// self-referencing, composite, cyclic; names may be empty, huge, contain newlines, RTL or
// zero-width characters. Nothing here throws, nothing loops without bound, every pass is
// linear or n log n, and the same input always gives the same output in the same order.
// Names are never truncated or normalised (display is the scene's job); a table's identity is
// its exact (schema, name), never a label.

import { nameMatches } from "../../lib/nameMatch";
import type { GraphColumn, GraphLink, GraphTable, SchemaGraph } from "../../lib/types";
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
  name: string;
  columns: GraphColumn[];
  pk: Set<string>;
  fk: Set<string>;
  /** Column name -> nullable (the first column of that name wins). */
  nullable: Map<string, boolean>;
  /** Signatures of the primary key and of the unique keys. */
  unique: Set<string>;
}

const strings = (v: unknown): string[] =>
  Array.isArray(v) ? v.filter((x): x is string => typeof x === "string") : [];

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null;

/**
 * One `table` node per table, one `external` node per table of another schema that is
 * referenced, one `missing` node per absent target of the same schema, one edge per distinct link
 * whose referencing table is in the graph. The result does not depend on the order of the
 * graph's tables or links: nodes are by name (tables, then ghosts by kind, schema, name), edges
 * by (from, name, columns, to, refColumns); of tables sharing a name the smallest by JSON text
 * is kept; malformed entries are skipped.
 *
 * Rows: the columns in definition order, `pk` / `fk` flagged. Past `MAX_ROWS` columns, the first
 * `MAX_ROWS` then the following key columns; `moreRows` counts the others. With `keysOnly`, only
 * the `pk` / `fk` columns, and `moreRows` counts the columns left out (so it is the true total).
 */
export function buildModel(g: SchemaGraph, opts: { keysOnly: boolean }): DiagramModel {
  const steps = modelSteps(g, opts, Infinity);
  for (;;) {
    const r = steps.next();
    if (r.done) return r.value;
  }
}

/**
 * Work units of `buildModel` done between two pauses of `modelSteps` (#800): one per table
 * and per column read, two per link read, one per link in the ghosts pass and `LINK_WEIGHT`
 * in the edges pass, then the sort's. At the caps (2,000 tables of 49 columns, 50,000 links) a slice
 * is a few milliseconds.
 */
export const MODEL_SLICE = 8192;

/** Units of one link in the edges pass (several JSON texts each: measured ~6 times a column). */
const LINK_WEIGHT = 6;

/**
 * `buildModel` as steps: the same passes in the same order, paused (`yield`, the units done
 * so far) after every `slice` work units, so a caller can give the UI a turn between two
 * slices (`buildModelSliced`). Its result is `buildModel`'s: the sync build drains it.
 */
export function* modelSteps(
  g: SchemaGraph,
  opts: { keysOnly: boolean },
  slice: number = MODEL_SLICE,
): Generator<number, DiagramModel, void> {
  const pace = new Pace(slice);
  const rawTables: unknown[] = Array.isArray(g?.tables) ? g.tables : [];
  const rawLinks: unknown[] = Array.isArray(g?.links) ? g.links : [];
  const schema = typeof g?.schema === "string" ? g.schema : "";
  const keysOnly = opts?.keysOnly === true;

  // Tables by exact name; a repeated name keeps the smallest by JSON text (order-independent).
  const picked = new Map<string, GraphTable[]>();
  for (const t of rawTables) {
    if (pace.add(1)) yield pace.units;
    if (!isObject(t) || typeof t.name !== "string") continue;
    const list = picked.get(t.name);
    if (list) list.push(t as unknown as GraphTable);
    else picked.set(t.name, [t as unknown as GraphTable]);
  }
  const names = Array.from(picked.keys()).sort(compare);
  const infos = new Map<string, TableInfo>();
  for (const name of names) {
    const list = picked.get(name) as GraphTable[];
    let table = list[0];
    if (list.length > 1) {
      let best = JSON.stringify(table);
      for (const other of list.slice(1)) {
        const text = JSON.stringify(other);
        if (text < best) {
          best = text;
          table = other;
        }
      }
    }
    const columns = (Array.isArray(table.columns) ? table.columns : []).filter(
      (c): c is GraphColumn => isObject(c) && typeof c.name === "string",
    );
    const nullable = new Map<string, boolean>();
    for (const c of columns) if (!nullable.has(c.name)) nullable.set(c.name, c.nullable === true);
    const primaryKey = strings(table.primaryKey);
    const unique = new Set<string>();
    if (primaryKey.length > 0) unique.add(keySignature(primaryKey));
    for (const key of Array.isArray(table.uniqueKeys) ? table.uniqueKeys : []) {
      const k = strings(key);
      if (k.length > 0) unique.add(keySignature(k));
    }
    infos.set(name, { name, columns, pk: new Set(primaryKey), fk: new Set(), nullable, unique });
    if (pace.add(1 + columns.length)) yield pace.units;
  }

  // Links whose referencing table is in the graph; their foreign key columns.
  interface Cleaned {
    link: GraphLink;
    columns: string[];
    refColumns: string[];
    refTable: string;
    /** Referenced schema when it is another one, else null. */
    other: string | null;
  }
  const cleaned: Cleaned[] = [];
  for (const l of rawLinks) {
    if (pace.add(2)) yield pace.units;
    if (!isObject(l) || typeof l.table !== "string") continue;
    const info = infos.get(l.table);
    if (!info) continue;
    const link = l as unknown as GraphLink;
    const columns = strings(link.columns);
    for (const c of columns) info.fk.add(c);
    const refSchema = typeof link.refSchema === "string" ? link.refSchema : null;
    cleaned.push({
      link,
      columns,
      refColumns: strings(link.refColumns),
      refTable: typeof link.refTable === "string" ? link.refTable : "",
      other: refSchema === null || refSchema === schema ? null : refSchema,
    });
  }

  // Table nodes, by name.
  const nodes: DiagramNode[] = [];
  const shown = new Map<string, Set<string>>(); // node id -> names of the rows it shows
  const usedIds = new Set<string>();
  for (const name of names) {
    const info = infos.get(name) as TableInfo;
    const rows: DiagramRow[] = [];
    let more = 0;
    for (let i = 0; i < info.columns.length; i++) {
      const c = info.columns[i];
      const pk = info.pk.has(c.name);
      const fk = info.fk.has(c.name);
      const key = pk || fk;
      if ((keysOnly || i >= MAX_ROWS) && !key) {
        more++;
        continue;
      }
      rows.push({ name: c.name, type: String(c.typeName ?? ""), pk, fk, nullable: c.nullable === true });
    }
    nodes.push({ id: name, kind: "table", schema, name, rows, moreRows: more });
    shown.set(name, new Set(rows.map((r) => r.name)));
    usedIds.add(name);
    if (pace.add(1 + info.columns.length)) yield pace.units;
  }

  // Ghost nodes, created in sorted order so that their ids do not depend on the links' order.
  // The ids encode (schema, name) unambiguously (JSON text), with `#n` only against real tables.
  const wanted: { kind: "external" | "missing"; schema: string; name: string }[] = [];
  const seenGhost = new Set<string>();
  for (const c of cleaned) {
    if (pace.add(1)) yield pace.units;
    const exists = c.other === null && infos.has(c.refTable);
    if (exists) continue;
    const kind = c.other === null ? "missing" : "external";
    const gs = c.other === null ? schema : c.other;
    const key = JSON.stringify([kind, gs, c.refTable]);
    if (seenGhost.has(key)) continue;
    seenGhost.add(key);
    wanted.push({ kind, schema: gs, name: c.refTable });
  }
  wanted.sort(
    (a, b) => compare(a.kind, b.kind) || compare(a.schema, b.schema) || compare(a.name, b.name),
  );
  const ghostIds = new Map<string, string>();
  for (const w of wanted) {
    const base =
      w.kind === "missing"
        ? `missing:${JSON.stringify(w.name)}`
        : `ext:${JSON.stringify([w.schema, w.name])}`;
    let id = base;
    for (let n = 2; usedIds.has(id); n++) id = `${base}#${n}`;
    usedIds.add(id);
    ghostIds.set(JSON.stringify([w.kind, w.schema, w.name]), id);
    nodes.push({ id, kind: w.kind, schema: w.schema, name: w.name, rows: [], moreRows: 0 });
  }

  // Edges, distinct, sorted; the id is the text of the fields that make a link distinct.
  interface Pending {
    edge: DiagramEdge;
    cols: string;
    refs: string;
  }
  const pending: Pending[] = [];
  const seen = new Set<string>();
  for (const c of cleaned) {
    // The costliest pass per link: its key, its texts, its key signature.
    if (pace.add(LINK_WEIGHT)) yield pace.units;
    const link = c.link;
    const from = link.table;
    const to =
      c.other === null && infos.has(c.refTable)
        ? c.refTable
        : (ghostIds.get(
            JSON.stringify([c.other === null ? "missing" : "external", c.other ?? schema, c.refTable]),
          ) as string);
    const name = typeof link.name === "string" ? link.name : "";
    const onUpdate = typeof link.onUpdate === "string" ? link.onUpdate : "";
    const onDelete = typeof link.onDelete === "string" ? link.onDelete : "";
    const cols = JSON.stringify(c.columns);
    const refs = JSON.stringify(c.refColumns);
    const key = JSON.stringify([from, name, cols, to, refs, onUpdate, onDelete]);
    if (seen.has(key)) continue;
    seen.add(key);

    const info = infos.get(from) as TableInfo;
    const first = c.columns[0];
    const firstRef = c.refColumns[0];
    pending.push({
      cols,
      refs,
      edge: {
        id: `edge:${key}`,
        name,
        from,
        fromRow: first !== undefined && shown.get(from)?.has(first) ? first : null,
        to,
        toRow: firstRef !== undefined && shown.get(to)?.has(firstRef) ? firstRef : null,
        columns: c.columns,
        refColumns: c.refColumns,
        childOne: c.columns.length > 0 && info.unique.has(keySignature(c.columns)),
        optional: c.columns.some((x) => info.nullable.get(x) === true),
        self: to === from,
        onUpdate,
        onDelete,
      },
    });
  }
  const sorted = yield* sortSteps(
    pending,
    (a, b) =>
      compare(a.edge.from, b.edge.from) ||
      compare(a.edge.name, b.edge.name) ||
      compare(a.cols, b.cols) ||
      compare(a.edge.to, b.edge.to) ||
      compare(a.refs, b.refs) ||
      compare(a.edge.onUpdate, b.edge.onUpdate) ||
      compare(a.edge.onDelete, b.edge.onDelete),
    pace,
  );

  return { schema, nodes, edges: sorted.map((p) => p.edge) };
}

/** Counts work units and says when a slice of them is done. */
class Pace {
  units = 0;
  private mark: number;
  private readonly slice: number;
  constructor(slice: number) {
    this.slice = slice;
    this.mark = slice;
  }
  /** Adds `n` units; true when a slice is complete (the caller pauses). */
  add(n: number): boolean {
    this.units += n;
    if (this.units < this.mark) return false;
    this.mark = this.units + this.slice;
    return true;
  }
}

/** Elements sorted by one `Array.prototype.sort` call in `sortSteps`. */
const SORT_RUN = 1024;

/**
 * `items` sorted by `cmp`, the same as a stable `Array.prototype.sort` (which the language
 * requires): runs of `SORT_RUN` sorted in place, then merged two by two, the left one first
 * on ties, so the order of equal items is kept. Pauses like `modelSteps` (one unit per item
 * per pass, `SORT_RUN`'s log for a run's sort). `items` itself is left in an unspecified order.
 */
function* sortSteps<T>(items: T[], cmp: (a: T, b: T) => number, pace: Pace): Generator<number, T[], void> {
  const n = items.length;
  for (let start = 0; start < n; start += SORT_RUN) {
    const end = Math.min(n, start + SORT_RUN);
    const run = items.slice(start, end).sort(cmp);
    for (let i = 0; i < run.length; i++) items[start + i] = run[i];
    if (pace.add((end - start) * 10)) yield pace.units;
  }
  let from = items;
  let to: T[] = new Array<T>(n);
  for (let width = SORT_RUN; width < n; width *= 2) {
    for (let lo = 0; lo < n; lo += 2 * width) {
      const mid = Math.min(n, lo + width);
      const hi = Math.min(n, lo + 2 * width);
      let i = lo;
      let j = mid;
      let k = lo;
      while (i < mid && j < hi) {
        to[k++] = cmp(from[j], from[i]) < 0 ? from[j++] : from[i++];
        if ((k & 255) === 0 && pace.add(256)) yield pace.units;
      }
      while (i < mid) to[k++] = from[i++];
      while (j < hi) to[k++] = from[j++];
    }
    const t = from;
    from = to;
    to = t;
  }
  return from;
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
 * Node ids matching `query` by the sidebar filter's rule (`nameMatches`: trimmed, lowercased,
 * no other folding): first the names that start with it, then the names that contain it; each
 * group by name (then id). An empty query matches every node.
 */
export function searchNodes(m: DiagramModel, query: string): string[] {
  const q = String(query ?? "").trim().toLowerCase();
  const starts: DiagramNode[] = [];
  const contains: DiagramNode[] = [];
  for (const n of m.nodes) {
    if (nameMatches(n.name, q, "startsWith")) starts.push(n);
    else if (nameMatches(n.name, q, "contains")) contains.push(n);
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
