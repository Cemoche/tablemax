import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import type { CellValue, Filter, PageRequest, RowKey, TableInfo } from "../../lib/types";
import {
  type ExportTarget,
  MAX_EXPORT_ROWS,
  exportTarget,
  pageExport,
  selectedRowsExport,
  tableExport,
} from "./exportSources";

const object = { schema: "public", name: "orders" };
const info = (over: Partial<TableInfo> = {}): TableInfo => ({
  object,
  kind: "table",
  columns: ["id", "status", "total", "note"].map((name) => ({ name }) as TableInfo["columns"][number]),
  primaryKey: ["id"],
  indexes: [],
  foreignKeys: [],
  rowKey: ["id"],
  hasRowid: false,
  ...over,
});
const target = (over: Partial<TableInfo> = {}): ExportTarget => exportTarget("w1", object, info(over), []);
const f1: Filter = { column: "status", op: "eq", values: ["paid"] };
const f2: Filter = { column: "total", op: "gt", values: ["5"] };
const int = (v: number): CellValue => ({ t: "int", v });
const key = (id: number): RowKey => [["id", int(id)]];

/** A page of loaded rows 0..n-1 (key = row + 1), with `inserts` new rows after them. */
const model = (n: number, inserts = 0, keyOf: (row: number) => RowKey | null = (r) => key(r + 1)) => ({
  rowKeyAt: (row: number) => (row < n ? keyOf(row) : null),
  rowState: (row: number) => (row >= n && row < n + inserts ? ("insert" as const) : null),
});

test("table_export_keeps_filters_sort_and_shown_columns", () => {
  const req = tableExport(target(), { filters: [f1, f2], combine: "or", sort: ["total", "desc"] }, ["total", "id"]);
  expect(req).toEqual({
    workspaceId: "w1",
    title: "orders",
    source: { kind: "table", object, columns: [], filters: [f1, f2], combine: "or", sort: ["total", "desc"] },
    // The shown columns first, in the grid's order; the hidden ones offered after, unchecked.
    columns: ["total", "id", "status", "note"],
    checked: ["total", "id"],
    tableSource: true,
  });
});

test("table_export_of_a_view: no DROP / CREATE; nothing shown yet: every column checked", () => {
  const req = tableExport(target({ kind: "view", rowKey: null }), { filters: [], combine: "and", sort: null }, []);
  expect(req.tableSource).toBe(false);
  expect(req.columns).toEqual(["id", "status", "total", "note"]);
  expect(req.checked).toEqual(["id", "status", "total", "note"]);
});

test("table info not loaded: the grid's columns, not a table source", () => {
  const t = exportTarget("w1", object, null, ["a", "b"]);
  const req = tableExport(t, { filters: [], combine: "and", sort: null }, ["b"]);
  expect(req.columns).toEqual(["b", "a"]);
  expect(req.tableSource).toBe(false);
});

test("page_export_is_the_page_request", () => {
  const page: PageRequest = { object, limit: 300, offset: 600, sort: ["id", "asc"], filters: [f1], combine: "and" };
  const req = pageExport(target(), page, ["id", "status"], 300);
  expect(req.source).toEqual({ kind: "page", request: page, columns: [] });
  expect(req.rowCount).toBe(300);
  expect(req.checked).toEqual(["id", "status"]);
  expect(req.tableSource).toBe(true);
});

test("selected_rows_by_key_skip_inserts", () => {
  // Rows 0..2 loaded, rows 3 and 4 new (not in the database yet): only the loaded ones go.
  const req = selectedRowsExport(target(), model(3, 2), [4, 0, 2, 3], ["id"]);
  if ("reason" in req) throw new Error(req.reason);
  expect(req.source).toEqual({ kind: "rows", object, columns: [], keys: [key(1), key(3)] });
  expect(req.rowCount).toBe(2);
  expect(req.checked).toEqual(["id"]);
});

test("selected_rows_reasons", () => {
  const r = strings.grid.exportReason;
  expect(selectedRowsExport(target({ kind: "view", rowKey: null }), model(3), [0], [])).toEqual({ reason: r.view });
  expect(selectedRowsExport(target({ rowKey: null }), model(3, 0, () => null), [0], [])).toEqual({ reason: r.noKey });
  expect(selectedRowsExport(exportTarget("w1", object, null, ["id"]), model(3), [0], [])).toEqual({ reason: r.noKey });
  expect(selectedRowsExport(target(), model(3, 2), [3, 4], [])).toEqual({ reason: r.onlyNew });
  expect(selectedRowsExport(target(), model(3), [], [])).toEqual({ reason: r.none });
  const many = Array.from({ length: MAX_EXPORT_ROWS + 1 }, (_, i) => i);
  expect(selectedRowsExport(target(), model(MAX_EXPORT_ROWS + 1), many, [])).toEqual({ reason: r.tooMany });
  expect("reason" in selectedRowsExport(target(), model(MAX_EXPORT_ROWS + 1), many.slice(1), [])).toBe(false);
  // A key value only partly loaded cannot find its row again.
  const cut: RowKey = [["id", { t: "longText", v: { preview: "ab", len: 99 } } as CellValue]];
  expect(selectedRowsExport(target(), model(3, 0, () => cut), [0], [])).toEqual({ reason: r.cut });
});
