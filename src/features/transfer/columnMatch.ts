/** A table column as the import window maps it: generated columns are never a target. */
export interface MatchColumn {
  name: string;
  generated: boolean;
  /** NOT NULL, no default and not auto-increment: an insert without it is refused. */
  required?: boolean;
}

/** One target per file field: a column name, or null (Do not import). */
export type FieldMapping = (string | null)[];

const key = (s: string) => s.trim().toLowerCase();

/**
 * Each field goes to the column of the same name, without case or the spaces around it; an
 * exact name wins over a case-insensitive one, and a column is taken once (the first field
 * naming it). Generated columns are left out.
 */
export function matchByName(headers: string[], columns: MatchColumn[]): FieldMapping {
  const targets = columns.filter((c) => !c.generated).map((c) => c.name);
  const taken = new Set<string>();
  const exact = headers.map((h) => {
    const name = targets.find((t) => t === h.trim() && !taken.has(t)) ?? null;
    if (name !== null) taken.add(name);
    return name;
  });
  return headers.map((h, i) => {
    if (exact[i] !== null) return exact[i];
    const name = targets.find((t) => key(t) === key(h) && !taken.has(t)) ?? null;
    if (name !== null) taken.add(name);
    return name;
  });
}

/** Field n goes to the n-th column (generated ones left out), as far as the shorter list goes. */
export function matchByPosition(headers: string[], columns: MatchColumn[]): FieldMapping {
  const targets = columns.filter((c) => !c.generated).map((c) => c.name);
  return headers.map((_, i) => targets[i] ?? null);
}
