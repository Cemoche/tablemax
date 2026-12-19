// Editing rules of the table grid: which cells can be edited, the row key of a loaded
// row, and how typed text becomes an EditValue. Pure functions (no store, no IPC).
import { dict, hasKey } from "../../lib/records";
import { strings } from "../../lib/strings";
import type { Capabilities, CellValue, ColumnInfo, EditValue, RowIds, RowKey, TableInfo } from "../../lib/types";
import { cellContent } from "./cellContent";

/** The loaded value is a preview: long text / JSON cut, or bytes beyond the preview. */
export function isTruncated(v: CellValue): boolean {
  if (v.t === "longText") return true;
  if (v.t === "bytes") return v.v.len * 2 > v.v.hexPreview.length;
  return false;
}

/** The text an editor starts from (what Ctrl+C copies); "" for NULL. */
export function cellText(v: CellValue): string {
  return cellContent(v).copyText;
}

/**
 * What the grid asks of the workspace's capabilities: `gridEditing` only. Null / undefined
 * (the capabilities are not known yet) is "off": editing fails closed. `identityReadOnly`:
 * auto-increment columns cannot be written (SQL Server identity columns: the server
 * generates them and refuses an update).
 */
export type GridCaps =
  | (Pick<Capabilities, "gridEditing"> & Partial<Pick<Capabilities, "sqlEditor">> & { identityReadOnly?: boolean })
  | null
  | undefined;

/** The workspace's rows can be edited from the grid; anything else than a clear yes is no. */
export const gridEditingOn = (caps: GridCaps): boolean => caps?.gridEditing === true;

/** The engine reason; it points to the SQL editor only where the connection has one. */
export const engineReason = (caps: GridCaps): string =>
  caps?.sqlEditor === false ? strings.grid.readOnlyEngineNoSql : strings.grid.readOnlyEngine;

/**
 * Why the whole table is read-only, or null when it can be edited. The reasons in order,
 * one only: the engine (`gridEditing` off: ClickHouse, documents, keys; also while the
 * capabilities are unknown), then a view, then no row key. `info` null (not loaded yet):
 * the engine reason when it applies, else nothing known.
 */
export function readOnlyReason(info: TableInfo | null, caps: GridCaps): string | null {
  if (!gridEditingOn(caps)) return engineReason(caps);
  if (!info) return null;
  if (info.kind === "view") return strings.grid.readOnlyView;
  if (!info.rowKey) return strings.grid.readOnlyNoKey;
  return null;
}

/** The rowid of a loaded row (`ResultSet.rowIds`), named as a RowKey gives it back. */
export interface RowId {
  column: string;
  value: CellValue;
}

/** The rowid of page row `index`, when the page carries rowids. */
export function rowIdAt(ids: RowIds | undefined, index: number): RowId | null {
  const value = ids?.values[index];
  return ids && value && value.t !== "null" ? { column: ids.column, value } : null;
}

/**
 * Why the row key of a loaded row cannot identify it (a NULL or truncated key value, a
 * key column missing from the result), or null when it can. A NULL key value is fine when
 * the row's rowid is known (SQLite: `rowId`).
 */
export function rowKeyIssue(
  info: TableInfo,
  columns: string[],
  row: CellValue[],
  caps: GridCaps,
  rowId: RowId | null = null,
): string | null {
  if (!gridEditingOn(caps)) return engineReason(caps);
  if (!info.rowKey) return readOnlyReason(info, caps);
  for (const name of info.rowKey) {
    const v = row[columns.indexOf(name)];
    if (!v) return strings.grid.readOnlyNoKey;
    if (v.t === "null" && !rowId) return strings.grid.nullKey;
    if (isTruncated(v)) return strings.grid.truncatedKey;
  }
  return null;
}

/**
 * The row key of a loaded row in row-key order, or null when it cannot identify the row.
 * A key holding NULL ends with the row's rowid (`k IS NULL AND rowid = …` finds it).
 */
export function rowKeyOf(
  info: TableInfo,
  columns: string[],
  row: CellValue[],
  caps: GridCaps,
  rowId: RowId | null = null,
): RowKey | null {
  if (!info.rowKey || rowKeyIssue(info, columns, row, caps, rowId) !== null) return null;
  const key: RowKey = info.rowKey.map((name) => [name, row[columns.indexOf(name)]]);
  if (rowId && key.some(([, v]) => v.t === "null")) key.push([rowId.column, rowId.value]);
  return key;
}

export interface Editability {
  editable: boolean;
  reason?: string;
}

/** Whether a cell of `column` holding `value` may be edited (the row key aside). */
export function cellEditability(
  info: TableInfo,
  column: string,
  value: CellValue | null,
  caps: GridCaps,
): Editability {
  const table = readOnlyReason(info, caps);
  if (table) return { editable: false, reason: table };
  const c = info.columns.find((x) => x.name === column);
  if (!c) return { editable: false, reason: strings.grid.readOnlyNoKey };
  if (c.generated) return { editable: false, reason: strings.grid.generatedColumn };
  if (c.autoIncrement && caps?.identityReadOnly) return { editable: false, reason: strings.grid.identityColumn };
  if (c.binary || value?.t === "bytes") {
    return { editable: false, reason: strings.grid.binaryReadOnly };
  }
  return { editable: true };
}

/**
 * An empty string is a value of the column: character types (char, varchar, text…,
 * MySQL SET, SQLite TEXT affinity or no declared type), not numbers, booleans, dates,
 * JSON, UUIDs, enums, arrays or bytes. Read from the base type (domains resolved).
 */
export function acceptsEmptyString(c: ColumnInfo): boolean {
  if (c.binary) return false;
  const t = c.baseType.trim().toLowerCase();
  if (t === "") return true;
  if (t.endsWith("]")) return false;
  return /char|text|clob/.test(t) || t.startsWith("set(");
}

/** What the editor writes: NULL and DEFAULT are explicit choices, never parsed from text. */
export function parseEditorInput(
  text: string,
  opts: { setNull?: boolean; setDefault?: boolean },
): EditValue {
  if (opts.setNull) return { t: "null" };
  if (opts.setDefault) return { t: "default" };
  return { t: "text", v: text };
}

/** The value typed equals the loaded one (a truncated value never matches). */
export function matchesOriginal(value: EditValue, original: CellValue): boolean {
  if (value.t === "null") return original.t === "null";
  if (value.t === "default") return false;
  if (original.t === "null" || isTruncated(original)) return false;
  return cellText(original) === value.v;
}

/**
 * The values of a duplicated row, as the user sees it (`edits`, the row's pending values,
 * over the loaded ones): every column but auto-increment, generated and binary ones (they
 * get their default). Truncated values are listed in `truncated` instead: the caller loads
 * them in full (cell_value) before inserting. `values` has a null prototype.
 */
export function insertValuesOf(
  info: TableInfo,
  columns: string[],
  row: CellValue[],
  edits?: Readonly<Record<string, EditValue>>,
): { values: Record<string, EditValue>; truncated: string[] } {
  const values = dict<EditValue>();
  const truncated: string[] = [];
  for (const c of info.columns) {
    if (c.autoIncrement || c.generated || c.binary) continue;
    if (edits && hasKey(edits, c.name)) {
      values[c.name] = edits[c.name];
      continue;
    }
    const v = row[columns.indexOf(c.name)];
    if (!v || v.t === "bytes") continue;
    if (v.t === "null") values[c.name] = { t: "null" };
    else if (isTruncated(v)) truncated.push(c.name);
    else values[c.name] = { t: "text", v: cellText(v) };
  }
  return { values, truncated };
}
