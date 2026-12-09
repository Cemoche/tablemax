// What the Structure view tells the user in place before the backend refuses it (plan
// 2026-12-08 structure editing, Task 14). Pure functions over the table as loaded and the
// tab's draft. They mirror the checks of `driver::ddl::validate` and `ddl::fragment` that do
// not need the SQL lexer: names, typed fragments, comments, names taken twice after the
// renames, a name another change of the same commit gives up. The backend stays the
// authority (it plans on the table read again, and refuses with "change <i>: …", which the
// changes panel shows); nothing here writes or reads SQL.
import { strings } from "../../lib/strings";
import type { ColumnInfo, ColumnPatch, Dialect, NewColumn, ObjectRef, TableInfo } from "../../lib/types";
import { hasKey } from "../../lib/records";
import { type StructureDraft, sameName } from "./draft";
import { shownName } from "./shownText";

const p = strings.structureEdit.columns.problems;

/** PostgreSQL keeps 63 bytes of a longer name (`NAMEDATALEN - 1`): refused instead (spec D16). */
const PG_MAX_NAME_BYTES = 63;
/** MySQL / MariaDB refuse a name longer than 64 characters. */
const MYSQL_MAX_NAME_CHARS = 64;
/** SQLite has no limit of its own: the backend's, to keep a name readable. */
const SQLITE_MAX_NAME_CHARS = 255;
/** `ddl::fragment::MAX_FRAGMENT_CHARS`. */
const MAX_FRAGMENT_CHARS = 256;
/** MySQL / MariaDB cut a longer column comment (with a warning only): refused. */
const MYSQL_MAX_COMMENT_CHARS = 1024;

/**
 * Control (Cc), format (Cf), line and paragraph separator characters: the backend's
 * `is_control_or_format`. Invisible or reordering, so a preview holding one may not read as
 * what runs.
 */
const CONTROL_OR_FORMAT = /[\p{Cc}\p{Cf}\u2028\u2029]/u;

const encoder = new TextEncoder();
/** Characters (code points), as Rust's `chars().count()`. */
const charCount = (text: string) => Array.from(text).length;
const codePoint = (char: string) => `U+${(char.codePointAt(0) ?? 0).toString(16).toUpperCase().padStart(4, "0")}`;

/** The first control or format character of `text`, as `U+XXXX`. */
function hiddenCharOf(text: string): string | null {
  const m = CONTROL_OR_FORMAT.exec(text);
  return m ? codePoint(m[0]) : null;
}

/** Why a column or table name cannot be given on `dialect` (the backend's `check_name`). */
export function nameProblem(dialect: Dialect, name: string): string | null {
  if (name.trim() === "") return p.nameEmpty;
  if (name.includes("\0")) return p.nameNul;
  if (name.trim() !== name) return p.nameEdges;
  const hidden = hiddenCharOf(name);
  if (hidden) return p.nameHidden(hidden);
  if (dialect === "postgres" && encoder.encode(name).length > PG_MAX_NAME_BYTES) return p.nameTooLongBytes(PG_MAX_NAME_BYTES);
  if (dialect === "mySql" && charCount(name) > MYSQL_MAX_NAME_CHARS) return p.nameTooLongChars(MYSQL_MAX_NAME_CHARS);
  if (dialect === "sqlite" && charCount(name) > SQLITE_MAX_NAME_CHARS) return p.nameTooLongChars(SQLITE_MAX_NAME_CHARS);
  return null;
}

/**
 * Why a typed type or default cannot be sent (the parts of `ddl::fragment` that need no
 * lexer: the backend also checks that it is one expression). `what` names it in the message.
 */
export function fragmentProblem(dialect: Dialect, what: "type" | "default", text: string): string | null {
  const f = p.fragment[what];
  if (text.trim() === "") return f.empty;
  if (charCount(text) > MAX_FRAGMENT_CHARS) return f.tooLong(MAX_FRAGMENT_CHARS);
  if (text.trim() !== text) return f.edges;
  const hidden = hiddenCharOf(text);
  if (hidden) return f.hidden(hidden);
  // A client character set (GBK, SJIS…) can end a multi-byte character with a backslash.
  if (dialect === "mySql" && /[^\x00-\x7f]/.test(text)) return f.ascii;
  return null;
}

/** Why a column comment cannot be written (SQLite has none: its control is absent). */
export function commentProblem(dialect: Dialect, comment: string): string | null {
  if (comment.includes("\0")) return p.commentNul;
  if (dialect === "mySql" && charCount(comment) > MYSQL_MAX_COMMENT_CHARS) return p.commentTooLong(MYSQL_MAX_COMMENT_CHARS);
  return null;
}

/** One line of the Structure view's columns, existing or added. */
export type EditorRow =
  | {
      kind: "existing";
      /** `c:<name as loaded>`: stable while the column changes state. */
      id: string;
      original: ColumnInfo;
      patch: ColumnPatch | null;
      dropped: boolean;
    }
  | { kind: "added"; id: string; tempId: string; column: NewColumn }
  | {
      /**
       * A change of the draft for a column the table read now does not have (changed or
       * dropped elsewhere since): shown, never dropped silently; the backend refuses it.
       */
      kind: "missing";
      id: string;
      name: string;
      patch: ColumnPatch | null;
      dropped: boolean;
    };

/** The lines of the view: the loaded columns, the added ones, then the draft's orphans. */
export function editorRows(info: TableInfo, d: StructureDraft): EditorRow[] {
  const loaded = new Set(info.columns.map((c) => c.name));
  const rows: EditorRow[] = info.columns.map((c) => ({
    kind: "existing",
    id: `c:${c.name}`,
    original: c,
    patch: hasKey(d.columns, c.name) ? d.columns[c.name] : null,
    dropped: hasKey(d.droppedColumns, c.name),
  }));
  for (const a of d.addedColumns) rows.push({ kind: "added", id: `a:${a.tempId}`, tempId: a.tempId, column: a.column });
  const orphans = [...Object.keys(d.droppedColumns), ...Object.keys(d.columns)].filter((n) => !loaded.has(n));
  for (const name of new Set(orphans)) {
    rows.push({
      kind: "missing",
      id: `m:${name}`,
      name,
      patch: hasKey(d.columns, name) ? d.columns[name] : null,
      dropped: hasKey(d.droppedColumns, name),
    });
  }
  return rows;
}

/** The problems of one line, by cell (`row`: the line as a whole). */
export interface RowProblems {
  name?: string;
  type?: string;
  default?: string;
  comment?: string;
  row?: string;
}

/**
 * What the backend would refuse in the draft, by line id (`EditorRow.id`); a line without a
 * problem has no entry. In the backend's order (dropped columns, changed columns, added
 * columns): of two changes that give the same name, the later one is flagged, as the
 * backend refuses the later one. A rename or an addition that takes a name another change
 * of the commit drops or renames away is flagged, as the backend refuses it ("commit that
 * first"): a swap `a` ↔ `b` on both of its renames, drop `a` and add `a` on the addition.
 */
export function columnProblems(info: TableInfo, d: StructureDraft, dialect: Dialect): Map<string, RowProblems> {
  const out = new Map<string, RowProblems>();
  const flag = (id: string, cell: keyof RowProblems, message: string) => {
    const cur = out.get(id) ?? {};
    if (cur[cell] === undefined) out.set(id, { ...cur, [cell]: message });
  };
  const loaded = new Set(info.columns.map((c) => c.name));

  // Names the commit gives: existing columns keeping theirs (`by` null), renames, additions.
  // `order` is the change's place in the commit (the backend's list order).
  interface Given {
    name: string;
    by: { id: string; order: number } | null;
  }
  const given: Given[] = [];
  /** Existing names the commit gives up (dropped, renamed away), with the line that does it. */
  const givenUp: { name: string; id: string }[] = [];
  let order = 0;
  const dropOrder = new Map<string, number>();
  for (const name of Object.keys(d.droppedColumns)) dropOrder.set(name, order++);
  const renameOrder = new Map<string, number>();
  for (const name of Object.keys(d.columns)) renameOrder.set(name, order++);
  for (const c of info.columns) {
    const id = `c:${c.name}`;
    if (hasKey(d.droppedColumns, c.name)) {
      givenUp.push({ name: c.name, id });
      continue;
    }
    const renamed = hasKey(d.columns, c.name) ? d.columns[c.name].name : undefined;
    if (renamed !== undefined && renamed !== c.name) {
      givenUp.push({ name: c.name, id });
      given.push({ name: renamed, by: { id, order: renameOrder.get(c.name) ?? 0 } });
    } else given.push({ name: c.name, by: null });
  }
  for (const a of d.addedColumns) given.push({ name: a.column.name, by: { id: `a:${a.tempId}`, order: order++ } });

  /** The name line `id` gives (renamed or added), checked against the whole commit. */
  const checkGivenName = (id: string, name: string, at: number) => {
    const problem = nameProblem(dialect, name);
    if (problem) return flag(id, "name", problem);
    const freed = givenUp.find((g) => g.id !== id && sameName(dialect, g.name, name));
    if (freed) return flag(id, "name", p.reusesFreed(shownName(freed.name)));
    const taken = given.find((g) => (g.by === null || (g.by.id !== id && g.by.order < at)) && sameName(dialect, g.name, name));
    if (taken) flag(id, "name", taken.by === null ? p.duplicate(shownName(taken.name)) : p.duplicateChange(shownName(taken.name)));
  };
  const checkPatch = (id: string, patch: ColumnPatch) => {
    if (patch.typeName !== undefined) {
      const problem = fragmentProblem(dialect, "type", patch.typeName);
      if (problem) flag(id, "type", problem);
    }
    if (patch.default?.t === "expression") {
      const problem = fragmentProblem(dialect, "default", patch.default.v);
      if (problem) flag(id, "default", problem);
    }
    if (patch.comment !== undefined && dialect !== "sqlite") {
      const problem = commentProblem(dialect, patch.comment);
      if (problem) flag(id, "comment", problem);
    }
  };

  for (const [name, patch] of Object.entries(d.columns)) {
    const id = loaded.has(name) ? `c:${name}` : `m:${name}`;
    if (!loaded.has(name)) flag(id, "row", p.missing);
    if (patch.name !== undefined && loaded.has(name)) checkGivenName(id, patch.name, renameOrder.get(name) ?? 0);
    checkPatch(id, patch);
  }
  for (const name of Object.keys(d.droppedColumns)) if (!loaded.has(name)) flag(`m:${name}`, "row", p.missing);
  // Every column of the table dropped: the backend refuses the last drop of the list.
  const dropped = info.columns.filter((c) => hasKey(d.droppedColumns, c.name));
  if (info.columns.length > 0 && dropped.length === info.columns.length) {
    const last = [...dropOrder.entries()].filter(([n]) => loaded.has(n)).sort((a, b) => b[1] - a[1])[0];
    if (last) flag(`c:${last[0]}`, "row", p.lastColumn);
  }
  let at = dropOrder.size + renameOrder.size;
  for (const a of d.addedColumns) {
    const id = `a:${a.tempId}`;
    const col = a.column;
    checkGivenName(id, col.name, at++);
    const typeProblem = fragmentProblem(dialect, "type", col.typeName);
    if (typeProblem) flag(id, "type", typeProblem);
    if (col.default.t === "expression") {
      const problem = fragmentProblem(dialect, "default", col.default.v);
      if (problem) flag(id, "default", problem);
    }
    if (col.comment && dialect !== "sqlite") {
      const problem = commentProblem(dialect, col.comment);
      if (problem) flag(id, "comment", problem);
    }
  }
  return out;
}

/** Why the structure of `info` stays read-only in this view, or null when it can be altered. */
export type ReadOnlyReason = "view" | "system";

/**
 * The engines' own schemas: `exact` compared as written (the engine's names are case-sensitive
 * there), `folded` in any case (the engine itself compares them so).
 */
const SYSTEM_SCHEMAS: Record<Dialect, { exact: readonly string[]; folded: readonly string[] }> = {
  // The app quotes every name: "Information_Schema" is a user's schema, not the catalog.
  postgres: { exact: ["pg_catalog", "information_schema"], folded: [] },
  // Database names follow the file system (case-sensitive on Linux); INFORMATION_SCHEMA is
  // the server's own in any case.
  mySql: { exact: ["mysql", "performance_schema", "sys"], folded: ["information_schema"] },
  sqlite: { exact: [], folded: [] },
  // Schema names compare under the database's collation, case-insensitive by default.
  sqlServer: { exact: [], folded: ["sys", "information_schema"] },
  // Case-sensitive: ClickHouse has both information_schema and INFORMATION_SCHEMA.
  clickHouse: { exact: ["system", "information_schema", "INFORMATION_SCHEMA"], folded: [] },
};

/** A table of the engine itself (catalogs, `sqlite_…` tables), never altered from here. */
export function isSystemTable(dialect: Dialect, object: ObjectRef): boolean {
  const schema = object.schema;
  if (schema !== null) {
    const own = SYSTEM_SCHEMAS[dialect];
    if (own.exact.includes(schema) || own.folded.includes(schema.toLowerCase())) return true;
    // TOAST tables, and the temporary sessions' (`pg_toast_temp_3`).
    if (dialect === "postgres" && schema.startsWith("pg_toast")) return true;
  }
  // SQLite reserves every name starting with "sqlite_", in any case.
  return dialect === "sqlite" && object.name.toLowerCase().startsWith("sqlite_");
}

/**
 * Why the columns of `info` are read-only even with the capability: a view (spec §3), or a
 * table of the engine itself. Null: editable (a table needs no key to be altered).
 */
export function readOnlyReason(info: TableInfo, dialect: Dialect): ReadOnlyReason | null {
  if (info.kind !== "table") return "view";
  if (isSystemTable(dialect, info.object)) return "system";
  return null;
}
