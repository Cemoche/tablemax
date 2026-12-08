import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import type { Dialect, KillAction, ProcessInfo } from "../../lib/types";
import { type KillRequest, heldBack, killReport, sameSession, statementsMatch } from "./processKill";

const S = strings.processes.kill;

const proc = (id: number, over: Partial<ProcessInfo> = {}): ProcessInfo => ({
  id,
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
  background: false,
  ...over,
});

const request = (action: KillAction, targets: ProcessInfo[], dialect: Dialect = "postgres"): KillRequest => ({
  action,
  targets,
  statements: targets.map((t) =>
    action === "query" ? `SELECT pg_cancel_backend(${t.id})` : `SELECT pg_terminate_backend(${t.id})`,
  ),
  sessionId: "s1",
  dialect,
});

test("a session is the same while its id, account, client address and application stay; what it runs may change", () => {
  const moved = { state: "idle", idle: true, query: null, seconds: 90, wait: "Client: ClientRead" };
  expect(sameSession(proc(7), proc(7, moved), "postgres")).toBe(true);
  expect(sameSession(proc(7), proc(7, { host: "10.0.0.5:51001" }), "postgres")).toBe(false);
  expect(sameSession(proc(7), proc(7, { user: "reporting" }), "postgres")).toBe(false);
  expect(sameSession(proc(7), proc(7, { application: "pgbench" }), "postgres")).toBe(false);
  expect(sameSession(proc(7), proc(7, { background: true }), "postgres")).toBe(false);
  expect(sameSession(proc(7), proc(8), "postgres")).toBe(false);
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
  const fresh = [proc(1, { state: "idle", idle: true, query: "COMMIT" }), proc(3, { user: "billing" }), proc(4)];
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

test("Kill Query is also held back when the session is idle or runs another statement now", () => {
  const targets = [proc(1, { query: "UPDATE a" }), proc(2, { query: "UPDATE b" }), proc(3, { query: "UPDATE c" })];
  const fresh = [
    proc(1, { query: "UPDATE a", seconds: 300 }),
    proc(2, { query: "UPDATE b", idle: true, state: "idle" }),
    proc(3, { query: "DELETE FROM c" }),
  ];
  expect(heldBack(request("query", targets), fresh)).toEqual(
    new Map([
      [2, S.idleNow],
      [3, S.otherQuery],
    ]),
  );
  expect(heldBack(request("connection", targets), fresh).size).toBe(0);
});

test("the statements shown must be one per target and name its id, or nothing is asked", () => {
  const targets = [proc(11), proc(115)];
  expect(statementsMatch(targets, ["SELECT pg_cancel_backend(11)", "SELECT pg_cancel_backend(115)"])).toBe(true);
  expect(statementsMatch(targets, ["KILL QUERY 11", "KILL QUERY 115"])).toBe(true);
  expect(statementsMatch(targets, ["KILL QUERY 11"])).toBe(false);
  // Swapped, or a number that only contains the id.
  expect(statementsMatch(targets, ["KILL QUERY 115", "KILL QUERY 11"])).toBe(false);
  expect(statementsMatch([proc(11)], ["KILL QUERY 115"])).toBe(false);
  expect(statementsMatch([proc(11)], ["KILL QUERY 211"])).toBe(false);
});

test("one line per confirmed target, in the confirmed order, with the server's own messages", () => {
  const lines = killReport(request("connection", [proc(1), proc(2), proc(3)]), new Map(), [
    { id: 3, sql: "SELECT pg_terminate_backend(3)", error: "must be a superuser to terminate superuser process" },
    { id: 1, sql: "SELECT pg_terminate_backend(1)", error: null },
    { id: 2, sql: "SELECT pg_terminate_backend(2)", error: "no such process (it may have ended)" },
  ]);
  expect(lines).toEqual([
    { id: 1, error: null },
    { id: 2, error: "no such process (it may have ended)" },
    { id: 3, error: "must be a superuser to terminate superuser process" },
  ]);
});

test("a target is never reported killed without the server saying so for the confirmed statement", () => {
  const lines = killReport(request("connection", [proc(1), proc(2), proc(3), proc(4)]), new Map([[4, S.gone]]), [
    { id: 1, sql: "SELECT pg_terminate_backend(1)", error: null },
    // Another statement than the one shown in the confirmation.
    { id: 2, sql: "SELECT pg_cancel_backend(2)", error: null },
    // 3: no outcome at all. 4: held back, whatever the answer says.
    { id: 4, sql: "SELECT pg_terminate_backend(4)", error: null },
  ]);
  expect(lines).toEqual([
    { id: 1, error: null },
    { id: 2, error: S.otherStatement("SELECT pg_cancel_backend(2)") },
    { id: 3, error: S.noOutcome },
    { id: 4, error: S.gone },
  ]);
});
