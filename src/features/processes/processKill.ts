import { strings } from "../../lib/strings";
import type { KillAction, KillOutcome, ProcessInfo } from "../../lib/types";

const S = strings.processes.kill;

/**
 * What a confirmation asks about, frozen when it opens: the processes as the list showed
 * them at that moment, and the statement the backend gave for each (same order). The list
 * keeps refreshing underneath; nothing of it changes this.
 */
export interface KillRequest {
  action: KillAction;
  targets: ProcessInfo[];
  statements: string[];
}

/** The outcome of one confirmed target; `error` null = killed. */
export interface KillLine {
  id: number;
  error: string | null;
}

/**
 * Is `b` the session `a` was? A server gives the id of an ended session to a later one, so
 * the id alone does not say it; the account and the client address and port do not change
 * while a session lives.
 */
export const sameSession = (a: ProcessInfo, b: ProcessInfo): boolean =>
  a.id === b.id && a.user === b.user && a.host === b.host && a.background === b.background;

/**
 * The targets whose id the list now shows under another session: killing them would stop a
 * session nobody confirmed. A target that is simply gone is not one of them (the server
 * answers "no such process" for it).
 */
export function replacedTargets(targets: ProcessInfo[], latest: readonly ProcessInfo[] | undefined): Set<number> {
  const now = new Map((latest ?? []).map((p) => [p.id, p]));
  return new Set(
    targets
      .filter((t) => {
        const p = now.get(t.id);
        return p !== undefined && !sameSession(t, p);
      })
      .map((t) => t.id),
  );
}

/**
 * One line per confirmed target, in the confirmed order: never a success the server did not
 * report. `notSent` targets were held back; a target without an outcome, or whose outcome
 * names another statement than the confirmed one, is a failure.
 */
export function killReport(
  request: KillRequest,
  notSent: ReadonlySet<number>,
  outcomes: readonly KillOutcome[],
): KillLine[] {
  const byId = new Map(outcomes.map((o) => [o.id, o]));
  return request.targets.map((t, i) => {
    if (notSent.has(t.id)) return { id: t.id, error: S.otherSession };
    const o = byId.get(t.id);
    if (!o) return { id: t.id, error: S.noOutcome };
    if (o.sql !== request.statements[i]) return { id: t.id, error: S.otherStatement(o.sql) };
    return { id: t.id, error: o.error };
  });
}
