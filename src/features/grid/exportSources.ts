import { strings } from "../../lib/strings";
import type { Filter, FilterCombine, ObjectKind, ObjectRef, PageRequest, RowKey, SortDir, TableInfo } from "../../lib/types";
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
}

/** The grid's filters and order. */
export interface ExportView {
  filters: Filter[];
  combine: FilterCombine;
  sort: [string, SortDir] | null;
}

/** The target from `table_info` (null while it loads: the grid's columns stand in). */
export const exportTarget = (
  workspaceId: string,
  object: ObjectRef,
  info: TableInfo | null,
  gridColumns: string[],
): ExportTarget => ({
  workspaceId,
  object,
  columns: info ? info.columns.map((c) => c.name) : gridColumns,
  kind: info?.kind ?? null,
  rowKey: info?.rowKey ?? null,
});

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

/** What `selectedRowsExport` reads of the grid's model. */
export interface SelectedRowsModel {
  rowKeyAt: (row: number) => RowKey | null;
  rowState: (row: number) => "insert" | "delete" | "failed" | null;
}

/**
 * The selected rows, by their row key. New rows (not committed) are left out; refused with the
 * reason when the object is a view, has no row key, none of the rows is in the database, a key
 * value is only partly loaded, or more than `MAX_EXPORT_ROWS` rows are selected.
 */
export function selectedRowsExport(
  t: ExportTarget,
  model: SelectedRowsModel,
  rows: number[],
  shown: string[],
): ExportDialogRequest | { reason: string } {
  const r = strings.grid.exportReason;
  if (t.kind === "view") return { reason: r.view };
  if (t.kind === null || t.rowKey === null) return { reason: r.noKey };
  const loaded = [...rows].sort((a, b) => a - b).filter((row) => model.rowState(row) !== "insert");
  if (loaded.length === 0) return { reason: rows.length === 0 ? r.none : r.onlyNew };
  if (loaded.length > MAX_EXPORT_ROWS) return { reason: r.tooMany };
  const keys: RowKey[] = [];
  for (const row of loaded) {
    const key = model.rowKeyAt(row);
    if (!key) return { reason: r.noKey };
    if (key.some(([, v]) => isTruncated(v))) return { reason: r.cut };
    keys.push(key);
  }
  return request(t, { kind: "rows", object: t.object, columns: [], keys }, shown, keys.length);
}
