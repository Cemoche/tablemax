import { afterEach, beforeEach, expect, test, vi } from "vitest";
import * as ipc from "./ipc";
import { RELOAD_CLOSE_WAIT_MS, reloadWindow } from "./reloadWindow";

vi.mock("./ipc");

beforeEach(() => {
  vi.resetAllMocks();
});
afterEach(() => {
  vi.useRealTimers();
});

test("reload_closes_then_reloads: the backend closes the window's connections first, then the page reloads", async () => {
  const order: string[] = [];
  vi.mocked(ipc.windowReady).mockImplementation(async () => {
    order.push("windowReady");
    return { label: "main", openConnection: null };
  });
  await reloadWindow(() => order.push("reload"));
  expect(order).toEqual(["windowReady", "reload"]);
});

test("reload_after_failure: a failed close still reloads", async () => {
  vi.mocked(ipc.windowReady).mockRejectedValue(new Error("no backend"));
  const reload = vi.fn();
  await reloadWindow(reload);
  expect(reload).toHaveBeenCalledTimes(1);
});

test("reload_bounded_wait: a close that does not answer is not waited for past the bound", async () => {
  vi.useFakeTimers();
  vi.mocked(ipc.windowReady).mockReturnValue(new Promise(() => {}));
  const reload = vi.fn();
  const done = reloadWindow(reload);
  await vi.advanceTimersByTimeAsync(RELOAD_CLOSE_WAIT_MS - 1);
  expect(reload).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(1);
  await done;
  expect(reload).toHaveBeenCalledTimes(1);
});
