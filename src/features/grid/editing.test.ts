import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import type { CellValue } from "../../lib/types";
import {
  clickHouseCapabilities,
  documentCapabilities,
  keyValueCapabilities,
  sqlCapabilities,
} from "../../stores/workspaces";
import { col, tableInfo } from "../../test/tableInfo";
import {
  acceptsEmptyString,
  cellEditability,
  cellText,
  insertValuesOf,
  isTruncated,
  matchesOriginal,
  parseEditorInput,
  readOnlyReason,
  rowIdAt,
  rowKeyIssue,
  rowKeyOf,
} from "./editing";

const sql = sqlCapabilities("postgres");
const columns = ["id", "order_id", "line", "note", "total", "data"];
const int = (v: number): CellValue => ({ t: "int", v });
const text = (v: string): CellValue => ({ t: "text", v });

test("rowKeyOf follows the row key order of a composite primary key", () => {
  const row = [int(9), int(42), int(3), text("x"), { t: "decimal", v: "1.50" } as CellValue, { t: "null" } as CellValue];
  expect(rowKeyOf(tableInfo(), columns, row, sql)).toEqual([
    ["order_id", int(42)],
    ["line", int(3)],
  ]);
  expect(rowKeyIssue(tableInfo(), columns, row, sql)).toBeNull();
});

test("rowKeyOf is null when a key value is truncated, NULL or missing", () => {
  const info = tableInfo({ rowKey: ["note"], primaryKey: [] });
  const long: CellValue = { t: "longText", v: { preview: "abc", len: 20000 } };
  expect(rowKeyOf(info, columns, [int(1), int(1), int(1), long, int(0), int(0)], sql)).toBeNull();
  expect(rowKeyIssue(info, columns, [int(1), int(1), int(1), long, int(0), int(0)], sql)).toBe(
    strings.grid.truncatedKey,
  );
  const nul: CellValue = { t: "null" };
  expect(rowKeyOf(info, columns, [int(1), int(1), int(1), nul, int(0), int(0)], sql)).toBeNull();
  expect(rowKeyIssue(info, columns, [int(1), int(1), int(1), nul, int(0), int(0)], sql)).toBe(
    strings.grid.nullKey,
  );
  const bytesKey = tableInfo({ rowKey: ["data"] });
  const cut: CellValue = { t: "bytes", v: { len: 65, hexPreview: "00".repeat(64) } };
  const whole: CellValue = { t: "bytes", v: { len: 2, hexPreview: "beef" } };
  expect(rowKeyOf(bytesKey, columns, [int(1), int(1), int(1), nul, nul, cut], sql)).toBeNull();
  expect(rowKeyOf(bytesKey, columns, [int(1), int(1), int(1), nul, nul, whole], sql)).toEqual([["data", whole]]);
  expect(rowKeyOf(tableInfo(), ["id"], [int(1)], sql)).toBeNull();
  expect(rowKeyOf(tableInfo({ rowKey: null }), columns, [], sql)).toBeNull();
});

test("a NULL key value is found by the row's rowid (SQLite keys that may hold NULL)", () => {
  const info = tableInfo({ rowKey: ["note", "line"], primaryKey: ["note", "line"], hasRowid: true });
  const nul: CellValue = { t: "null" };
  const row = [int(1), int(1), int(3), nul, int(0), int(0)];
  const rowId = { column: "rowid", value: int(17) };
  expect(rowKeyIssue(info, columns, row, sql, rowId)).toBeNull();
  expect(rowKeyOf(info, columns, row, sql, rowId)).toEqual([
    ["note", nul],
    ["line", int(3)],
    ["rowid", int(17)],
  ]);
  // Without a rowid the row cannot be found; a key without NULL keeps its own values.
  expect(rowKeyIssue(info, columns, row, sql)).toBe(strings.grid.nullKey);
  expect(rowKeyOf(info, columns, row, sql, null)).toBeNull();
  const keyed = [int(1), int(1), int(3), text("a"), int(0), int(0)];
  expect(rowKeyOf(info, columns, keyed, sql, rowId)).toEqual([
    ["note", text("a")],
    ["line", int(3)],
  ]);
  // A truncated key value stays unusable.
  const long: CellValue = { t: "longText", v: { preview: "abc", len: 20000 } };
  expect(rowKeyIssue(info, columns, [int(1), int(1), long, nul, int(0), int(0)], sql, rowId)).toBe(
    strings.grid.truncatedKey,
  );
});

test("rowIdAt reads a page's rowids", () => {
  const ids = { column: "_rowid_", values: [int(4), { t: "null" } as CellValue] };
  expect(rowIdAt(ids, 0)).toEqual({ column: "_rowid_", value: int(4) });
  expect(rowIdAt(ids, 1)).toBeNull();
  expect(rowIdAt(ids, 2)).toBeNull();
  expect(rowIdAt(undefined, 0)).toBeNull();
});

test("cellEditability: generated, binary and read-only tables are not editable", () => {
  const info = tableInfo();
  expect(cellEditability(info, "note", text("x"), sql)).toEqual({ editable: true });
  expect(cellEditability(info, "total", int(1), sql)).toEqual({
    editable: false,
    reason: strings.grid.generatedColumn,
  });
  // A bytea column holding NULL is still binary.
  expect(cellEditability(info, "data", { t: "null" }, sql)).toEqual({
    editable: false,
    reason: strings.grid.binaryReadOnly,
  });
  expect(cellEditability(info, "note", { t: "bytes", v: { len: 1, hexPreview: "00" } }, sql).editable).toBe(false);
  const view = tableInfo({ kind: "view", rowKey: null, primaryKey: [] });
  expect(cellEditability(view, "note", text("x"), sql)).toEqual({
    editable: false,
    reason: strings.grid.readOnlyView,
  });
  const keyless = tableInfo({ rowKey: null, primaryKey: [] });
  expect(cellEditability(keyless, "note", text("x"), sql)).toEqual({
    editable: false,
    reason: strings.grid.readOnlyNoKey,
  });
  expect(readOnlyReason(info, sql)).toBeNull();
  expect(readOnlyReason(view, sql)).toBe(strings.grid.readOnlyView);
});

test("parseEditorInput keeps NULL, DEFAULT and empty strings apart", () => {
  expect(parseEditorInput("", {})).toEqual({ t: "text", v: "" });
  expect(parseEditorInput("NULL", {})).toEqual({ t: "text", v: "NULL" });
  expect(parseEditorInput("x", { setNull: true })).toEqual({ t: "null" });
  expect(parseEditorInput("x", { setDefault: true })).toEqual({ t: "default" });
});

test("matchesOriginal compares a typed value with the loaded one", () => {
  expect(matchesOriginal({ t: "text", v: "5" }, int(5))).toBe(true);
  expect(matchesOriginal({ t: "text", v: "" }, { t: "null" })).toBe(false);
  expect(matchesOriginal({ t: "null" }, { t: "null" })).toBe(true);
  expect(matchesOriginal({ t: "text", v: "true" }, { t: "bool", v: true })).toBe(true);
  expect(matchesOriginal({ t: "text", v: "abc" }, { t: "longText", v: { preview: "abc", len: 20000 } })).toBe(false);
  expect(matchesOriginal({ t: "default" }, int(1))).toBe(false);
  expect(cellText({ t: "json", v: '{"a": 1}' })).toBe('{"a": 1}');
  expect(isTruncated({ t: "longText", v: { preview: "a", len: 2 } })).toBe(true);
  expect(isTruncated({ t: "bytes", v: { len: 2, hexPreview: "beef" } })).toBe(false);
});

test("insertValuesOf copies a row without auto, generated or binary columns", () => {
  const long: CellValue = { t: "longText", v: { preview: "abc", len: 20000 } };
  const row = [int(9), int(42), int(3), long, int(7), { t: "bytes", v: { len: 1, hexPreview: "00" } } as CellValue];
  expect(insertValuesOf(tableInfo(), columns, row)).toEqual({
    values: { order_id: { t: "text", v: "42" }, line: { t: "text", v: "3" } },
    truncated: ["note"],
  });
  const withNull = [int(9), int(42), int(4), { t: "null" } as CellValue, int(7), { t: "null" } as CellValue];
  expect(insertValuesOf(tableInfo(), columns, withNull).values.note).toEqual({ t: "null" });
});

test("binary comes from the backend flag, not the type name", () => {
  const info = tableInfo({
    columns: [...tableInfo().columns, col("raw", { typeName: "blob_like_text" }), col("bits", { typeName: "bit(8)", binary: true })],
  });
  expect(cellEditability(info, "raw", text("x"), sql)).toEqual({ editable: true });
  expect(cellEditability(info, "bits", text("1"), sql).editable).toBe(false);
});

test("insertValuesOf copies pending edits over the loaded values", () => {
  const row = [int(9), int(42), int(3), text("old"), int(7), { t: "null" } as CellValue];
  const edits = Object.assign(Object.create(null), {
    note: { t: "text", v: "edited" },
    total: { t: "text", v: "99" },
  });
  const { values, truncated } = insertValuesOf(tableInfo(), columns, row, edits);
  expect(values.note).toEqual({ t: "text", v: "edited" });
  expect(values.total).toBeUndefined();
  expect(truncated).toEqual([]);
  // A pending value replaces a truncated one: nothing left to load.
  const long: CellValue = { t: "longText", v: { preview: "abc", len: 20000 } };
  const r2 = [int(9), int(42), int(3), long, int(7), { t: "null" } as CellValue];
  expect(insertValuesOf(tableInfo(), columns, r2, edits).truncated).toEqual([]);
});

test("columns named __proto__ and constructor are plain keys", () => {
  const info = tableInfo({
    columns: [col("id", { nullable: false }), col("__proto__"), col("constructor")],
    rowKey: ["id"],
    primaryKey: ["id"],
  });
  const names = ["id", "__proto__", "constructor"];
  const { values } = insertValuesOf(info, names, [int(1), text("p"), text("c")]);
  expect(Object.getPrototypeOf(values)).toBeNull();
  expect(Object.keys(values)).toEqual(["id", "__proto__", "constructor"]);
  expect(values["__proto__"]).toEqual({ t: "text", v: "p" });
});

test("only character columns offer the empty string", () => {
  const yes = ["text", "character varying", "bpchar", "varchar(20)", "char(3)", "longtext", "tinytext",
    "citext", "NVARCHAR(10)", "CLOB", "set('a','b')", ""];
  const no = ["integer", "numeric", "boolean", "date", "timestamp with time zone", "uuid", "jsonb", "json",
    "text[]", "enum('a','b')", "REAL", "DATETIME", "tinyint(1)", "bit(3)"];
  for (const t of yes) expect(acceptsEmptyString(col("c", { baseType: t })), t).toBe(true);
  for (const t of no) expect(acceptsEmptyString(col("c", { baseType: t })), t).toBe(false);
  expect(acceptsEmptyString(col("c", { baseType: "text", binary: true }))).toBe(false);
});

const ch = clickHouseCapabilities;
const engine = strings.grid.readOnlyEngine;

test("engine_read_only_reason_wins: without gridEditing the engine reason comes before the view and no-key ones", () => {
  const keyless = tableInfo({ rowKey: null, primaryKey: [] });
  const view = tableInfo({ kind: "view", rowKey: null, primaryKey: [] });
  // A ClickHouse table without a key: the engine message, not the key's.
  expect(readOnlyReason(keyless, ch)).toBe(engine);
  expect(readOnlyReason(view, ch)).toBe(engine);
  // A table that WOULD be editable is read-only all the same.
  expect(readOnlyReason(tableInfo(), ch)).toBe(engine);
  // The table's info is not loaded yet: the engine reason already stands.
  expect(readOnlyReason(null, ch)).toBe(engine);
  expect(engine).toBe(
    "Read-only: rows of this database cannot be edited in the grid yet. Use the SQL editor to change data.",
  );
});

test("sql_capabilities_keep_existing_reasons: with gridEditing the view, then the key, then nothing", () => {
  for (const dialect of ["postgres", "mySql", "sqlite", "sqlServer"] as const) {
    const caps = sqlCapabilities(dialect);
    expect(readOnlyReason(tableInfo(), caps)).toBeNull();
    expect(readOnlyReason(tableInfo({ kind: "view", rowKey: null, primaryKey: [] }), caps)).toBe(strings.grid.readOnlyView);
    expect(readOnlyReason(tableInfo({ rowKey: null, primaryKey: [] }), caps)).toBe(strings.grid.readOnlyNoKey);
  }
  expect(readOnlyReason(null, sql)).toBeNull();
});

test("capabilities not loaded yet, or unknown, are not editable (fail closed)", () => {
  for (const caps of [null, undefined, { gridEditing: false }]) {
    expect(readOnlyReason(tableInfo(), caps)).toBe(engine);
    expect(rowKeyIssue(tableInfo(), columns, [int(9), int(42), int(3), text("x"), int(1), int(0)], caps)).toBe(engine);
    expect(cellEditability(tableInfo(), "note", text("x"), caps)).toEqual({ editable: false, reason: engine });
  }
  // A value that is not a clear `true` is no either (a stale or malformed report).
  expect(readOnlyReason(tableInfo(), { gridEditing: "yes" } as unknown as { gridEditing: boolean })).toBe(engine);
});

test("the engine reason points to the SQL editor only where there is one (ClickHouse yes, documents and keys no)", () => {
  expect(readOnlyReason(tableInfo(), clickHouseCapabilities)).toBe(engine);
  for (const caps of [documentCapabilities, keyValueCapabilities]) {
    expect(readOnlyReason(tableInfo(), caps)).toBe(strings.grid.readOnlyEngineNoSql);
  }
});

test("without gridEditing a row has no key, an issue naming the engine, and no cell is editable", () => {
  const row = [int(9), int(42), int(3), text("x"), int(1), int(0)];
  expect(rowKeyOf(tableInfo(), columns, row, ch)).toBeNull();
  expect(rowKeyIssue(tableInfo(), columns, row, ch)).toBe(engine);
  expect(rowKeyIssue(tableInfo({ rowKey: null }), columns, row, ch)).toBe(engine);
  expect(cellEditability(tableInfo(), "note", text("x"), ch)).toEqual({ editable: false, reason: engine });
  expect(cellEditability(tableInfo(), "nope", null, ch)).toEqual({ editable: false, reason: engine });
});

test("sql_server_identity_cells_are_read_only", () => {
  // tableInfo(): `id` is an auto-increment column.
  const sqlServer = { ...sqlCapabilities("sqlServer"), identityReadOnly: true };
  expect(cellEditability(tableInfo(), "id", int(1), sqlServer)).toEqual({
    editable: false,
    reason: strings.grid.identityColumn,
  });
  expect(cellEditability(tableInfo(), "id", null, sqlServer).editable).toBe(false);
  expect(cellEditability(tableInfo(), "note", text("x"), sqlServer)).toEqual({ editable: true });
  // Elsewhere a serial / AUTO_INCREMENT value can be written.
  expect(cellEditability(tableInfo(), "id", int(1), sql)).toEqual({ editable: true });
});
