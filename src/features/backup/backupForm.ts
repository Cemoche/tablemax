import { strings } from "../../lib/strings";
import type {
  BackupContent,
  BackupFlavor,
  BackupFormat,
  BackupRequest,
  Dialect,
  MySqlBackupOptions,
  ObjectRef,
  PgBackupOptions,
} from "../../lib/types";

const S = strings.backup;

/** What the backup window holds (backup plan, Task 11). The table selection is never saved. */
export interface BackupFormState {
  /** The database (PostgreSQL) or schema (MySQL / MariaDB); null: the workspace's own (SQLite). */
  database: string | null;
  content: BackupContent;
  tablesMode: "all" | "selected";
  tables: ObjectRef[];
  format: BackupFormat;
  gzip: boolean;
  /** A tool chosen by hand; null: the backend picks by the server's version. */
  toolId: string | null;
  pg: PgBackupOptions;
  mysql: MySqlBackupOptions;
}

export const DEFAULT_PG_OPTIONS: PgBackupOptions = { noOwner: false, noPrivileges: false, create: false, clean: false };
export const DEFAULT_MYSQL_OPTIONS: MySqlBackupOptions = {
  routines: true,
  events: false,
  singleTransaction: true,
  gtid: false,
  createDatabase: false,
};

/** The formats an engine offers, the default first. */
export function formatsOf(dialect: Dialect | null): BackupFormat[] {
  if (dialect === "postgres") return ["custom", "plain"];
  if (dialect === "sqlite") return ["sqliteFile"];
  return ["plain"];
}

/** The window as it opens on `currentDatabase` (spec §4: the workspace's current database). */
export function defaultForm(dialect: Dialect | null, currentDatabase: string | null): BackupFormState {
  return {
    database: dialect === "sqlite" ? null : currentDatabase,
    content: "full",
    tablesMode: "all",
    tables: [],
    format: formatsOf(dialect)[0],
    gzip: false,
    toolId: null,
    pg: { ...DEFAULT_PG_OPTIONS },
    mysql: { ...DEFAULT_MYSQL_OPTIONS },
  };
}

/** The choices remembered per connection (`backupPrefs`): never the database or the tables. */
export type BackupPrefs = Partial<Pick<BackupFormState, "content" | "format" | "gzip" | "toolId" | "pg" | "mysql">>;

/** `form` with the remembered choices that fit this engine (a format it lacks is dropped). */
export function withPrefs(form: BackupFormState, prefs: BackupPrefs, dialect: Dialect | null): BackupFormState {
  const format = prefs.format && formatsOf(dialect).includes(prefs.format) ? prefs.format : form.format;
  return {
    ...form,
    content: prefs.content ?? form.content,
    format,
    gzip: prefs.gzip ?? form.gzip,
    toolId: dialect === "sqlite" ? null : (prefs.toolId ?? form.toolId),
    pg: { ...form.pg, ...prefs.pg },
    mysql: { ...form.mysql, ...prefs.mysql },
  };
}

const pad = (n: number, w = 2) => String(n).padStart(w, "0");

/** `YYYYMMDD-HHMMSS` in local time: the stamp of the proposed file name. */
export function localStamp(now: Date): string {
  return (
    `${pad(now.getFullYear(), 4)}${pad(now.getMonth() + 1)}${pad(now.getDate())}-` +
    `${pad(now.getHours())}${pad(now.getMinutes())}${pad(now.getSeconds())}`
  );
}

/** A control that is there but off, and why. */
export interface Off {
  off: boolean;
  reason: string | null;
}
const on: Off = { off: false, reason: null };
const offBecause = (reason: string): Off => ({ off: true, reason });

export interface FormContext {
  dialect: Dialect | null;
  /** The database the workspace browses (PostgreSQL: its tables are the ones listed). */
  workspaceDatabase: string | null;
  /** The server's family, from the last preview; null before one. */
  flavor: BackupFlavor | null;
}

export interface FormRules {
  /** The formats offered (one: shown as text, no choice). */
  formats: BackupFormat[];
  /** The content choice is shown (not for a SQLite file copy). */
  content: boolean;
  /** The table choice is shown (not for a SQLite file copy). */
  tables: boolean;
  /** "Selected" tables can be chosen. */
  selectedTables: Off;
  /** Compress with gzip is shown: a SQL file only (Custom is already compressed). */
  gzip: boolean;
  /** PostgreSQL's Add DROP statements: Plain only. */
  pgClean: boolean;
  /** MySQL / MariaDB's Include CREATE DATABASE. */
  createDatabase: Off;
  /** GTID information: a MySQL server only (known from the preview). */
  gtid: boolean;
}

/** What the window hides or turns off for `state`, with the reasons it shows. */
export function formRules(state: BackupFormState, ctx: FormContext): FormRules {
  const sqlite = ctx.dialect === "sqlite";
  const pg = ctx.dialect === "postgres";
  const mysql = !sqlite && !pg;
  const selectedTables =
    pg && state.database !== null && state.database !== ctx.workspaceDatabase
      ? offBecause(S.selectedOtherDatabase)
      : mysql && state.mysql.createDatabase
        ? offBecause(S.selectedWithCreateDatabase)
        : on;
  return {
    formats: formatsOf(ctx.dialect),
    content: !sqlite,
    tables: !sqlite,
    selectedTables,
    gzip: state.format === "plain",
    pgClean: pg && state.format === "plain",
    createDatabase: mysql && state.tablesMode === "selected" ? offBecause(S.createDatabaseWithTables) : on,
    gtid: mysql && ctx.flavor === "mysql",
  };
}

/**
 * The request for `state`: only what the window shows and allows is sent (a hidden gzip, a
 * table selection behind "All", CREATE DATABASE with tables, GTID off a MySQL server are not).
 */
export function toRequest(state: BackupFormState, now: Date, flavor: BackupFlavor | null = null): BackupRequest {
  const sqlite = state.format === "sqliteFile";
  const selected = !sqlite && state.tablesMode === "selected";
  return {
    database: state.database,
    tables: selected ? state.tables : [],
    content: sqlite ? "full" : state.content,
    format: state.format,
    gzip: state.format === "plain" && state.gzip,
    toolId: sqlite ? null : state.toolId,
    pg: { ...state.pg, clean: state.format === "plain" && state.pg.clean },
    mysql: {
      ...state.mysql,
      gtid: flavor === "mysql" && state.mysql.gtid,
      createDatabase: !selected && state.mysql.createDatabase,
    },
    stamp: localStamp(now),
  };
}
