// What the table grid shows once pending changes are laid over the loaded page: inserted
// rows first, then the page rows with their edits and deletes. Pure (no store, no IPC);
// DataGrid draws it, TableDataTab acts on it.
import type { CellValue, EditValue, ResultSet, RowKey, TableInfo } from "../../lib/types";
import { type PendingEdit, type PendingTab, rowKeyId } from "../../stores/pendingChanges";
import {
  acceptsEmptyString,
  cellEditability,
  isTruncated,
  type GridCaps,
  readOnlyReason,
  rowIdAt,
  rowKeyIssue,
  rowKeyOf,
} from "./editing";

export type DisplayRow =
  | { kind: "insert"; tempId: string; values: Record<string, EditValue> }
  | {
      kind: "row";
      /** Index in the loaded page. */
      index: number;
      key: RowKey | null;
      keyId: string | null;
      /** Why the row cannot be edited (NULL / truncated key), else null. */
      keyIssue: string | null;
      deleted: boolean;
      edit: PendingEdit | null;
    };

export interface EditCell {
  /** The pending value, else the loaded one; "default" = DEFAULT (the column's default). */
  value: CellValue | "default";
  editable: boolean;
  /** Why the cell is not editable (null when editable or locked by a commit). */
  reason: string | null;
  /** A pending value set on this cell. */
  edited: boolean;
  /** The loaded value is a preview: the editor loads the whole value first. */
  truncated: boolean;
  /** The value as loaded (under any pending one); null in a new row. */
  loaded: CellValue | null;
}

export type RowState = "insert" | "delete" | "failed" | null;

export interface GridModel {
  info: TableInfo | null;
  /** A commit is running: nothing is editable and the menu offers nothing. */
  locked: boolean;
  /**
   * Why the whole table is read-only (engine, view, no key: `readOnlyReason`), else null.
   * Not loaded yet (`info` null) counts as read-only without a reason.
   */
  readOnly: string | null;
  /** The table accepts edits: its info is loaded and no reason says otherwise. */
  editable: boolean;
  columns: string[];
  rows: DisplayRow[];
  cell: (row: number, col: number) => EditCell;
  rowState: (row: number) => RowState;
  /** The apply error of the row's change. */
  rowError: (row: number) => string | null;
  /** Row key of a loaded row (null for inserts and unusable keys). */
  rowKeyAt: (row: number) => RowKey | null;
  /** The table and the row accept edits (inserts always do when the table does). */
  rowEditable: (row: number) => boolean;
  /**
   * Per column: it holds numbers (its loaded values say so, else its type), so a pending
   * value there is drawn like one (right-aligned), not as text.
   */
  numeric: boolean[];
  /** The row's number on the page (1 for its first loaded row); null for a new row. */
  rowNumber: (row: number) => number | null;
}

const NUMBER_KINDS: ReadonlySet<CellValue["t"]> = new Set(["int", "float", "bigInt", "decimal"]);
/** Number types (base types, lower case) of PostgreSQL, MySQL / MariaDB and SQLite. */
const NUMBER_TYPES: ReadonlySet<string> = new Set([
  "smallint", "integer", "int", "bigint", "tinyint", "mediumint", "int2", "int4", "int8",
  "smallserial", "serial", "bigserial", "serial2", "serial4", "serial8",
  "numeric", "decimal", "dec", "real", "double", "double precision", "float", "float4", "float8",
]);

/** A base type names a number type (`int unsigned`, `DECIMAL(10,2)` and the like included). */
function isNumberType(baseType: string): boolean {
  const t = baseType.split("(")[0].trim().toLowerCase().replace(/(\s+(unsigned|signed|zerofill))+$/, "");
  return NUMBER_TYPES.has(t);
}

/**
 * Which columns hold numbers: the loaded values decide (every one that is not NULL is a
 * number, as the backend read the column), else the column's type (an empty page, NULLs only).
 */
function numericColumns(data: ResultSet, info: TableInfo | null): boolean[] {
  return data.columns.map((c, col) => {
    let seen = false;
    for (const r of data.rows) {
      const v = r[col];
      if (!v || v.t === "null") continue;
      if (!NUMBER_KINDS.has(v.t)) return false;
      seen = true;
    }
    if (seen) return true;
    const column = info?.columns.find((x) => x.name === c.name);
    return column !== undefined && isNumberType(column.baseType);
  });
}

const toCell = (v: EditValue): CellValue | "default" =>
  v.t === "default" ? "default" : v.t === "null" ? { t: "null" } : { t: "text", v: v.v };

const NONE: EditCell = { value: { t: "null" }, editable: false, reason: null, edited: false, truncated: false, loaded: null };

/** The change ids a display row can carry. */
function changeIdOf(r: DisplayRow): string[] {
  if (r.kind === "insert") return [`insert:${r.tempId}`];
  return r.keyId ? [`update:${r.keyId}`, `delete:${r.keyId}`] : [];
}

/**
 * `locked`: a commit is running (nothing editable). `info` null: not loaded (read-only).
 * `caps`: the workspace's capabilities; without `gridEditing` (or unknown) nothing is
 * editable, whatever the table, and the model never holds an insert or a row key.
 */
export function buildGridModel(
  data: ResultSet,
  info: TableInfo | null,
  pending: PendingTab | undefined,
  locked: boolean,
  caps: GridCaps,
): GridModel {
  const columns = data.columns.map((c) => c.name);
  const readOnly = readOnlyReason(info, caps);
  const tableEditable = info !== null && readOnly === null;
  const rows: DisplayRow[] = [
    ...(tableEditable ? (pending?.inserts ?? []) : []).map(
      (i): DisplayRow => ({ kind: "insert", tempId: i.tempId, values: i.values }),
    ),
    ...data.rows.map((r, index): DisplayRow => {
      const rowId = rowIdAt(data.rowIds, index);
      const key = info ? rowKeyOf(info, columns, r, caps, rowId) : null;
      const keyId = key ? rowKeyId(key) : null;
      return {
        kind: "row",
        index,
        key,
        keyId,
        keyIssue: info && tableEditable ? rowKeyIssue(info, columns, r, caps, rowId) : null,
        deleted: keyId !== null && pending?.deletes[keyId] !== undefined,
        edit: keyId !== null ? (pending?.edits[keyId] ?? null) : null,
      };
    }),
  ];

  const rowError = (row: number) => {
    const r = rows[row];
    if (!r || !pending) return null;
    for (const id of changeIdOf(r)) if (pending.errors[id]) return pending.errors[id];
    return null;
  };

  const rowEditable = (row: number) => {
    const r = rows[row];
    if (!r || !tableEditable || locked) return false;
    return r.kind === "insert" || (r.key !== null && !r.deleted);
  };

  const cell = (row: number, col: number): EditCell => {
    const r = rows[row];
    const name = columns[col];
    if (!r || name === undefined) return NONE;
    if (r.kind === "insert") {
      const v = r.values[name];
      const e = info ? cellEditability(info, name, null, caps) : { editable: false };
      return {
        value: v ? toCell(v) : "default",
        editable: e.editable && !locked,
        reason: e.reason ?? null,
        edited: v !== undefined,
        truncated: false,
        loaded: null,
      };
    }
    const loaded = data.rows[r.index][col] ?? { t: "null" };
    const pendingValue = r.edit?.set[name];
    const value = pendingValue ? toCell(pendingValue) : loaded;
    let editable = false;
    let reason: string | null = null;
    if (!info) reason = null;
    else if (!tableEditable) reason = readOnly;
    else if (r.keyIssue) reason = r.keyIssue;
    else if (!r.deleted) {
      const e = cellEditability(info, name, loaded, caps);
      editable = e.editable && !locked;
      reason = e.reason ?? null;
    }
    return {
      value,
      editable,
      reason,
      edited: pendingValue !== undefined,
      truncated: pendingValue === undefined && isTruncated(loaded),
      loaded,
    };
  };

  return {
    info,
    locked,
    readOnly,
    editable: tableEditable,
    columns,
    rows,
    cell,
    rowState: (row) => {
      const r = rows[row];
      if (!r) return null;
      if (rowError(row) !== null) return "failed";
      if (r.kind === "insert") return "insert";
      return r.deleted ? "delete" : null;
    },
    rowError,
    rowKeyAt: (row) => {
      const r = rows[row];
      return r?.kind === "row" ? r.key : null;
    },
    rowEditable,
    numeric: numericColumns(data, info),
    rowNumber: (row) => {
      const r = rows[row];
      return r?.kind === "row" ? r.index + 1 : null;
    },
  };
}

export type MenuAction =
  | "setNull"
  | "setEmpty"
  | "setDefault"
  | "revertCell"
  | "duplicateRow"
  | "deleteRow"
  | "restoreRow";

/**
 * The context menu of a cell (`col` null: the row marker). Cell actions only on editable
 * cells (Set NULL on nullable columns, Set empty string on character columns, Set DEFAULT
 * in inserts and on non-key columns with a default or taking NULL), then the row actions.
 */
export function menuActions(model: GridModel, row: number, col: number | null): MenuAction[] {
  const { info } = model;
  const r = model.rows[row];
  if (!r || !info || model.locked || !model.editable) return [];
  const out: MenuAction[] = [];
  if (col !== null) {
    const c = model.cell(row, col);
    if (c.editable) {
      const column = info.columns.find((x) => x.name === model.columns[col]);
      if (column?.nullable) out.push("setNull");
      if (column && acceptsEmptyString(column)) out.push("setEmpty");
      // An insert leaves the column out; a loaded row is updated to DEFAULT, offered where that
      // writes something (the column has a default, or takes NULL: its default without one)
      // and not on a key column (a fresh key, a serial's next value, would make it another row).
      const name = model.columns[col];
      const key = info.primaryKey.includes(name) || (info.rowKey ?? []).includes(name);
      if (r.kind === "insert" || (!key && (column?.default != null || column?.nullable))) out.push("setDefault");
      if (c.edited) out.push("revertCell");
    }
  }
  out.push("duplicateRow");
  if (r.kind === "insert") out.push("deleteRow");
  else if (r.key) out.push(r.deleted ? "restoreRow" : "deleteRow");
  return out;
}
