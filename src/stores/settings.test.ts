import { beforeEach, expect, test, vi } from "vitest";
import * as ipc from "../lib/ipc";
import type { Settings } from "../lib/types";
import { THEME_KEY } from "../lib/theme";
import { DEFAULT_SETTINGS, __resetSettingsQueueForTests, useSettings } from "./settings";

vi.mock("../lib/ipc");

beforeEach(() => {
  vi.resetAllMocks();
  __resetSettingsQueueForTests();
  delete document.documentElement.dataset.theme;
  localStorage.clear();
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS, loaded: false, error: null });
});

test("load fetches the settings and applies the theme", async () => {
  vi.mocked(ipc.settingsGet).mockResolvedValue({ ...DEFAULT_SETTINGS, theme: "dark" });
  await useSettings.getState().load();
  expect(useSettings.getState().loaded).toBe(true);
  expect(useSettings.getState().settings.theme).toBe("dark");
  expect(document.documentElement.dataset.theme).toBe("dark");
});

test("a failed load keeps the defaults, marks the store loaded and exposes the error", async () => {
  vi.mocked(ipc.settingsGet).mockRejectedValue({ kind: "io", message: "boom" });
  await useSettings.getState().load();
  expect(useSettings.getState().loaded).toBe(true);
  expect(useSettings.getState().settings).toEqual(DEFAULT_SETTINGS);
  expect(useSettings.getState().error).toBe("boom");
});

test("update applies optimistically, then the clamped value from the backend", async () => {
  let resolve!: (s: Settings) => void;
  vi.mocked(ipc.settingsSet).mockReturnValue(new Promise((r) => (resolve = r)));
  const p = useSettings.getState().update({ editorFontSize: 99, theme: "light" });
  expect(useSettings.getState().settings.editorFontSize).toBe(99);
  expect(document.documentElement.dataset.theme).toBe("light");
  await vi.waitFor(() =>
    expect(ipc.settingsSet).toHaveBeenCalledWith({
      ...DEFAULT_SETTINGS,
      editorFontSize: 99,
      theme: "light",
    }),
  );
  resolve({ ...DEFAULT_SETTINGS, editorFontSize: 24, theme: "light" });
  await p;
  expect(useSettings.getState().settings.editorFontSize).toBe(24);
  expect(useSettings.getState().error).toBeNull();
});

/** Lets every pending promise callback run. */
const flush = () => new Promise((r) => setTimeout(r, 0));

function deferred() {
  let resolve!: (s: Settings) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<Settings>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

test("a stale response does not clobber a newer optimistic update", async () => {
  const a = deferred();
  const b = deferred();
  vi.mocked(ipc.settingsSet).mockReturnValueOnce(a.promise).mockReturnValueOnce(b.promise);
  const pa = useSettings.getState().update({ theme: "light" });
  const pb = useSettings.getState().update({ theme: "dark", editorFontSize: 99 });
  a.resolve({ ...DEFAULT_SETTINGS, theme: "light" });
  await pa;
  expect(useSettings.getState().settings.theme).toBe("dark");
  expect(document.documentElement.dataset.theme).toBe("dark");
  await vi.waitFor(() => expect(ipc.settingsSet).toHaveBeenCalledTimes(2));
  b.resolve({ ...DEFAULT_SETTINGS, theme: "dark", editorFontSize: 24 });
  await pb;
  expect(useSettings.getState().settings.editorFontSize).toBe(24);
  expect(document.documentElement.dataset.theme).toBe("dark");
});

test("when the newer update fails it reverts to the last confirmed value", async () => {
  const a = deferred();
  const b = deferred();
  vi.mocked(ipc.settingsSet).mockReturnValueOnce(a.promise).mockReturnValueOnce(b.promise);
  const pa = useSettings.getState().update({ theme: "light" });
  const pb = useSettings.getState().update({ theme: "dark" });
  a.resolve({ ...DEFAULT_SETTINGS, theme: "light" });
  await pa;
  await vi.waitFor(() => expect(ipc.settingsSet).toHaveBeenCalledTimes(2));
  b.reject({ kind: "io", message: "disk full" });
  await pb;
  expect(useSettings.getState().settings.theme).toBe("light");
  expect(document.documentElement.dataset.theme).toBe("light");
  expect(useSettings.getState().error).toBe("disk full");
});

test("update reverts and exposes the error when the backend rejects", async () => {
  vi.mocked(ipc.settingsSet).mockRejectedValue({ kind: "io", message: "disk full" });
  await useSettings.getState().update({ theme: "dark" });
  expect(useSettings.getState().settings.theme).toBe("system");
  expect(document.documentElement.hasAttribute("data-theme")).toBe(false);
  expect(useSettings.getState().error).toBe("disk full");
});

test("load drops keymap entries the backend should not have sent", async () => {
  vi.mocked(ipc.settingsGet).mockResolvedValue({
    ...DEFAULT_SETTINGS,
    keymap: { "editor.run": "Mod+R", nope: "Mod+N", "grid.commit": "Mod-S" },
  });
  await useSettings.getState().load();
  expect(useSettings.getState().settings.keymap).toEqual({ "editor.run": "Mod+R" });
  expect(useSettings.getState().confirmed.keymap).toEqual({ "editor.run": "Mod+R" });
});

test("update sends and keeps a cleaned keymap", async () => {
  vi.mocked(ipc.settingsSet).mockImplementation(async (s) => ({ ...s, keymap: { ...s.keymap, bogus: "x" } }));
  await useSettings.getState().update({ keymap: { "query.new": "Mod+Shift+N", "query.newer": "Mod+N" } });
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, keymap: { "query.new": "Mod+Shift+N" } });
  expect(useSettings.getState().settings.keymap).toEqual({ "query.new": "Mod+Shift+N" });
});

test("interface_scale_applied_on_load_and_change", async () => {
  vi.mocked(ipc.windowSetZoom).mockResolvedValue(undefined);
  vi.mocked(ipc.settingsGet).mockResolvedValue({ ...DEFAULT_SETTINGS, interfaceScale: 1.15 });
  await useSettings.getState().load();
  expect(ipc.windowSetZoom).toHaveBeenLastCalledWith(1.15);

  // A change applies at once (optimistic), then the value the backend stored.
  vi.mocked(ipc.settingsSet).mockResolvedValue({ ...DEFAULT_SETTINGS, interfaceScale: 1.3 });
  const p = useSettings.getState().update({ interfaceScale: 1.5 });
  expect(ipc.windowSetZoom).toHaveBeenLastCalledWith(1.5);
  await p;
  expect(ipc.windowSetZoom).toHaveBeenLastCalledWith(1.3);

  // Another setting does not re-apply the zoom.
  vi.mocked(ipc.windowSetZoom).mockClear();
  vi.mocked(ipc.settingsSet).mockResolvedValue({ ...DEFAULT_SETTINGS, interfaceScale: 1.3, pageSize: 100 });
  await useSettings.getState().update({ pageSize: 100 });
  expect(ipc.windowSetZoom).not.toHaveBeenCalled();

  // A failed update reverts the zoom with the settings.
  vi.mocked(ipc.settingsSet).mockRejectedValue({ kind: "io", message: "boom" });
  await useSettings.getState().update({ interfaceScale: 0.9 });
  expect(ipc.windowSetZoom).toHaveBeenLastCalledWith(1.3);
});

test("a failing zoom call does not fail the settings load", async () => {
  vi.mocked(ipc.windowSetZoom).mockRejectedValue({ kind: "io", message: "no webview" });
  vi.mocked(ipc.settingsGet).mockResolvedValue({ ...DEFAULT_SETTINGS, theme: "dark" });
  await useSettings.getState().load();
  expect(useSettings.getState().error).toBeNull();
  expect(useSettings.getState().settings.theme).toBe("dark");
});

test("load_update_sequencing (#53): a change made before the load lands on the loaded settings, not the defaults", async () => {
  const saved: Settings = {
    ...DEFAULT_SETTINGS,
    theme: "dark",
    pageSize: 1000,
    keymap: { "editor.run": "Mod+R" },
  };
  const get = deferred();
  vi.mocked(ipc.settingsGet).mockReturnValue(get.promise);
  vi.mocked(ipc.settingsSet).mockImplementation(async (s) => s);
  const loading = useSettings.getState().load();
  // A font shortcut pressed at once: shown at once, but not saved over a file not read yet.
  const updating = useSettings.getState().update({ editorFontSize: 15 });
  expect(useSettings.getState().settings.editorFontSize).toBe(15);
  await flush();
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  get.resolve(saved);
  await loading;
  // The pending change stays on screen, on top of what was loaded.
  expect(useSettings.getState().settings).toEqual({ ...saved, editorFontSize: 15 });
  expect(document.documentElement.dataset.theme).toBe("dark");
  await updating;
  expect(ipc.settingsSet).toHaveBeenCalledTimes(1);
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...saved, editorFontSize: 15 });
  expect(useSettings.getState().settings).toEqual({ ...saved, editorFontSize: 15 });
  expect(useSettings.getState().confirmed).toEqual({ ...saved, editorFontSize: 15 });
});

test("a load waits for the update in flight, so it never shows a value read before that save", async () => {
  const set = deferred();
  vi.mocked(ipc.settingsSet).mockReturnValue(set.promise);
  vi.mocked(ipc.settingsGet).mockResolvedValue({ ...DEFAULT_SETTINGS, pageSize: 100 });
  const updating = useSettings.getState().update({ pageSize: 100 });
  const loading = useSettings.getState().load();
  await flush();
  expect(ipc.settingsGet).not.toHaveBeenCalled();
  set.resolve({ ...DEFAULT_SETTINGS, pageSize: 100 });
  await updating;
  await loading;
  expect(ipc.settingsGet).toHaveBeenCalledTimes(1);
  expect(useSettings.getState().settings.pageSize).toBe(100);
});

test("a failed stale update shows its error; the newer update re-sends its change and clears it once saved", async () => {
  const a = deferred();
  const b = deferred();
  vi.mocked(ipc.settingsSet).mockReturnValueOnce(a.promise).mockReturnValueOnce(b.promise);
  const pa = useSettings.getState().update({ theme: "dark" });
  const pb = useSettings.getState().update({ pageSize: 100 });
  a.reject({ kind: "io", message: "disk full" });
  await pa;
  // Not dropped: the failure shows while the newer update, which still carries it, runs.
  expect(useSettings.getState().error).toBe("disk full");
  expect(useSettings.getState().settings).toEqual({ ...DEFAULT_SETTINGS, theme: "dark", pageSize: 100 });
  await vi.waitFor(() => expect(ipc.settingsSet).toHaveBeenCalledTimes(2));
  expect(ipc.settingsSet).toHaveBeenLastCalledWith({ ...DEFAULT_SETTINGS, theme: "dark", pageSize: 100 });
  b.resolve({ ...DEFAULT_SETTINGS, theme: "dark", pageSize: 100 });
  await pb;
  expect(useSettings.getState().error).toBeNull();
  expect(useSettings.getState().settings).toEqual({ ...DEFAULT_SETTINGS, theme: "dark", pageSize: 100 });
});

test("the theme shown is remembered for the next start's first frame", async () => {
  vi.mocked(ipc.settingsGet).mockResolvedValue({ ...DEFAULT_SETTINGS, theme: "dark" });
  await useSettings.getState().load();
  expect(localStorage.getItem(THEME_KEY)).toBe("dark");
  vi.mocked(ipc.settingsSet).mockRejectedValue({ kind: "io", message: "disk full" });
  await useSettings.getState().update({ theme: "light" });
  // Reverted with the failed update.
  expect(localStorage.getItem(THEME_KEY)).toBe("dark");
  vi.mocked(ipc.settingsSet).mockImplementation(async (s) => s);
  await useSettings.getState().update({ theme: "system" });
  expect(localStorage.getItem(THEME_KEY)).toBe("system");
});

test("a font step asked before the load steps from the saved sizes, not the defaults", async () => {
  const get = deferred();
  vi.mocked(ipc.settingsGet).mockReturnValue(get.promise);
  vi.mocked(ipc.settingsSet).mockImplementation(async (s) => s);
  const loading = useSettings.getState().load();
  const stepping = useSettings.getState().stepFontSizes(1);
  // Nothing is shown or sent before the saved sizes are known.
  expect(useSettings.getState().settings.editorFontSize).toBe(DEFAULT_SETTINGS.editorFontSize);
  get.resolve({ ...DEFAULT_SETTINGS, theme: "dark", editorFontSize: 20, dataFontSize: 16 });
  await loading;
  await stepping;
  // Saved 20 + 1 gives 21, not the default 13 + 1.
  expect(ipc.settingsSet).toHaveBeenCalledTimes(1);
  expect(ipc.settingsSet).toHaveBeenCalledWith({
    ...DEFAULT_SETTINGS,
    theme: "dark",
    editorFontSize: 21,
    dataFontSize: 17,
  });
});

test("after a failed load, an update reads the file again before it saves anything", async () => {
  vi.mocked(ipc.settingsGet).mockRejectedValueOnce({ kind: "io", message: "busy" });
  await useSettings.getState().load();
  expect(useSettings.getState().settings).toEqual(DEFAULT_SETTINGS);
  const saved: Settings = { ...DEFAULT_SETTINGS, theme: "dark", keymap: { "editor.run": "Mod+R" } };
  vi.mocked(ipc.settingsGet).mockResolvedValueOnce(saved);
  vi.mocked(ipc.settingsSet).mockImplementation(async (s) => s);
  await useSettings.getState().update({ pageSize: 100 });
  // Saved on the settings read now, never the defaults shown after the failed load.
  expect(ipc.settingsSet).toHaveBeenCalledTimes(1);
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...saved, pageSize: 100 });
  expect(useSettings.getState().settings).toEqual({ ...saved, pageSize: 100 });
  expect(useSettings.getState().error).toBeNull();
  expect(document.documentElement.dataset.theme).toBe("dark");
});

test("after a failed load, an update whose read fails again saves nothing", async () => {
  vi.mocked(ipc.settingsGet).mockRejectedValue({ kind: "io", message: "busy" });
  await useSettings.getState().load();
  vi.mocked(ipc.settingsSet).mockImplementation(async (s) => s);
  await useSettings.getState().update({ pageSize: 100 });
  expect(ipc.settingsSet).not.toHaveBeenCalled();
  expect(useSettings.getState().error).toBe("busy");
  expect(useSettings.getState().settings).toEqual(DEFAULT_SETTINGS);
  // Once the file reads, updates save again.
  vi.mocked(ipc.settingsGet).mockResolvedValue(DEFAULT_SETTINGS);
  await useSettings.getState().update({ pageSize: 200 });
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, pageSize: 200 });
});

test("after a failed load, a font step reads the saved sizes first", async () => {
  vi.mocked(ipc.settingsGet).mockRejectedValueOnce({ kind: "io", message: "busy" });
  await useSettings.getState().load();
  vi.mocked(ipc.settingsGet).mockResolvedValue({ ...DEFAULT_SETTINGS, editorFontSize: 20, dataFontSize: 16 });
  vi.mocked(ipc.settingsSet).mockImplementation(async (s) => s);
  await useSettings.getState().stepFontSizes(1);
  expect(ipc.settingsSet).toHaveBeenCalledWith({ ...DEFAULT_SETTINGS, editorFontSize: 21, dataFontSize: 17 });
});

test("a job that throws never blocks the ones after it", async () => {
  vi.mocked(ipc.windowSetZoom).mockResolvedValue(undefined);
  const a = deferred();
  vi.mocked(ipc.settingsSet).mockReturnValueOnce(a.promise).mockImplementation(async (s) => s);
  const pa = useSettings.getState().update({ interfaceScale: 1.2 });
  await flush();
  // The revert after this failure throws (the zoom call, here).
  vi.mocked(ipc.windowSetZoom).mockImplementation(() => {
    throw new Error("no window");
  });
  a.reject({ kind: "io", message: "disk full" });
  await expect(pa).rejects.toThrow("no window");
  vi.mocked(ipc.windowSetZoom).mockResolvedValue(undefined);
  await useSettings.getState().update({ pageSize: 100 });
  expect(ipc.settingsSet).toHaveBeenCalledTimes(2);
});
