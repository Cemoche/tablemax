import { strings } from "../../lib/strings";
import type { ResultSet, StatementOutcome } from "../../lib/types";
import type { QueryRun } from "../../stores/queryRuns";
import type { ExportDialogRequest } from "../../stores/transfers";

/** Every result set of a statement: `result`, then the ones it sent after it (a MySQL CALL, #36). */
export function setsOf(outcome: StatementOutcome): ResultSet[] {
  return outcome.result ? [outcome.result, ...(outcome.more ?? [])] : [];
}

/**
 * The column names the export window offers for a result, each once: a name the result
 * gives twice (`SELECT a.id, b.id`) is told apart by its position (`id (2)`). The window
 * sends positions, so the label never reaches the file.
 */
export function resultColumnLabels(names: string[]): string[] {
  const seen = new Map<string, number>();
  for (const n of names) seen.set(n, (seen.get(n) ?? 0) + 1);
  return names.map((n, i) => ((seen.get(n) ?? 0) > 1 ? strings.transfer.export.resultColumn(n, i + 1) : n));
}

/**
 * The export window's request for the whole result of statement `index` of the tab's last run
 * (import / export plan, Task 11), or why there is none: the run is still going, the
 * statement sent no rows or several sets (a CALL: run again it is not a read), or the tab has
 * no session. The statement is the one the run sent, as written before the automatic LIMIT
 * (`QueryRun.written`), never the editor's current text: the backend checks it is one the
 * session's last run ran, and a read.
 */
export function resultExport(
  workspaceId: string,
  sessionId: string | null,
  run: QueryRun | undefined,
  index: number,
): ExportDialogRequest | { reason: string } {
  const S = strings.transfer.export;
  if (!run || run.running) return { reason: S.resultRunning };
  const result = run.results.find((r) => r.index === index);
  const sets = result ? setsOf(result.outcome) : [];
  if (sets.length === 0) return { reason: S.resultNoRows };
  if (sets.length > 1) return { reason: S.resultSeveralSets };
  const sql = (run.written ?? run.statements)[index];
  if (!sessionId || sql === undefined) return { reason: S.resultRunning };
  const columns = resultColumnLabels(sets[0].columns.map((c) => c.name));
  return {
    workspaceId,
    title: S.resultTitle(index + 1),
    source: { kind: "sqlResult", sessionId, sql, columns: [] },
    columns,
    checked: columns,
    // No table behind a result: SQL INSERTs name one, never DROP / CREATE TABLE.
    tableSource: false,
  };
}
