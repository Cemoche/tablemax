/** How a name search matches (the sidebar's Items search offers the three). */
export type NameMatchMode = "contains" | "startsWith" | "endsWith";

/**
 * Does `name` match `query` in `mode`? The app's one rule for finding objects by name (the
 * sidebar's Items search, the diagram's find field): `query` is already trimmed and lowercased;
 * the name is lowercased; nothing else is folded.
 */
export function nameMatches(name: string, query: string, mode: NameMatchMode): boolean {
  if (!query) return true;
  const n = name.toLowerCase();
  if (mode === "startsWith") return n.startsWith(query);
  if (mode === "endsWith") return n.endsWith(query);
  return n.includes(query);
}
