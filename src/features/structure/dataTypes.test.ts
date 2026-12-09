import { expect, test } from "vitest";
import type { Dialect } from "../../lib/types";
import { fragmentProblem } from "./columnChecks";
import { dataTypes, newColumnType } from "./dataTypes";
import { NEW_COLUMN_TYPE } from "./draft";

const DIALECTS: Dialect[] = ["postgres", "mySql", "sqlite", "sqlServer", "clickHouse"];

/**
 * A type name of the engine: words (`double precision`, `int unsigned`), an optional
 * length or precision and scale, PostgreSQL's array suffix. Nothing a statement could be
 * continued with: no quote, semicolon, comment or second clause.
 */
const TYPE_NAME: Record<Dialect, RegExp> = {
  postgres: /^[a-z][a-z0-9]*(?: [a-z]+)?(?:\(\d+(?:, \d+)?\))?(?:\[\])?$/,
  mySql: /^[a-z][a-z0-9]*(?:\(\d+(?:,\d+)?\))?(?: unsigned)?$/,
  sqlite: /^[A-Z][A-Z0-9]*(?:\(\d+(?:, \d+)?\))?$/,
  sqlServer: /^[a-z][a-z0-9]*(?:\((?:\d+(?:, \d+)?|max)\))?$/,
  // Case-sensitive names (`String`, `UInt64`, `DateTime64(3)`).
  clickHouse: /^[A-Z][A-Za-z0-9]*(?:\(\d+(?:, \d+)?\))?$/,
};

/**
 * What a typed fragment must never hold, whatever the engine (`ddl::fragment`); brackets
 * only in PostgreSQL's array suffix (`TYPE_NAME`).
 */
const NEVER = /[;'"`$#?@:\\]|--|\/\*/;

test("every_dialect_has_suggestions", () => {
  for (const d of DIALECTS) {
    const types = dataTypes(d);
    expect(types.length, d).toBeGreaterThanOrEqual(10);
    // Each a type name of its engine, once (whatever the case).
    for (const t of types) {
      expect(t, `${d}: ${t}`).toMatch(TYPE_NAME[d]);
      expect(t, `${d}: ${t}`).not.toMatch(NEVER);
      // Not refused by the checks the view runs before the backend's.
      expect(fragmentProblem(d, "type", t), `${d}: ${t}`).toBeNull();
    }
    expect(new Set(types.map((t) => t.toLowerCase())).size, d).toBe(types.length);
  }
});

test("suggestions are a copy: the list cannot be changed through them", () => {
  const first = dataTypes("postgres");
  first.push("x");
  expect(dataTypes("postgres")).not.toContain("x");
});

test("the type of a new column is the draft's, and one of the suggestions", () => {
  for (const d of DIALECTS) {
    expect(newColumnType(d)).toBe(NEW_COLUMN_TYPE[d]);
    expect(dataTypes(d), d).toContain(newColumnType(d));
  }
});

test("no PostgreSQL pseudo-type: serial cannot be the target of a type change", () => {
  expect(dataTypes("postgres").filter((t) => /serial/.test(t))).toEqual([]);
});

test("MySQL / MariaDB suggestions are types both engines have", () => {
  // MariaDB-only types would be refused by MySQL.
  for (const t of ["uuid", "inet4", "inet6"]) expect(dataTypes("mySql")).not.toContain(t);
});
