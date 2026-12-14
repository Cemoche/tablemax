// A table's pending structure changes (plan 2026-12-08, structure editing): pure functions
// over an immutable draft, which the pending changes store keeps per table tab. The draft
// holds what the user changed, never SQL: the backend plans the statements from the
// `AlterOp`s of `draftEntries` (spec D4).
import { dict, hasKey } from "../../lib/records";
import type {
  AlterOp,
  ColumnDefault,
  ColumnInfo,
  ColumnPatch,
  Dialect,
  NewColumn,
  NewIndex,
  TableInfo,
} from "../../lib/types";

export interface AddedColumn {
  tempId: string;
  column: NewColumn;
}

export interface AddedIndex {
  tempId: string;
  index: NewIndex;
  /** The user typed the name: it is no longer proposed from the columns. */
  nameTouched: boolean;
}

export interface StructureDraft {
  /**
   * Changes to existing columns by their name as loaded (null prototype: a column may be
   * named `__proto__`); only the attributes that differ from the loaded column.
   */
  columns: Record<string, ColumnPatch>;
  addedColumns: AddedColumn[];
  /** Existing columns to drop, by name (null prototype). */
  droppedColumns: Record<string, true>;
  addedIndexes: AddedIndex[];
  /** Existing indexes to drop, by name (null prototype). */
  droppedIndexes: Record<string, true>;
  /** The table's new name, null when it keeps its own. */
  rename: string | null;
}

export const EMPTY_DRAFT: StructureDraft = Object.freeze({
  columns: Object.freeze(dict<ColumnPatch>()),
  addedColumns: [],
  droppedColumns: Object.freeze(dict<true>()),
  addedIndexes: [],
  droppedIndexes: Object.freeze(dict<true>()),
  rename: null,
});

/**
 * One change of the draft and the operation sent for it. Ids: `alterColumn:<name>`,
 * `addColumn:<tempId>`, `dropColumn:<name>`, `addIndex:<tempId>`, `dropIndex:<name>`,
 * `renameTable` (none of them clashes with the row changes' `update:` / `insert:` /
 * `delete:` ids).
 */
export interface StructureEntry {
  id: string;
  op: AlterOp;
}

const ENTRY_KINDS = new Set(["alterColumn", "addColumn", "dropColumn", "addIndex", "dropIndex", "renameTable"]);

const splitId = (id: string) => {
  const sep = id.indexOf(":");
  return sep < 0 ? { kind: id, ref: "" } : { kind: id.slice(0, sep), ref: id.slice(sep + 1) };
};

/** `id` names a structure change (else it is a row change's). */
export function isStructureEntryId(id: string): boolean {
  return ENTRY_KINDS.has(splitId(id).kind);
}

/**
 * The type a new column gets, per dialect (the user changes it before committing; a
 * suggestion, like its `column_<n>` name).
 */
export const NEW_COLUMN_TYPE: Record<Dialect, string> = {
  // SQL Server's structure is read-only for now (`STRUCTURE_EDITING`): not offered yet.
  sqlServer: "nvarchar(255)",
  postgres: "text",
  mySql: "varchar(255)",
  sqlite: "TEXT",
  // ClickHouse's structure is read-only for now (`STRUCTURE_EDITING`): not offered.
  clickHouse: "String",
};

/**
 * The changes in the order they are sent: dropped indexes, dropped columns, changed
 * columns, added columns, added indexes, the table's rename. An index dropped before the
 * column it covers, an index added after the columns it names.
 */
export function draftEntries(d: StructureDraft): StructureEntry[] {
  return [
    ...Object.keys(d.droppedIndexes).map((name) => ({ id: `dropIndex:${name}`, op: { kind: "dropIndex", name } as AlterOp })),
    ...Object.keys(d.droppedColumns).map((name) => ({ id: `dropColumn:${name}`, op: { kind: "dropColumn", name } as AlterOp })),
    ...Object.entries(d.columns).map(([name, patch]) => ({
      id: `alterColumn:${name}`,
      op: { kind: "alterColumn", name, patch: { ...patch } } as AlterOp,
    })),
    ...d.addedColumns.map((a) => ({ id: `addColumn:${a.tempId}`, op: { kind: "addColumn", column: { ...a.column } } as AlterOp })),
    ...d.addedIndexes.map((a) => ({
      id: `addIndex:${a.tempId}`,
      op: { kind: "addIndex", index: { ...a.index, columns: [...a.index.columns] } } as AlterOp,
    })),
    ...(d.rename === null ? [] : [{ id: "renameTable", op: { kind: "renameTable", name: d.rename } as AlterOp }]),
  ];
}

/** How many changes the draft holds (one per entry). */
export function draftCount(d: StructureDraft): number {
  return (
    Object.keys(d.columns).length +
    d.addedColumns.length +
    Object.keys(d.droppedColumns).length +
    d.addedIndexes.length +
    Object.keys(d.droppedIndexes).length +
    (d.rename === null ? 0 : 1)
  );
}

/**
 * A default as loaded (`ColumnInfo.default`: null without a default or with DEFAULT NULL)
 * is `d`: "no default" and NULL both match a missing one.
 */
function sameDefault(d: ColumnDefault, loaded: string | null): boolean {
  if (loaded === null) return d.t === "none" || d.t === "null";
  return d.t === "expression" && d.v === loaded;
}

/** The attributes of `p` that differ from the loaded column. */
function changedOnly(p: ColumnPatch, c: ColumnInfo): ColumnPatch {
  const out: ColumnPatch = {};
  if (p.name !== undefined && p.name !== c.name) out.name = p.name;
  if (p.typeName !== undefined && p.typeName !== c.typeName) out.typeName = p.typeName;
  if (p.nullable !== undefined && p.nullable !== c.nullable) out.nullable = p.nullable;
  if (p.default !== undefined && !sameDefault(p.default, c.default)) out.default = p.default;
  if (p.comment !== undefined && p.comment !== (c.comment ?? "")) out.comment = p.comment;
  return out;
}

/**
 * Sets attributes of the existing column `original` (as loaded). An attribute set back to
 * its loaded value is no change any more; a column left without one has no entry. A
 * dropped column takes no change (the draft comes back as is).
 */
export function patchColumn(d: StructureDraft, original: ColumnInfo, patch: ColumnPatch): StructureDraft {
  const name = original.name;
  if (hasKey(d.droppedColumns, name)) return d;
  const prev = hasKey(d.columns, name) ? d.columns[name] : {};
  // An attribute given as undefined leaves the pending one alone.
  const merged: ColumnPatch = { ...prev };
  for (const [k, v] of Object.entries(patch)) if (v !== undefined) Object.assign(merged, { [k]: v });
  const kept = changedOnly(merged, original);
  const columns = dict(d.columns);
  if (Object.keys(kept).length === 0) delete columns[name];
  else columns[name] = kept;
  return { ...d, columns };
}

/** Drops the existing column `name` (its changes go), or brings it back (without them). */
export function toggleDropColumn(d: StructureDraft, name: string): StructureDraft {
  const droppedColumns = dict(d.droppedColumns);
  const columns = dict(d.columns);
  if (hasKey(droppedColumns, name)) delete droppedColumns[name];
  else {
    droppedColumns[name] = true;
    delete columns[name];
  }
  return { ...d, columns, droppedColumns };
}

let tempSeq = 0;

/**
 * A new column at the end: `column_<n>` (the first free among `existing` and the columns
 * already added), the dialect's type, nullable, no default.
 */
export function addColumn(
  d: StructureDraft,
  dialect: Dialect,
  existing: string[],
): { draft: StructureDraft; tempId: string } {
  const taken = new Set([...existing, ...d.addedColumns.map((a) => a.column.name)]);
  let n = 1;
  while (taken.has(`column_${n}`)) n++;
  const tempId = `new-column-${++tempSeq}`;
  const column: NewColumn = { name: `column_${n}`, typeName: NEW_COLUMN_TYPE[dialect], nullable: true, default: { t: "none" } };
  return { draft: { ...d, addedColumns: [...d.addedColumns, { tempId, column }] }, tempId };
}

export function updateAddedColumn(d: StructureDraft, tempId: string, patch: Partial<NewColumn>): StructureDraft {
  return {
    ...d,
    addedColumns: d.addedColumns.map((a) => (a.tempId === tempId ? { ...a, column: { ...a.column, ...patch } } : a)),
  };
}

export function removeAddedColumn(d: StructureDraft, tempId: string): StructureDraft {
  return { ...d, addedColumns: d.addedColumns.filter((a) => a.tempId !== tempId) };
}

/** `<table>_<columns>_idx`, `_key` when unique (PostgreSQL's own naming). */
export function defaultIndexName(table: string, columns: string[], unique: boolean): string {
  return `${[table, ...columns].join("_")}_${unique ? "key" : "idx"}`;
}

/** A new index without columns or name yet (the name is proposed once columns are set). */
export function addIndex(d: StructureDraft): { draft: StructureDraft; tempId: string } {
  const tempId = `new-index-${++tempSeq}`;
  const added: AddedIndex = { tempId, index: { name: "", columns: [], unique: false }, nameTouched: false };
  return { draft: { ...d, addedIndexes: [...d.addedIndexes, added] }, tempId };
}

/**
 * Changes an added index of `table`. Until a name is typed the name follows the columns
 * and uniqueness (`defaultIndexName`); typing an empty name brings the proposal back.
 */
export function updateAddedIndex(
  d: StructureDraft,
  tempId: string,
  patch: Partial<NewIndex>,
  table: string,
): StructureDraft {
  return {
    ...d,
    addedIndexes: d.addedIndexes.map((a) => {
      if (a.tempId !== tempId) return a;
      const nameTouched = patch.name !== undefined ? patch.name !== "" : a.nameTouched;
      const index = { ...a.index, ...patch };
      if (!nameTouched) index.name = defaultIndexName(table, index.columns, index.unique);
      return { ...a, index, nameTouched };
    }),
  };
}

export function removeAddedIndex(d: StructureDraft, tempId: string): StructureDraft {
  return { ...d, addedIndexes: d.addedIndexes.filter((a) => a.tempId !== tempId) };
}

/** Drops the existing index `name`, or keeps it again. */
export function toggleDropIndex(d: StructureDraft, name: string): StructureDraft {
  const droppedIndexes = dict(d.droppedIndexes);
  if (hasKey(droppedIndexes, name)) delete droppedIndexes[name];
  else droppedIndexes[name] = true;
  return { ...d, droppedIndexes };
}

/** Renames the table `info` shows; its own name (or an empty one) clears the rename. */
export function renameTable(d: StructureDraft, info: TableInfo, name: string): StructureDraft {
  return { ...d, rename: name === "" || name === info.object.name ? null : name };
}

/** Takes back one change by its entry id (an unknown id: the draft as is). */
export function revertEntry(d: StructureDraft, id: string): StructureDraft {
  const { kind, ref } = splitId(id);
  switch (kind) {
    case "alterColumn": {
      if (!hasKey(d.columns, ref)) return d;
      const columns = dict(d.columns);
      delete columns[ref];
      return { ...d, columns };
    }
    case "dropColumn":
      return hasKey(d.droppedColumns, ref) ? toggleDropColumn(d, ref) : d;
    case "dropIndex":
      return hasKey(d.droppedIndexes, ref) ? toggleDropIndex(d, ref) : d;
    case "addColumn":
      return removeAddedColumn(d, ref);
    case "addIndex":
      return removeAddedIndex(d, ref);
    case "renameTable":
      return { ...d, rename: null };
    default:
      return d;
  }
}

/**
 * The table's column names once the draft is committed, in order: the loaded columns not
 * dropped (renamed ones under their new name), then the added ones.
 */
export function columnNamesAfter(info: TableInfo, d: StructureDraft): string[] {
  return [
    ...info.columns
      .filter((c) => !hasKey(d.droppedColumns, c.name))
      .map((c) => (hasKey(d.columns, c.name) ? (d.columns[c.name].name ?? c.name) : c.name)),
    ...d.addedColumns.map((a) => a.column.name),
  ];
}

/**
 * Two column or index names are the same for the engine (Rust `ddl::same_name`): exact on
 * PostgreSQL (the backend quotes every name, so case counts) and ClickHouse (case-sensitive
 * names); case-insensitive on MySQL / MariaDB and SQL Server; ASCII case-insensitive on
 * SQLite (it folds only A-Z). The Structure and Index views use it to tell a name taken twice.
 */
export function sameName(dialect: Dialect, a: string, b: string): boolean {
  if (a === b) return true;
  switch (dialect) {
    case "postgres":
    case "clickHouse":
      return false;
    case "mySql":
    case "sqlServer":
      return a.toLowerCase() === b.toLowerCase();
    case "sqlite":
      return a.length === b.length && a.replace(/[A-Z]/g, (c) => c.toLowerCase()) === b.replace(/[A-Z]/g, (c) => c.toLowerCase());
  }
}
