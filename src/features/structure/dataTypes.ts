// The column types the Structure view suggests (plan 2026-12-08 structure editing, Task 14).
// A convenience only: the Type field takes any text, which is sent as typed and checked by
// the backend (`ddl::fragment`, then the server). Static data, no server call. Each name
// is valid both in `ADD COLUMN` and in a type change of its engine (no PostgreSQL `serial`,
// a pseudo-type `ALTER COLUMN … TYPE` refuses), written the way its engine's documentation
// spells it, with a typical length where the type needs one.
import type { Dialect } from "../../lib/types";
import { NEW_COLUMN_TYPE } from "./draft";

const TYPES: Record<Dialect, readonly string[]> = {
  postgres: [
    "smallint",
    "integer",
    "bigint",
    "numeric",
    "numeric(12, 2)",
    "real",
    "double precision",
    "boolean",
    "text",
    "varchar(255)",
    "char(1)",
    "uuid",
    "date",
    "time",
    "timestamp",
    "timestamptz",
    "interval",
    "json",
    "jsonb",
    "bytea",
    "inet",
    "cidr",
    "macaddr",
    "money",
    "xml",
    "tsvector",
    "integer[]",
    "text[]",
  ],
  // MySQL and MariaDB: only the types both have (no MariaDB `uuid` / `inet6`).
  mySql: [
    "tinyint",
    "smallint",
    "mediumint",
    "int",
    "int unsigned",
    "bigint",
    "bigint unsigned",
    "decimal(12,2)",
    "float",
    "double",
    "bit(1)",
    "boolean",
    "char(1)",
    "varchar(255)",
    "tinytext",
    "text",
    "mediumtext",
    "longtext",
    "binary(16)",
    "varbinary(255)",
    "blob",
    "mediumblob",
    "longblob",
    "date",
    "time",
    "datetime",
    "timestamp",
    "year",
    "json",
  ],
  // SQLite takes any type name (its affinity rules); a STRICT table only INTEGER, INT, REAL,
  // TEXT, BLOB and ANY: the first five lead.
  sqlite: ["INTEGER", "TEXT", "REAL", "NUMERIC", "BLOB", "BOOLEAN", "DATE", "DATETIME", "VARCHAR(255)", "DECIMAL(12, 2)", "JSON"],
  // ClickHouse's structure is read-only for now (`STRUCTURE_EDITING`): listed for the day it is not.
  clickHouse: [
    "String",
    "FixedString(16)",
    "UInt8",
    "UInt32",
    "UInt64",
    "Int32",
    "Int64",
    "Float64",
    "Decimal(12, 2)",
    "Bool",
    "Date",
    "Date32",
    "DateTime",
    "DateTime64(3)",
    "UUID",
    "IPv4",
    "IPv6",
  ],
  // SQL Server's structure is read-only for now (`STRUCTURE_EDITING`): listed for the day it is not.
  sqlServer: [
    "int",
    "bigint",
    "smallint",
    "tinyint",
    "bit",
    "decimal(12, 2)",
    "float",
    "real",
    "money",
    "nvarchar(255)",
    "nvarchar(max)",
    "varchar(255)",
    "nchar(1)",
    "uniqueidentifier",
    "date",
    "time",
    "datetime2",
    "datetimeoffset",
    "varbinary(max)",
  ],
};

/** The common types of `dialect`, as suggestions (the field takes any text). */
export function dataTypes(dialect: Dialect): string[] {
  return [...TYPES[dialect]];
}

/** The type a new column gets on `dialect` (the draft's `addColumn`). */
export function newColumnType(dialect: Dialect): string {
  return NEW_COLUMN_TYPE[dialect];
}
