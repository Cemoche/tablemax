import { strings } from "../../lib/strings";
import type { CellValue } from "../../lib/types";

export interface CellContent {
  /** "absent": a document field that does not exist (MongoDB), drawn blank, unlike NULL. */
  kind: "text" | "number" | "boolean" | "null" | "absent";
  display: string;
  copyText: string;
  /** NULL, EMPTY or DEFAULT: drawn as a dim, smaller placeholder, not as a value. */
  placeholder: boolean;
}

const oneLine = (s: string) => s.replace(/\s*[\r\n]+\s*/g, " ");

const value = (kind: CellContent["kind"], display: string, copyText: string): CellContent => ({
  kind,
  display,
  copyText,
  placeholder: false,
});

/**
 * A float as the grid shows it: at most 15 significant digits (the sqlite3 shell's `%.15g`),
 * so a stored 15.3 does not read 15.299999999999999. A whole number that is exact (up to
 * 2^53 - 1) keeps every digit; from 1e15 up anything else takes the exponent form, so a
 * rounded value never looks exact. Copy and the editor keep the exact value.
 */
function shortFloat(n: number): string {
  if (Number.isSafeInteger(n)) return String(n);
  if (Math.abs(n) >= 1e15) {
    const [mantissa, exp] = n.toExponential(14).split("e");
    return `${mantissa.replace(/\.?0+$/, "")}e${exp}`;
  }
  return String(Number(n.toPrecision(15)));
}

/**
 * Pure mapping from a wire cell (or "default", the DEFAULT of a new row) to what the grid
 * shows and what Ctrl+C copies.
 */
export function cellContent(v: CellValue | "default"): CellContent {
  if (v === "default") return { kind: "null", display: strings.grid.defaultText, copyText: "", placeholder: true };
  switch (v.t) {
    case "null":
      return { kind: "null", display: strings.grid.nullText, copyText: "", placeholder: true };
    case "absent":
      return { kind: "absent", display: "", copyText: "", placeholder: false };
    case "bool":
      return value("boolean", String(v.v), String(v.v));
    case "int":
      return value("number", String(v.v), String(v.v));
    case "float":
      return value("number", shortFloat(v.v), String(v.v));
    case "bigInt":
    case "decimal":
      return value("number", v.v, v.v);
    case "text":
      return v.v === ""
        ? { kind: "text", display: strings.grid.emptyText, copyText: "", placeholder: true }
        : value("text", oneLine(v.v), v.v);
    case "longText":
      return value("text", oneLine(v.v.preview) + "…", v.v.preview);
    case "bytes": {
      const s = strings.grid.binary(v.v.len, v.v.hexPreview);
      return value("text", s, s);
    }
    case "json": {
      const compact = v.v
        .split(/\r?\n/)
        .map((l) => l.trim())
        .join(" ");
      return value("text", compact, v.v);
    }
    case "temporal":
      return value("text", v.v, v.v);
  }
}
