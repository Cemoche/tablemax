// Foreign key links of a loaded row: which referenced table a cell opens, filtered on the
// referenced columns. Pure (no store, no IPC).
import type { CellValue, Dialect, Filter, ForeignKeyInfo, ObjectRef, TableInfo } from "../../lib/types";

export interface FkLink {
  fk: ForeignKeyInfo;
  /** The referenced table. */
  object: ObjectRef;
  /** `ref_columns[i] = value[i]`, one `eq` filter per key column. */
  filters: Filter[];
}

/**
 * Does the dialect have a boolean type that reads `true` / `false`? MySQL booleans are
 * TINYINT(1), SQLite stores them as integers and SQL Server's are `bit`: they match 1 / 0. ClickHouse has `Bool`, written true / false.
 */
const BOOLEAN_TYPE: Record<Dialect, boolean> = { postgres: true, mySql: false, sqlite: false, sqlServer: false, clickHouse: true };

/**
 * The text an `eq` filter binds for a loaded value (the backend casts it to the column's
 * type), or null when the value cannot be matched: NULL, an absent document field, a
 * truncated preview, or bytes (filters bind text, which never equals a binary key).
 */
export function fkFilterValue(d: Dialect, v: CellValue): string | null {
  switch (v.t) {
    case "null":
    case "absent":
    case "longText":
    case "bytes":
      return null;
    case "bool":
      return BOOLEAN_TYPE[d] ? String(v.v) : v.v ? "1" : "0";
    case "int":
    case "float":
      return String(v.v);
    default:
      return v.v;
  }
}

/** Why a key's loaded value cannot be matched by a filter (#44). */
export type FkBlock = "binary" | "json" | "truncated";

/** A foreign key whose referenced row cannot be opened from this row, and why. */
export interface FkBlocked {
  fk: ForeignKeyInfo;
  object: ObjectRef;
  reason: FkBlock;
}

/**
 * Why `v`, loaded from a column of type `baseType`, can never find its referenced row: bytes
 * (filters bind text), a cut long text, or PostgreSQL `json` (no `=` operator). Null for a
 * value that can be matched, and for NULL (it references nothing).
 */
export function fkValueBlock(d: Dialect, v: CellValue, baseType: string | undefined): FkBlock | null {
  if (v.t === "bytes") return "binary";
  if (v.t === "longText") return "truncated";
  if (v.t === "json" && d === "postgres" && baseType === "json") return "json";
  return null;
}

type KeyTarget = { link: FkLink } | { blocked: FkBlocked } | null;

/** What the key `fk` of a loaded row opens: a link, a reason, or nothing (NULL, missing column). */
function keyTarget(info: TableInfo, dialect: Dialect, columns: string[], row: CellValue[], fk: ForeignKeyInfo): KeyTarget {
  const object = { schema: fk.refSchema ?? info.object.schema, name: fk.refTable };
  const filters: Filter[] = [];
  let reason: FkBlock | null = null;
  for (const [i, name] of fk.columns.entries()) {
    const at = columns.indexOf(name);
    const v = at < 0 ? undefined : row[at];
    const ref = fk.refColumns[i];
    if (!v || ref === undefined || v.t === "null") return null;
    reason ??= fkValueBlock(dialect, v, info.columns.find((c) => c.name === name)?.baseType);
    const value = fkFilterValue(dialect, v);
    if (value !== null) filters.push({ column: ref, op: "eq", values: [value] });
  }
  if (reason !== null) return { blocked: { fk, object, reason } };
  return filters.length === fk.columns.length ? { link: { fk, object, filters } } : null;
}

/**
 * The links of `column` in a loaded row (`columns` names its values), one per foreign key
 * holding the column, in key order. A key with a column missing from the page or a value
 * that cannot be matched (see fkFilterValue, fkValueBlock) gives no link.
 */
export function fkLinksAt(
  info: TableInfo,
  dialect: Dialect,
  columns: string[],
  row: CellValue[],
  column: string,
): FkLink[] {
  return info.foreignKeys.flatMap((fk) => {
    const target = fk.columns.includes(column) ? keyTarget(info, dialect, columns, row, fk) : null;
    return target && "link" in target ? [target.link] : [];
  });
}

/** The keys holding `column` whose referenced row cannot be opened from this row, and why. */
export function fkBlockedAt(
  info: TableInfo,
  dialect: Dialect,
  columns: string[],
  row: CellValue[],
  column: string,
): FkBlocked[] {
  return info.foreignKeys.flatMap((fk) => {
    const target = fk.columns.includes(column) ? keyTarget(info, dialect, columns, row, fk) : null;
    return target && "blocked" in target ? [target.blocked] : [];
  });
}
