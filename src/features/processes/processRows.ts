import { strings } from "../../lib/strings";
import type { Dialect, ProcessInfo, SortDir } from "../../lib/types";

const S = strings.processes;

/** What the toolbar of the Process List filters on (all applied in the interface). */
export interface ProcessFilter {
  /** Looked for, without case, in user, host, database, application, state, wait and query; a whole id matches too. */
  text: string;
  /** One database, or null for all. */
  database: string | null;
  hideIdle: boolean;
  hideBackground: boolean;
}

export type ProcessSort = [keyof ProcessInfo, SortDir];

/** The longest-running first: what one opens the list to find. */
export const DEFAULT_PROCESS_SORT: ProcessSort = ["seconds", "desc"];

const TEXT_FIELDS = ["user", "host", "database", "application", "state", "wait", "query"] as const;

export function filterProcesses(list: ProcessInfo[], f: ProcessFilter): ProcessInfo[] {
  const needle = f.text.trim().toLowerCase();
  return list.filter((p) => {
    if (f.hideIdle && p.idle) return false;
    if (f.hideBackground && p.background) return false;
    if (f.database !== null && p.database !== f.database) return false;
    if (needle === "") return true;
    return String(p.id) === needle || TEXT_FIELDS.some((k) => p[k]?.toLowerCase().includes(needle));
  });
}

const collator = new Intl.Collator("en", { numeric: true, sensitivity: "base" });
const missing = (v: unknown) => v === null || v === undefined || v === "";

/**
 * A sorted copy. Missing values (null, empty) go last in both directions, and equal values
 * keep the order of their ids, so rows do not jump between two refreshes.
 */
export function sortProcesses(list: ProcessInfo[], sort: ProcessSort = DEFAULT_PROCESS_SORT): ProcessInfo[] {
  const [key, dir] = sort;
  const sign = dir === "asc" ? 1 : -1;
  return [...list].sort((a, b) => {
    const x = a[key];
    const y = b[key];
    const xm = missing(x);
    const ym = missing(y);
    if (xm || ym) return xm && ym ? a.id - b.id : xm ? 1 : -1;
    const c =
      typeof x === "number" && typeof y === "number"
        ? x - y
        : typeof x === "boolean" || typeof y === "boolean"
          ? Number(x) - Number(y)
          : collator.compare(String(x), String(y));
    return c !== 0 ? sign * c : a.id - b.id;
  });
}

export interface ProcessColumn {
  key: keyof ProcessInfo;
  label: string;
  /** Right-aligned; a duration when `duration`. */
  numeric: boolean;
  duration: boolean;
}

const column = (key: keyof typeof S.columns, kind: "text" | "number" | "duration" = "text"): ProcessColumn => ({
  key,
  label: S.columns[key],
  numeric: kind !== "text",
  duration: kind === "duration",
});

/** The columns of the list: `Application` and `Transaction` exist on PostgreSQL only. */
export function processColumns(dialect: Dialect | null): ProcessColumn[] {
  const pg = dialect === "postgres";
  return [
    column("id", "number"),
    column("user"),
    column("host"),
    column("database"),
    ...(pg ? [column("application")] : []),
    column("state"),
    column("wait"),
    column("seconds", "duration"),
    ...(pg ? [column("transactionSeconds", "duration")] : []),
    column("query"),
  ];
}

/** `75` → "1 min 15 s"; whole seconds, never negative (a server clock behind ours). */
export function formatDuration(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const d = S.duration;
  if (s < 60) return d.seconds(s);
  if (s < 3600) return d.minutes(Math.floor(s / 60), s % 60);
  if (s < 86_400) return d.hours(Math.floor(s / 3600), Math.floor((s % 3600) / 60));
  return d.days(Math.floor(s / 86_400), Math.floor((s % 86_400) / 3600));
}

/** The text of one cell (empty for a missing value). */
export function processCell(p: ProcessInfo, c: ProcessColumn): string {
  const v = p[c.key];
  if (v === null || v === undefined) return "";
  if (c.duration && typeof v === "number") return formatDuration(v);
  return String(v);
}

/** The databases that have a process, sorted, each once. */
export function databasesOf(list: ProcessInfo[]): string[] {
  const names = new Set<string>();
  for (const p of list) if (p.database) names.add(p.database);
  return [...names].sort(collator.compare);
}

/**
 * Server text on one line, at most `max` characters: line breaks and runs of blanks become
 * one space, and a longer text ends with an ellipsis. Cells and tooltips show another
 * session's statement (up to 10 000 characters): this bounds what the page holds.
 */
export function oneLine(text: string, max: number): { text: string; cut: boolean } {
  const flat = text.replace(/\s+/g, " ").trim();
  const chars = [...flat];
  if (chars.length <= max) return { text: flat, cut: false };
  return { text: chars.slice(0, max).join("") + S.ellipsis, cut: true };
}
