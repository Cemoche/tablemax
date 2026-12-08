import { beforeEach, expect, test } from "vitest";
import type { KeyEntry, KeyScanPage } from "../lib/types";
import { KEY_CAP, indexOfKey, useKeyBrowser } from "./keyBrowser";
import { type Workspace, useWorkspaces } from "./workspaces";

const ws = (id: string, over: Partial<Workspace> = {}): Workspace => ({
  id,
  connectionId: `c-${id}`,
  name: id,
  color: "swatch-1",
  envTag: "dev",
  dialect: null,
  kind: "redis",
  status: "connected",
  database: "db0",
  schemas: ["db0", "db1"],
  currentSchema: "db0",
  tabs: [],
  activeTabId: null,
  mru: [],
  ...over,
});

const entry = (key: string, kind = "string"): KeyEntry => ({ key, kind, ttlMs: null });
const page = (keys: string[], cursor: string): KeyScanPage => ({ keys: keys.map((k) => entry(k)), cursor });
const store = () => useKeyBrowser.getState();
const scan = (wsId = "w1") => store().scans[wsId];
const names = (wsId = "w1") => scan(wsId).keys.map((k) => k.key);

beforeEach(() => {
  useKeyBrowser.setState({ scans: {}, keyspaces: {} });
  useWorkspaces.setState({ workspaces: [ws("w1"), ws("w2")], activeWorkspaceId: "w1" });
});

test("pages add up without the duplicates SCAN returns; cursor 0 ends the scan", () => {
  const id = store().begin("w1", "db0");
  expect(scan()).toMatchObject({ schema: "db0", cursor: "0", done: false, capped: false, search: "", kind: null });
  expect(store().addPage("w1", id, page(["m", "b"], "17"))).toBe(true);
  const first = scan();
  expect(names()).toEqual(["b", "m"]);
  expect(store().addPage("w1", id, page(["b", "z", "a", "z", "m", "c"], "0"))).toBe(true);
  // Kept sorted by name (code units), whatever order the server scans in.
  expect(names()).toEqual(["a", "b", "c", "m", "z"]);
  expect(scan()).toMatchObject({ cursor: "0", done: true, capped: false });
  // A change is a new state with a new array: nothing a component holds is changed under it.
  expect(scan()).not.toBe(first);
  expect(first.keys.map((k) => k.key)).toEqual(["b", "m"]);
  // The entry kept for a name is the first one the scan gave.
  store().begin("w1", "db0");
  store().addPage("w1", scan().scanId, { keys: [entry("k", "hash"), entry("k", "string")], cursor: "3" });
  store().addPage("w1", scan().scanId, { keys: [entry("k", "list"), entry("B")], cursor: "0" });
  expect(scan().keys).toEqual([entry("B"), entry("k", "hash")]);
});

test("a page of another scan is dropped: after a new search, another database, a closed workspace", () => {
  const old = store().begin("w1", "db0");
  const next = store().begin("w1", "db0", { search: "user", kind: "hash" });
  expect(store().addPage("w1", old, page(["late"], "5"))).toBe(false);
  expect(names()).toEqual([]);
  expect(scan()).toMatchObject({ search: "user", kind: "hash", cursor: "0" });
  expect(store().addPage("w1", next, page(["user:1"], "5"))).toBe(true);
  // Another database starts from zero and keeps the filter.
  store().begin("w1", "db1");
  expect(store().addPage("w1", next, page(["user:2"], "9"))).toBe(false);
  expect(scan()).toMatchObject({ schema: "db1", search: "user", kind: "hash", cursor: "0" });
  expect(names()).toEqual([]);
  store().dropWorkspace("w1");
  expect(store().addPage("w1", next, page(["x"], "0"))).toBe(false);
  expect(scan()).toBeUndefined();
});

test("at most KEY_CAP keys are held: the scan is capped, later keys are left out", () => {
  const id = store().begin("w1", "db0");
  const batch = (from: number, n: number) => Array.from({ length: n }, (_, i) => `k${from + i}`);
  store().addPage("w1", id, page(batch(0, KEY_CAP - 10), "7"));
  expect(scan()).toMatchObject({ capped: false, done: false });
  store().addPage("w1", id, page(batch(KEY_CAP - 10, 25), "8"));
  expect(scan().keys).toHaveLength(KEY_CAP);
  expect(scan().capped).toBe(true);
  // The first ones of the page, in its order, took the room that was left.
  expect(indexOfKey(scan().keys, `k${KEY_CAP - 1}`)).toBeGreaterThanOrEqual(0);
  expect(indexOfKey(scan().keys, `k${KEY_CAP}`)).toBe(-1);
});

test("a scan that ends exactly full is done, not capped; one that leaves keys out at its end is capped", () => {
  const batch = (from: number, n: number) => Array.from({ length: n }, (_, i) => `k${from + i}`);
  let id = store().begin("w1", "db0");
  store().addPage("w1", id, page(batch(0, KEY_CAP), "0"));
  expect(scan()).toMatchObject({ done: true, capped: false });
  id = store().begin("w1", "db0");
  store().addPage("w1", id, page(batch(0, KEY_CAP + 1), "0"));
  expect(scan().keys).toHaveLength(KEY_CAP);
  expect(scan()).toMatchObject({ done: true, capped: true });
});

test("the open namespaces are kept for the same database, forgotten for another", () => {
  store().begin("w1", "db0");
  store().setExpanded("w1", "db0", "user:", true);
  store().setExpanded("w1", "db0", "cart:", true);
  store().setExpanded("w1", "db0", "cart:", false);
  // Another database's path is not this scan's.
  store().setExpanded("w1", "db1", "x:", true);
  expect([...scan().expanded]).toEqual(["user:"]);
  store().begin("w1", "db0", { search: "u", kind: null });
  expect([...scan().expanded]).toEqual(["user:"]);
  store().begin("w1", "db1");
  expect([...scan().expanded]).toEqual([]);
});

test("remove_key_updates_counts: the key leaves the loaded ones and its database counts one less", () => {
  const id = store().begin("w1", "db0");
  store().addPage("w1", id, page(["a", "b\\x00", "c"], "0"));
  store().setKeyspace("w1", [
    { schema: "db0", keys: 3, expires: 0 },
    { schema: "db1", keys: 5, expires: 1 },
  ]);
  const before = scan();
  store().removeKey("w1", "db0", "b\\x00");
  expect(names()).toEqual(["a", "c"]);
  expect(scan()).not.toBe(before);
  expect(store().keyspaces.w1).toEqual([
    { schema: "db0", keys: 2, expires: 0 },
    { schema: "db1", keys: 5, expires: 1 },
  ]);
  // A key of another database that is not the one browsed: only its count changes.
  store().removeKey("w1", "db1", "a");
  expect(names()).toEqual(["a", "c"]);
  expect(store().keyspaces.w1[1].keys).toBe(4);
  // Never under zero, and nothing for a workspace without keys.
  store().setKeyspace("w1", [{ schema: "db0", keys: 0, expires: 0 }]);
  store().removeKey("w1", "db0", "a");
  expect(store().keyspaces.w1[0].keys).toBe(0);
  expect(names()).toEqual(["c"]);
  store().removeKey("w9", "db0", "a");
  expect(store().scans.w9).toBeUndefined();
});

test("a closed or disconnected workspace is forgotten, the others stay", () => {
  for (const id of ["w1", "w2"]) {
    store().addPage(id, store().begin(id, "db0"), page([`${id}:key`], "0"));
    store().setKeyspace(id, [{ schema: "db0", keys: 1, expires: 0 }]);
  }
  // Closed.
  useWorkspaces.setState({ workspaces: [ws("w2")] });
  expect(scan("w1")).toBeUndefined();
  expect(store().keyspaces.w1).toBeUndefined();
  expect(names("w2")).toEqual(["w2:key"]);
  // Disconnected (the workspace stays in the list).
  useWorkspaces.setState({ workspaces: [ws("w2", { status: "disconnected" })] });
  expect(scan("w2")).toBeUndefined();
  expect(store().keyspaces.w2).toBeUndefined();
});
