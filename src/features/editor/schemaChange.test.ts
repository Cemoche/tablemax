import { expect, test } from "vitest";
import { changesSchema } from "./schemaChange";

test("CREATE, ALTER, DROP and RENAME change the schema, whatever their case", () => {
  expect(changesSchema("CREATE FUNCTION f() RETURNS int AS $$ select 1 $$ LANGUAGE sql", "postgres")).toBe(true);
  expect(changesSchema("create or replace view v as select 1", "postgres")).toBe(true);
  expect(changesSchema("Alter table t add column c int", "mySql")).toBe(true);
  expect(changesSchema("DROP PROCEDURE p", "mySql")).toBe(true);
  expect(changesSchema("RENAME TABLE a TO b", "mySql")).toBe(true);
  expect(changesSchema("CREATE PROCEDURE p() BEGIN SELECT 1; END", "mySql")).toBe(true);
});

test("leading comments are skipped", () => {
  expect(changesSchema("-- the new table\n/* v2 */ CREATE TABLE t (id int)", "sqlite")).toBe(true);
  expect(changesSchema("# MySQL comment\nDROP TABLE t", "mySql")).toBe(true);
});

test("queries and data changes do not", () => {
  expect(changesSchema("SELECT * FROM t", "postgres")).toBe(false);
  expect(changesSchema("insert into t values (1)", "postgres")).toBe(false);
  expect(changesSchema("UPDATE t SET dropped = 1", "mySql")).toBe(false);
  expect(changesSchema("-- CREATE TABLE t\nSELECT 1", "postgres")).toBe(false);
  expect(changesSchema("'create'", "postgres")).toBe(false);
  expect(changesSchema("", "postgres")).toBe(false);
});
