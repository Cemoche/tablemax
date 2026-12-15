import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type * as PageLoad from "./pageLoad";
import * as ipc from "./ipc";

vi.mock("./ipc");

/** A fresh module: one page load per test. */
let pageLoad: typeof PageLoad;
beforeEach(async () => {
  vi.resetAllMocks();
  vi.resetModules();
  pageLoad = await import("./pageLoad");
});
afterEach(() => {
  vi.useRealTimers();
});

test("page_ready_once (#695): windowReady is sent once per page load, whatever the callers", async () => {
  vi.mocked(ipc.windowReady).mockResolvedValue({ label: "main", openConnection: null });
  const first = pageLoad.pageReady();
  const waiting = pageLoad.whenPageReady();
  expect(waiting).toBe(first);
  await first;
  await pageLoad.pageReady();
  expect(ipc.windowReady).toHaveBeenCalledTimes(1);
  // Settled: an open no longer waits at all.
  expect(pageLoad.whenPageReady()).toBeUndefined();
  expect(ipc.windowReady).toHaveBeenCalledTimes(1);
});

test("page_ready_failure: a refused windowReady does not hold the page", async () => {
  vi.mocked(ipc.windowReady).mockRejectedValue(new Error("no backend"));
  await expect(pageLoad.pageReady()).resolves.toBeUndefined();
  expect(pageLoad.whenPageReady()).toBeUndefined();
});

test("page_ready_bounded: a windowReady that never answers holds opens at most PAGE_READY_WAIT_MS", async () => {
  vi.useFakeTimers();
  vi.mocked(ipc.windowReady).mockReturnValue(new Promise(() => {}));
  let done = false;
  void pageLoad.pageReady().then(() => (done = true));
  await vi.advanceTimersByTimeAsync(pageLoad.PAGE_READY_WAIT_MS - 1);
  expect(done).toBe(false);
  await vi.advanceTimersByTimeAsync(1);
  expect(done).toBe(true);
  expect(ipc.windowReady).toHaveBeenCalledTimes(1);
});
