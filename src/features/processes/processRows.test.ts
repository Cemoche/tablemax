import { expect, test } from "vitest";
import { strings } from "../../lib/strings";
import type { ProcessInfo } from "../../lib/types";
import {
  DEFAULT_PROCESS_SORT,
  type ProcessFilter,
  databasesOf,
  filterProcesses,
  formatDuration,
  oneLine,
  processCell,
  processColumns,
  sortProcesses,
} from "./processRows";

const proc = (id: number, over: Partial<ProcessInfo> = {}): ProcessInfo => ({
  id,
  started: 1_765_200_000_000_000 + id,
  user: "app",
  host: "10.0.0.5:51000",
  database: "shop",
  application: null,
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

const ALL: ProcessFilter = { text: "", database: null, hideIdle: false, hideBackground: false };
const ids = (list: ProcessInfo[]) => list.map((p) => p.id);

const list = [
  proc(1, { query: "UPDATE orders SET paid = true", seconds: 40 }),
  proc(2, { idle: true, running: false, state: "idle", query: null, seconds: 900 }),
  proc(3, { background: true, user: null, host: null, database: null, state: null, query: null, seconds: null }),
  proc(4, { database: "audit", user: "Reporting", wait: "Lock: transactionid", seconds: 5 }),
  proc(5, { application: "TableMax", host: "db-client.internal:4000", seconds: 12 }),
];

test("filters_idle_background_text_and_database", () => {
  expect(ids(filterProcesses(list, ALL))).toEqual([1, 2, 3, 4, 5]);
  expect(ids(filterProcesses(list, { ...ALL, hideIdle: true }))).toEqual([1, 3, 4, 5]);
  expect(ids(filterProcesses(list, { ...ALL, hideBackground: true }))).toEqual([1, 2, 4, 5]);
  expect(ids(filterProcesses(list, { ...ALL, hideIdle: true, hideBackground: true }))).toEqual([1, 4, 5]);
  expect(ids(filterProcesses(list, { ...ALL, database: "audit" }))).toEqual([4]);
  // The text is looked for without case in each text column.
  expect(ids(filterProcesses(list, { ...ALL, text: "ORDERS" }))).toEqual([1]); // query
  expect(ids(filterProcesses(list, { ...ALL, text: "reporting" }))).toEqual([4]); // user
  expect(ids(filterProcesses(list, { ...ALL, text: "db-client" }))).toEqual([5]); // host
  expect(ids(filterProcesses(list, { ...ALL, text: "audit" }))).toEqual([4]); // database
  expect(ids(filterProcesses(list, { ...ALL, text: "tablemax" }))).toEqual([5]); // application
  expect(ids(filterProcesses(list, { ...ALL, text: " idle " }))).toEqual([2]); // state, trimmed
  expect(ids(filterProcesses(list, { ...ALL, text: "transactionid" }))).toEqual([4]); // wait
  // A whole id finds its process; digits inside another id or a port do not count as an id.
  expect(ids(filterProcesses([proc(12), proc(123)], { ...ALL, text: "12" }))).toEqual([12]);
  // The filters combine.
  expect(ids(filterProcesses(list, { ...ALL, text: "select", database: "shop", hideIdle: true }))).toEqual([5]);
});

test("sorts_longest_first_by_default", () => {
  expect(DEFAULT_PROCESS_SORT).toEqual(["seconds", "desc"]);
  expect(ids(sortProcesses(list))).toEqual([2, 1, 5, 4, 3]);
  expect(ids(sortProcesses(list, ["seconds", "asc"]))).toEqual([4, 5, 1, 2, 3]);
  // Text sorts without case, numbers inside it by value; the input is not changed.
  const named = [proc(1, { user: "bob10" }), proc(2, { user: "Bob9" }), proc(3, { user: "alice" })];
  expect(ids(sortProcesses(named, ["user", "asc"]))).toEqual([3, 2, 1]);
  expect(ids(named)).toEqual([1, 2, 3]);
  // Equal values keep the order of their ids, in both directions.
  const same = [proc(9), proc(7), proc(8)];
  expect(ids(sortProcesses(same, ["seconds", "desc"]))).toEqual([7, 8, 9]);
  expect(ids(sortProcesses(same, ["seconds", "asc"]))).toEqual([7, 8, 9]);
});

test("missing_values_sort_last", () => {
  const rows = [proc(1, { database: null }), proc(2, { database: "b" }), proc(3, { database: "" }), proc(4, { database: "a" })];
  expect(ids(sortProcesses(rows, ["database", "asc"]))).toEqual([4, 2, 1, 3]);
  expect(ids(sortProcesses(rows, ["database", "desc"]))).toEqual([2, 4, 1, 3]);
  const timed = [proc(1, { seconds: null }), proc(2, { seconds: 0 }), proc(3, { seconds: 7 })];
  expect(ids(sortProcesses(timed, ["seconds", "asc"]))).toEqual([2, 3, 1]);
  expect(ids(sortProcesses(timed, ["seconds", "desc"]))).toEqual([3, 2, 1]);
});

test("columns_per_dialect", () => {
  const c = strings.processes.columns;
  expect(processColumns("postgres").map((x) => x.label)).toEqual([
    c.id,
    c.user,
    c.host,
    c.database,
    c.application,
    c.state,
    c.wait,
    c.seconds,
    c.transactionSeconds,
    c.query,
  ]);
  const mysql = processColumns("mySql").map((x) => x.label);
  expect(mysql).toEqual([c.id, c.user, c.host, c.database, c.state, c.wait, c.seconds, c.query]);
  expect(processColumns(null).map((x) => x.label)).toEqual(mysql);
});

test("cells show durations in words and nothing for a missing value", () => {
  const [, , , , , , , time, transaction, query] = processColumns("postgres");
  const p = proc(1, { seconds: 75.9, transactionSeconds: null });
  expect(processCell(p, time)).toBe("1 min 15 s");
  expect(processCell(p, transaction)).toBe("");
  expect(processCell(p, query)).toBe("SELECT 1");
  expect(formatDuration(0)).toBe("0 s");
  expect(formatDuration(-3)).toBe("0 s");
  expect(formatDuration(59)).toBe("59 s");
  expect(formatDuration(3605)).toBe("1 h 00 min");
  expect(formatDuration(90_000)).toBe("1 d 1 h");
});

test("databasesOf lists each database once, sorted, without the missing ones", () => {
  expect(databasesOf(list)).toEqual(["audit", "shop"]);
  expect(databasesOf([proc(1, { database: "" }), proc(2, { database: null })])).toEqual([]);
});

test("oneLine flattens line breaks and cuts a long text with an ellipsis", () => {
  expect(oneLine("SELECT *\n  FROM\torders ", 100)).toEqual({ text: "SELECT * FROM orders", cut: false });
  expect(oneLine("abcdef", 3)).toEqual({ text: `abc${strings.processes.ellipsis}`, cut: true });
  expect(oneLine("abc", 3)).toEqual({ text: "abc", cut: false });
  // Counted in characters, never cutting a surrogate pair in two.
  expect(oneLine("😀😀😀", 2).text).toBe(`😀😀${strings.processes.ellipsis}`);
});
