import type { MySqlBackupOptions, PgBackupOptions } from "../../lib/types";
import type { BackupPrefs } from "./backupForm";

/**
 * The backup window's choices, remembered per connection on this machine (spec §4, as
 * TablePlus): content, format, gzip, a tool chosen by hand, the engine's options. Never the
 * database or the table selection.
 */
export const BACKUP_PREFS_KEY = "tablemax.backup.v1";

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
/** A tool id is the backend's opaque 16-hex id: anything else is not one. */
const TOOL_ID = /^[0-9a-f]{16}$/;

function bools<T extends object>(raw: unknown, keys: (keyof T)[]): Partial<T> | undefined {
  if (!isObject(raw)) return undefined;
  const out: Partial<T> = {};
  for (const k of keys) if (typeof raw[k as string] === "boolean") out[k] = raw[k as string] as T[keyof T];
  return Object.keys(out).length > 0 ? out : undefined;
}

function clean(raw: unknown): BackupPrefs {
  if (!isObject(raw)) return {};
  const p: BackupPrefs = {};
  if (raw.content === "full" || raw.content === "schemaOnly" || raw.content === "dataOnly") p.content = raw.content;
  if (raw.format === "custom" || raw.format === "plain" || raw.format === "sqliteFile") p.format = raw.format;
  if (typeof raw.gzip === "boolean") p.gzip = raw.gzip;
  if (typeof raw.toolId === "string" && TOOL_ID.test(raw.toolId)) p.toolId = raw.toolId;
  const pg = bools<PgBackupOptions>(raw.pg, ["noOwner", "noPrivileges", "create", "clean"]);
  if (pg) p.pg = pg as PgBackupOptions;
  const mysql = bools<MySqlBackupOptions>(raw.mysql, ["routines", "events", "singleTransaction", "gtid", "createDatabase"]);
  if (mysql) p.mysql = mysql as MySqlBackupOptions;
  return p;
}

function readAll(): Record<string, unknown> {
  try {
    const text = localStorage.getItem(BACKUP_PREFS_KEY);
    const raw: unknown = text === null ? null : JSON.parse(text);
    return isObject(raw) ? raw : {};
  } catch {
    return {};
  }
}

/** The connection's remembered choices; anything missing or unknown is left out. */
export function loadBackupPrefs(connectionId: string): BackupPrefs {
  return clean(readAll()[connectionId]);
}

/** Remembers the choices of `connectionId`; a storage failure only loses them. */
export function saveBackupPrefs(connectionId: string, prefs: BackupPrefs): void {
  try {
    localStorage.setItem(BACKUP_PREFS_KEY, JSON.stringify({ ...readAll(), [connectionId]: clean(prefs) }));
  } catch {
    // Storage unavailable: the choices only last for this window.
  }
}
