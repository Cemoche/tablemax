import { listen as globalListen } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import keymapActions from "./keymap-actions.json";
import { KEYMAP_ACTIONS, defaultShortcuts, isKeymapActionId, isValidShortcut } from "./keymapRegistry";
import menu from "./macos-menu.json";
import { MENU_ACTION_EVENT, MENU_ACTION_IDS, PAGE_COMMAND_IDS, menuActionOf, onMenuAction } from "./macosMenu";
import { strings } from "./strings";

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
    label: "main",
    listen: windowListen,
  } as unknown as ReturnType<typeof getCurrentWebviewWindow>);
});
afterEach(() => {
  delete internals.__TAURI_INTERNALS__;
});

/** The callback `onMenuAction` registered on the current window. */
const registered = (): Callback => windowListen.mock.calls[0][1] as Callback;

/** A spec with its modifiers in a fixed order: "Shift+Mod+Z" is "Mod+Shift+Z". */
const sorted = (spec: string) => {
  const parts = spec.split("+");
  const key = parts.pop() as string;
  return [...parts.sort(), key].join("+");
};

test("menu_accelerators_never_shadow_a_mac_default: no action's macOS default or alternate is a key of the menu", () => {
  // On macOS the page sees a ⌘ key before the menu does, and the menu only gets the keys
  // the page did not cancel (wry hands them to WebKit first). A shortcut cancels its key:
  // an action bound by default to a key of the menu would take it from the menu, and ⌘Q
  // would stop quitting, ⌘H hiding, ⌘M minimizing.
  const taken = new Set(menu.accelerators.map(sorted));
  expect(taken.size).toBe(menu.accelerators.length);
  for (const action of KEYMAP_ACTIONS) {
    for (const spec of defaultShortcuts(action.id, true)) {
      expect(taken.has(sorted(spec)), `${action.id} (${spec}) is taken by the macOS menu`).toBe(false);
    }
  }
  // Mod+W stays Close tab: the menu has no Close Window item to take it.
  expect(defaultShortcuts("tab.close", true)).toContain("Mod+W");
  expect(taken.has("Mod+W")).toBe(false);
});

test("the menu's accelerators are written in the keymap's grammar, each with Mod", () => {
  for (const spec of menu.accelerators) {
    expect(isValidShortcut(spec), spec).toBe(true);
    expect(spec.split("+"), spec).toContain("Mod");
  }
  // Quit, and the Edit menu a WKWebView needs for cut, copy and paste in a text field.
  for (const spec of ["Mod+Q", "Mod+Z", "Mod+Shift+Z", "Mod+X", "Mod+C", "Mod+V", "Mod+A"]) {
    expect(menu.accelerators, spec).toContain(spec);
  }
});

test("every action of the menu is a keymap action, or a command of the page without a key, that the page handles", () => {
  const ids = Object.values(menu.actions);
  expect(ids).toEqual(["updates.check", "settings.open"]);
  expect([...MENU_ACTION_IDS]).toEqual(ids);
  for (const id of ids) {
    if ((PAGE_COMMAND_IDS as readonly string[]).includes(id)) {
      // A command without a shortcut (the palette's "Check for Updates…"): never a keymap action.
      expect(keymapActions, id).not.toContain(id);
      expect(isKeymapActionId(id), id).toBe(false);
      continue;
    }
    expect(keymapActions, id).toContain(id);
    expect(isKeymapActionId(id), id).toBe(true);
  }
  expect([...PAGE_COMMAND_IDS]).toEqual(["updates.check"]);
  // Each action names the item that carries it.
  for (const item of Object.keys(menu.actions)) expect(Object.keys(menu.labels)).toContain(item);
});

test("the labels are the menu's wording, read by strings.ts and by Rust", () => {
  expect(strings.menu).toBe(menu.labels);
  expect(Object.keys(menu.labels)).toEqual([
    "app",
    "about",
    "checkForUpdates",
    "settings",
    "services",
    "hide",
    "hideOthers",
    "showAll",
    "quit",
    "edit",
    "undo",
    "redo",
    "cut",
    "copy",
    "paste",
    "selectAll",
    "window",
    "minimize",
    "zoom",
  ]);
  for (const [key, label] of Object.entries(menu.labels)) {
    expect(label.trim(), key).not.toBe("");
    // "&" marks a mnemonic in a native menu label.
    expect(label, key).not.toContain("&");
  }
  expect(menu.labels.about).toBe(`About ${strings.appName}`);
  expect(menu.labels.quit).toBe(`Quit ${strings.appName}`);
  expect(menu.labels.settings).toBe("Settings…");
  expect(menu.labels.checkForUpdates).toBe(strings.palette.action.checkForUpdates);
  // No Close Window: ⌘W closes the tab.
  expect(Object.keys(menu.labels).some((key) => /close/i.test(key))).toBe(false);
});

test("menu_action_unknown_id_is_ignored: only a known action id reaches the handler", async () => {
  const handler = vi.fn();
  await onMenuAction(handler);
  const ignored = [
    undefined,
    null,
    "",
    "settings.open",
    1,
    true,
    [],
    ["settings.open"],
    {},
    { id: null },
    { id: 1 },
    { id: "" },
    { id: "app.quit" },
    { id: "tab.close" },
    { id: "settings.open " },
    { id: "SETTINGS.OPEN" },
    { id: "__proto__" },
    { id: "constructor" },
    { id: ["settings.open"] },
    { action: "settings.open" },
  ];
  for (const payload of ignored) registered()({ payload });
  expect(handler).not.toHaveBeenCalled();
  for (const payload of ignored) expect(menuActionOf(payload)).toBeNull();

  registered()({ payload: { id: "settings.open" } });
  expect(handler).toHaveBeenCalledTimes(1);
  expect(handler).toHaveBeenLastCalledWith("settings.open");
  // The id is the only thing read from the payload.
  registered()({ payload: { id: "settings.open", window: "main", run: "rm -rf" } });
  expect(handler).toHaveBeenCalledTimes(2);
  expect(handler).toHaveBeenLastCalledWith("settings.open");
});

test("menu_action_listens_on_current_window: the event of this window, never the global listener", async () => {
  const stop = await onMenuAction(vi.fn());
  expect(getCurrentWebviewWindow).toHaveBeenCalledTimes(1);
  expect(windowListen).toHaveBeenCalledTimes(1);
  expect(windowListen.mock.calls[0][0]).toBe("menu-action");
  expect(MENU_ACTION_EVENT).toBe("menu-action");
  // The global `listen` receives every event whatever its target: every window would act.
  expect(globalListen).not.toHaveBeenCalled();
  expect(unlisten).not.toHaveBeenCalled();
  stop();
  expect(unlisten).toHaveBeenCalledTimes(1);
});

test("outside Tauri nothing is listened to, and a listener that cannot be registered is a no-op", async () => {
  delete internals.__TAURI_INTERNALS__;
  const stop = await onMenuAction(vi.fn());
  expect(getCurrentWebviewWindow).not.toHaveBeenCalled();
  expect(() => stop()).not.toThrow();

  internals.__TAURI_INTERNALS__ = {};
  windowListen.mockRejectedValue(new Error("event.listen not allowed"));
  const none = await onMenuAction(vi.fn());
  expect(() => none()).not.toThrow();
  vi.mocked(getCurrentWebviewWindow).mockImplementation(() => {
    throw new Error("no current webview");
  });
  await expect(onMenuAction(vi.fn())).resolves.toBeTypeOf("function");
});
