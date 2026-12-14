import { expect, test } from "vitest";
import type { AlterOp } from "../../lib/types";
import { col, tableInfo } from "../../test/tableInfo";
import {
  EMPTY_DRAFT,
  NEW_COLUMN_TYPE,
  addColumn,
  addIndex,
  columnNamesAfter,
  defaultIndexName,
  draftCount,
  draftEntries,
  isStructureEntryId,
  patchColumn,
  removeAddedColumn,
  renameTable,
  revertEntry,
  sameName,
  toggleDropColumn,
  toggleDropIndex,
  updateAddedColumn,
  updateAddedIndex,
} from "./draft";

const info = tableInfo();
const note = info.columns.find((c) => c.name === "note")!;
const line = info.columns.find((c) => c.name === "line")!;
const ops = (d: typeof EMPTY_DRAFT): AlterOp[] => draftEntries(d).map((e) => e.op);

test("patch_back_to_original_drops_the_attribute", () => {
  let d = patchColumn(EMPTY_DRAFT, note, { typeName: "varchar(20)" });
  d = patchColumn(d, note, { nullable: false });
  expect(ops(d)).toEqual([{ kind: "alterColumn", name: "note", patch: { typeName: "varchar(20)", nullable: false } }]);
  // The type typed back as loaded: only the nullability stays.
  d = patchColumn(d, note, { typeName: "text" });
  expect(ops(d)).toEqual([{ kind: "alterColumn", name: "note", patch: { nullable: false } }]);
  // Nothing left: no entry at all.
  d = patchColumn(d, note, { nullable: true });
  expect(draftCount(d)).toBe(0);
  expect(Object.keys(d.columns)).toEqual([]);
  // A rename back to the loaded name, a comment back to none: nothing either.
  d = patchColumn(d, note, { name: "memo", comment: "free text" });
  d = patchColumn(d, note, { name: "note", comment: "" });
  expect(draftCount(d)).toBe(0);
  // The draft given is never changed.
  expect(EMPTY_DRAFT.columns).toEqual({});
});

test("null_and_none_defaults_match_a_missing_default", () => {
  // `note` has no default (loaded null): neither "no default" nor DEFAULT NULL is a change.
  expect(draftCount(patchColumn(EMPTY_DRAFT, note, { default: { t: "none" } }))).toBe(0);
  expect(draftCount(patchColumn(EMPTY_DRAFT, note, { default: { t: "null" } }))).toBe(0);
  const withDefault = col("status", { default: "'new'::text" });
  expect(draftCount(patchColumn(EMPTY_DRAFT, withDefault, { default: { t: "expression", v: "'new'::text" } }))).toBe(0);
  const d = patchColumn(EMPTY_DRAFT, withDefault, { default: { t: "none" } });
  expect(ops(d)).toEqual([{ kind: "alterColumn", name: "status", patch: { default: { t: "none" } } }]);
  expect(ops(patchColumn(EMPTY_DRAFT, note, { default: { t: "expression", v: "''" } }))).toEqual([
    { kind: "alterColumn", name: "note", patch: { default: { t: "expression", v: "''" } } },
  ]);
});

test("drop_discards_the_patch_and_restore_comes_back_without_it", () => {
  let d = patchColumn(EMPTY_DRAFT, note, { typeName: "varchar(20)" });
  d = toggleDropColumn(d, "note");
  expect(ops(d)).toEqual([{ kind: "dropColumn", name: "note" }]);
  // A dropped column takes no change.
  expect(patchColumn(d, note, { nullable: false })).toBe(d);
  d = toggleDropColumn(d, "note");
  expect(draftCount(d)).toBe(0);
  // The same for an index.
  d = toggleDropIndex(d, "order_lines_note_idx");
  expect(ops(d)).toEqual([{ kind: "dropIndex", name: "order_lines_note_idx" }]);
  expect(draftCount(toggleDropIndex(d, "order_lines_note_idx"))).toBe(0);
});

test("entries_in_canonical_order", () => {
  let d = renameTable(EMPTY_DRAFT, info, "lines");
  const { draft: withIndex, tempId: idx } = addIndex(d);
  d = updateAddedIndex(withIndex, idx, { columns: ["note"] }, "order_lines");
  const { draft: withColumn, tempId: colId } = addColumn(d, "postgres", columnNamesAfter(info, d));
  d = patchColumn(withColumn, note, { nullable: false });
  d = toggleDropColumn(d, "data");
  d = toggleDropIndex(d, "old_idx");
  const entries = draftEntries(d);
  expect(entries.map((e) => e.id)).toEqual([
    "dropIndex:old_idx",
    "dropColumn:data",
    "alterColumn:note",
    `addColumn:${colId}`,
    `addIndex:${idx}`,
    "renameTable",
  ]);
  expect(entries.map((e) => e.op)).toEqual([
    { kind: "dropIndex", name: "old_idx" },
    { kind: "dropColumn", name: "data" },
    { kind: "alterColumn", name: "note", patch: { nullable: false } },
    { kind: "addColumn", column: { name: "column_1", typeName: "text", nullable: true, default: { t: "none" } } },
    { kind: "addIndex", index: { name: "order_lines_note_idx", columns: ["note"], unique: false } },
    { kind: "renameTable", name: "lines" },
  ]);
  expect(draftCount(d)).toBe(6);
  expect(entries.every((e) => isStructureEntryId(e.id))).toBe(true);
  expect(isStructureEntryId("update:[]")).toBe(false);
  expect(isStructureEntryId("insert:new-1")).toBe(false);
});

test("revert_entry_by_id", () => {
  let d = renameTable(EMPTY_DRAFT, info, "lines");
  const a = addIndex(d);
  const b = addColumn(a.draft, "sqlite", []);
  d = patchColumn(b.draft, note, { typeName: "varchar(9)" });
  d = toggleDropColumn(d, "data");
  d = toggleDropIndex(d, "old_idx");
  for (const id of ["dropIndex:old_idx", "dropColumn:data", "alterColumn:note", `addColumn:${b.tempId}`, `addIndex:${a.tempId}`]) {
    const before = draftCount(d);
    d = revertEntry(d, id);
    expect(draftCount(d)).toBe(before - 1);
    expect(draftEntries(d).map((e) => e.id)).not.toContain(id);
  }
  expect(draftEntries(d).map((e) => e.id)).toEqual(["renameTable"]);
  d = revertEntry(d, "renameTable");
  expect(draftCount(d)).toBe(0);
  // An unknown id changes nothing.
  expect(revertEntry(d, "update:x")).toBe(d);
});

test("added_column_names_are_unique", () => {
  const existing = ["id", "column_1", "column_3"];
  const first = addColumn(EMPTY_DRAFT, "mySql", existing);
  const second = addColumn(first.draft, "mySql", existing);
  expect(first.tempId).not.toBe(second.tempId);
  expect(second.draft.addedColumns.map((a) => a.column)).toEqual([
    { name: "column_2", typeName: NEW_COLUMN_TYPE.mySql, nullable: true, default: { t: "none" } },
    { name: "column_4", typeName: NEW_COLUMN_TYPE.mySql, nullable: true, default: { t: "none" } },
  ]);
  // A renamed added column frees its name; its tempId stays.
  let d = updateAddedColumn(second.draft, first.tempId, { name: "label", typeName: "varchar(40)" });
  expect(d.addedColumns[0]).toEqual({
    tempId: first.tempId,
    column: { name: "label", typeName: "varchar(40)", nullable: true, default: { t: "none" } },
  });
  d = addColumn(d, "mySql", existing).draft;
  expect(d.addedColumns.map((a) => a.column.name)).toEqual(["label", "column_4", "column_2"]);
  d = removeAddedColumn(d, first.tempId);
  expect(d.addedColumns.map((a) => a.column.name)).toEqual(["column_4", "column_2"]);
  // Each dialect has a type for a new column.
  for (const dialect of ["postgres", "mySql", "sqlite"] as const) expect(NEW_COLUMN_TYPE[dialect]).not.toBe("");
});

test("column_names_after_follow_renames_adds_and_drops", () => {
  let d = patchColumn(EMPTY_DRAFT, note, { name: "memo" });
  d = patchColumn(d, line, { nullable: true });
  d = toggleDropColumn(d, "data");
  const added = addColumn(d, "postgres", columnNamesAfter(info, d));
  d = updateAddedColumn(added.draft, added.tempId, { name: "added_at" });
  expect(columnNamesAfter(info, d)).toEqual(["order_id", "line", "id", "memo", "total", "added_at"]);
  // A column named like an Object.prototype key is an ordinary column.
  const odd = tableInfo({ columns: [col("__proto__"), col("constructor")] });
  const o = patchColumn(EMPTY_DRAFT, odd.columns[0], { name: "proto" });
  expect(columnNamesAfter(odd, o)).toEqual(["proto", "constructor"]);
  expect(ops(o)).toEqual([{ kind: "alterColumn", name: "__proto__", patch: { name: "proto" } }]);
});

test("default_index_name_until_the_name_is_typed", () => {
  expect(defaultIndexName("orders", ["customer_id", "placed_at"], false)).toBe("orders_customer_id_placed_at_idx");
  expect(defaultIndexName("orders", ["email"], true)).toBe("orders_email_key");
  const { draft, tempId } = addIndex(EMPTY_DRAFT);
  let d = updateAddedIndex(draft, tempId, { columns: ["note"] }, "order_lines");
  expect(d.addedIndexes[0]).toEqual({
    tempId,
    index: { name: "order_lines_note_idx", columns: ["note"], unique: false },
    nameTouched: false,
  });
  d = updateAddedIndex(d, tempId, { unique: true }, "order_lines");
  expect(d.addedIndexes[0].index.name).toBe("order_lines_note_key");
  // Typed: kept whatever the columns become.
  d = updateAddedIndex(d, tempId, { name: "by_note" }, "order_lines");
  d = updateAddedIndex(d, tempId, { columns: ["note", "line"] }, "order_lines");
  expect(d.addedIndexes[0]).toMatchObject({ index: { name: "by_note", columns: ["note", "line"] }, nameTouched: true });
  // Emptied: proposed again.
  d = updateAddedIndex(d, tempId, { name: "" }, "order_lines");
  expect(d.addedIndexes[0]).toMatchObject({ index: { name: "order_lines_note_line_key" }, nameTouched: false });
});

test("renaming the table back to its name clears the rename", () => {
  let d = renameTable(EMPTY_DRAFT, info, "lines");
  expect(d.rename).toBe("lines");
  d = renameTable(d, info, "order_lines");
  expect(d.rename).toBeNull();
  expect(renameTable(EMPTY_DRAFT, info, "").rename).toBeNull();
});

test("same name: exact on PostgreSQL and ClickHouse, case-insensitive on MySQL and SQL Server, ASCII on SQLite", () => {
  expect(sameName("postgres", "note", "note")).toBe(true);
  expect(sameName("postgres", "note", "Note")).toBe(false);
  expect(sameName("clickHouse", "note", "Note")).toBe(false);
  expect(sameName("mySql", "note", "NOTE")).toBe(true);
  expect(sameName("mySql", "été", "ÉTÉ")).toBe(true);
  expect(sameName("sqlServer", "note", "NOTE")).toBe(true);
  expect(sameName("sqlite", "note", "NOTE")).toBe(true);
  // SQLite folds A-Z only.
  expect(sameName("sqlite", "été", "ÉTÉ")).toBe(false);
});
