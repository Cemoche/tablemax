import { act, renderHook } from "@testing-library/react";
import { beforeEach, describe, expect, test, vi } from "vitest";
import { insertValuesOf } from "../features/grid/editing";
import { EMPTY_DRAFT, patchColumn, renameTable, toggleDropColumn } from "../features/structure/draft";
import { isStructureChanged } from "../lib/errors";
import * as ipc from "../lib/ipc";
import { strings } from "../lib/strings";
import type {
  AppError,
  CellValue,
  ColumnPatch,
  DdlNote,
  RowKey,
  StructureOutcome,
  StructurePreview,
} from "../lib/types";
import { tableInfo } from "../test/tableInfo";
import {
  guardPending,
  guardTableSwitch,
  noteTableIdentity,
  refusedChange,
  refusedEntry,
  rowKeyId,
  setTabLookup,
  tableKey,
  usePendingChanges,
  useTableRevision,
} from "./pendingChanges";

vi.mock("../lib/ipc");

const T = "tab1";
const columns = ["id", "order_id", "line", "note", "total", "data"];
const int = (v: number): CellValue => ({ t: "int", v });
const row = (line: number, note: string): CellValue[] => [
  int(100 + line),
  int(42),
  int(line),
  { t: "text", v: note },
  { t: "decimal", v: "1.50" },
  { t: "null" },
];
const key = (line: number): RowKey => [
  ["order_id", int(42)],
  ["line", int(line)],
];
/** `STRUCTURE_CHANGED` of src-tauri/src/manager.rs (`isStructureChanged`). */
const STRUCTURE_CHANGED = "the table changed since this commit was reviewed: review the changes again";
const s = () => usePendingChanges.getState();
const obj = { schema: "public", name: "order_lines" };

beforeEach(() => {
  vi.resetAllMocks();
  // Nothing noted from another test (#791).
  noteTableIdentity(T, obj, null);
  usePendingChanges.setState({
    tabs: {},
    blocked: {},
    committing: {},
    committingIn: {},
    confirming: {},
    applied: {},
    editorOpen: {},
    awaitingReload: {},
    epoch: {},
    cancelFailures: {},
  });
});

test("setting a cell back to its original value removes the edit", () => {
  s().setCell(T, obj, key(1), "note", { t: "text", v: "new" }, row(1, "old"), columns);
  expect(s().count(T)).toBe(1);
  s().setCell(T, obj, key(1), "note", { t: "text", v: "old" }, row(1, "old"), columns);
  expect(s().count(T)).toBe(0);
  expect(s().tabs[T].edits).toEqual({});
  // Two columns, one reverted: the other stays.
  s().setCell(T, obj, key(1), "note", { t: "null" }, row(1, "old"), columns);
  s().setCell(T, obj, key(1), "line", { t: "text", v: "9" }, row(1, "old"), columns);
  s().revertCell(T, key(1), "note");
  expect(s().tabs[T].edits[rowKeyId(key(1))].set).toEqual({ line: { t: "text", v: "9" } });
});

test("duplicating a row leaves out auto and generated columns", () => {
  const { values } = insertValuesOf(tableInfo(), columns, row(1, "copy me"));
  const tempId = s().addInsert(T, obj, values);
  expect(s().tabs[T].inserts).toEqual([
    {
      tempId,
      values: {
        order_id: { t: "text", v: "42" },
        line: { t: "text", v: "1" },
        note: { t: "text", v: "copy me" },
      },
    },
  ]);
  expect(s().toChanges(T)[0]).toEqual({
    kind: "insert",
    values: [
      ["order_id", { t: "text", v: "42" }],
      ["line", { t: "text", v: "1" }],
      ["note", { t: "text", v: "copy me" }],
    ],
  });
});

test("toChanges lists updates, then inserts, then deletes", () => {
  s().toggleDelete(T, obj, key(3));
  const a = s().addInsert(T, obj)!;
  s().setInsertCell(T, a, "note", { t: "text", v: "fresh" });
  s().setInsertCell(T, a, "line", { t: "default" });
  s().setCell(T, obj, key(1), "note", { t: "null" }, row(1, "old"), columns);
  s().setCell(T, obj, key(2), "note", { t: "text", v: "" }, row(2, "old"), columns);
  expect(s().count(T)).toBe(4);
  expect(s().toChanges(T)).toEqual([
    { kind: "update", key: key(1), set: [["note", { t: "null" }]] },
    { kind: "update", key: key(2), set: [["note", { t: "text", v: "" }]] },
    { kind: "insert", values: [["note", { t: "text", v: "fresh" }]] },
    { kind: "delete", key: key(3) },
  ]);
  expect(s().changeList(T).map((c) => c.id)).toEqual([
    `update:${rowKeyId(key(1))}`,
    `update:${rowKeyId(key(2))}`,
    `insert:${a}`,
    `delete:${rowKeyId(key(3))}`,
  ]);
});

test("deleting an edited row keeps only the delete; restoring it brings nothing back", () => {
  s().setCell(T, obj, key(1), "note", { t: "text", v: "new" }, row(1, "old"), columns);
  s().toggleDelete(T, obj, key(1));
  expect(s().toChanges(T)).toEqual([{ kind: "delete", key: key(1) }]);
  // A deleted row cannot be edited.
  s().setCell(T, obj, key(1), "note", { t: "text", v: "again" }, row(1, "old"), columns);
  expect(s().toChanges(T)).toEqual([{ kind: "delete", key: key(1) }]);
  s().toggleDelete(T, obj, key(1));
  expect(s().count(T)).toBe(0);
});

test("revertChange, removeInsert and discard", () => {
  s().setCell(T, obj, key(1), "note", { t: "text", v: "new" }, row(1, "old"), columns);
  const a = s().addInsert(T, obj)!;
  s().toggleDelete(T, obj, key(2));
  s().revertChange(T, `update:${rowKeyId(key(1))}`);
  s().removeInsert(T, a);
  expect(s().toChanges(T)).toEqual([{ kind: "delete", key: key(2) }]);
  s().discard(T);
  expect(s().count(T)).toBe(0);
  expect(s().count("unknown")).toBe(0);
});

test("guardPending refuses while changes are pending and flags the tab", () => {
  expect(guardPending(T)).toBe(true);
  expect(s().blocked[T]).toBeFalsy();
  s().toggleDelete(T, obj, key(1));
  expect(guardPending(T)).toBe(false);
  expect(s().blocked[T]).toBe(true);
  s().discard(T);
  expect(s().blocked[T]).toBeFalsy();
  expect(guardPending(T)).toBe(true);
});

// #791: the table a tab's changes were made on goes with their commit.
/** `TABLE_REPLACED` of src-tauri/src/driver/dml.rs (`isTableReplaced`). */
const TABLE_REPLACED =
  "the table was dropped and created again, or changed, since this tab read it: nothing was written";
/** `TABLE_NOT_IDENTIFIED` of src-tauri/src/manager.rs (`isTableNotIdentified`). */
const TABLE_NOT_IDENTIFIED = "this tab did not record which table it read: reload the table and make the changes again";

test("the first change binds the table's identity as shown, and the commit sends it", async () => {
  vi.mocked(ipc.changesApply).mockResolvedValue({ applied: true, affected: [1, 1], failedIndex: null, error: null });
  noteTableIdentity(T, obj, "oid-1");
  s().setCell(T, obj, key(1), "note", { t: "text", v: "new" }, row(1, "old"), columns);
  // Read again meanwhile (another tab refreshed it, the table was replaced): the changes keep theirs.
  noteTableIdentity(T, obj, "oid-2");
  s().toggleDelete(T, obj, key(2));
  expect(s().tabs[T]?.identity).toBe("oid-1");
  const changes = s().toChanges(T);
  await expect(s().commit(T, "w1", obj)).resolves.toBe(true);
  expect(ipc.changesApply).toHaveBeenCalledWith("w1", null, null, obj, changes, "oid-1", false);
  // Committed: nothing stays bound.
  expect(s().tabs[T]?.identity).toBeUndefined();
});

test("discarded changes unbind the identity: the next first change binds the one shown then", () => {
  noteTableIdentity(T, obj, "oid-1");
  s().toggleDelete(T, obj, key(1));
  noteTableIdentity(T, obj, "oid-2");
  expect(s().discard(T)).toBe(true);
  s().toggleDelete(T, obj, key(1));
  expect(s().tabs[T]?.identity).toBe("oid-2");
});

test("an identity noted for another table is not bound", () => {
  noteTableIdentity(T, { schema: "public", name: "other" }, "oid-9");
  s().toggleDelete(T, obj, key(1));
  expect(s().tabs[T]?.identity).toBeNull();
});

test("a commit confirmed later sends the bound identity too", async () => {
  noteTableIdentity(T, obj, "oid-1");
  s().toggleDelete(T, obj, key(1));
  vi.mocked(ipc.changesApply)
    .mockRejectedValueOnce({ kind: "confirmationRequired", message: "0" })
    .mockResolvedValueOnce({ applied: true, affected: [1], failedIndex: null, error: null });
  vi.mocked(ipc.changesPreview).mockResolvedValue(["DELETE …"]);
  await s().commit(T, "w1", obj);
  noteTableIdentity(T, obj, "oid-2");
  await expect(s().confirmCommit(T)).resolves.toBe(true);
  expect(ipc.changesApply).toHaveBeenLastCalledWith("w1", null, null, obj, expect.any(Array), "oid-1", true);
});

test("a commit refused because the table was replaced keeps the changes, re-reads the table, and discard reloads", async () => {
  noteTableIdentity(T, obj, "oid-1");
  s().toggleDelete(T, obj, key(1));
  const { result } = renderHook(() => useTableRevision("w1", obj));
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({ kind: "invalid", message: TABLE_REPLACED });
  await act(async () => {
    await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
  });
  const t = s().tabs[T];
  // Shown like a commit for another database: the tab says why, nothing is said to be unknown.
  expect(t?.error).toBe(strings.grid.tableReplaced);
  expect(t?.outcomeUnknown).toBe(false);
  expect(s().count(T)).toBe(1);
  // The metadata is read again from the database (useTableInfo follows the revision).
  expect(result.current).toBe(1);
  expect(s().applied[T] ?? 0).toBe(0);
  expect(s().discard(T)).toBe(true);
  // The rows on screen were the old table's: discarding reloads them.
  expect(s().applied[T]).toBe(1);
});

test("on SQLite the refusal says the database's structure changed, not that the table was replaced", async () => {
  noteTableIdentity(T, obj, "17");
  s().toggleDelete(T, obj, key(1));
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({
    kind: "invalid",
    message:
      "the database's structure changed since this tab read the table (a table, index or view was created, changed or dropped): nothing was written",
  });
  await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
  expect(s().tabs[T]?.error).toBe(strings.grid.databaseStructureChanged);
  expect(s().count(T)).toBe(1);
  expect(s().discard(T)).toBe(true);
  expect(s().applied[T]).toBe(1);
});

test("a commit refused because the connection reaches another server keeps the changes and says so", async () => {
  noteTableIdentity(T, obj, "srv-1/17");
  s().toggleDelete(T, obj, key(1));
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({
    kind: "invalid",
    message:
      "the connection reaches another server, or another database file, than the one this tab read the table on: nothing was written",
  });
  await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
  expect(s().tabs[T]?.error).toBe(strings.grid.serverChanged);
  expect(s().tabs[T]?.outcomeUnknown).toBe(false);
  expect(s().count(T)).toBe(1);
  // Discarding reloads the page from the server reached now.
  expect(s().discard(T)).toBe(true);
  expect(s().applied[T]).toBe(1);
});

test("a commit refused because the server may have restarted says so", async () => {
  noteTableIdentity(T, obj, "restart-1/17");
  s().toggleDelete(T, obj, key(1));
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({
    kind: "invalid",
    message: "the server restarted, or the connection reaches another server, since this tab read the table: nothing was written",
  });
  await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
  expect(s().tabs[T]?.error).toBe(strings.grid.serverRestarted);
  expect(s().count(T)).toBe(1);
});

test("a commit refused for naming no identity says so", async () => {
  s().toggleDelete(T, obj, key(1));
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({ kind: "invalid", message: TABLE_NOT_IDENTIFIED });
  await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
  expect(s().tabs[T]?.error).toBe(strings.grid.tableNotIdentified);
  expect(s().count(T)).toBe(1);
});

test("commit applies toChanges, then clears the tab and bumps applied", async () => {
  vi.mocked(ipc.changesApply).mockResolvedValue({
    applied: true,
    affected: [1, 1],
    failedIndex: null,
    error: null,
  });
  s().setCell(T, obj, key(1), "note", { t: "text", v: "new" }, row(1, "old"), columns);
  s().toggleDelete(T, obj, key(2));
  const changes = s().toChanges(T);
  await expect(s().commit(T, "w1", obj)).resolves.toBe(true);
  expect(ipc.changesApply).toHaveBeenCalledWith("w1", null, null, obj, changes, null, false);
  expect(s().count(T)).toBe(0);
  expect(s().applied[T]).toBe(1);
  expect(s().committing[T]).toBeFalsy();
});

test("a failed change is marked with its message and nothing is removed", async () => {
  vi.mocked(ipc.changesApply).mockResolvedValue({
    applied: false,
    affected: [1, 0],
    failedIndex: 1,
    error: { kind: "query", message: "the row was deleted or its key changed since it was loaded" },
  });
  s().setCell(T, obj, key(1), "note", { t: "text", v: "new" }, row(1, "old"), columns);
  s().toggleDelete(T, obj, key(2));
  await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
  expect(s().count(T)).toBe(2);
  expect(s().tabs[T].errors).toEqual({
    [`delete:${rowKeyId(key(2))}`]: "the row was deleted or its key changed since it was loaded",
  });
  expect(s().applied[T]).toBeUndefined();
  // Touching the failed change clears its error.
  s().toggleDelete(T, obj, key(2));
  expect(s().tabs[T].errors).toEqual({});
});

test("a refused change ('change N: …') and a failed commit are reported", async () => {
  s().setCell(T, obj, key(1), "note", { t: "text", v: "new" }, row(1, "old"), columns);
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({
    kind: "invalid",
    message: "change 0: row has a NULL key: it cannot be edited",
  });
  await s().commit(T, "w1", obj);
  expect(s().tabs[T].errors).toEqual({
    [`update:${rowKeyId(key(1))}`]: "row has a NULL key: it cannot be edited",
  });
  vi.mocked(ipc.changesApply).mockResolvedValueOnce({
    applied: false,
    affected: [1],
    failedIndex: null,
    error: { kind: "query", message: "deferred constraint violated" },
  });
  await s().commit(T, "w1", obj);
  expect(s().tabs[T].errors).toEqual({});
  expect(s().tabs[T].error).toBe("deferred constraint violated");
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({ kind: "cancelled", message: "query cancelled" });
  await s().commit(T, "w1", obj);
  expect(s().tabs[T].error).toBe(strings.grid.commitCancelled);
  expect(s().count(T)).toBe(1);
});

test("a commit finishing after its tab was closed leaves nothing behind", async () => {
  let resolve!: (o: Awaited<ReturnType<typeof ipc.changesApply>>) => void;
  vi.mocked(ipc.changesApply).mockImplementation(() => new Promise((r) => (resolve = r)));
  s().toggleDelete(T, obj, key(1));
  const done = s().commit(T, "w1", obj);
  s().drop(T);
  resolve({ applied: true, affected: [1], failedIndex: null, error: null });
  await done;
  expect(s().tabs[T]).toBeUndefined();
  expect(s().committing[T]).toBeUndefined();
  expect(s().applied[T]).toBeUndefined();
});

test("changes are refused while a commit runs, and a second commit is not sent", async () => {
  let resolve!: (o: Awaited<ReturnType<typeof ipc.changesApply>>) => void;
  vi.mocked(ipc.changesApply).mockImplementation(() => new Promise((r) => (resolve = r)));
  s().toggleDelete(T, obj, key(1));
  const done = s().commit(T, "w1", obj);
  expect(s().setCell(T, obj, key(2), "note", { t: "null" }, row(2, "old"), columns)).toBe(false);
  expect(s().addInsert(T, obj)).toBeNull();
  expect(s().toggleDelete(T, obj, key(3))).toBe(false);
  expect(s().toggleDelete(T, obj, key(1))).toBe(false);
  expect(s().revertChange(T, `delete:${rowKeyId(key(1))}`)).toBe(false);
  expect(s().discard(T)).toBe(false);
  expect(s().toChanges(T)).toEqual([{ kind: "delete", key: key(1) }]);
  await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  resolve({ applied: true, affected: [1], failedIndex: null, error: null });
  await expect(done).resolves.toBe(true);
  expect(s().count(T)).toBe(0);
  // Still locked until the reload of the committed page lands.
  expect(s().setCell(T, obj, key(2), "note", { t: "null" }, row(2, "old"), columns)).toBe(false);
  s().pageSettled(T, s().epochOf(T), true);
  expect(s().setCell(T, obj, key(2), "note", { t: "null" }, row(2, "old"), columns)).toBe(true);
});

test("after a successful commit the tab stays locked until a page loaded after it settles", async () => {
  vi.mocked(ipc.changesApply).mockResolvedValue({ applied: true, affected: [1], failedIndex: null, error: null });
  s().toggleDelete(T, obj, key(1));
  const before = s().epochOf(T);
  await expect(s().commit(T, "w1", obj)).resolves.toBe(true);
  expect(s().committing[T]).toBeFalsy();
  expect(s().awaitingReload[T]).toBe(true);
  expect(s().addInsert(T, obj)).toBeNull();
  // A page requested before the commit ended does not unlock.
  s().pageSettled(T, before, true);
  expect(s().addInsert(T, obj)).toBeNull();
  // A failed reload unlocks too (the load error is shown instead).
  s().pageSettled(T, s().epochOf(T), false);
  expect(s().awaitingReload[T]).toBe(false);
  expect(s().addInsert(T, obj)).not.toBeNull();
});

test("a lost connection during the commit leaves the outcome unknown until a reload", async () => {
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({ kind: "connectionLost", message: "server gone" });
  s().toggleDelete(T, obj, key(1));
  const before = s().epochOf(T);
  await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
  expect(s().tabs[T].outcomeUnknown).toBe(true);
  // The changes stay, but no second commit until the page was reloaded.
  expect(s().count(T)).toBe(1);
  await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  // Edits keep the warning; paging stays blocked, reloading is allowed.
  s().setCell(T, obj, key(2), "note", { t: "null" }, row(2, "old"), columns);
  expect(s().tabs[T].outcomeUnknown).toBe(true);
  expect(guardPending(T)).toBe(false);
  expect(s().guardReload(T)).toBe(true);
  s().pageSettled(T, before, true);
  expect(s().tabs[T].outcomeUnknown).toBe(true);
  s().pageSettled(T, s().epochOf(T), false);
  expect(s().tabs[T].outcomeUnknown).toBe(true);
  s().pageSettled(T, s().epochOf(T), true);
  expect(s().tabs[T].outcomeUnknown).toBe(false);
  expect(s().guardReload(T)).toBe(false);
  vi.mocked(ipc.changesApply).mockResolvedValueOnce({ applied: true, affected: [1, 1], failedIndex: null, error: null });
  await expect(s().commit(T, "w1", obj)).resolves.toBe(true);
});

test("only a connection failure makes the outcome unknown", async () => {
  s().toggleDelete(T, obj, key(1));
  for (const kind of ["cancelled", "invalid", "notFound", "query"] as const) {
    vi.mocked(ipc.changesApply).mockRejectedValueOnce({ kind, message: "x" });
    await s().commit(T, "w1", obj);
    expect(s().tabs[T].outcomeUnknown, kind).toBe(false);
  }
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({ kind: "connection", message: "refused" });
  await s().commit(T, "w1", obj);
  expect(s().tabs[T].outcomeUnknown).toBe(true);
});

test("cancelCommit cancels the workspace's commit only while one runs", async () => {
  let resolve!: (o: Awaited<ReturnType<typeof ipc.changesApply>>) => void;
  vi.mocked(ipc.changesApply).mockImplementation(() => new Promise((r) => (resolve = r)));
  vi.mocked(ipc.changesCancel).mockResolvedValue(undefined);
  await s().cancelCommit(T, "w1");
  expect(ipc.changesCancel).not.toHaveBeenCalled();
  s().toggleDelete(T, obj, key(1));
  const done = s().commit(T, "w1", obj);
  await s().cancelCommit(T, "w1");
  expect(ipc.changesCancel).toHaveBeenCalledWith("w1");
  vi.mocked(ipc.changesApply).mockReset();
  resolve({ applied: false, affected: [], failedIndex: null, error: null });
  await done;
});

test("a cancel that does not stop the commit is kept for the tab until the commit ends (#437)", async () => {
  let resolve!: (o: Awaited<ReturnType<typeof ipc.changesApply>>) => void;
  vi.mocked(ipc.changesApply).mockImplementation(() => new Promise((r) => (resolve = r)));
  const timedOut = { kind: "connection", message: "cancel timed out: the statement is still running" };
  vi.mocked(ipc.changesCancel).mockRejectedValueOnce(timedOut);
  s().toggleDelete(T, obj, key(1));
  const done = s().commit(T, "w1", obj);
  // Never rejects: the failure is the tab's.
  await expect(s().cancelCommit(T, "w1")).resolves.toBeUndefined();
  expect(s().cancelFailures[T]).toBe(strings.grid.cancelCommitFailed(timedOut.message));
  // The commit is still the tab's: nothing else changed.
  expect(s().committing[T]).toBe(true);
  expect(s().tabs[T].error).toBeNull();
  // The commit ends (here it is applied): the cancel failure no longer holds.
  resolve({ applied: true, affected: [1], failedIndex: null, error: null });
  await expect(done).resolves.toBe(true);
  expect(s().cancelFailures[T]).toBeUndefined();
});

test("a cancel failure answered after its commit ended is dropped (#437)", async () => {
  let resolve!: (o: Awaited<ReturnType<typeof ipc.changesApply>>) => void;
  vi.mocked(ipc.changesApply).mockImplementation(() => new Promise((r) => (resolve = r)));
  let reject!: (e: unknown) => void;
  vi.mocked(ipc.changesCancel).mockReturnValueOnce(new Promise((_, r) => (reject = r)));
  s().toggleDelete(T, obj, key(1));
  const first = s().commit(T, "w1", obj);
  const cancelling = s().cancelCommit(T, "w1");
  resolve({ applied: false, affected: [], failedIndex: 0, error: { kind: "query", message: "locked" } });
  await first;
  // Another commit of the tab runs when the old cancel answers: it is not about this one.
  const second = s().commit(T, "w1", obj);
  expect(s().committing[T]).toBe(true);
  reject({ kind: "connection", message: "cancel request timed out" });
  await cancelling;
  expect(s().cancelFailures[T]).toBeUndefined();
  resolve({ applied: true, affected: [1], failedIndex: null, error: null });
  await second;
});

test("columns named __proto__ and constructor are ordinary columns", () => {
  const names = ["id", "__proto__", "constructor"];
  const orig: CellValue[] = [int(1), { t: "text", v: "p" }, { t: "text", v: "c" }];
  const k: RowKey = [["id", int(1)]];
  s().setCell(T, obj, k, "__proto__", { t: "text", v: "P" }, orig, names);
  s().setCell(T, obj, k, "constructor", { t: "null" }, orig, names);
  expect(s().toChanges(T)).toEqual([
    { kind: "update", key: k, set: [["__proto__", { t: "text", v: "P" }], ["constructor", { t: "null" }]] },
  ]);
  s().setCell(T, obj, k, "__proto__", { t: "text", v: "p" }, orig, names);
  expect(s().toChanges(T)).toEqual([{ kind: "update", key: k, set: [["constructor", { t: "null" }]] }]);
  const a = s().addInsert(T, obj)!;
  s().setInsertCell(T, a, "constructor", { t: "text", v: "x" });
  s().setInsertCell(T, a, "__proto__", { t: "text", v: "y" });
  expect(s().toChanges(T)[1]).toEqual({
    kind: "insert",
    values: [["constructor", { t: "text", v: "x" }], ["__proto__", { t: "text", v: "y" }]],
  });
  s().setInsertCell(T, a, "constructor", { t: "default" });
  expect(s().toChanges(T)[1]).toEqual({ kind: "insert", values: [["__proto__", { t: "text", v: "y" }]] });
});

test("the editor-open flag is per tab", () => {
  s().setEditorOpen(T, true);
  expect(s().editorOpen[T]).toBe(true);
  s().setEditorOpen(T, false);
  expect(s().editorOpen[T]).toBeUndefined();
});

test("closing a tab with its editor open leaves no editor-open flag", () => {
  s().setEditorOpen(T, true);
  // The tab is dropped first; its editor closes (unmounts) after.
  s().drop(T);
  s().setEditorOpen(T, false);
  expect(Object.keys(s().editorOpen)).toEqual([]);
  // Nothing to change: the state is left as it is (no re-render of its readers).
  const before = s();
  s().setEditorOpen(T, false);
  expect(s()).toBe(before);
});

test("changes are bound to the table of their first change", async () => {
  const other = { schema: "public", name: "orders" };
  expect(s().addInsert(T, obj)).not.toBeNull();
  expect(s().addInsert(T, other)).toBeNull();
  expect(s().setCell(T, other, key(1), "note", { t: "null" }, row(1, "old"), columns)).toBe(false);
  expect(s().toggleDelete(T, other, key(2))).toBe(false);
  expect(s().count(T)).toBe(1);
  await expect(s().commit(T, "w1", other)).resolves.toBe(false);
  expect(ipc.changesApply).not.toHaveBeenCalled();
  expect(s().tabs[T].refusal).toBe(strings.grid.otherTableChanges("order_lines"));
  expect(s().tabs[T].error).toBeNull();
  expect(s().count(T)).toBe(1);
  // Once nothing is pending, the tab can take changes for another table.
  s().discard(T);
  expect(s().toggleDelete(T, other, key(2))).toBe(true);
  expect(s().tabs[T].object).toEqual(other);
  s().revertChange(T, `delete:${rowKeyId(key(2))}`);
  expect(s().tabs[T].object).toBeNull();
});

const ok = { applied: true, affected: [1, 1], failedIndex: null, error: null };
const confirmFirst = () =>
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({ kind: "confirmationRequired", message: "0,1" });
const twoChanges = () => {
  s().setCell(T, obj, key(1), "note", { t: "text", v: "new" }, row(1, "old"), columns);
  s().toggleDelete(T, obj, key(2));
  return s().changeList(T);
};

test("a protected connection's refusal asks for confirmation with a fresh preview, then Run resends the same list", async () => {
  const list = twoChanges();
  const changes = list.map((c) => c.change);
  confirmFirst();
  vi.mocked(ipc.changesPreview).mockResolvedValueOnce(["UPDATE one", "DELETE two"]);
  await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  expect(ipc.changesApply).toHaveBeenCalledWith("w1", null, null, obj, changes, null, false);
  expect(ipc.changesPreview).toHaveBeenCalledWith("w1", null, null, obj, changes);
  expect(s().confirming[T]).toEqual({
    workspaceId: "w1",
    object: obj,
    list,
    statements: ["UPDATE one", "DELETE two"],
    flagged: [0, 1],
  });
  // Nothing written, nothing failed: the changes stay pending, no error.
  expect(s().count(T)).toBe(2);
  expect(s().tabs[T].error).toBeNull();
  expect(s().tabs[T].errors).toEqual({});
  expect(s().tabs[T].outcomeUnknown).toBe(false);
  expect(s().committing[T]).toBeFalsy();
  vi.mocked(ipc.changesApply).mockResolvedValueOnce(ok);
  await expect(s().confirmCommit(T)).resolves.toBe(true);
  expect(ipc.changesApply).toHaveBeenCalledTimes(2);
  expect(ipc.changesApply).toHaveBeenLastCalledWith("w1", null, null, obj, changes, null, true);
  expect(s().confirming[T]).toBeUndefined();
  expect(s().count(T)).toBe(0);
  expect(s().applied[T]).toBe(1);
});

test("while confirming the tab is locked; Cancel applies nothing and keeps the changes", async () => {
  twoChanges();
  confirmFirst();
  vi.mocked(ipc.changesPreview).mockResolvedValueOnce(["a", "b"]);
  await s().commit(T, "w1", obj);
  expect(s().addInsert(T, obj)).toBeNull();
  expect(s().toggleDelete(T, obj, key(3))).toBe(false);
  expect(s().discard(T)).toBe(false);
  await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  s().cancelConfirm(T);
  expect(s().confirming[T]).toBeUndefined();
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  expect(s().count(T)).toBe(2);
  expect(s().tabs[T].error).toBeNull();
  // Unlocked again.
  expect(s().addInsert(T, obj)).not.toBeNull();
  // Run without a pending confirmation does nothing.
  await expect(s().confirmCommit(T)).resolves.toBe(false);
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
});

test("a failing confirmation preview shows its error and applies nothing", async () => {
  twoChanges();
  confirmFirst();
  vi.mocked(ipc.changesPreview).mockRejectedValueOnce({ kind: "connection", message: "gone away" });
  await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
  expect(s().confirming[T]).toBeUndefined();
  expect(s().tabs[T].error).toBe(strings.grid.confirmPreviewFailed("gone away"));
  // A preview failure is not a commit failure: nothing was sent.
  expect(s().tabs[T].outcomeUnknown).toBe(false);
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  expect(s().count(T)).toBe(2);
  expect(s().committing[T]).toBeFalsy();
});

test("closing the tab forgets its confirmation and its commit slot", async () => {
  twoChanges();
  confirmFirst();
  vi.mocked(ipc.changesPreview).mockResolvedValueOnce(["a", "b"]);
  await s().commit(T, "w1", obj);
  s().drop(T);
  expect(s().confirming[T]).toBeUndefined();
  let resolve!: (o: Awaited<ReturnType<typeof ipc.changesApply>>) => void;
  vi.mocked(ipc.changesApply).mockImplementation(() => new Promise((r) => (resolve = r)));
  s().toggleDelete(T, obj, key(1));
  const done = s().commit(T, "w1", obj);
  expect(s().committingIn.w1).toBe(T);
  s().drop(T);
  expect(s().committingIn.w1).toBeUndefined();
  resolve(ok);
  await done;
  expect(s().committingIn.w1).toBeUndefined();
});

test("one committing tab per workspace", async () => {
  let resolve!: (o: Awaited<ReturnType<typeof ipc.changesApply>>) => void;
  vi.mocked(ipc.changesApply).mockImplementationOnce(() => new Promise((r) => (resolve = r)));
  s().toggleDelete(T, obj, key(1));
  s().toggleDelete("tab2", obj, key(2));
  s().toggleDelete("tab3", obj, key(3));
  const done = s().commit(T, "w1", obj);
  expect(s().committingIn).toEqual({ w1: T });
  // Another tab of the same workspace is refused (and told why); another workspace is not.
  await expect(s().commit("tab2", "w1", obj)).resolves.toBe(false);
  // A refusal, not a failure: nothing was attempted.
  expect(s().tabs.tab2.refusal).toBe(strings.grid.otherTabCommitting);
  expect(s().tabs.tab2.error).toBeNull();
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  vi.mocked(ipc.changesApply).mockResolvedValueOnce(ok);
  await expect(s().commit("tab3", "w2", obj)).resolves.toBe(true);
  resolve(ok);
  await done;
  // Released: tab2's refusal no longer holds.
  expect(s().tabs.tab2.refusal).toBeNull();
  expect(s().committingIn).toEqual({});
  // The backend's own refusal of a concurrent commit is shown like any failure.
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({
    kind: "invalid",
    message: "a commit is already running in this workspace",
  });
  await expect(s().commit("tab2", "w1", obj)).resolves.toBe(false);
  expect(s().tabs.tab2.error).toBe("a commit is already running in this workspace");
});

test("Discard after an unknown outcome drops the edits but stays blocked until a reload settles", async () => {
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({ kind: "connection", message: "outcome unknown" });
  s().toggleDelete(T, obj, key(1));
  await s().commit(T, "w1", obj);
  expect(s().tabs[T].outcomeUnknown).toBe(true);
  const applied = s().applied[T] ?? 0;
  expect(s().discard(T)).toBe(true);
  expect(s().count(T)).toBe(0);
  expect(s().tabs[T].outcomeUnknown).toBe(true);
  expect(s().tabs[T].error).toBe("outcome unknown");
  expect(s().guardReload(T)).toBe(true);
  // The page is reloaded (the same signal as after a commit).
  expect(s().applied[T]).toBe(applied + 1);
  s().toggleDelete(T, obj, key(2));
  await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  s().pageSettled(T, s().epochOf(T), true);
  expect(s().tabs[T].outcomeUnknown).toBe(false);
  expect(s().tabs[T].error).toBeNull();
});

test("a plain Discard and a successful commit still reset the tab", async () => {
  vi.mocked(ipc.changesApply).mockResolvedValueOnce({
    applied: false,
    affected: [],
    failedIndex: null,
    error: { kind: "query", message: "deferred constraint violated" },
  });
  s().toggleDelete(T, obj, key(1));
  await s().commit(T, "w1", obj);
  expect(s().tabs[T].error).toBe("deferred constraint violated");
  s().discard(T);
  expect(s().tabs[T].error).toBeNull();
  expect(s().applied[T]).toBeUndefined();
  vi.mocked(ipc.changesApply).mockResolvedValueOnce({
    applied: false,
    affected: [],
    failedIndex: null,
    error: { kind: "query", message: "again" },
  });
  s().toggleDelete(T, obj, key(1));
  await s().commit(T, "w1", obj);
  vi.mocked(ipc.changesApply).mockResolvedValueOnce(ok);
  await expect(s().commit(T, "w1", obj)).resolves.toBe(true);
  expect(s().tabs[T]).toMatchObject({ error: null, outcomeUnknown: false, errors: {} });
});

test("Run refused because another tab of the workspace commits closes the confirmation and says why", async () => {
  twoChanges();
  confirmFirst();
  vi.mocked(ipc.changesPreview).mockResolvedValueOnce(["a", "b"]);
  await s().commit(T, "w1", obj);
  expect(s().confirming[T]).toBeDefined();
  usePendingChanges.setState({ committingIn: { w1: "tab2" } });
  await expect(s().confirmCommit(T)).resolves.toBe(false);
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  expect(s().confirming[T]).toBeUndefined();
  expect(s().tabs[T].refusal).toBe(strings.grid.otherTabCommitting);
  expect(s().tabs[T].error).toBeNull();
  expect(s().count(T)).toBe(2);
  expect(s().committingIn).toEqual({ w1: "tab2" });
});

test("a preview with another number of statements than changes is a preview failure", async () => {
  twoChanges();
  confirmFirst();
  vi.mocked(ipc.changesPreview).mockResolvedValueOnce(["only one"]);
  await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
  expect(s().confirming[T]).toBeUndefined();
  expect(s().tabs[T].error).toBe(strings.grid.confirmPreviewFailed(strings.grid.previewCountMismatch(1, 2)));
  expect(ipc.changesApply).toHaveBeenCalledTimes(1);
  expect(s().count(T)).toBe(2);
});

test("the commit slot is freed after a failed outcome and after a thrown error", async () => {
  s().toggleDelete(T, obj, key(1));
  vi.mocked(ipc.changesApply).mockResolvedValueOnce({
    applied: false,
    affected: [0],
    failedIndex: 0,
    error: { kind: "query", message: "nope" },
  });
  await s().commit(T, "w1", obj);
  expect(s().committingIn).toEqual({});
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({ kind: "query", message: "boom" });
  await s().commit(T, "w1", obj);
  expect(s().committingIn).toEqual({});
  expect(s().committing[T]).toBe(false);
});

test("a confirmed commit that fails shows the error, keeps the changes and asks nothing again", async () => {
  twoChanges();
  confirmFirst();
  vi.mocked(ipc.changesPreview).mockResolvedValueOnce(["a", "b"]);
  await s().commit(T, "w1", obj);
  vi.mocked(ipc.changesApply).mockResolvedValueOnce({
    applied: false,
    affected: [1, 0],
    failedIndex: null,
    error: { kind: "query", message: "deadlock detected" },
  });
  await expect(s().confirmCommit(T)).resolves.toBe(false);
  expect(s().tabs[T].error).toBe("deadlock detected");
  expect(s().confirming[T]).toBeUndefined();
  expect(s().count(T)).toBe(2);
  expect(s().committingIn).toEqual({});
  expect(ipc.changesPreview).toHaveBeenCalledTimes(1);
  expect(ipc.changesApply).toHaveBeenCalledTimes(2);
});

test("a confirmed commit that loses its connection is an unknown outcome and asks nothing again", async () => {
  twoChanges();
  confirmFirst();
  vi.mocked(ipc.changesPreview).mockResolvedValueOnce(["a", "b"]);
  await s().commit(T, "w1", obj);
  const epoch = s().epochOf(T);
  vi.mocked(ipc.changesApply).mockRejectedValueOnce({ kind: "connection", message: "gone" });
  await expect(s().confirmCommit(T)).resolves.toBe(false);
  expect(s().tabs[T].outcomeUnknown).toBe(true);
  expect(s().epochOf(T)).toBe(epoch + 1);
  expect(s().count(T)).toBe(2);
  expect(s().confirming[T]).toBeUndefined();
  expect(s().committingIn).toEqual({});
  expect(s().committing[T]).toBe(false);
  expect(ipc.changesPreview).toHaveBeenCalledTimes(1);
});

describe("structure drafts", () => {
  const info = tableInfo();
  const note = info.columns.find((c) => c.name === "note")!;
  const orders = { schema: "public", name: "orders" };
  const editNote = (patch: ColumnPatch, touched: string[] = []) =>
    s().editStructure(T, obj, touched, (d) => patchColumn(d, note, patch));
  const dropData = () => s().editStructure(T, obj, [], (d) => toggleDropColumn(d, "data"));
  /** Two changes: drop `data`, then change `note` (entries in that order). */
  const twoOps = () => {
    editNote({ typeName: "varchar(20)" });
    dropData();
    return s().structureList(T);
  };
  const outcome = (over: Partial<StructureOutcome> = {}): StructureOutcome => ({
    applied: true,
    failedIndex: null,
    error: null,
    committed: 0,
    ...over,
  });
  const askConfirmation = () =>
    vi.mocked(ipc.structureApply).mockRejectedValueOnce({ kind: "confirmationRequired", message: "0,1" });
  const preview = (statements: string[], notes: DdlNote[] = [], transactional = true) =>
    vi.mocked(ipc.structurePreview).mockResolvedValueOnce({ statements, transactional, notes });
  const revision = () => s().revisions[tableKey("w1", obj)];
  /** The SQL the user was shown for the draft as it is now (the changes panel's preview). */
  const SHOWN = ["ALTER TABLE shown"];
  /** A `structure_preview` answer. */
  const plan = (statements: string[], notes: DdlNote[] = [], transactional = true): StructurePreview => ({
    statements,
    transactional,
    notes,
  });
  const approve = (statements: string[] = SHOWN) =>
    s().reviewStructure(T, "w1", obj, s().structureList(T), plan(statements));
  /** Commits the draft once its SQL was shown, as the toolbar's Commit does. */
  const commit = () => {
    approve();
    return s().commit(T, "w1", obj);
  };

  beforeEach(() => {
    usePendingChanges.setState({ revisions: {}, structureCommits: {}, structureReviews: {} });
  });

  test("structure_counts_in_count_not_in_the_row_guard", () => {
    twoOps();
    expect(s().count(T)).toBe(2);
    expect(s().rowCount(T)).toBe(0);
    expect(s().tabs[T].object).toEqual(obj);
    // Page, sort and filters stay free, and so does a reload.
    expect(guardPending(T)).toBe(true);
    expect(s().guardReload(T)).toBe(true);
    expect(s().blocked[T]).toBeFalsy();
    // Showing another table in the tab is not: the draft belongs to this one.
    expect(guardTableSwitch(T)).toBe(false);
    expect(s().blocked[T]).toBe(true);
    s().discard(T);
    expect(s().count(T)).toBe(0);
    expect(s().blocked[T]).toBe(false);
    expect(guardTableSwitch(T)).toBe(true);
    // With row changes both guards refuse, as guardPending always did.
    s().toggleDelete(T, obj, key(1));
    expect(guardTableSwitch(T)).toBe(false);
    expect(guardPending(T)).toBe(false);
    expect(s().rowCount(T)).toBe(1);
    expect(s().count(T)).toBe(1);
  });

  test("row_and_structure_changes_exclude_each_other", async () => {
    s().toggleDelete(T, obj, key(1));
    expect(editNote({ nullable: false })).toBe(false);
    expect(s().tabs[T].refusal).toBe(strings.structureEdit.store.rowChangesFirst);
    expect(s().structureList(T)).toEqual([]);
    expect(s().count(T)).toBe(1);
    s().discard(T);
    expect(editNote({ nullable: false })).toBe(true);
    expect(s().tabs[T].refusal).toBeNull();
    // Every row change is refused now, with the reason.
    expect(s().setCell(T, obj, key(1), "note", { t: "null" }, row(1, "old"), columns)).toBe(false);
    expect(s().tabs[T].refusal).toBe(strings.structureEdit.store.structureChangesFirst);
    expect(s().addInsert(T, obj)).toBeNull();
    expect(s().toggleDelete(T, obj, key(2))).toBe(false);
    expect(s().rowCount(T)).toBe(0);
    expect(s().count(T)).toBe(1);
    // The next structure change clears the refusal.
    expect(editNote({ typeName: "varchar(9)" })).toBe(true);
    expect(s().tabs[T].refusal).toBeNull();
    // Bound to their table, like row changes.
    expect(s().editStructure(T, orders, [], (d) => toggleDropColumn(d, "id"))).toBe(false);
    await expect(s().commit(T, "w1", orders)).resolves.toBe(false);
    expect(s().tabs[T].refusal).toBe(strings.grid.otherTableChanges("order_lines"));
    expect(ipc.structureApply).not.toHaveBeenCalled();
    expect(s().structureDraft(T).columns.note).toEqual({ nullable: false, typeName: "varchar(9)" });
    expect(s().structureDraft("other tab")).toBe(EMPTY_DRAFT);
  });

  test("structure_commit_sends_ops_and_clears", async () => {
    const ops = twoOps().map((e) => e.op);
    vi.mocked(ipc.structureApply).mockResolvedValueOnce(outcome());
    await expect(commit()).resolves.toBe(true);
    expect(ipc.structureApply).toHaveBeenCalledWith("w1", null, null, obj, ops, false, plan(SHOWN));
    expect(ipc.changesApply).not.toHaveBeenCalled();
    expect(s().count(T)).toBe(0);
    expect(s().tabs[T].structure).toBeUndefined();
    expect(s().tabs[T].object).toBeNull();
    expect(s().applied[T]).toBe(1);
    expect(s().committing[T]).toBe(false);
    expect(s().committingIn).toEqual({});
    // Locked until a page loaded after the commit lands, like rows.
    expect(s().awaitingReload[T]).toBe(true);
    expect(editNote({ nullable: false })).toBe(false);
    s().pageSettled(T, s().epochOf(T), true);
    expect(editNote({ nullable: false })).toBe(true);
  });

  test("a structure commit holds the workspace's commit slot and can be cancelled", async () => {
    let resolve!: (o: StructureOutcome) => void;
    vi.mocked(ipc.structureApply).mockImplementation(() => new Promise((r) => (resolve = r)));
    vi.mocked(ipc.changesCancel).mockResolvedValue(undefined);
    twoOps();
    const done = commit();
    expect(s().committing[T]).toBe(true);
    expect(s().committingIn.w1).toBe(T);
    expect(editNote({ nullable: false })).toBe(false);
    expect(s().revertChange(T, "dropColumn:data")).toBe(false);
    expect(s().discard(T)).toBe(false);
    await expect(commit()).resolves.toBe(false);
    s().toggleDelete("tab2", orders, key(1));
    await expect(s().commit("tab2", "w1", orders)).resolves.toBe(false);
    expect(s().tabs.tab2.refusal).toBe(strings.grid.otherTabCommitting);
    await s().cancelCommit(T, "w1");
    expect(ipc.changesCancel).toHaveBeenCalledWith("w1");
    resolve(outcome());
    await expect(done).resolves.toBe(true);
    expect(ipc.structureApply).toHaveBeenCalledTimes(1);
    expect(s().committingIn).toEqual({});
    expect(s().tabs.tab2.refusal).toBeNull();
  });

  test("structure_confirmation_previews_every_statement", async () => {
    const entries = twoOps();
    const ops = entries.map((e) => e.op);
    askConfirmation();
    preview(["ALTER TABLE a", "ALTER TABLE b", "ALTER TABLE c"]);
    await expect(commit()).resolves.toBe(false);
    expect(ipc.structurePreview).toHaveBeenCalledWith("w1", null, null, obj, ops);
    expect(s().confirming[T]).toEqual({
      kind: "structure",
      workspaceId: "w1",
      object: obj,
      entries,
      preview: plan(["ALTER TABLE a", "ALTER TABLE b", "ALTER TABLE c"]),
      statements: ["ALTER TABLE a", "ALTER TABLE b", "ALTER TABLE c"],
      flagged: [0, 1, 2],
    });
    // Nothing written, nothing failed.
    expect(s().count(T)).toBe(2);
    expect(s().tabs[T].error).toBeNull();
    expect(s().committing[T]).toBe(false);
    // Locked while the question is open; Cancel keeps the changes.
    expect(editNote({ nullable: false })).toBe(false);
    s().cancelConfirm(T);
    expect(s().confirming[T]).toBeUndefined();
    expect(s().structureList(T)).toEqual(entries);
    expect(ipc.structureApply).toHaveBeenCalledTimes(1);
  });

  test("confirm_resends_the_same_ops", async () => {
    const ops = twoOps().map((e) => e.op);
    askConfirmation();
    preview(["a", "b"]);
    await commit();
    vi.mocked(ipc.structureApply).mockResolvedValueOnce(outcome());
    await expect(s().confirmCommit(T)).resolves.toBe(true);
    expect(ipc.structureApply).toHaveBeenCalledTimes(2);
    // Confirmed: with the plan of the question, which the backend must plan again.
    expect(ipc.structureApply).toHaveBeenLastCalledWith("w1", null, null, obj, ops, true, plan(["a", "b"]));
    expect(ipc.structurePreview).toHaveBeenCalledTimes(1);
    expect(ipc.changesApply).not.toHaveBeenCalled();
    expect(s().confirming[T]).toBeUndefined();
    expect(s().count(T)).toBe(0);
    expect(s().applied[T]).toBe(1);
  });

  test("the confirmation keeps the preview's notes and the confirmed commit approves them", async () => {
    const ops = twoOps().map((e) => e.op);
    const notes: DdlNote[] = [{ kind: "indexesAffected", names: ["order_lines_note_idx"] }, { kind: "nonTransactional" }];
    askConfirmation();
    preview(["ALTER TABLE a"], notes, false);
    await commit();
    // The warnings are part of what the confirmation shows.
    expect(s().confirming[T]).toMatchObject({
      kind: "structure",
      statements: ["ALTER TABLE a"],
      preview: { transactional: false, notes },
    });
    vi.mocked(ipc.structureApply).mockResolvedValueOnce(outcome());
    await expect(s().confirmCommit(T)).resolves.toBe(true);
    expect(ipc.structureApply).toHaveBeenLastCalledWith("w1", null, null, obj, ops, true, {
      statements: ["ALTER TABLE a"],
      transactional: false,
      notes,
    });
  });

  test("refused_op_marks_its_entry", async () => {
    twoOps();
    vi.mocked(ipc.structureApply).mockRejectedValueOnce({
      kind: "invalid",
      message: 'change 1: column "note" no longer exists',
    });
    await expect(commit()).resolves.toBe(false);
    expect(s().tabs[T].errors).toEqual({ "alterColumn:note": 'column "note" no longer exists' });
    expect(s().tabs[T].error).toBeNull();
    expect(s().count(T)).toBe(2);
    // Touching the change clears its error.
    editNote({ nullable: false }, ["alterColumn:note"]);
    expect(s().tabs[T].errors).toEqual({});
    // A refusal of the whole list is the tab's.
    vi.mocked(ipc.structureApply).mockRejectedValueOnce({ kind: "invalid", message: "nothing to change" });
    await commit();
    expect(s().tabs[T].error).toBe("nothing to change");
    // The confirmation's preview refusing a change marks it too, and asks nothing.
    askConfirmation();
    vi.mocked(ipc.structurePreview).mockRejectedValueOnce({
      kind: "invalid",
      message: 'change 0: column "data" is used by a view',
    });
    await expect(commit()).resolves.toBe(false);
    expect(s().tabs[T].errors).toEqual({ "dropColumn:data": 'column "data" is used by a view' });
    expect(s().confirming[T]).toBeUndefined();
    // revertChange knows the structure ids.
    expect(s().revertChange(T, "dropColumn:data")).toBe(true);
    expect(s().tabs[T].errors).toEqual({});
    expect(s().structureList(T).map((e) => e.id)).toEqual(["alterColumn:note"]);
    expect(s().revertChange(T, "alterColumn:note")).toBe(true);
    expect(s().count(T)).toBe(0);
    expect(s().tabs[T].object).toBeNull();
  });

  test("failure_keeps_the_draft", async () => {
    const entries = twoOps();
    vi.mocked(ipc.structureApply).mockResolvedValueOnce(
      outcome({ applied: false, failedIndex: 1, error: { kind: "query", message: "cannot cast type" } }),
    );
    await expect(commit()).resolves.toBe(false);
    expect(s().tabs[T].error).toBe(strings.structureEdit.store.statementFailed(2, "cannot cast type"));
    expect(s().tabs[T].errors).toEqual({});
    expect(s().structureList(T)).toEqual(entries);
    expect(s().applied[T]).toBeUndefined();
    expect(revision()).toBeUndefined();
    expect(s().tabs[T].outcomeUnknown).toBe(false);
    // The commit itself failed: its message as is.
    vi.mocked(ipc.structureApply).mockResolvedValueOnce(
      outcome({ applied: false, error: { kind: "query", message: "deadlock detected" } }),
    );
    await commit();
    expect(s().tabs[T].error).toBe("deadlock detected");
    vi.mocked(ipc.structureApply).mockRejectedValueOnce({ kind: "cancelled", message: "query cancelled" });
    await commit();
    expect(s().tabs[T].error).toBe(strings.grid.commitCancelled);
    expect(s().structureList(T)).toEqual(entries);
    expect(s().committingIn).toEqual({});
  });

  test("a structure commit losing its connection leaves the outcome unknown and the structure to reload", async () => {
    twoOps();
    const epoch = s().epochOf(T);
    vi.mocked(ipc.structureApply).mockRejectedValueOnce({ kind: "connectionLost", message: "server gone" });
    await expect(commit()).resolves.toBe(false);
    expect(s().tabs[T].outcomeUnknown).toBe(true);
    expect(s().tabs[T].error).toBe("server gone");
    expect(s().epochOf(T)).toBe(epoch + 1);
    expect(revision()).toBe(1);
    expect(s().count(T)).toBe(2);
    // No second commit until a page loaded after it.
    await expect(commit()).resolves.toBe(false);
    expect(ipc.structureApply).toHaveBeenCalledTimes(1);
    s().pageSettled(T, s().epochOf(T), true);
    expect(s().tabs[T].outcomeUnknown).toBe(false);
  });

  test("partial_outcome_discards_and_bumps_the_revision", async () => {
    twoOps();
    vi.mocked(ipc.structureApply).mockResolvedValueOnce(
      outcome({ applied: false, failedIndex: 1, error: { kind: "query", message: "duplicate" }, committed: 1 }),
    );
    await expect(commit()).resolves.toBe(false);
    expect(s().count(T)).toBe(0);
    expect(s().tabs[T].structure).toBeUndefined();
    expect(s().tabs[T].error).toBe(strings.structureEdit.store.partiallyApplied(1));
    expect(revision()).toBe(1);
    expect(s().applied[T]).toBe(1);
    expect(s().awaitingReload[T]).toBe(true);
    expect(s().structureCommits[T]).toBeUndefined();
    // Something was written: flagged, so that no view says "nothing was written".
    expect(s().partlyApplied(T)).toBe(true);
    expect(s().partlyApplied("other tab")).toBe(false);
    // The flag is that error's: a new change, which clears the error, clears it.
    s().pageSettled(T, s().epochOf(T), true);
    editNote({ nullable: false });
    expect(s().tabs[T].error).toBeNull();
    expect(s().partlyApplied(T)).toBe(false);
    // And another error is not a partial one.
    vi.mocked(ipc.structureApply).mockResolvedValueOnce(
      outcome({ applied: false, failedIndex: 0, error: { kind: "query", message: "duplicate" }, committed: 0 }),
    );
    await commit();
    expect(s().tabs[T].error).toBe(strings.structureEdit.store.statementFailed(1, "duplicate"));
    expect(s().partlyApplied(T)).toBe(false);
    s().discard(T);
  });

  test("discard_and_drop_forget_the_draft", async () => {
    twoOps();
    expect(s().discard(T)).toBe(true);
    expect(s().count(T)).toBe(0);
    expect(s().tabs[T].structure).toBeUndefined();
    expect(s().tabs[T].object).toBeNull();
    twoOps();
    vi.mocked(ipc.structureApply).mockResolvedValueOnce(outcome());
    await commit();
    expect(s().structureCommits[T]).toBeDefined();
    s().pageSettled(T, s().epochOf(T), true);
    editNote({ nullable: false });
    s().drop(T);
    expect(s().tabs[T]).toBeUndefined();
    expect(s().structureCommits[T]).toBeUndefined();
    expect(s().count(T)).toBe(0);
    expect(s().structureList(T)).toEqual([]);
  });

  test("success_bumps_the_revision_and_records_the_commit", async () => {
    s().editStructure(T, obj, [], (d) => renameTable(d, info, "lines"));
    const ops = s().structureList(T).map((e) => e.op);
    expect(ops).toEqual([{ kind: "renameTable", name: "lines" }]);
    const hook = renderHook(() => useTableRevision("w1", obj));
    expect(hook.result.current).toBe(0);
    vi.mocked(ipc.structureApply).mockResolvedValue(outcome());
    await act(() => commit());
    expect(hook.result.current).toBe(1);
    expect(s().structureCommits[T]).toEqual({ seq: expect.any(Number), workspaceId: "w1", object: obj, ops });
    // The table under its new name is read from the database too, never from a cache.
    expect(s().revisions[tableKey("w1", { schema: "public", name: "lines" })]).toBe(1);
    const first = s().structureCommits[T].seq;
    // Another table, another workspace: their own revisions.
    expect(s().revisions[tableKey("w1", orders)]).toBeUndefined();
    expect(tableKey("w2", obj)).not.toBe(tableKey("w1", obj));
    s().pageSettled(T, s().epochOf(T), true);
    editNote({ nullable: false });
    await act(() => commit());
    expect(hook.result.current).toBe(2);
    expect(s().structureCommits[T].seq).toBeGreaterThan(first);
    // A commit finishing after its tab was closed still says the table changed, and its
    // record reaches the subscribers but does not stay.
    s().pageSettled(T, s().epochOf(T), true);
    editNote({ nullable: false });
    let resolve!: (o: StructureOutcome) => void;
    vi.mocked(ipc.structureApply).mockImplementationOnce(() => new Promise((r) => (resolve = r)));
    const done = commit();
    s().drop(T);
    expect(s().structureCommits[T]).toBeUndefined();
    const seen: number[] = [];
    const unsubscribe = usePendingChanges.subscribe((st, prev) => {
      const c = st.structureCommits[T];
      if (c && c !== prev.structureCommits[T]) seen.push(c.seq);
    });
    resolve(outcome());
    await act(() => done);
    unsubscribe();
    expect(hook.result.current).toBe(3);
    expect(seen).toHaveLength(1);
    expect(seen[0]).toBeGreaterThan(first);
    expect(s().structureCommits[T]).toBeUndefined();
    expect(Object.keys(s().structureCommits)).toEqual([]);
    expect(s().tabs[T]).toBeUndefined();
    expect(s().applied[T]).toBeUndefined();
  });

  // ---- What runs is what the user was shown (Task 13).

  test("commit_waits_for_the_sql_of_the_draft_as_it_is", async () => {
    const first = twoOps();
    vi.mocked(ipc.structureApply).mockResolvedValue(outcome());
    // Nothing was shown yet: no commit goes out, and the tab says why.
    await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
    expect(s().tabs[T].refusal).toBe(strings.structureEdit.changes.previewFirst);
    expect(ipc.structureApply).not.toHaveBeenCalled();
    expect(approve(["ALTER 1"])).toBe(true);
    expect(s().tabs[T].refusal).toBeNull();
    expect(s().structureReview(T, "w1")?.preview.statements).toEqual(["ALTER 1"]);
    // The draft changes after that preview: the SQL shown is no longer its plan.
    editNote({ nullable: false });
    expect(s().structureReview(T, "w1")).toBeNull();
    await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
    expect(ipc.structureApply).not.toHaveBeenCalled();
    // An answer for the older draft arriving late is not kept.
    expect(
      s().reviewStructure(T, "w1", obj, first, { statements: ["ALTER 1"], transactional: true, notes: [] }),
    ).toBe(false);
    expect(s().structureReview(T, "w1")).toBeNull();
    // Nor one for another table, nor one that is no preview.
    expect(
      s().reviewStructure(T, "w1", orders, s().structureList(T), { statements: ["x"], transactional: true, notes: [] }),
    ).toBe(false);
    expect(s().reviewStructure(T, "w1", obj, s().structureList(T), { statements: "ALTER" } as never)).toBe(false);
    expect(s().reviewStructure(T, "w1", obj, s().structureList(T), { statements: [1] } as never)).toBe(false);
    // Nothing is repaired: an answer without its notes or its transactional flag is no plan.
    expect(s().reviewStructure(T, "w1", obj, s().structureList(T), { statements: ["x"], notes: [] } as never)).toBe(false);
    expect(
      s().reviewStructure(T, "w1", obj, s().structureList(T), { statements: ["x"], transactional: true } as never),
    ).toBe(false);
    expect(
      s().reviewStructure(T, "w1", obj, s().structureList(T), { statements: ["x"], transactional: true, notes: ["n"] } as never),
    ).toBe(false);
    await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
    expect(ipc.structureApply).not.toHaveBeenCalled();
    // The plan of the draft as it is now: the commit sends exactly its statements back.
    const ops = s().structureList(T).map((e) => e.op);
    expect(approve(["ALTER 2", "COMMENT 2"])).toBe(true);
    await expect(s().commit(T, "w1", obj)).resolves.toBe(true);
    expect(ipc.structureApply).toHaveBeenCalledTimes(1);
    expect(ipc.structureApply).toHaveBeenCalledWith("w1", null, null, obj, ops, false, plan(["ALTER 2", "COMMENT 2"]));
    expect(s().structureReviews[T]).toBeUndefined();
  });

  test("a plan made through another workspace id is not this workspace's", async () => {
    twoOps();
    approve(["ALTER 1"]);
    // The connection was opened again under a new id: planned again before any commit.
    expect(s().structureReview(T, "w9")).toBeNull();
    await expect(s().commit(T, "w9", obj)).resolves.toBe(false);
    expect(s().tabs[T].refusal).toBe(strings.structureEdit.changes.previewFirst);
    expect(ipc.structureApply).not.toHaveBeenCalled();
  });

  test("the commit passes back the whole plan it was shown, as it was received", async () => {
    const ops = twoOps().map((e) => e.op);
    // As the backend answered: notes, and not one transaction. Key order and text are its own.
    const received = JSON.parse(
      '{"notes":[{"kind":"notStrictSqlMode"},{"names":["order_lines_data_idx"],"kind":"indexesAffected"},{"kind":"somethingNew","detail":" kept "}],"transactional":false,"statements":["ALTER  TABLE t  DROP COLUMN data ","ALTER TABLE t MODIFY note varchar(20)"]}',
    ) as StructurePreview;
    const text = JSON.stringify(received);
    expect(s().reviewStructure(T, "w1", obj, s().structureList(T), received)).toBe(true);
    vi.mocked(ipc.structureApply).mockRejectedValueOnce({ kind: "confirmationRequired", message: "0,1" });
    const asked = JSON.parse(text) as StructurePreview;
    vi.mocked(ipc.structurePreview).mockResolvedValueOnce(asked);
    await s().commit(T, "w1", obj);
    // Unconfirmed: the very object the panel showed, not a copy rebuilt field by field.
    expect(vi.mocked(ipc.structureApply).mock.calls[0][6]).toBe(received);
    expect(JSON.stringify(vi.mocked(ipc.structureApply).mock.calls[0][6])).toBe(text);
    // The question keeps the whole plan, notes included.
    const confirm = s().confirming[T];
    expect(confirm.kind === "structure" && confirm.preview).toBe(asked);
    expect(confirm.statements).toBe(asked.statements);
    expect(s().structureReview(T, "w1")?.preview).toBe(asked);
    vi.mocked(ipc.structureApply).mockResolvedValueOnce(outcome());
    await expect(s().confirmCommit(T)).resolves.toBe(true);
    // Confirmed: the very object of the question.
    expect(vi.mocked(ipc.structureApply).mock.calls[1]).toEqual(["w1", null, null, obj, ops, true, asked]);
    expect(vi.mocked(ipc.structureApply).mock.calls[1][6]).toBe(asked);
    expect(JSON.stringify(asked)).toBe(text);
    // And nothing can change it on the way.
    expect(Object.isFrozen(asked) && Object.isFrozen(asked.statements) && Object.isFrozen(asked.notes)).toBe(true);
    expect(Object.isFrozen(asked.notes[1])).toBe(true);
  });

  test("going back to a draft already shown needs no new plan", () => {
    twoOps();
    approve(["ALTER 1"]);
    editNote({ nullable: false });
    expect(s().structureReview(T, "w1")).toBeNull();
    // Undone: the draft is the one whose SQL is still known.
    editNote({ nullable: true });
    expect(s().structureReview(T, "w1")?.preview.statements).toEqual(["ALTER 1"]);
  });

  test("a plan that changed since the preview is refused as such, and nothing is committed", async () => {
    const entries = twoOps();
    const changed: AppError = { kind: "invalid", message: STRUCTURE_CHANGED };
    expect(isStructureChanged(changed)).toBe(true);
    vi.mocked(ipc.structureApply).mockRejectedValueOnce(changed);
    await expect(commit()).resolves.toBe(false);
    // A refusal, not a failure: nothing was attempted.
    expect(s().tabs[T].refusal).toBe(strings.structureEdit.changes.tableChanged);
    expect(s().tabs[T].error).toBeNull();
    expect(s().tabs[T].outcomeUnknown).toBe(false);
    expect(s().structureList(T)).toEqual(entries);
    expect(s().applied[T]).toBeUndefined();
    expect(revision()).toBeUndefined();
    expect(s().structureCommits[T]).toBeUndefined();
    // The SQL shown is out of date: Commit waits for the new plan.
    expect(s().structureReview(T, "w1")).toBeNull();
    await expect(s().commit(T, "w1", obj)).resolves.toBe(false);
    expect(ipc.structureApply).toHaveBeenCalledTimes(1);
  });

  test("whatever did not apply drops the plan shown", async () => {
    twoOps();
    vi.mocked(ipc.structureApply).mockResolvedValueOnce(
      outcome({ applied: false, failedIndex: 0, error: { kind: "query", message: "boom" } }),
    );
    await commit();
    expect(s().structureReview(T, "w1")).toBeNull();
    vi.mocked(ipc.structureApply).mockRejectedValueOnce({ kind: "cancelled", message: "query cancelled" });
    await commit();
    expect(s().structureReview(T, "w1")).toBeNull();
    vi.mocked(ipc.structureApply).mockRejectedValueOnce({ kind: "invalid", message: "change 0: no" });
    await commit();
    expect(s().structureReview(T, "w1")).toBeNull();
    // An unknown outcome may have changed the table: every plan of that table goes.
    s().editStructure("tab2", obj, [], (d) => toggleDropColumn(d, "id"));
    s().reviewStructure("tab2", "w1", obj, s().structureList("tab2"), { statements: ["x"], transactional: true, notes: [] });
    vi.mocked(ipc.structureApply).mockRejectedValueOnce({ kind: "connectionLost", message: "gone" });
    await commit();
    expect(s().structureReview(T, "w1")).toBeNull();
    expect(s().structureReview("tab2", "w1")).toBeNull();
  });

  test("the plan of the confirmation is the one sent back, and the one shown from then on", async () => {
    const ops = twoOps().map((e) => e.op);
    askConfirmation();
    // The table changed between the panel's preview and the question.
    preview(["NEW 1", "NEW 2"]);
    approve(["OLD"]);
    await s().commit(T, "w1", obj);
    expect(ipc.structureApply).toHaveBeenLastCalledWith("w1", null, null, obj, ops, false, plan(["OLD"]));
    expect(s().confirming[T].statements).toEqual(["NEW 1", "NEW 2"]);
    expect(s().structureReview(T, "w1")?.preview.statements).toEqual(["NEW 1", "NEW 2"]);
    vi.mocked(ipc.structureApply).mockResolvedValueOnce(outcome());
    await expect(s().confirmCommit(T)).resolves.toBe(true);
    expect(ipc.structureApply).toHaveBeenLastCalledWith("w1", null, null, obj, ops, true, plan(["NEW 1", "NEW 2"]));
    // A question whose preview is no preview asks nothing.
    s().pageSettled(T, s().epochOf(T), true);
    twoOps();
    askConfirmation();
    vi.mocked(ipc.structurePreview).mockResolvedValueOnce({ statements: null } as never);
    await commit();
    expect(s().confirming[T]).toBeUndefined();
    expect(s().tabs[T].error).toBe(strings.grid.confirmPreviewFailed(strings.unknownError));
  });

  test("row changes of the table in another tab and a structure commit exclude each other", async () => {
    twoOps();
    // Tabs of the same workspace, except `far`.
    setTabLookup((tabId) => ({
      workspaceId: tabId === "far" ? "w2" : "w1",
      title: tabId === "tab2" ? `lines${String.fromCharCode(0x202e)}` : "order_lines",
      pane: tabId === "tab2" ? 1 : 0,
      database: null,
      target: null,
      lock: null,
    }));
    try {
      s().toggleDelete("far", obj, key(1));
      s().toggleDelete("tab2", obj, key(1));
      await expect(commit()).resolves.toBe(false);
      // The tab holding them is named (its title shown inert), and that it is in the other pane.
      expect(s().tabs[T].refusal).toBe(
        strings.structureEdit.changes.rowChangesElsewhere("lines\\xe2\\x80\\xae", true),
      );
      expect(ipc.structureApply).not.toHaveBeenCalled();
      // Nothing was dropped on either side.
      expect(s().rowCount("tab2")).toBe(1);
      expect(s().count(T)).toBe(2);
      s().discard("tab2");
      // Another workspace's tab (the same names on another connection) does not count.
      let resolve!: (o: StructureOutcome) => void;
      vi.mocked(ipc.structureApply).mockImplementation(() => new Promise((r) => (resolve = r)));
      const done = commit();
      expect(s().committing[T]).toBe(true);
      // While it runs, no row change is taken for that table in the workspace's other tabs.
      expect(s().toggleDelete("tab2", obj, key(1))).toBe(false);
      expect(s().addInsert("tab2", obj)).toBeNull();
      expect(s().setCell("tab2", obj, key(1), "note", { t: "null" }, row(1, "old"), columns)).toBe(false);
      expect(s().tabs.tab2.refusal).toBe(strings.structureEdit.changes.structureCommitRunning);
      expect(s().rowCount("tab2")).toBe(0);
      // Another table, or another workspace, is free.
      expect(s().toggleDelete("tab2", orders, key(1))).toBe(true);
      expect(s().toggleDelete("far", obj, key(2))).toBe(true);
      resolve(outcome());
      await expect(done).resolves.toBe(true);
      s().discard("tab2");
      expect(s().toggleDelete("tab2", obj, key(1))).toBe(true);
    } finally {
      setTabLookup(() => undefined);
    }
  });

  test("a confirmed structure commit is held too when row changes appeared in another tab", async () => {
    twoOps();
    askConfirmation();
    preview(["a"]);
    await commit();
    s().toggleDelete("tab2", obj, key(1));
    await expect(s().confirmCommit(T)).resolves.toBe(false);
    // Where the tabs are is not known here: the message names none.
    expect(s().tabs[T].refusal).toBe(strings.structureEdit.changes.rowChangesElsewhere(null, false));
    expect(ipc.structureApply).toHaveBeenCalledTimes(1);
    expect(s().confirming[T]).toBeUndefined();
  });

  test("retargetObject moves the pending changes of a renamed table", () => {
    const lines = { schema: "public", name: "lines" };
    twoOps();
    approve();
    s().toggleDelete("tab2", orders, key(1));
    s().retargetObject([T, "tab2", "nowhere"], obj, lines);
    expect(s().tabs[T].object).toEqual(lines);
    expect(s().tabs.tab2.object).toEqual(orders);
    expect(s().count(T)).toBe(2);
    // Planned for the old name: planned again.
    expect(s().structureReviews[T]).toBeUndefined();
    expect(s().editStructure(T, lines, [], (d) => toggleDropColumn(d, "id"))).toBe(true);
  });

  test("a refusal names a change only by an index of the list", () => {
    expect(refusedChange({ kind: "invalid", message: "change 1: no" })).toEqual({ index: 1, reason: "no" });
    expect(refusedChange({ kind: "invalid", message: "change 99999999999999999999: no" })).toBeNull();
    expect(refusedChange({ kind: "invalid", message: "change 1.5: no" })).toBeNull();
    expect(refusedChange({ kind: "invalid", message: "change -1: no" })).toBeNull();
    expect(refusedChange({ kind: "invalid", message: '"change 0: x" is a view' })).toBeNull();
    expect(refusedChange({ kind: "notFound", message: "change 0: x" })).toBeNull();
    const list = ["a", "b"];
    expect(refusedEntry(list, { kind: "invalid", message: "change 1: no" })).toEqual({ entry: "b", reason: "no" });
    expect(refusedEntry(list, { kind: "invalid", message: "change 2: no" })).toBeNull();
    expect(refusedEntry([], { kind: "invalid", message: "change 0: no" })).toBeNull();
    expect(refusedEntry(list, { kind: "notFound", message: "change 0: x" })).toBeNull();
  });
});
