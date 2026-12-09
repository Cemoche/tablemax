import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import type { Dialect, TableInfo } from "../../lib/types";
import { col, tableInfo } from "../../test/tableInfo";
import {
  columnProblems,
  commentProblem,
  editorRows,
  fragmentProblem,
  isSystemTable,
  nameProblem,
  readOnlyReason,
} from "./columnChecks";
import { EMPTY_DRAFT, type StructureDraft, addColumn, patchColumn, toggleDropColumn, updateAddedColumn } from "./draft";

const p = strings.structureEdit.columns.problems;
/** A character by its code point (never typed in this file: some are invisible). */
const ch = (code: number) => String.fromCodePoint(code);

/** `a`, `b`, `Note` and an identity `id` (the key). */
const info: TableInfo = tableInfo({
  object: { schema: "public", name: "t" },
  columns: [col("id", { typeName: "integer", nullable: false }), col("a"), col("b"), col("Note")],
  primaryKey: ["id"],
  rowKey: ["id"],
});
const byName = (name: string) => info.columns.find((c) => c.name === name)!;
const rename = (d: StructureDraft, from: string, to: string) => patchColumn(d, byName(from), { name: to });
const added = (d: StructureDraft, dialect: Dialect, name: string) => {
  const r = addColumn(d, dialect, []);
  return { draft: updateAddedColumn(r.draft, r.tempId, { name }), id: `a:${r.tempId}` };
};

test("names: empty, NUL, spaces at the ends, hidden characters, as the backend's check_name", () => {
  for (const d of ["postgres", "mySql", "sqlite"] as Dialect[]) {
    expect(nameProblem(d, ""), d).toBe(p.nameEmpty);
    expect(nameProblem(d, "   "), d).toBe(p.nameEmpty);
    expect(nameProblem(d, `a${ch(0)}b`), d).toBe(p.nameNul);
    expect(nameProblem(d, "a "), d).toBe(p.nameEdges);
    expect(nameProblem(d, " a"), d).toBe(p.nameEdges);
    // A bidi override, a zero-width space, a line separator, a tab inside.
    expect(nameProblem(d, `a${ch(0x202e)}b`), d).toBe(p.nameHidden("U+202E"));
    expect(nameProblem(d, `a${ch(0x200b)}b`), d).toBe(p.nameHidden("U+200B"));
    expect(nameProblem(d, `a${ch(0x2028)}b`), d).toBe(p.nameHidden("U+2028"));
    expect(nameProblem(d, "a\tb"), d).toBe(p.nameHidden("U+0009"));
    // Quotes, spaces inside, other scripts: every name is quoted by the backend.
    expect(nameProblem(d, 'my "odd" col'), d).toBeNull();
    expect(nameProblem(d, "prénom"), d).toBeNull();
  }
});

test("name length limits per dialect: 63 bytes on PostgreSQL, 64 characters on MySQL, 255 on SQLite", () => {
  expect(nameProblem("postgres", "a".repeat(63))).toBeNull();
  expect(nameProblem("postgres", "a".repeat(64))).toBe(p.nameTooLongBytes(63));
  // 32 two-byte characters are 64 bytes: too long on PostgreSQL, fine on MySQL.
  expect(nameProblem("postgres", "é".repeat(32))).toBe(p.nameTooLongBytes(63));
  expect(nameProblem("mySql", "é".repeat(64))).toBeNull();
  expect(nameProblem("mySql", "é".repeat(65))).toBe(p.nameTooLongChars(64));
  // A character outside the BMP counts once, as on the server.
  expect(nameProblem("mySql", ch(0x1f600).repeat(64))).toBeNull();
  expect(nameProblem("sqlite", "a".repeat(255))).toBeNull();
  expect(nameProblem("sqlite", "a".repeat(256))).toBe(p.nameTooLongChars(255));
});

test("typed fragments: empty, padded, hidden characters, length, ASCII only on MySQL", () => {
  for (const d of ["postgres", "mySql", "sqlite"] as Dialect[]) {
    expect(fragmentProblem(d, "type", ""), d).toBe(p.fragment.type.empty);
    expect(fragmentProblem(d, "type", "int "), d).toBe(p.fragment.type.edges);
    expect(fragmentProblem(d, "default", " 0"), d).toBe(p.fragment.default.edges);
    expect(fragmentProblem(d, "type", `int${ch(0x200b)}`), d).toBe(p.fragment.type.hidden("U+200B"));
    expect(fragmentProblem(d, "type", "x".repeat(256)), d).toBeNull();
    expect(fragmentProblem(d, "type", "x".repeat(257)), d).toBe(p.fragment.type.tooLong(256));
    expect(fragmentProblem(d, "default", "'abc'"), d).toBeNull();
  }
  expect(fragmentProblem("mySql", "default", "'é'")).toBe(p.fragment.default.ascii);
  expect(fragmentProblem("postgres", "default", "'é'")).toBeNull();
  expect(fragmentProblem("sqlite", "default", "'é'")).toBeNull();
});

test("comments: NUL refused, 1024 characters at most on MySQL", () => {
  expect(commentProblem("postgres", `a${ch(0)}`)).toBe(p.commentNul);
  expect(commentProblem("mySql", "x".repeat(1024))).toBeNull();
  expect(commentProblem("mySql", "x".repeat(1025))).toBe(p.commentTooLong(1024));
  expect(commentProblem("postgres", "x".repeat(5000))).toBeNull();
});

test("a rename onto an existing name is flagged per dialect's case rules", () => {
  const d = rename(EMPTY_DRAFT, "a", "note");
  // PostgreSQL: "note" and "Note" are two columns (every name is quoted).
  expect(columnProblems(info, d, "postgres").size).toBe(0);
  expect(columnProblems(info, d, "mySql").get("c:a")).toEqual({ name: p.duplicate("Note") });
  expect(columnProblems(info, d, "sqlite").get("c:a")).toEqual({ name: p.duplicate("Note") });
  // The exact name everywhere.
  const exact = rename(EMPTY_DRAFT, "a", "Note");
  for (const dialect of ["postgres", "mySql", "sqlite"] as Dialect[]) {
    expect(columnProblems(info, exact, dialect).get("c:a"), dialect).toEqual({ name: p.duplicate("Note") });
  }
});

test("a rename that only changes the case of its own name is fine everywhere", () => {
  const d = rename(EMPTY_DRAFT, "Note", "note");
  for (const dialect of ["postgres", "mySql", "sqlite"] as Dialect[]) {
    expect(columnProblems(info, d, dialect).size, dialect).toBe(0);
  }
});

test("of two changes giving the same name, the later one is flagged (as the backend refuses it)", () => {
  // A rename comes before an added column in the commit: the added one is flagged.
  let d = rename(EMPTY_DRAFT, "a", "x");
  const first = added(d, "postgres", "x");
  d = first.draft;
  expect(columnProblems(info, d, "postgres")).toEqual(new Map([[first.id, { name: p.duplicateChange("x") }]]));
  // Two added columns with one name: the second one.
  const second = added(d, "postgres", "x");
  const problems = columnProblems(info, second.draft, "postgres");
  expect(problems.get(second.id)).toEqual({ name: p.duplicateChange("x") });
  expect(problems.has("c:a")).toBe(false);
});

test("a swap a <-> b is flagged on both renames: the backend refuses reusing a name given up in the same commit", () => {
  const d = rename(rename(EMPTY_DRAFT, "a", "b"), "b", "a");
  const problems = columnProblems(info, d, "postgres");
  expect(problems.get("c:a")).toEqual({ name: p.reusesFreed("b") });
  expect(problems.get("c:b")).toEqual({ name: p.reusesFreed("a") });
});

test("dropping a column and adding one of the same name flags the addition (commit the drop first)", () => {
  const d0 = toggleDropColumn(EMPTY_DRAFT, "a");
  const { draft, id } = added(d0, "mySql", "A");
  const problems = columnProblems(info, draft, "mySql");
  expect(problems.get(id)).toEqual({ name: p.reusesFreed("a") });
  expect(problems.has("c:a")).toBe(false);
  // On PostgreSQL "A" is another name.
  expect(columnProblems(info, added(d0, "postgres", "A").draft, "postgres").size).toBe(0);
});

test("typed type, default and comment of a change are checked; an added column's too", () => {
  let d = patchColumn(EMPTY_DRAFT, byName("a"), { typeName: "", default: { t: "expression", v: "'x' " }, comment: `c${ch(0)}` });
  const r = addColumn(d, "postgres", []);
  d = updateAddedColumn(r.draft, r.tempId, { name: "", typeName: "int ", default: { t: "expression", v: "0" } });
  const problems = columnProblems(info, d, "postgres");
  expect(problems.get("c:a")).toEqual({ type: p.fragment.type.empty, default: p.fragment.default.edges, comment: p.commentNul });
  expect(problems.get(`a:${r.tempId}`)).toEqual({ name: p.nameEmpty, type: p.fragment.type.edges });
  // NULL and no default are no typed text.
  const none = patchColumn(EMPTY_DRAFT, byName("b"), { default: { t: "null" } });
  expect(columnProblems(info, none, "postgres").size).toBe(0);
});

test("dropping every column flags the last drop; a change to a column gone from the table is flagged", () => {
  let d = EMPTY_DRAFT;
  for (const c of info.columns) d = toggleDropColumn(d, c.name);
  expect(columnProblems(info, d, "postgres")).toEqual(new Map([["c:Note", { row: p.lastColumn }]]));
  // The table read again no longer has `b`: the draft keeps its change, flagged, never dropped.
  const changed = patchColumn(EMPTY_DRAFT, byName("b"), { typeName: "bigint" });
  const fresh = { ...info, columns: info.columns.filter((c) => c.name !== "b") };
  expect(editorRows(fresh, changed).map((r) => r.id)).toEqual(["c:id", "c:a", "c:Note", "m:b"]);
  expect(columnProblems(fresh, changed, "postgres").get("m:b")).toEqual({ row: p.missing });
});

test("editor rows: loaded columns with their draft, added ones, then the orphans", () => {
  let d = patchColumn(EMPTY_DRAFT, byName("a"), { nullable: false });
  d = toggleDropColumn(d, "b");
  const r = addColumn(d, "sqlite", info.columns.map((c) => c.name));
  const rows = editorRows(info, r.draft);
  expect(rows.map((x) => x.id)).toEqual(["c:id", "c:a", "c:b", "c:Note", `a:${r.tempId}`]);
  expect(rows[1]).toMatchObject({ kind: "existing", patch: { nullable: false }, dropped: false });
  expect(rows[2]).toMatchObject({ kind: "existing", patch: null, dropped: true });
  // A line keeps the draft's own objects: an unrelated change re-renders nothing else.
  const again = editorRows(info, patchColumn(r.draft, byName("Note"), { typeName: "int" }));
  expect((again[1] as { patch: unknown }).patch).toBe((rows[1] as { patch: unknown }).patch);
  expect((again[4] as { column: unknown }).column).toBe((rows[4] as { column: unknown }).column);
});

test("read-only: views and system tables only; a table without a key is altered like any other", () => {
  expect(readOnlyReason({ ...info, kind: "view" }, "postgres")).toBe("view");
  expect(readOnlyReason(info, "postgres")).toBeNull();
  // No key needed to alter a table (spec §3, ddl::validate).
  expect(readOnlyReason(tableInfo({ rowKey: null, primaryKey: [] }), "postgres")).toBeNull();
  expect(readOnlyReason({ ...info, object: { schema: "main", name: "sqlite_sequence" } }, "sqlite")).toBe("system");
});

test("system schemas compare as the engine does: exactly on PostgreSQL and ClickHouse", () => {
  const sys = (dialect: Dialect, schema: string, name = "t") => isSystemTable(dialect, { schema, name });
  // PostgreSQL: every name is quoted, so a user's "Information_Schema" is not the catalog.
  expect(sys("postgres", "pg_catalog", "pg_class")).toBe(true);
  expect(sys("postgres", "information_schema", "tables")).toBe(true);
  expect(sys("postgres", "pg_toast")).toBe(true);
  expect(sys("postgres", "pg_toast_temp_3")).toBe(true);
  expect(sys("postgres", "Information_Schema")).toBe(false);
  expect(sys("postgres", "PG_CATALOG")).toBe(false);
  expect(sys("postgres", "public", "pg_like_name")).toBe(false);
  // MySQL / MariaDB: database names are case-sensitive on Linux; INFORMATION_SCHEMA is the
  // server's own whatever its case.
  expect(sys("mySql", "mysql", "user")).toBe(true);
  expect(sys("mySql", "performance_schema")).toBe(true);
  expect(sys("mySql", "sys")).toBe(true);
  expect(sys("mySql", "INFORMATION_SCHEMA")).toBe(true);
  expect(sys("mySql", "MySQL")).toBe(false);
  expect(sys("mySql", "shop", "user")).toBe(false);
  // SQL Server: schema names under a case-insensitive collation.
  expect(sys("sqlServer", "SYS")).toBe(true);
  expect(sys("sqlServer", "dbo")).toBe(false);
  // ClickHouse: case-sensitive, both information schemas.
  expect(sys("clickHouse", "system")).toBe(true);
  expect(sys("clickHouse", "INFORMATION_SCHEMA")).toBe(true);
  expect(sys("clickHouse", "System")).toBe(false);
  // SQLite reserves "sqlite_" names in any case, whatever the schema.
  expect(sys("sqlite", "main", "sqlite_sequence")).toBe(true);
  expect(sys("sqlite", "aux", "SQLITE_stat1")).toBe(true);
  expect(sys("sqlite", "main", "my_sqlite_notes")).toBe(false);
});
