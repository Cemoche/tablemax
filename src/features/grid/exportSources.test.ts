import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import type { CellValue, Filter, PageRequest, ResultSet, RowKey, TableInfo } from "../../lib/types";
import type { PendingTab } from "../../stores/pendingChanges";
import { sqlCapabilities } from "../../stores/workspaces";
import { col } from "../../test/tableInfo";
import { type GridModel, buildGridModel } from "./editModel";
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
  columns: [col("id", { typeName: "integer", baseType: "integer", nullable: false }), col("status"), col("total"), col("note")],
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

const text = (v: string): CellValue => ({ t: "text", v });
const names = ["id", "status", "total", "note"];
const row = (id: number): CellValue[] => [int(id), text("paid"), int(5), text("n")];
const page = (rows: CellValue[][]): ResultSet => ({
  columns: names.map((name) => ({ name, typeName: "x" })),
  rows,
  truncated: false,
});
/** What the table tab hands `selectedRowsExport`: the model's rows over the loaded page. */
const gridOf = (m: GridModel, data: CellValue[][]) => ({ rows: m.rows, columns: names, data });
/** Pending new rows `tempIds` (shown first), with apply errors by change id. */
const pendingTab = (tempIds: string[], errors: Record<string, string> = {}): PendingTab =>
  ({
    edits: {},
    inserts: tempIds.map((tempId) => ({ tempId, values: Object.create(null) })),
    deletes: {},
    errors,
    error: null,
    refusal: null,
    outcomeUnknown: false,
    object,
  }) as unknown as PendingTab;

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

test("selected_rows_by_key_skip_inserts: new rows, committed or failed, are left out", () => {
  // Display rows: 0 and 1 new (1's commit failed), then the loaded ids 1, 2, 3.
  const pending = pendingTab(["a", "b"], { "insert:b": "duplicate key" });
  const m = buildGridModel(page([row(1), row(2), row(3)]), info(), pending, false, sqlCapabilities("postgres"));
  expect(m.rowState(1)).toBe("failed");
  const req = selectedRowsExport(target(), gridOf(m, [row(1), row(2), row(3)]), [4, 0, 1, 2], ["id"]);
  if ("reason" in req) throw new Error(req.reason);
  expect(req.source).toEqual({ kind: "rows", object, columns: [], keys: [key(1), key(3)] });
  expect(req.rowCount).toBe(2);
  expect(req.checked).toEqual(["id"]);
});

test("selected rows are keyed as loaded, whether or not the grid can edit them", () => {
  const caps = { ...sqlCapabilities("postgres"), gridEditing: false };
  const data = [row(1), row(2)];
  const m = buildGridModel(page(data), info(), undefined, false, caps);
  expect(m.rowKeyAt(0)).toBeNull();
  const req = selectedRowsExport(target(), gridOf(m, data), [0, 1], []);
  expect("reason" in req ? req.reason : req.source).toEqual({ kind: "rows", object, columns: [], keys: [key(1), key(2)] });
});

test("selected_rows_reasons", () => {
  const r = strings.grid.exportReason;
  const data = [row(1), row(2), row(3)];
  const grid = (d = data, pending?: PendingTab, inf = info()) =>
    gridOf(buildGridModel(page(d), inf, pending, false, sqlCapabilities("postgres")), d);
  expect(selectedRowsExport(target({ kind: "view", rowKey: null }), grid(), [0], [])).toEqual({ reason: r.view });
  expect(selectedRowsExport(target({ rowKey: null }), grid(), [0], [])).toEqual({ reason: r.noKey });
  expect(selectedRowsExport(exportTarget("w1", object, null, ["id"]), grid(), [0], [])).toEqual({ reason: r.noKey });
  expect(selectedRowsExport(target(), grid(data, pendingTab(["a"], { "insert:a": "x" })), [0], [])).toEqual({ reason: r.onlyNew });
  expect(selectedRowsExport(target(), grid(), [], [])).toEqual({ reason: r.none });
  const many = Array.from({ length: MAX_EXPORT_ROWS + 1 }, (_, i) => i);
  const big = many.map((i) => row(i + 1));
  expect(selectedRowsExport(target(), grid(big), many, [])).toEqual({ reason: r.tooMany });
  expect("reason" in selectedRowsExport(target(), grid(big), many.slice(1), [])).toBe(false);
  // A key value only partly loaded cannot find its row again (the grid's own key is null there).
  const cut: CellValue = { t: "longText", v: { preview: "ab", len: 99 } };
  const cutRows = [[cut, text("paid"), int(5), text("n")]];
  const textKey = info({ columns: [col("id"), col("status"), col("total"), col("note")] });
  expect(selectedRowsExport(target({ columns: textKey.columns }), grid(cutRows, undefined, textKey), [0], [])).toEqual({
    reason: r.cut,
  });
  // SQLite's rowid fallback: a NULL key value (the grid keys it [[id, NULL], [rowid, 7]]); the
  // backend refuses both the NULL and the rowid pair.
  const nullRows = [[{ t: "null" } as CellValue, text("paid"), int(5), text("n")]];
  const withRowid = { ...page(nullRows), rowIds: { column: "rowid", values: [int(7)] } };
  const m = buildGridModel(withRowid, info(), undefined, false, sqlCapabilities("sqlite"));
  expect(m.rowKeyAt(0)).toEqual([["id", { t: "null" }], ["rowid", int(7)]]);
  expect(selectedRowsExport(target(), gridOf(m, nullRows), [0], [])).toEqual({ reason: r.nullKey });
  // A MySQL / MariaDB single-precision FLOAT key: the backend's UNRELIABLE_KEY, said up front.
  const floatKey = info({ columns: [col("id", { typeName: "float", baseType: "float" }), col("status")] });
  const loose = exportTarget("w1", object, floatKey, [], "mySql");
  expect(selectedRowsExport(loose, grid(), [0], [])).toEqual({ reason: r.looseKey });
  expect(exportTarget("w1", object, floatKey, [], "postgres").looseKey).toBe(false);
  const dbl = info({ columns: [col("id", { typeName: "double", baseType: "double" })] });
  expect(exportTarget("w1", object, dbl, [], "mySql").looseKey).toBe(false);
});

test("pending changes: the window is told they are not in the file", () => {
  const t = exportTarget("w1", object, info(), [], "postgres", 3);
  const req = tableExport(t, { filters: [], combine: "and", sort: null }, []);
  expect(req.note).toBe(strings.grid.exportPendingNote(3));
  expect(tableExport(target(), { filters: [], combine: "and", sort: null }, []).note).toBeUndefined();
});
