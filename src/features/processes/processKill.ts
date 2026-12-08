import { strings } from "../../lib/strings";
import type { Dialect, KillAction, KillOutcome, ProcessInfo } from "../../lib/types";

const S = strings.processes.kill;

/**
 * What a confirmation asks about, frozen when it opens: the processes as the list showed
 * them at that moment, the statement the backend gave for each (same order), and the list's
 * session that gave them. The list keeps refreshing underneath; nothing of it changes this.
 */
export interface KillRequest {
  action: KillAction;
  targets: ProcessInfo[];
  statements: string[];
  /** The list's session when the targets were frozen: another one may be another server. */
  sessionId: string;
  dialect: Dialect | null;
}

/** The outcome of one confirmed target; `error` null = killed. */
export interface KillLine {
  id: number;
  error: string | null;
}

/**
 * Is `b` the session `a` was? A server gives the id of an ended session to a later one, so
 * the id alone does not say it. What does not change while a session lives: its account, its
 * client address and port (absent over a local socket), its application and, on PostgreSQL,
 * its database (a MySQL session changes it with `USE`). What it runs, its state and its
 * times do change, and are not part of it.
 */
export const sameSession = (a: ProcessInfo, b: ProcessInfo, dialect: Dialect | null): boolean =>
  a.id === b.id &&
  a.user === b.user &&
  a.host === b.host &&
  a.application === b.application &&
  a.background === b.background &&
  (dialect !== "postgres" || a.database === b.database);

/**
 * The targets a kill must not be sent for, with the reason, given the list read just before
 * it: a target that is not in it any more, one whose id another session has now and, for
 * Kill Query, one that is idle or runs another statement than the one confirmed (there is
 * nothing left of it to stop). Killing them would stop something nobody confirmed.
 */
export function heldBack(request: KillRequest, fresh: readonly ProcessInfo[]): Map<number, string> {
  const now = new Map(fresh.map((p) => [p.id, p]));
  const held = new Map<number, string>();
  for (const t of request.targets) {
    const p = now.get(t.id);
    let why: string | null = null;
    if (!p) why = S.gone;
    else if (!sameSession(t, p, request.dialect)) why = S.otherSession;
    else if (request.action === "query" && p.idle) why = S.idleNow;
    else if (request.action === "query" && p.query !== t.query) why = S.otherQuery;
    if (why !== null) held.set(t.id, why);
  }
  return held;
}

/**
 * Can `statements` be shown as what will run for `targets`? The backend answers the
 * statements alone, in the order of the ids asked: one per target, and each must name its
 * target's id as a whole number.
 */
export function statementsMatch(targets: readonly ProcessInfo[], statements: readonly string[]): boolean {
  return (
    statements.length === targets.length &&
    targets.every((t, i) => new RegExp(`(?<!\\d)${t.id}(?!\\d)`).test(statements[i]))
  );
}

/**
 * One line per confirmed target, in the confirmed order: never a success the server did not
 * report. `held` targets were not sent; a target without an outcome, or whose outcome names
 * another statement than the confirmed one, is a failure.
 */
export function killReport(
  request: KillRequest,
  held: ReadonlyMap<number, string>,
  outcomes: readonly KillOutcome[],
): KillLine[] {
  const byId = new Map(outcomes.map((o) => [o.id, o]));
  return request.targets.map((t, i) => {
    const why = held.get(t.id);
    if (why !== undefined) return { id: t.id, error: why };
    const o = byId.get(t.id);
    if (!o) return { id: t.id, error: S.noOutcome };
    if (o.sql !== request.statements[i]) return { id: t.id, error: S.otherStatement(o.sql) };
    return { id: t.id, error: o.error };
  });
}
