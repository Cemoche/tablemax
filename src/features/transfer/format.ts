import { strings } from "../../lib/strings";
import type { Transfer } from "../../stores/transfers";

const s = strings.transfer;

/** `0 B`, `999 B`, `1.2 KB`, `12 KB`, `3.4 MB` (1 KB = 1000 B, as the status pill's rate). */
export function formatSize(bytes: number): string {
  let value = Number.isFinite(bytes) && bytes > 0 ? bytes : 0;
  const units = s.sizeUnits;
  for (let i = 0; ; i++) {
    const text = i === 0 || value >= 9.95 ? String(Math.round(value)) : value.toFixed(1);
    if (i === units.length - 1 || Number(text) < 1000) return s.size(text, units[i]);
    value /= 1000;
  }
}

/** `12 s`, `3 min 05 s`, `1 h 02 min`. */
export function formatElapsed(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1000));
  if (total < 60) return s.elapsed.seconds(total);
  const m = Math.floor(total / 60);
  if (total < 3600) return s.elapsed.minutes(m, total % 60);
  return s.elapsed.hours(Math.floor(m / 60), m % 60);
}

/** Whole percent (0 to 100) when the total is known and positive, else null (indeterminate). */
export function percentOf(t: Pick<Transfer, "bytes" | "totalBytes">): number | null {
  if (t.totalBytes === null || !(t.totalBytes > 0)) return null;
  return Math.max(0, Math.min(100, Math.floor((t.bytes / t.totalBytes) * 100)));
}

/**
 * A path for display: the file and its folder (`…/folder/file.csv`), not the whole path
 * (home directory and user name stay out of the screen); the full path is the tooltip and Copy path.
 */
export function shortPath(path: string): string {
  const parts = path.split(/[\\/]+/).filter(Boolean);
  if (parts.length <= 2) return path;
  return `${strings.transfer.pathLead}${parts.slice(-2).join("/")}`;
}
