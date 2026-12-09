import { beforeEach, expect, test } from "vitest";
import { strings } from "../../lib/strings";
import type { CellValue, ResultSet, RowKey } from "../../lib/types";
import { rowKeyId, usePendingChanges } from "../../stores/pendingChanges";
import { col, tableInfo } from "../../test/tableInfo";
import { clickHouseCapabilities, sqlCapabilities } from "../../stores/workspaces";
import { buildGridModel, menuActions } from "./editModel";

const T = "tab1";
const obj = { schema: "public", name: "order_lines" };
const int = (v: number): CellValue => ({ t: "int", v });
const names = ["id", "order_id", "line", "note", "total", "data"];
const rs = (rows: CellValue[][]): ResultSet => ({
  columns: names.map((name) => ({ name, typeName: "x" })),
  rows,
  truncated: false,
});
const row = (line: number, note: CellValue = { t: "text", v: "n" }): CellValue[] => [
  int(line),
  int(42),
  int(line),
  note,
  { t: "decimal", v: "1.50" },
  { t: "null" },
];
const key = (line: number): RowKey => [
  ["order_id", int(42)],
  ["line", int(line)],
];
const s = () => usePendingChanges.getState();
const model = (data: ResultSet, info = tableInfo(), locked = false) =>
  buildGridModel(data, info, s().tabs[T], locked, sqlCapabilities("postgres"));

beforeEach(() => {
  usePendingChanges.setState({
    tabs: {},
    blocked: {},
    committing: {},
    committingIn: {},
    confirming: {},
    applied: {},
    editorOpen: {},
    awaitingReload: {},
    epoch: {},
  });
});

test("inserts come first, then the page rows with their pending state", () => {
  const data = rs([row(1), row(2), row(3)]);
  s().setCell(T, obj, key(1), "note", { t: "null" }, row(1), names);
  s().toggleDelete(T, obj, key(2));
  const a = s().addInsert(T, obj, { note: { t: "text", v: "fresh" } });
  const m = model(data);
  expect(m.rows.length).toBe(4);
  expect(m.rowState(0)).toBe("insert");
  expect(m.cell(0, 3)).toMatchObject({ value: { t: "text", v: "fresh" }, editable: true, edited: true });
  expect(m.cell(0, 0)).toMatchObject({ value: "default", editable: true });
  expect(m.cell(0, 4)).toMatchObject({ value: "default", editable: false, reason: strings.grid.generatedColumn });
  expect(m.cell(1, 3)).toMatchObject({ value: { t: "null" }, edited: true, editable: true });
  expect(m.cell(1, 1)).toMatchObject({ value: int(42), edited: false });
  expect(m.rowState(1)).toBeNull();
  expect(m.rowState(2)).toBe("delete");
  expect(m.cell(2, 3).editable).toBe(false);
  expect(m.rowKeyAt(3)).toEqual(key(3));
  expect(m.rows[0]).toMatchObject({ kind: "insert", tempId: a });
});

test("numeric columns: by their loaded values, else by their type; new rows have no row number", () => {
  const data = rs([row(1), row(2, { t: "null" })]);
  s().addInsert(T, obj);
  const m = model(data);
  // id, order_id, line: ints; note: text; total: decimal; data: NULL only, so its type (bytea).
  expect(m.numeric).toEqual([true, true, true, false, true, false]);
  // Loaded rows keep their number on the page, whatever is inserted above them.
  expect([0, 1, 2].map((r) => m.rowNumber(r))).toEqual([null, 1, 2]);
  // An empty page (a new row in an empty table): the column's type decides.
  expect(model(rs([])).numeric).toEqual([true, true, true, false, true, false]);
  // A column mixing numbers and text (SQLite) is not numeric.
  expect(model(rs([row(1), row(2, int(5))])).numeric[3]).toBe(false);
  expect(model(rs([row(1, int(4)), row(2, int(5))])).numeric[3]).toBe(true);
});

test("numeric types of every dialect, modifiers and unsigned aside", () => {
  const types = ["int unsigned", "double precision", "DECIMAL", "bigint", "real", "tinyint", "interval", "point", "money", "varchar"];
  const info = tableInfo({ columns: types.map((t, i) => col(`c${i}`, { typeName: t, baseType: t })) });
  const data: ResultSet = { columns: types.map((_, i) => ({ name: `c${i}`, typeName: "x" })), rows: [], truncated: false };
  expect(buildGridModel(data, info, undefined, false, sqlCapabilities("postgres")).numeric).toEqual([
    true, true, true, true, true, true, false, false, false, false,
  ]);
  // Without the table info (not loaded yet): numbers only from the values.
  expect(buildGridModel(data, null, undefined, false, null).numeric).toEqual(types.map(() => false));
});

test("a failed change marks its row", () => {
  const data = rs([row(1)]);
  s().toggleDelete(T, obj, key(1));
  usePendingChanges.setState((st) => ({
    tabs: { ...st.tabs, [T]: { ...st.tabs[T], errors: { [`delete:${rowKeyId(key(1))}`]: "stale" } } },
  }));
  expect(model(data).rowState(0)).toBe("failed");
  expect(model(data).rowError(0)).toBe("stale");
});

test("read-only tables, locked grids and rows without a usable key", () => {
  const nullKey = row(5);
  nullKey[2] = { t: "null" };
  const long: CellValue = { t: "longText", v: { preview: "p", len: 20000 } };
  const data = rs([row(1, long), nullKey]);
  const m = model(data);
  expect(m.cell(0, 3)).toMatchObject({ editable: true, truncated: true });
  expect(m.cell(1, 3)).toMatchObject({ editable: false, reason: strings.grid.nullKey });
  expect(m.rowKeyAt(1)).toBeNull();
  expect(model(data, tableInfo(), true).cell(0, 3).editable).toBe(false);
  const view = model(data, tableInfo({ kind: "view", rowKey: null }));
  expect(view.cell(0, 3)).toMatchObject({ editable: false, reason: strings.grid.readOnlyView });
  expect(buildGridModel(data, null, undefined, false, null).cell(0, 3).editable).toBe(false);
});

test("a page's rowids complete the key of rows whose key holds NULL", () => {
  const info = tableInfo({ rowKey: ["note"], primaryKey: ["note"], hasRowid: true });
  const nul: CellValue = { t: "null" };
  const data: ResultSet = { ...rs([row(1, nul), row(2)]), rowIds: { column: "rowid", values: [int(7), int(8)] } };
  const m = model(data, info);
  expect(m.rowKeyAt(0)).toEqual([
    ["note", nul],
    ["rowid", int(7)],
  ]);
  expect(m.rowKeyAt(1)).toEqual([["note", { t: "text", v: "n" }]]);
  expect(m.cell(0, 3)).toMatchObject({ editable: true });
  // Without rowids such a row stays read-only.
  const plain = model(rs([row(1, nul)]), info);
  expect(plain.rowKeyAt(0)).toBeNull();
  expect(plain.cell(0, 3)).toMatchObject({ editable: false, reason: strings.grid.nullKey });
});

test("menu actions depend on the row and the cell", () => {
  const data = rs([row(1), row(2)]);
  s().setCell(T, obj, key(1), "note", { t: "null" }, row(1), names);
  s().toggleDelete(T, obj, key(2));
  s().addInsert(T, obj, { note: { t: "text", v: "x" } });
  const m = model(data);
  // Insert row, nullable cell that was set.
  expect(menuActions(m, 0, 3)).toEqual([
    "setNull",
    "setEmpty",
    "setDefault",
    "revertCell",
    "duplicateRow",
    "deleteRow",
  ]);
  // Edited cell of a loaded row: DEFAULT too (an UPDATE writes the column's default, here NULL).
  expect(menuActions(m, 1, 3)).toEqual([
    "setNull",
    "setEmpty",
    "setDefault",
    "revertCell",
    "duplicateRow",
    "deleteRow",
  ]);
  // NOT NULL integer cell without a default: no NULL, no DEFAULT (it would write NULL), and no
  // empty string either (not a text column).
  expect(menuActions(m, 1, 1)).toEqual(["duplicateRow", "deleteRow"]);
  // With a default it takes DEFAULT, except on a key column (a new key would be another row).
  const withDefault = tableInfo({
    columns: tableInfo().columns.map((c) => (c.name === "order_id" || c.name === "id" ? { ...c, default: "42" } : c)),
  });
  expect(menuActions(model(data, withDefault), 1, 0)).toEqual(["setDefault", "duplicateRow", "deleteRow"]);
  expect(menuActions(model(data, withDefault), 1, 1)).toEqual(["duplicateRow", "deleteRow"]);
  const pkOnly = tableInfo({ ...withDefault, primaryKey: ["id"] });
  expect(menuActions(model(data, pkOnly), 1, 0)).toEqual(["duplicateRow", "deleteRow"]);
  // A new row still offers it on its key columns (the INSERT leaves them out).
  expect(menuActions(model(data, withDefault), 0, 1)).toContain("setDefault");
  const varchar = tableInfo({
    columns: tableInfo().columns.map((c) =>
      c.name === "order_id" ? { ...c, typeName: "varchar(10)", baseType: "character varying" } : c,
    ),
  });
  expect(menuActions(model(data, varchar), 1, 1)).toEqual(["setEmpty", "duplicateRow", "deleteRow"]);
  // Deleted row, row marker.
  expect(menuActions(m, 2, 3)).toEqual(["duplicateRow", "restoreRow"]);
  expect(menuActions(m, 2, null)).toEqual(["duplicateRow", "restoreRow"]);
  // A commit is running: nothing.
  expect(menuActions(model(data, tableInfo(), true), 1, 3)).toEqual([]);
  // Read-only table: nothing.
  expect(menuActions(model(data, tableInfo({ rowKey: null })), 1, 3)).toEqual([]);
});

test("without gridEditing the model offers nothing: no insert, no key, no editable cell, no menu action", () => {
  const data = rs([row(1), row(2)]);
  // Even with changes already in the store (a draft from before), the model shows none of the inserts.
  s().addInsert(T, obj, { note: { t: "text", v: "x" } });
  for (const caps of [clickHouseCapabilities, null]) {
    const m = buildGridModel(data, tableInfo(), s().tabs[T], false, caps);
    expect(m.editable).toBe(false);
    expect(m.readOnly).toBe(strings.grid.readOnlyEngine);
    expect(m.rows.every((r) => r.kind === "row")).toBe(true);
    expect(m.rows.length).toBe(2);
    expect(m.rowKeyAt(0)).toBeNull();
    for (const r of [0, 1]) {
      expect(m.rowEditable(r)).toBe(false);
      for (const c of [0, 1, 2, 3]) {
        expect(m.cell(r, c)).toMatchObject({ editable: false, reason: strings.grid.readOnlyEngine });
        expect(menuActions(m, r, c)).toEqual([]);
      }
      expect(menuActions(m, r, null)).toEqual([]);
    }
  }
  // The same table on a SQL connection is editable (the reasons are the existing ones).
  const sql = buildGridModel(data, tableInfo(), s().tabs[T], false, sqlCapabilities("postgres"));
  expect(sql.editable).toBe(true);
  expect(sql.readOnly).toBeNull();
});
