import { expect, test } from "vitest";
import { ANY_OPS, ARITY } from "../../lib/quickFilter";
import { strings } from "../../lib/strings";
import type { Filter } from "../../lib/types";
import {
  ANY_COLUMN,
  arityOf,
  draftsFromFilters,
  filtersFromDrafts,
  newDraft,
  opsFor,
  RAW_SQL,
  withColumn,
  withOp,
} from "./filterDrafts";

test("ILIKE is offered on PostgreSQL only", () => {
  expect(opsFor("postgres", "name")).toContain("ilike");
  expect(opsFor("mySql", "name")).not.toContain("ilike");
  expect(opsFor("sqlite", "name")).not.toContain("ilike");
  expect(opsFor("mySql", "name")).toContain("like");
});

test("any column is limited to =, contains, not contains and LIKE", () => {
  expect(opsFor("postgres", ANY_COLUMN)).toEqual(["eq", "contains", "notContains", "like"]);
  expect(opsFor("postgres", "name")).not.toContain("raw");
});

test("arity per operator", () => {
  expect(arityOf("isNull")).toBe(0);
  expect(arityOf("isNotNull")).toBe(0);
  expect(arityOf("eq")).toBe(1);
  expect(arityOf("raw")).toBe(1);
  expect(arityOf("between")).toBe(2);
  expect(arityOf("notBetween")).toBe(2);
  expect(arityOf("in")).toBe("list");
  expect(arityOf("notIn")).toBe("list");
});

test("switching to any column resets an operator it does not allow", () => {
  const d = withOp(newDraft(["status"]), "gt");
  expect(withColumn(d, ANY_COLUMN).op).toBe("eq");
  const c = withOp(newDraft(["status"]), "contains");
  expect(withColumn(c, ANY_COLUMN).op).toBe("contains");
  expect(withColumn(c, RAW_SQL).op).toBe("raw");
  expect(withColumn(withColumn(c, RAW_SQL), "status").op).toBe("eq");
});

test("changing the operator keeps the values that still fit", () => {
  let d = withOp(newDraft(["total"]), "between");
  d = { ...d, values: ["1", "9"] };
  expect(withOp(d, "eq").values).toEqual(["1"]);
  expect(withOp(d, "isNull").values).toEqual([]);
  expect(withOp(withOp(d, "eq"), "between").values).toEqual(["1", ""]);
  expect(withOp(d, "in").list).toBe("1, 9");
});

test("filters → drafts → filters round-trips, raw and any column included", () => {
  const filters: Filter[] = [
    { column: "status", op: "eq", values: ["paid"] },
    { column: null, op: "contains", values: ["x"] },
    { column: "id", op: "in", values: ["1", "a, b"] },
    { column: "total", op: "between", values: ["1", "9"] },
    { column: "notes", op: "isNotNull", values: [] },
    { column: null, op: "raw", values: ["total > 2 * id"] },
  ];
  const drafts = draftsFromFilters(filters);
  expect(drafts.map((d) => d.column)).toEqual(["status", ANY_COLUMN, "id", "total", "notes", RAW_SQL]);
  expect(drafts[2].list).toBe("1, 'a, b'");
  const r = filtersFromDrafts(drafts);
  expect(r.filters).toEqual(filters);
  expect(r.errors).toEqual({});
  expect(r.byRow[drafts[5].id]).toEqual([filters[5]]);
});

test("raw_sql_mode_uses_quick_syntax: a Raw SQL row in the quick syntax gives bound filters", () => {
  const raw = (text: string) => ({ ...withColumn(newDraft(["status"]), RAW_SQL), values: [text] });
  const one = raw("status contains 'pa'");
  const two = raw("status = 'paid' AND total > 5");
  const sql = raw("total > 2 * cost");
  const columns = ["status", "total", "cost"];
  const and = filtersFromDrafts([one, two, sql], { columns, combine: "and" });
  expect(and.byRow[one.id]).toEqual([{ column: "status", op: "contains", values: ["pa"] }]);
  expect(and.byRow[two.id]).toEqual([
    { column: "status", op: "eq", values: ["paid"] },
    { column: "total", op: "gt", values: ["5"] },
  ]);
  expect(and.byRow[sql.id]).toEqual([{ column: null, op: "raw", values: ["total > 2 * cost"] }]);
  expect(and.filters).toHaveLength(4);
  // Under OR a row of several conditions stays one SQL condition.
  const or = filtersFromDrafts([one, two], { columns, combine: "or" });
  expect(or.byRow[two.id]).toEqual([{ column: null, op: "raw", values: ["status = 'paid' AND total > 5"] }]);
  expect(or.filters).toHaveLength(2);
});

test("a Raw SQL row with ILIKE is an error on MySQL and SQLite (write LIKE), fine on PostgreSQL", () => {
  const row = { ...withColumn(newDraft(["note"]), RAW_SQL), values: ["note ILIKE 'a%'"] };
  const columns = ["note"];
  expect(filtersFromDrafts([row], { columns, dialect: "postgres" }).filters).toEqual([
    { column: "note", op: "ilike", values: ["a%"] },
  ]);
  for (const dialect of ["mySql", "sqlite"] as const) {
    const r = filtersFromDrafts([row], { columns, dialect });
    expect(r.filters).toEqual([]);
    expect(r.errors[row.id]).toBe(strings.filters.ilikePostgresOnly(dialect));
  }
});

test("invalid drafts give per-row errors and no filters", () => {
  const list = { ...withOp(newDraft(["id"]), "in"), list: "1,,2" };
  const raw = { ...withColumn(newDraft(["id"]), RAW_SQL), values: ["  "] };
  const fine = { ...newDraft(["id"]), values: [""] };
  const r = filtersFromDrafts([fine, list, raw]);
  expect(r.filters).toEqual([]);
  expect(Object.keys(r.errors).sort()).toEqual([list.id, raw.id].sort());
  expect(r.errors[list.id]).toMatch(/empty value/);
});

test("an empty value is a legitimate single value", () => {
  const d = { ...newDraft(["note"]), values: [""] };
  expect(filtersFromDrafts([d]).filters).toEqual([{ column: "note", op: "eq", values: [""] }]);
});

test("operator tables are shared with the quick filter", () => {
  expect(opsFor("postgres", ANY_COLUMN)).toEqual([...ANY_OPS]);
  for (const op of ["isNull", "isNotNull", "between", "notBetween", "eq"] as const) {
    expect(arityOf(op)).toBe(ARITY[op] ?? 1);
  }
});

test("ilike_offered_for_clickhouse: ILIKE on ClickHouse columns, the other dialects unchanged", () => {
  expect(opsFor("clickHouse", "name")).toContain("ilike");
  expect(opsFor("clickHouse", "name")).toEqual(opsFor("postgres", "name"));
  expect(opsFor("clickHouse", ANY_COLUMN)).toEqual(["eq", "contains", "notContains", "like"]);
  expect(opsFor("clickHouse", RAW_SQL)).toEqual(["raw"]);
  for (const dialect of ["mySql", "sqlite", "sqlServer"] as const) expect(opsFor(dialect, "name")).not.toContain("ilike");
  // The label comes from the strings.
  expect(strings.filters.ops.ilike).toBe("ILIKE");
});

// The backend (`query.rs`, ClickHouse): ILIKE and LIKE read a text column as it is (`String`,
// `FixedString(N)`) and any other column through `toString(c)`, so no column kind refuses an
// operator the dialect offers. What the interface offers per ClickHouse type, as the backend takes it.
const CLICKHOUSE_TYPES: [type: string, viaToString: boolean][] = [
  ["String", false],
  ["FixedString(16)", false],
  ["Nullable(String)", false],
  ["LowCardinality(String)", false],
  ["LowCardinality(Nullable(String))", false],
  ["Enum8('a' = 1, 'b' = 2)", true],
  ["UInt64", true],
  ["Int128", true],
  ["Float64", true],
  ["Decimal(18, 4)", true],
  ["Date", true],
  ["DateTime64(3, 'UTC')", true],
  ["UUID", true],
  ["IPv4", true],
  ["Array(String)", true],
  ["Tuple(String, UInt8)", true],
  ["Map(String, UInt64)", true],
  ["JSON", true],
  ["Bool", true],
  ["AggregateFunction(uniq, UInt64)", true],
];

test("ilike_per_clickhouse_type: every column kind gets the same operators, ILIKE included", () => {
  const same = opsFor("clickHouse", "c");
  for (const [type] of CLICKHOUSE_TYPES) {
    // `opsFor` knows the column by its name: the type changes nothing the backend refuses.
    const ops = opsFor("clickHouse", `col_${type}`);
    expect(ops, type).toEqual(same);
    expect(ops, type).toContain("ilike");
    expect(ops, type).toContain("like");
    expect(ops, type).not.toContain("raw");
  }
  expect(CLICKHOUSE_TYPES.filter(([, viaToString]) => viaToString).length).toBeGreaterThan(10);
});
