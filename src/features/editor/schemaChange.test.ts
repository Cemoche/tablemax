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

test("sql_server_batch_changes_the_schema_wherever_its_ddl_stands", () => {
  // A GO batch is one statement here, and T-SQL statements need no `;`.
  expect(changesSchema("SET NOCOUNT ON; CREATE TABLE t (id int)", "sqlServer")).toBe(true);
  expect(changesSchema("DECLARE @n int = 1\nIF @n = 1 DROP TABLE t", "sqlServer")).toBe(true);
  expect(changesSchema("SELECT 1\nALTER TABLE t ADD c int", "sqlServer")).toBe(true);
  expect(changesSchema("EXEC sp_rename 'dbo.t', 'u'", "sqlServer")).toBe(true);
  // Not in a string, a comment or a [name], and not a word that only starts like one.
  expect(changesSchema("SELECT N'create table x' AS a", "sqlServer")).toBe(false);
  expect(changesSchema("/* DROP TABLE t */ SELECT [drop] FROM t -- ALTER", "sqlServer")).toBe(false);
  expect(changesSchema("UPDATE t SET dropped = 1", "sqlServer")).toBe(false);
  expect(changesSchema("CREATE INDEX i ON t (DROP_EXISTING)", "sqlServer")).toBe(true);
  // SELECT … INTO creates a table; INSERT INTO and MERGE INTO do not.
  expect(changesSchema("SELECT * INTO dbo.copy FROM dbo.t", "sqlServer")).toBe(true);
  expect(changesSchema("SELECT a, b\nINTO #tmp\nFROM t", "sqlServer")).toBe(true);
  expect(changesSchema("INSERT INTO t (a) SELECT a FROM u", "sqlServer")).toBe(false);
  expect(changesSchema("MERGE INTO t USING u ON t.a = u.a WHEN MATCHED THEN UPDATE SET b = 1;", "sqlServer")).toBe(false);
  // Other dialects still read the first word only.
  expect(changesSchema("SELECT 1; DROP TABLE t", "postgres")).toBe(false);
});
