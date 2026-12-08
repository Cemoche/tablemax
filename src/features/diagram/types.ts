// The diagram's own model: what the layout, the scene and the drawing work on, built from
// a `SchemaGraph` (src/lib/types.ts).

export interface Point {
  x: number;
  y: number;
}

export interface Size {
  w: number;
  h: number;
}

export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** What the screen shows: the world point at its top left corner, and the scale. */
export interface Viewport {
  x: number;
  y: number;
  zoom: number;
}

/** One column row of a table box. */
export interface DiagramRow {
  name: string;
  type: string;
  /** Part of the primary key. */
  pk: boolean;
  /** Part of a foreign key. */
  fk: boolean;
  nullable: boolean;
}

/** A table of the schema, a table of another schema, or a referenced table that is absent. */
export type NodeKind = "table" | "external" | "missing";

export interface DiagramNode {
  /** The table name; `ext:<schema>.<name>` for a table of another schema; `missing:<name>`. */
  id: string;
  kind: NodeKind;
  schema: string;
  name: string;
  rows: DiagramRow[];
  /** Columns left out of `rows` (past `MAX_ROWS`). */
  moreRows: number;
}

/** A foreign key, from the referencing table to the referenced one. */
export interface DiagramEdge {
  id: string;
  name: string;
  /** Id of the table that references. */
  from: string;
  /** The row the line leaves from; null when it is not shown. */
  fromRow: string | null;
  /** Id of the referenced table. */
  to: string;
  toRow: string | null;
  columns: string[];
  refColumns: string[];
  /** At most one referencing row per referenced row (1:1). */
  childOne: boolean;
  /** The referencing columns may be null (0..1 on the referenced side). */
  optional: boolean;
  /** The table references itself. */
  self: boolean;
  onUpdate: string;
  onDelete: string;
}

export interface DiagramModel {
  schema: string;
  nodes: DiagramNode[];
  edges: DiagramEdge[];
}
