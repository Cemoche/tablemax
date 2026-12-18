import type { LineBreak } from "../../lib/types";

/** The export window's last format and options (not tied to a connection or a table). */
export const EXPORT_PREFS_KEY = "tablemax.export.v1";

export type ExportFormatKind = "csv" | "json" | "sql";

export interface CsvPrefs {
  delimiter: string;
  header: boolean;
  nullText: string;
  lineBreak: LineBreak;
  bom: boolean;
}

export interface SqlPrefs {
  rowsPerStatement: number;
  dropTable: boolean;
  createTable: boolean;
}

export interface ExportPrefs {
  format: ExportFormatKind;
  csv: CsvPrefs;
  sql: SqlPrefs;
}

/** The delimiters the window offers. */
export const DELIMITERS = [",", ";", "\t", "|"] as const;
/** What NULL can be written as in CSV. */
export const NULL_TEXTS = ["", "NULL", "\\N"] as const;
export const MAX_ROWS_PER_STATEMENT = 1000;

export const DEFAULT_EXPORT_PREFS: ExportPrefs = {
  format: "csv",
  csv: { delimiter: ",", header: true, nullText: "", lineBreak: "lf", bom: false },
  sql: { rowsPerStatement: 100, dropTable: false, createTable: false },
};

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const oneOf = <T>(list: readonly T[], v: unknown, fallback: T): T => (list.includes(v as T) ? (v as T) : fallback);
const bool = (v: unknown, fallback: boolean) => (typeof v === "boolean" ? v : fallback);

/** The saved preferences; any value that is missing, unknown or out of range is the default. */
export function loadExportPrefs(): ExportPrefs {
  const d = DEFAULT_EXPORT_PREFS;
  let raw: unknown;
  try {
    const text = localStorage.getItem(EXPORT_PREFS_KEY);
    if (text === null) return d;
    raw = JSON.parse(text);
  } catch {
    return d;
  }
  if (!isObject(raw)) return d;
  const csv = isObject(raw.csv) ? raw.csv : {};
  const sql = isObject(raw.sql) ? raw.sql : {};
  const rows = sql.rowsPerStatement;
  const createTable = bool(sql.createTable, d.sql.createTable);
  return {
    format: oneOf(["csv", "json", "sql"] as const, raw.format, d.format),
    csv: {
      delimiter: oneOf(DELIMITERS, csv.delimiter, d.csv.delimiter),
      header: bool(csv.header, d.csv.header),
      nullText: oneOf(NULL_TEXTS, csv.nullText, d.csv.nullText),
      lineBreak: oneOf(["crlf", "lf"] as const, csv.lineBreak, d.csv.lineBreak),
      bom: bool(csv.bom, d.csv.bom),
    },
    sql: {
      rowsPerStatement:
        typeof rows === "number" && Number.isInteger(rows) && rows >= 1 && rows <= MAX_ROWS_PER_STATEMENT
          ? rows
          : d.sql.rowsPerStatement,
      // DROP only goes with CREATE (the backend refuses it alone).
      dropTable: createTable && bool(sql.dropTable, d.sql.dropTable),
      createTable,
    },
  };
}

/** Keeps the preferences; storage that is blocked or full is not an error (they are only a convenience). */
export function saveExportPrefs(prefs: ExportPrefs): void {
  try {
    localStorage.setItem(EXPORT_PREFS_KEY, JSON.stringify(prefs));
  } catch {
    // Not kept: the next window starts from the defaults.
  }
}
