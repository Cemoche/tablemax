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
