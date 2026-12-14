import { listen as globalListen } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { type FlushRequest, flushRequestFrom, onFlushRequested } from "./windowClose";

vi.mock("@tauri-apps/api/event");
vi.mock("@tauri-apps/api/webviewWindow");

type Callback = (event: { payload: unknown }) => void;

const internals = window as unknown as Record<string, unknown>;
const unlisten = vi.fn();
const windowListen = vi.fn();

beforeEach(() => {
  vi.resetAllMocks();
  internals.__TAURI_INTERNALS__ = {};
  windowListen.mockResolvedValue(unlisten);
  vi.mocked(getCurrentWebviewWindow).mockReturnValue({
    label: "window-1",
    listen: windowListen,
  } as unknown as ReturnType<typeof getCurrentWebviewWindow>);
});
afterEach(() => {
  delete internals.__TAURI_INTERNALS__;
});

/** The callback `onFlushRequested` registered on the current window. */
const registered = (): Callback => windowListen.mock.calls[0][1] as Callback;

test("flush_listens_on_current_window_only: the close request of this window, never the global listener", async () => {
  const handler = vi.fn();
  const stop = await onFlushRequested(handler);
  // On the window this page runs in: an event sent to another window never reaches it.
  expect(getCurrentWebviewWindow).toHaveBeenCalledTimes(1);
  expect(windowListen).toHaveBeenCalledTimes(1);
  expect(windowListen.mock.calls[0][0]).toBe("session-flush-requested");
  // The global `listen` receives every event whatever its target: a window would flush
  // and confirm on the close request of another one.
  expect(globalListen).not.toHaveBeenCalled();

  registered()({ payload: { quitting: false, systemRequest: false } });
  expect(handler).toHaveBeenCalledTimes(1);
  expect(handler).toHaveBeenLastCalledWith({ quitting: false, systemRequest: false });
  registered()({ payload: { quitting: true, systemRequest: false } });
  expect(handler).toHaveBeenLastCalledWith({ quitting: true, systemRequest: false });
  // A log out, restart or shut down of macOS (#585).
  registered()({ payload: { quitting: true, systemRequest: true } });
  expect(handler).toHaveBeenLastCalledWith({ quitting: true, systemRequest: true });

  // Stopping removes that listener, and nothing else.
  expect(unlisten).not.toHaveBeenCalled();
  stop();
  expect(unlisten).toHaveBeenCalledTimes(1);
});

test("flush_payload_defaults_to_not_quitting: a missing or malformed payload is a plain window close", async () => {
  const seen: FlushRequest[] = [];
  await onFlushRequested((request) => seen.push(request));
  const malformed = [undefined, null, "", "quitting", 1, true, [], {}, { quitting: "true" }, { quitting: 1 }, { quitting: null }];
  for (const payload of malformed) registered()({ payload });
  expect(seen).toHaveLength(malformed.length);
  expect(seen.every((request) => request.quitting === false && request.systemRequest === false)).toBe(true);
  // Only the boolean `true` says the app is quitting.
  expect(flushRequestFrom({ quitting: true })).toEqual({ quitting: true, systemRequest: false });
  // Nothing of the payload but the flags goes on to the handler.
  expect(flushRequestFrom({ quitting: true, window: "main", extra: 1 })).toEqual({ quitting: true, systemRequest: false });
  // The system's request: only the boolean `true`, and only for a quit.
  expect(flushRequestFrom({ quitting: true, systemRequest: true })).toEqual({ quitting: true, systemRequest: true });
  for (const systemRequest of ["true", 1, null, undefined]) {
    expect(flushRequestFrom({ quitting: true, systemRequest }).systemRequest).toBe(false);
  }
  expect(flushRequestFrom({ quitting: false, systemRequest: true })).toEqual({ quitting: false, systemRequest: false });
});

test("outside Tauri nothing is listened to", async () => {
  delete internals.__TAURI_INTERNALS__;
  const stop = await onFlushRequested(vi.fn());
  expect(getCurrentWebviewWindow).not.toHaveBeenCalled();
  expect(globalListen).not.toHaveBeenCalled();
  expect(() => stop()).not.toThrow();
});

test("a listener that cannot be registered leaves a no-op (the backend's fallback closes the window)", async () => {
  windowListen.mockRejectedValue(new Error("event.listen not allowed"));
  const stop = await onFlushRequested(vi.fn());
  expect(() => stop()).not.toThrow();
  vi.mocked(getCurrentWebviewWindow).mockImplementation(() => {
    throw new Error("no current webview");
  });
  await expect(onFlushRequested(vi.fn())).resolves.toBeTypeOf("function");
});
