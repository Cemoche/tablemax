import { afterEach, expect, test, vi } from "vitest";
import * as ipc from "./lib/ipc";
import { THEME_KEY } from "./lib/theme";
import type { Settings } from "./lib/types";
import { DEFAULT_SETTINGS } from "./stores/settings";

vi.mock("./lib/ipc");
// The boot is under test, not the app.
vi.mock("./App", () => ({ default: () => null }));

afterEach(() => {
  delete document.documentElement.dataset.theme;
  localStorage.clear();
});

test("main_boot (#53): the remembered theme shows before the settings load, then the saved one wins", async () => {
  localStorage.setItem(THEME_KEY, "dark");
  document.body.innerHTML = '<div id="root"></div>';
  let resolve!: (s: Settings) => void;
  vi.mocked(ipc.settingsGet).mockReturnValue(new Promise((r) => (resolve = r)));
  await import("./main");
  // No frame of the OS theme: dark is set before React renders anything.
  expect(document.documentElement.dataset.theme).toBe("dark");
  expect(ipc.settingsGet).toHaveBeenCalledTimes(1);
  resolve({ ...DEFAULT_SETTINGS, theme: "light" });
  await vi.waitFor(() => expect(document.documentElement.dataset.theme).toBe("light"));
  expect(localStorage.getItem(THEME_KEY)).toBe("light");
  // The page load told the backend first, once (#695).
  expect(ipc.windowReady).toHaveBeenCalledTimes(1);
  expect(vi.mocked(ipc.windowReady).mock.invocationCallOrder[0]).toBeLessThan(
    vi.mocked(ipc.settingsGet).mock.invocationCallOrder[0],
  );
});

test("main_shows_window (#804): the page sends windowReady once, before React renders, whatever else asks for it", async () => {
  // The backend builds every window hidden and shows it on this call: it must come from the
  // page script itself, not from a component that might never mount.
  vi.resetModules();
  vi.mocked(ipc.windowReady).mockClear();
  let sentBeforeRender = -1;
  vi.doMock("./App", () => ({
    default: () => {
      sentBeforeRender = vi.mocked(ipc.windowReady).mock.calls.length;
      return null;
    },
  }));
  document.body.innerHTML = '<div id="root"></div>';
  vi.mocked(ipc.settingsGet).mockResolvedValue(DEFAULT_SETTINGS);
  await import("./main");
  // A workspace open waits on the same page load: no second call.
  const { pageReady } = await import("./lib/pageLoad");
  await pageReady();
  await vi.waitFor(() => expect(sentBeforeRender).toBe(1));
  expect(ipc.windowReady).toHaveBeenCalledTimes(1);
});
