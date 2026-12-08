import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import type { ProcessInfo } from "../../lib/types";
import { type KillRequest, killReport, replacedTargets, sameSession } from "./processKill";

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

const request = (...ids: number[]): KillRequest => ({
  action: "connection",
  targets: ids.map((id) => proc(id)),
  statements: ids.map((id) => `SELECT pg_terminate_backend(${id})`),
});

test("a session is the same while its id, account and client address stay; what it runs may change", () => {
  expect(sameSession(proc(7), proc(7, { state: "idle", query: null, seconds: 90, database: "audit" }))).toBe(true);
  expect(sameSession(proc(7), proc(7, { host: "10.0.0.5:51001" }))).toBe(false);
  expect(sameSession(proc(7), proc(7, { user: "reporting" }))).toBe(false);
  expect(sameSession(proc(7), proc(8))).toBe(false);
});

test("only a target whose id another session took is held back; one that ended is not", () => {
  const targets = [proc(1), proc(2), proc(3)];
  const latest = [proc(1), proc(3, { user: "billing", host: "10.0.0.9:40000" }), proc(4)];
  expect([...replacedTargets(targets, latest)]).toEqual([3]);
  expect(replacedTargets(targets, undefined).size).toBe(0);
});

test("one line per confirmed target, in the confirmed order, with the server's own messages", () => {
  const lines = killReport(request(1, 2, 3), new Set(), [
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
  const lines = killReport(request(1, 2, 3, 4), new Set([4]), [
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
    { id: 4, error: S.otherSession },
  ]);
});
