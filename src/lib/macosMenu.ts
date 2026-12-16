/**
 * The macOS application menu (built by Rust, `src-tauri/src/menu.rs`) and the page: an item
 * of ours ("Settings…", "Check for Updates…") reaches the page as one event, `menu-action`,
 * whose payload is the id of a keymap action (or of a command without a key) and nothing else. The page runs the handler it has for that id; an
 * id it does not know is ignored. The backend sends the event to the focused window only,
 * and the page listens on its own window (the global `listen` receives every event whatever
 * its target). Quit is not an action of the page: Rust takes it through the close handshake
 * (`close_gate.rs`).
 *
 * The labels, the action ids and the keys the menu takes are in `macos-menu.json`, read by
 * Rust too. The page sees a ⌘ key before the menu and the menu only gets the keys the page
 * did not cancel, so no default shortcut may be one of the menu's keys (macosMenu.test.ts). Outside Tauri (`pnpm web`, tests) nothing is listened to.
 */
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import type { KeymapActionId } from "./keymapRegistry";

export const MENU_ACTION_EVENT = "menu-action";

/**
 * Commands of the page the menu can ask for that have no shortcut, so are not keymap
 * actions: "Check for Updates…" (the palette's `updates.check`).
 */
export const PAGE_COMMAND_IDS = ["updates.check"] as const;

/**
 * The actions the menu can ask for: the values of `actions` in `macos-menu.json`
 * (macosMenu.test.ts compares the two lists), each a keymap action or a command of
 * `PAGE_COMMAND_IDS`.
 */
export const MENU_ACTION_IDS = ["updates.check", "settings.open"] as const satisfies readonly (
  | KeymapActionId
  | (typeof PAGE_COMMAND_IDS)[number]
)[];
export type MenuActionId = (typeof MENU_ACTION_IDS)[number];

/** The action a `menu-action` payload names; null for anything but `{ id: <known id> }`. */
export function menuActionOf(payload: unknown): MenuActionId | null {
  if (typeof payload !== "object" || payload === null) return null;
  const id = (payload as { id?: unknown }).id;
  return MENU_ACTION_IDS.find((known) => known === id) ?? null;
}

/** Calls `handler` with the action of each menu event of this window; resolves to the unlisten function. */
export async function onMenuAction(handler: (id: MenuActionId) => void): Promise<() => void> {
  if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) return () => {};
  try {
    return await getCurrentWebviewWindow().listen<unknown>(MENU_ACTION_EVENT, (event) => {
      const id = menuActionOf(event.payload);
      if (id) handler(id);
    });
  } catch {
    return () => {};
  }
}
