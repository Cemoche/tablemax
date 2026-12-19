import { strings } from "../../lib/strings";
import type {
  CellValue,
  Dialect,
  Filter,
  FilterCombine,
  ObjectKind,
  ObjectRef,
  PageRequest,
  RowKey,
  SortDir,
  TableInfo,
} from "../../lib/types";
import type { ExportDialogRequest } from "../../stores/transfers";
import { isTruncated } from "./editing";

/**
 * What a table tab exports from (import / export plan, Task 9): the export window's request for
 * every row through the grid's filters and order, the page shown, or the selected rows read
 * again by their row key. The checked columns are the ones the grid shows, in its order; the
 * hidden ones are offered after them, unchecked.
 */

/** The backend's `query::MAX_EXPORT_KEYS`: selected rows read again by key, at most. */
export const MAX_EXPORT_ROWS = 1000;

/** The exported table or view, as the tab knows it. */
export interface ExportTarget {
  workspaceId: string;
  object: ObjectRef;
  /** Every column, in definition order. */
  columns: string[];
  /** null: the table's info is not loaded (neither DROP / CREATE nor rows by key then). */
  kind: ObjectKind | null;
  rowKey: string[] | null;
  /**
   * A key column whose loaded values may not find their row again (the backend's
   * `query::loose_key`: a MySQL / MariaDB single-precision FLOAT).
   */
  looseKey: boolean;
  /** Read from the database: the tab's pending changes are not in the file (the window says so). */
  note?: string;
}

/** The grid's filters and order. */
export interface ExportView {
  filters: Filter[];
  combine: FilterCombine;
  sort: [string, SortDir] | null;
}

/** `query::mysql_single_float`: FLOAT, FLOAT(p…) or FLOAT UNSIGNED…, not DOUBLE. */
const singleFloat = (type: string) => {
  const t = type.trimStart().toLowerCase();
  return t === "float" || t.startsWith("float(") || t.startsWith("float ");
};

/** The target from `table_info` (null while it loads: the grid's columns stand in). */
export function exportTarget(
  workspaceId: string,
  object: ObjectRef,
  info: TableInfo | null,
  gridColumns: string[],
  dialect: Dialect | null = null,
  pendingRows = 0,
): ExportTarget {
  const rowKey = info?.rowKey ?? null;
  const looseKey =
    dialect === "mySql" &&
    (rowKey ?? []).some((k) => {
      const c = info?.columns.find((x) => x.name === k);
      return c !== undefined && (singleFloat(c.typeName) || singleFloat(c.baseType));
    });
  return {
    workspaceId,
    object,
    columns: info ? info.columns.map((c) => c.name) : gridColumns,
    kind: info?.kind ?? null,
    rowKey,
    looseKey,
    ...(pendingRows > 0 && { note: strings.grid.exportPendingNote(pendingRows) }),
  };
}

/** The window's request: `shown` checked first (columns the table no longer has dropped). */
function request(t: ExportTarget, source: ExportDialogRequest["source"], shown: string[], rowCount?: number): ExportDialogRequest {
  const known = new Set(t.columns);
  const checked = shown.filter((c) => known.has(c));
  const first = checked.length > 0 ? checked : t.columns;
  return {
    workspaceId: t.workspaceId,
    title: t.object.name,
    source,
    columns: [...first, ...t.columns.filter((c) => !first.includes(c))],
    checked: first,
    ...(rowCount !== undefined && { rowCount }),
    ...(t.note !== undefined && { note: t.note }),
    tableSource: t.kind === "table",
  };
}

/** Every row of the table through the grid's filters (AND / OR) and order. */
export const tableExport = (t: ExportTarget, view: ExportView, shown: string[]): ExportDialogRequest =>
  request(
    t,
    { kind: "table", object: t.object, columns: [], filters: view.filters, combine: view.combine, sort: view.sort },
    shown,
  );

/** Exactly the page the grid shows: its own request, and the rows it holds. */
export const pageExport = (t: ExportTarget, page: PageRequest, shown: string[], rowCount: number): ExportDialogRequest =>
  request(t, { kind: "page", request: page, columns: [] }, shown, rowCount);

/** What `selectedRowsExport` reads of the grid: what each display row is, and the loaded page. */
export interface SelectedRowsGrid {
  /** Per display row: a new row (not in the database, its commit failed or not), or a loaded one. */
  rows: ({ kind: "insert" } | { kind: "row"; index: number })[];
  /** The loaded page: its column names and rows (the values as loaded, under any pending edit). */
  columns: string[];
  data: CellValue[][];
}

/**
 * The selected rows, read again by their row key as loaded (whatever the grid can edit). New
 * rows are left out; refused with the reason when the object is a view, has no row key or a key
 * the grid cannot give back exactly, none of the rows is in the database, a key value is NULL
 * or only partly loaded, or more than `MAX_EXPORT_ROWS` rows are selected (the backend's
 * `query::check_export_key` refuses the same).
 */
export function selectedRowsExport(
  t: ExportTarget,
  grid: SelectedRowsGrid,
  rows: number[],
  shown: string[],
): ExportDialogRequest | { reason: string } {
  const r = strings.grid.exportReason;
  if (t.kind === "view") return { reason: r.view };
  if (t.kind === null || t.rowKey === null || t.rowKey.length === 0) return { reason: r.noKey };
  if (t.looseKey) return { reason: r.looseKey };
  const loaded = [...rows]
    .sort((a, b) => a - b)
    .map((row) => grid.rows[row])
    .flatMap((d) => (d?.kind === "row" ? [d.index] : []));
  if (loaded.length === 0) return { reason: rows.length === 0 ? r.none : r.onlyNew };
  if (loaded.length > MAX_EXPORT_ROWS) return { reason: r.tooMany };
  const keys: RowKey[] = [];
  for (const index of loaded) {
    const values = grid.data[index];
    const key: RowKey = [];
    for (const name of t.rowKey) {
      const v = values?.[grid.columns.indexOf(name)];
      if (v === undefined) return { reason: r.noKey };
      if (v.t === "null") return { reason: r.nullKey };
      if (isTruncated(v)) return { reason: r.cut };
      key.push([name, v]);
    }
    keys.push(key);
  }
  return request(t, { kind: "rows", object: t.object, columns: [], keys }, shown, keys.length);
}
