/**
 * The query text of the saved session, for the user who cannot open it (#810): the session
 * crashes the window, so nothing here renders or restores a tab. Only the name and the SQL of
 * query tabs are read; a connection id, a database, a saved query name, a table, a grid view
 * and every other field are left out (a session holds no secret, but nothing else is needed).
 * The text is read defensively: a session that does not parse is scanned for the query tabs
 * it still holds.
 */
export interface SavedQuery {
  title: string;
  sql: string;
}

export interface SavedQueries {
  queries: SavedQuery[];
  /** Something could not be read: a tab skipped, or the whole text unparsable. */
  partial: boolean;
}

const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

/** Query tabs found by scanning raw text, for a session that is not valid JSON. */
function scan(raw: string): SavedQuery[] {
  const found: SavedQuery[] = [];
  const re = /"kind"\s*:\s*"query"\s*,\s*"title"\s*:\s*("(?:[^"\\]|\\.)*")\s*,\s*"sql"\s*:\s*("(?:[^"\\]|\\.)*")/g;
  for (const m of raw.matchAll(re)) {
    try {
      found.push({ title: JSON.parse(m[1]) as string, sql: JSON.parse(m[2]) as string });
    } catch {
      // an escape that does not decode: this tab is not readable
    }
  }
  return found;
}

export function extractSavedQueries(raw: string | null): SavedQueries {
  if (!raw) return { queries: [], partial: false };
  let doc: unknown;
  try {
    doc = JSON.parse(raw);
  } catch {
    return { queries: scan(raw), partial: true };
  }
  const queries: SavedQuery[] = [];
  let partial = false;
  const workspaces = isRecord(doc) ? doc.workspaces : undefined;
  if (!Array.isArray(workspaces)) return { queries, partial: raw.trim() !== "" && !isRecord(doc) };
  for (const w of workspaces) {
    const tabs = isRecord(w) ? w.tabs : undefined;
    if (!Array.isArray(tabs)) {
      partial = true;
      continue;
    }
    for (const t of tabs) {
      if (!isRecord(t)) {
        partial = true;
        continue;
      }
      if (t.kind !== "query") continue;
      if (typeof t.sql !== "string") {
        partial = true;
        continue;
      }
      if (typeof t.title !== "string") partial = true;
      queries.push({ title: typeof t.title === "string" ? t.title : "", sql: t.sql });
    }
  }
  return { queries, partial };
}

/** One block per query: its name as a SQL comment (on one line), then its text. */
export function savedQueriesText({ queries }: SavedQueries): string {
  return queries.map((q) => `-- ${q.title.replace(/\s+/g, " ").trim()}\n${q.sql}`).join("\n\n");
}
