import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import type { Dialect, KillAction, KillOutcome, KillStatement, ProcessInfo } from "../../lib/types";
import { type KillRequest, heldBack, killReport, killTarget, sameSession, statementsMatch } from "./processKill";

const S = strings.processes.kill;

const proc = (id: number, over: Partial<ProcessInfo> = {}): ProcessInfo => ({
  id,
  started: 1_765_200_000_000_000 + id,
  user: "app",
  host: "10.0.0.5:51000",
  database: "shop",
  application: "psql",
  state: "active",
  wait: null,
  seconds: 1,
  transactionSeconds: null,
  query: "SELECT 1",
  idle: false,
  running: true,
  background: false,
  ...over,
});

const request = (action: KillAction, targets: ProcessInfo[], dialect: Dialect = "postgres"): KillRequest => ({
  action,
  targets,
  statements: targets.map((t) => ({
    id: t.id,
    sql: action === "query" ? `SELECT pg_cancel_backend(${t.id})` : `SELECT pg_terminate_backend(${t.id})`,
    background: false,
  })),
  sessionId: "s1",
  dialect,
});

test("a session is the same while its id, account, client address and application stay; what it runs may change", () => {
  const moved = { state: "idle", idle: true, running: false, query: null, seconds: 90, wait: "Client: ClientRead" };
  expect(sameSession(proc(7), proc(7, moved), "postgres")).toBe(true);
  expect(sameSession(proc(7), proc(7, { host: "10.0.0.5:51001" }), "postgres")).toBe(false);
  expect(sameSession(proc(7), proc(7, { user: "reporting" }), "postgres")).toBe(false);
  expect(sameSession(proc(7), proc(7, { application: "pgbench" }), "postgres")).toBe(false);
  expect(sameSession(proc(7), proc(7, { background: true }), "postgres")).toBe(false);
  expect(sameSession(proc(7), proc(8), "postgres")).toBe(false);
  // Another start: another session that got the pid.
  expect(sameSession(proc(7), proc(7, { started: 1 }), "postgres")).toBe(false);
});

test("the target sent to the backend is the id and the start the list showed", () => {
  expect(killTarget(proc(7))).toEqual({ id: 7, started: 1_765_200_000_000_007 });
  expect(killTarget(proc(7, { started: null }))).toEqual({ id: 7, started: null });
});

test("the database belongs to a PostgreSQL session for its life; a MySQL session changes it with USE", () => {
  expect(sameSession(proc(7), proc(7, { database: "audit" }), "postgres")).toBe(false);
  expect(sameSession(proc(7), proc(7, { database: "audit" }), "mySql")).toBe(true);
});

test("a reused id over a local socket (no client address) is told apart by its database and application", () => {
  const before = proc(7, { host: null, database: "shop", application: "TableMax" });
  const after = proc(7, { host: null, database: "billing", application: "payroll-batch" });
  expect(sameSession(before, after, "postgres")).toBe(false);
  expect(heldBack(request("connection", [before]), [after])).toEqual(new Map([[7, S.otherSession]]));
});

test("held back before a kill: a target that is gone, or whose id another session has", () => {
  const targets = [proc(1), proc(2), proc(3)];
  const fresh = [proc(1, { state: "idle", idle: true, running: false, query: "COMMIT" }), proc(3, { user: "billing" }), proc(4)];
  // Kill Connection: what the session runs does not matter, who it is does.
  expect(heldBack(request("connection", targets), fresh)).toEqual(
    new Map([
      [2, S.gone],
      [3, S.otherSession],
    ]),
  );
  expect(heldBack(request("connection", targets), [])).toEqual(
    new Map([
      [1, S.gone],
      [2, S.gone],
      [3, S.gone],
    ]),
  );
});

test("Kill Query is also held back when the session runs nothing or another statement now", () => {
  const targets = [
    proc(1, { query: "UPDATE a" }),
    proc(2, { query: "UPDATE b" }),
    proc(3, { query: "UPDATE c" }),
    proc(4, { query: "UPDATE d" }),
  ];
  const fresh = [
    proc(1, { query: "UPDATE a", seconds: 300 }),
    proc(2, { query: "UPDATE b", idle: true, running: false, state: "idle" }),
    proc(3, { query: "DELETE FROM c" }),
    // Idle inside its transaction: not idle, but no statement for a cancel to stop.
    proc(4, { query: "UPDATE d", state: "idle in transaction", running: false }),
  ];
  expect(heldBack(request("query", targets), fresh)).toEqual(
    new Map([
      [2, S.idleNow],
      [3, S.otherQuery],
      [4, S.idleNow],
    ]),
  );
  expect(heldBack(request("connection", targets), fresh).size).toBe(0);
});

test("the statements shown must be one per target, with its id, in order, or nothing is asked", () => {
  const st = (id: number, sql = `KILL QUERY ${id}`): KillStatement => ({ id, sql, background: false });
  const targets = [proc(11), proc(115)];
  expect(statementsMatch(targets, [st(11), st(115)])).toBe(true);
  // The pairing is by the id the backend returns, not by the text.
  expect(statementsMatch(targets, [st(11, "SELECT 1"), st(115, "SELECT 2")])).toBe(true);
  expect(statementsMatch(targets, [st(11)])).toBe(false);
  expect(statementsMatch(targets, [st(11), st(115), st(116)])).toBe(false);
  expect(statementsMatch(targets, [st(115), st(11)])).toBe(false);
  expect(statementsMatch([proc(11)], [st(115, "KILL QUERY 11")])).toBe(false);
});

/** The backend's outcome of a Kill Connection of `id`. */
const out = (id: number, kind: KillOutcome["kind"], error: string | null): KillOutcome => ({
  id,
  sql: `SELECT pg_terminate_backend(${id})`,
  kind,
  error,
});

test("one line per confirmed target, in the confirmed order, with the server's own messages", () => {
  const lines = killReport(request("connection", [proc(1), proc(2), proc(3)]), new Map(), [
    out(3, "notPermitted", "must be a superuser to terminate superuser process"),
    out(1, "killed", null),
    out(2, "notFound", "no such process (it may have ended)"),
  ]);
  expect(lines).toEqual([
    { id: 1, error: null },
    { id: 2, error: "no such process (it may have ended)" },
    { id: 3, error: "must be a superuser to terminate superuser process" },
  ]);
});

test("a target is never reported killed without the server saying so for the confirmed statement", () => {
  const targets = [proc(1), proc(2), proc(3), proc(4), proc(5)];
  const lines = killReport(request("connection", targets), new Map([[4, S.gone]]), [
    out(1, "killed", null),
    // Another statement than the one shown in the confirmation.
    { ...out(2, "killed", null), sql: "SELECT pg_cancel_backend(2)" },
    // 3: no outcome at all. 4: held back, whatever the answer says.
    out(4, "killed", null),
    // 5: not a success, whatever its text.
    out(5, "lost", null),
  ]);
  expect(lines).toEqual([
    { id: 1, error: null },
    { id: 2, error: S.otherStatement("SELECT pg_cancel_backend(2)") },
    { id: 3, error: S.noOutcome },
    { id: 4, error: S.gone },
    { id: 5, error: S.noOutcome },
  ]);
});
