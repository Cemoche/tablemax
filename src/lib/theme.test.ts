import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import * as ipc from "./ipc";
import { THEME_KEY, applyInterfaceScale, applyRememberedTheme, applyTheme, useResolvedDark } from "./theme";

vi.mock("./ipc");

function stubOs(dark: boolean) {
  vi.stubGlobal("matchMedia", () => ({
    matches: dark,
    addEventListener: () => {},
    removeEventListener: () => {},
  }));
}

afterEach(() => {
  vi.unstubAllGlobals();
  delete document.documentElement.dataset.theme;
});

test("applyTheme sets and removes data-theme", () => {
  applyTheme("dark");
  expect(document.documentElement.dataset.theme).toBe("dark");
  applyTheme("light");
  expect(document.documentElement.dataset.theme).toBe("light");
  applyTheme("system");
  expect(document.documentElement.hasAttribute("data-theme")).toBe(false);
});

test("useResolvedDark follows the OS when no theme is forced", () => {
  stubOs(true);
  const { result } = renderHook(() => useResolvedDark());
  expect(result.current).toBe(true);
});

test("useResolvedDark reacts to a data-theme change while the OS is light", async () => {
  stubOs(false);
  const { result } = renderHook(() => useResolvedDark());
  expect(result.current).toBe(false);
  act(() => applyTheme("dark"));
  await waitFor(() => expect(result.current).toBe(true));
  act(() => applyTheme("system"));
  await waitFor(() => expect(result.current).toBe(false));
});

test("a forced light theme wins over a dark OS", () => {
  stubOs(true);
  applyTheme("light");
  const { result } = renderHook(() => useResolvedDark());
  expect(result.current).toBe(false);
});

test("useResolvedDark reacts to an OS color-scheme change", () => {
  let handler: (() => void) | undefined;
  const mq = {
    matches: false,
    addEventListener: (_: string, h: () => void) => (handler = h),
    removeEventListener: vi.fn(),
  };
  vi.stubGlobal("matchMedia", () => mq);
  const { result, unmount } = renderHook(() => useResolvedDark());
  expect(result.current).toBe(false);
  mq.matches = true;
  act(() => handler?.());
  expect(result.current).toBe(true);
  unmount();
  expect(mq.removeEventListener).toHaveBeenCalled();
});

test("applyInterfaceScale sets the native zoom and swallows a failure", async () => {
  vi.mocked(ipc.windowSetZoom).mockRejectedValue({ kind: "io", message: "no window" });
  expect(() => applyInterfaceScale(1.3)).not.toThrow();
  expect(ipc.windowSetZoom).toHaveBeenCalledWith(1.3);
  // The rejection is handled: no unhandled rejection fails the run.
  await Promise.resolve();
});

test("applyTheme remembers the theme; applyRememberedTheme applies it at the next start (#53)", () => {
  localStorage.clear();
  applyTheme("dark");
  expect(localStorage.getItem(THEME_KEY)).toBe("dark");
  delete document.documentElement.dataset.theme;
  applyRememberedTheme();
  expect(document.documentElement.dataset.theme).toBe("dark");
  applyTheme("system");
  document.documentElement.dataset.theme = "light";
  applyRememberedTheme();
  expect(document.documentElement.hasAttribute("data-theme")).toBe(false);
});

test("applyRememberedTheme ignores junk, nothing stored and an unusable storage", () => {
  localStorage.clear();
  applyRememberedTheme();
  expect(document.documentElement.hasAttribute("data-theme")).toBe(false);
  localStorage.setItem(THEME_KEY, "purple");
  applyRememberedTheme();
  expect(document.documentElement.hasAttribute("data-theme")).toBe(false);
  localStorage.clear();
  const get = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
    throw new DOMException("denied", "SecurityError");
  });
  const set = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new DOMException("full", "QuotaExceededError");
  });
  expect(() => applyRememberedTheme()).not.toThrow();
  expect(() => applyTheme("dark")).not.toThrow();
  expect(document.documentElement.dataset.theme).toBe("dark");
  get.mockRestore();
  set.mockRestore();
});
