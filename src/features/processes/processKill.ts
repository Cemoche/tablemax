import { strings } from "../../lib/strings";
import type { Dialect, KillAction, KillOutcome, KillStatement, KillTarget, ProcessInfo } from "../../lib/types";

const S = strings.processes.kill;

/**
 * What a confirmation asks about, frozen when it opens: the processes as the list showed
 * them at that moment, the statement the backend gave for each (same order, each with its
 * id), and the list's session that gave them. The list keeps refreshing underneath; nothing
 * of it changes this.
 */
export interface KillRequest {
  action: KillAction;
  targets: ProcessInfo[];
  statements: KillStatement[];
  /** The list's session when the targets were frozen: another one may be another server. */
  sessionId: string;
  dialect: Dialect | null;
}

/** The outcome of one confirmed target; `error` null = killed. */
export interface KillLine {
  id: number;
  error: string | null;
}

/** What the backend kills for `p`: its id and its start (PostgreSQL), as the list showed it. */
export const killTarget = (p: ProcessInfo): KillTarget => ({ id: p.id, started: p.started });

/**
 * Is `b` the session `a` was? A server gives the id of an ended session to a later one, so
 * the id alone does not say it. What does not change while a session lives: its start
 * (PostgreSQL; the backend checks it again inside the kill), its account, its client address
 * and port (absent over a local socket), its application and, on PostgreSQL, its database (a
 * MySQL session changes it with `USE`). What it runs, its state and its times do change, and
 * are not part of it.
 */
export const sameSession = (a: ProcessInfo, b: ProcessInfo, dialect: Dialect | null): boolean =>
  a.id === b.id &&
  a.started === b.started &&
  a.user === b.user &&
  a.host === b.host &&
  a.application === b.application &&
  a.background === b.background &&
  (dialect !== "postgres" || a.database === b.database);

/**
 * The targets a kill must not be sent for, with the reason, given the list read just before
 * it: a target that is not in it any more, one whose id another session has now and, for
 * Kill Query, one that runs no statement now (idle, or idle inside a transaction) or another
 * statement than the one confirmed (there is nothing left of it to stop). Killing them would
 * stop something nobody confirmed.
 */
export function heldBack(request: KillRequest, fresh: readonly ProcessInfo[]): Map<number, string> {
  const now = new Map(fresh.map((p) => [p.id, p]));
  const held = new Map<number, string>();
  for (const t of request.targets) {
    const p = now.get(t.id);
    let why: string | null = null;
    if (!p) why = S.gone;
    else if (!sameSession(t, p, request.dialect)) why = S.otherSession;
    else if (request.action === "query" && !p.running) why = S.idleNow;
    else if (request.action === "query" && p.query !== t.query) why = S.otherQuery;
    if (why !== null) held.set(t.id, why);
  }
  return held;
}

/**
 * Can `statements` be shown as what will run for `targets`? The backend answers one
 * statement per target, with the target's id, in the order asked: anything else (a missing
 * or extra statement, another id) is not shown.
 */
export function statementsMatch(targets: readonly ProcessInfo[], statements: readonly KillStatement[]): boolean {
  return statements.length === targets.length && targets.every((t, i) => statements[i].id === t.id);
}

/** The confirmed statement of target `id` (`undefined` when it has none). */
export const statementOf = (request: KillRequest, id: number): string | undefined =>
  request.statements.find((s) => s.id === id)?.sql;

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
  return request.targets.map((t) => {
    const why = held.get(t.id);
    if (why !== undefined) return { id: t.id, error: why };
    const o = byId.get(t.id);
    if (!o) return { id: t.id, error: S.noOutcome };
    if (o.sql !== statementOf(request, t.id)) return { id: t.id, error: S.otherStatement(o.sql) };
    // A success is only what the backend calls one.
    if (o.kind !== "killed") return { id: t.id, error: o.error ?? S.noOutcome };
    return { id: t.id, error: null };
  });
}
