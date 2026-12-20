import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import type { TransferEvent } from "../lib/types";
import {
  MAX_FINISHED_TRANSFERS,
  PROGRESS_FLUSH_MS,
  __resetTransfersForTests,
  transferListener,
  useTransfers,
} from "./transfers";

vi.mock("../lib/ipc");

const meta = { workspaceId: "w1", kind: "export" as const, title: "Export orders" };
const start = (jobId = "j1") => ({ jobId, fileName: `${jobId}.csv`, path: `/home/u/${jobId}.csv` });
const progress = (rows: number, bytes = rows * 10, totalBytes: number | null = null): TransferEvent => ({
  event: "progress",
  data: { rows, bytes, totalBytes },
});
const get = (id = "j1") => useTransfers.getState().transfers.find((t) => t.jobId === id);
const flush = () => vi.advanceTimersByTime(PROGRESS_FLUSH_MS);

beforeEach(() => {
  vi.useFakeTimers();
  vi.resetAllMocks();
  __resetTransfersForTests();
});
afterEach(() => {
  vi.useRealTimers();
});

test("events_update_rows_and_status", () => {
  const s = useTransfers.getState();
  s.started(meta, start());
  expect(get()?.status).toBe("running");
  s.applyEvent("j1", progress(100, 4096, 8192));
  flush();
  expect(get()).toMatchObject({ rows: 100, bytes: 4096, totalBytes: 8192, status: "running" });
  s.applyEvent("j1", { event: "finished", data: { rows: 250, bytes: 9000, notes: ["n"] } });
  expect(get()).toMatchObject({ status: "finished", rows: 250, bytes: 9000, notes: ["n"] });
  expect(get()?.endedAt).not.toBeNull();
});

test("terminal_event_once", () => {
  const s = useTransfers.getState();
  s.started(meta, start());
  s.applyEvent("j1", { event: "failed", data: { rows: 3, line: 7, error: { kind: "invalid", message: "bad" } } });
  s.applyEvent("j1", { event: "finished", data: { rows: 9, bytes: 9, notes: [] } });
  s.applyEvent("j1", { event: "cancelled", data: { rows: 9 } });
  s.applyEvent("j1", progress(50));
  flush();
  expect(get()).toMatchObject({ status: "failed", rows: 3, line: 7, error: { message: "bad" } });
});

test("a pending progress never overwrites the final event", () => {
  const s = useTransfers.getState();
  s.started(meta, start());
  s.applyEvent("j1", progress(900));
  s.applyEvent("j1", { event: "cancelled", data: { rows: 1000 } });
  flush();
  expect(get()).toMatchObject({ status: "cancelled", rows: 1000 });
});

test("out of order and duplicate progress never go back", () => {
  const s = useTransfers.getState();
  s.started(meta, start());
  s.applyEvent("j1", progress(500));
  s.applyEvent("j1", progress(200)); // late
  s.applyEvent("j1", progress(500)); // duplicate
  flush();
  expect(get()?.rows).toBe(500);
  s.applyEvent("j1", progress(100)); // late, after a flush
  flush();
  expect(get()?.rows).toBe(500);
});

test("an event for an unknown job is ignored", () => {
  const s = useTransfers.getState();
  expect(() => {
    s.applyEvent("nope", progress(1));
    s.applyEvent("nope", { event: "finished", data: { rows: 1, bytes: 1, notes: [] } });
    flush();
  }).not.toThrow();
  expect(useTransfers.getState().transfers).toEqual([]);
});

test("events_before_started_are_kept", () => {
  const l = transferListener();
  l.onEvent(progress(10));
  l.onEvent(progress(30));
  l.onEvent(progress(20));
  l.onEvent({ event: "finished", data: { rows: 40, bytes: 400, notes: [] } });
  l.onEvent({ event: "failed", data: { rows: 1, line: null, error: { kind: "io", message: "x" } } });
  useTransfers.getState().started(meta, start());
  l.bind("j1");
  expect(get()).toMatchObject({ status: "finished", rows: 40 });
  // after the bind, events go straight through
  const l2 = transferListener();
  useTransfers.getState().started(meta, start("j2"));
  l2.bind("j2");
  l2.onEvent(progress(5));
  flush();
  expect(get("j2")?.rows).toBe(5);
});

test("a listener keeps O(1) events before the bind, however many come", () => {
  const l = transferListener();
  for (let i = 1; i <= 10_000; i++) l.onEvent(progress(i));
  useTransfers.getState().started(meta, start());
  l.bind("j1");
  flush();
  expect(get()?.rows).toBe(10_000);
});

test("10 000 progress events make a bounded number of store updates", () => {
  const s = useTransfers.getState();
  s.started(meta, start());
  const updates = vi.fn();
  const unsub = useTransfers.subscribe(updates);
  // A burst in one tick...
  for (let i = 1; i <= 10_000; i++) s.applyEvent("j1", progress(i));
  flush();
  expect(updates.mock.calls.length).toBeLessThanOrEqual(1);
  expect(get()?.rows).toBe(10_000);
  // ...and spread over 10 s of 1 ms steps.
  updates.mockClear();
  for (let i = 1; i <= 10_000; i++) {
    s.applyEvent("j1", progress(10_000 + i));
    vi.advanceTimersByTime(1);
  }
  flush();
  expect(updates.mock.calls.length).toBeLessThanOrEqual(Math.ceil(10_000 / PROGRESS_FLUSH_MS) + 2);
  expect(get()?.rows).toBe(20_000);
  unsub();
});

test("cancel calls the backend once and marks the transfer as cancelling", async () => {
  vi.mocked(ipc.transferCancel).mockResolvedValue(undefined);
  useTransfers.getState().started(meta, start());
  await useTransfers.getState().cancel("j1");
  await useTransfers.getState().cancel("j1");
  expect(ipc.transferCancel).toHaveBeenCalledTimes(1);
  expect(ipc.transferCancel).toHaveBeenCalledWith("j1");
  expect(get()?.cancelling).toBe(true);
  useTransfers.getState().applyEvent("j1", { event: "cancelled", data: { rows: 4 } });
  expect(get()).toMatchObject({ status: "cancelled", cancelling: false });
  await useTransfers.getState().cancel("j1"); // ended: no call
  expect(ipc.transferCancel).toHaveBeenCalledTimes(1);
});

test("a failed cancel call keeps the transfer running and says why", async () => {
  vi.mocked(ipc.transferCancel).mockRejectedValue({ kind: "io", message: "gone" });
  useTransfers.getState().started(meta, start());
  await useTransfers.getState().cancel("j1");
  expect(get()).toMatchObject({ status: "running", cancelling: false, cancelError: { message: "gone" } });
});

test("dismiss_only_ended", () => {
  const s = useTransfers.getState();
  s.started(meta, start());
  s.dismiss("j1");
  expect(get()).toBeDefined();
  s.applyEvent("j1", { event: "cancelled", data: { rows: 0 } });
  s.dismiss("j1");
  expect(get()).toBeUndefined();
});

test("the history of finished transfers is bounded and running ones stay", () => {
  const s = useTransfers.getState();
  s.started(meta, start("running"));
  for (let i = 0; i < MAX_FINISHED_TRANSFERS + 10; i++) {
    s.started(meta, start(`d${i}`));
    vi.advanceTimersByTime(1);
    s.applyEvent(`d${i}`, { event: "finished", data: { rows: i, bytes: 1, notes: [] } });
  }
  const all = useTransfers.getState().transfers;
  expect(all.filter((t) => t.status !== "running")).toHaveLength(MAX_FINISHED_TRANSFERS);
  expect(get("running")).toBeDefined();
  expect(get("d0")).toBeUndefined();
  expect(get(`d${MAX_FINISHED_TRANSFERS + 9}`)).toBeDefined();
});

test("a second started with the same job id changes nothing", () => {
  const s = useTransfers.getState();
  s.started(meta, start());
  s.started({ ...meta, title: "other" }, start());
  expect(useTransfers.getState().transfers).toHaveLength(1);
  expect(get()?.title).toBe("Export orders");
});

test("progress_step_and_final_log_are_kept", () => {
  const s = useTransfers.getState();
  s.started({ workspaceId: "w1", kind: "backup", title: "Back up shop" }, start("b1"));
  expect(get("b1")).toMatchObject({ kind: "backup", step: null, log: [] });
  s.applyEvent("b1", { event: "progress", data: { rows: 0, bytes: 4096, totalBytes: null, step: "Dumping" } });
  flush();
  expect(get("b1")).toMatchObject({ bytes: 4096, step: "Dumping" });
  // A new step starts its own count (the gzip phase reads the dump again from 0): kept, even
  // though its bytes are fewer.
  s.applyEvent("b1", { event: "progress", data: { rows: 0, bytes: 100, totalBytes: 8192, step: "Compressing" } });
  flush();
  expect(get("b1")).toMatchObject({ bytes: 100, totalBytes: 8192, step: "Compressing" });
  // Within one step, an older count is still dropped.
  s.applyEvent("b1", { event: "progress", data: { rows: 0, bytes: 50, totalBytes: 8192, step: "Compressing" } });
  flush();
  expect(get("b1")?.bytes).toBe(100);
  s.applyEvent("b1", { event: "finished", data: { rows: 0, bytes: 2048, notes: ["older tool"], log: ["l1", "l2"] } });
  expect(get("b1")).toMatchObject({ status: "finished", bytes: 2048, notes: ["older tool"], log: ["l1", "l2"] });

  s.started({ workspaceId: "w1", kind: "backup", title: "Back up shop" }, start("b2"));
  s.applyEvent("b2", {
    event: "failed",
    data: { rows: 0, line: null, error: { kind: "auth", message: "password refused" }, log: ["denied"] },
  });
  expect(get("b2")).toMatchObject({ status: "failed", log: ["denied"], error: { kind: "auth" } });
  // Export and import events carry no step or log: the transfer keeps its defaults.
  s.started(meta, start("e1"));
  s.applyEvent("e1", progress(10));
  flush();
  s.applyEvent("e1", { event: "finished", data: { rows: 10, bytes: 100, notes: [] } });
  expect(get("e1")).toMatchObject({ step: null, log: [] });
});

test("export_dialog_request_opens_replaces_and_closes", () => {
  const object = { schema: "public", name: "orders" };
  const req = {
    workspaceId: "w1",
    title: "orders",
    source: { kind: "table" as const, object, columns: [], filters: [], combine: "and" as const, sort: null },
    columns: ["id", "total"],
    checked: ["id", "total"],
    tableSource: true,
  };
  const s = useTransfers.getState();
  expect(s.dialog).toBeNull();
  s.openExport(req);
  const first = useTransfers.getState().dialogKey;
  expect(useTransfers.getState().dialog).toEqual(req);
  // A second request replaces the first, as a new window (new key).
  s.openExport({ ...req, title: "users" });
  expect(useTransfers.getState().dialog?.title).toBe("users");
  expect(useTransfers.getState().dialogKey).not.toBe(first);
  s.closeDialog();
  expect(useTransfers.getState().dialog).toBeNull();
  // Transfers are not touched by the window.
  expect(useTransfers.getState().transfers).toEqual([]);
});

test("import_dialog_request_replaces_the_export_window", () => {
  const object = { schema: "public", name: "orders" };
  const s = useTransfers.getState();
  s.openExport({
    workspaceId: "w1",
    title: "orders",
    source: { kind: "table", object, columns: [], filters: [], combine: "and", sort: null },
    columns: ["id"],
    checked: ["id"],
    tableSource: true,
  });
  const before = useTransfers.getState().dialogKey;
  s.openImport({ workspaceId: "w1", object });
  // One transfer window at a time: the import window replaces the export one, fresh.
  expect(useTransfers.getState().dialog).toBeNull();
  expect(useTransfers.getState().importDialog).toEqual({ workspaceId: "w1", object });
  expect(useTransfers.getState().dialogKey).not.toBe(before);
  s.openExport({
    workspaceId: "w1",
    title: "orders",
    source: { kind: "table", object, columns: [], filters: [], combine: "and", sort: null },
    columns: ["id"],
    checked: ["id"],
    tableSource: true,
  });
  expect(useTransfers.getState().importDialog).toBeNull();
  s.openImport({ workspaceId: "w1" });
  s.closeDialog();
  expect(useTransfers.getState().importDialog).toBeNull();
  expect(useTransfers.getState().dialog).toBeNull();
});
