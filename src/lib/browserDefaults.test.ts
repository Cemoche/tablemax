import { EditorState } from "@codemirror/state";
import { EditorView, keymap } from "@codemirror/view";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { BROWSER_KEYS, installBrowserKeyGuard, installContextMenuGuard, isBrowserKey } from "./browserDefaults";
import { KEYMAP_ACTIONS, type KeymapActionId, effectiveShortcuts } from "./keymapRegistry";
import { matchShortcut } from "./shortcuts";

/**
 * Each browser key WebView2 would act on, and who handles it in TableMax with the default
 * keymap (Linux / Windows): the app's action (its handler runs and cancels the key itself), or
 * nobody (the guard cancels the browser's action). `editor`: CodeMirror's own command on that
 * key while the SQL editor has the focus, which the guard must leave alone.
 */
const TABLE: { combo: string; init: KeyboardEventInit; app: KeymapActionId | null; editor?: string }[] = [
  { combo: "F5", init: { key: "F5", code: "F5" }, app: null },
  { combo: "Ctrl+F5", init: { key: "F5", code: "F5", ctrlKey: true }, app: null },
  { combo: "Shift+F5", init: { key: "F5", code: "F5", shiftKey: true }, app: null },
  { combo: "Ctrl+R", init: { key: "r", code: "KeyR", ctrlKey: true }, app: "workspace.reload" },
  { combo: "Ctrl+Shift+R", init: { key: "R", code: "KeyR", ctrlKey: true, shiftKey: true }, app: "workspace.reconnect" },
  { combo: "BrowserRefresh", init: { key: "BrowserRefresh", code: "BrowserRefresh" }, app: null },
  // Also the connection list's search (connections.search).
  { combo: "Ctrl+F", init: { key: "f", code: "KeyF", ctrlKey: true }, app: "grid.filters", editor: "find" },
  { combo: "F3", init: { key: "F3", code: "F3" }, app: null, editor: "find next" },
  { combo: "Shift+F3", init: { key: "F3", code: "F3", shiftKey: true }, app: null, editor: "find previous" },
  { combo: "Ctrl+G", init: { key: "g", code: "KeyG", ctrlKey: true }, app: null, editor: "find next" },
  { combo: "Ctrl+Shift+G", init: { key: "G", code: "KeyG", ctrlKey: true, shiftKey: true }, app: null, editor: "find previous" },
  { combo: "Ctrl+P", init: { key: "p", code: "KeyP", ctrlKey: true }, app: "palette.all" },
  { combo: "Ctrl+Shift+P", init: { key: "P", code: "KeyP", ctrlKey: true, shiftKey: true }, app: "grid.preview" },
  // Also a SQL tab's Save (query.save).
  { combo: "Ctrl+S", init: { key: "s", code: "KeyS", ctrlKey: true }, app: "grid.commit" },
  { combo: "Ctrl+U", init: { key: "u", code: "KeyU", ctrlKey: true }, app: null, editor: "undo selection" },
  { combo: "Ctrl+J", init: { key: "j", code: "KeyJ", ctrlKey: true }, app: null },
  { combo: "Ctrl+H", init: { key: "h", code: "KeyH", ctrlKey: true }, app: null },
  { combo: "F7", init: { key: "F7", code: "F7" }, app: null },
  { combo: "Alt+ArrowLeft", init: { key: "ArrowLeft", code: "ArrowLeft", altKey: true }, app: "nav.back", editor: "move by syntax unit" },
  { combo: "Alt+ArrowRight", init: { key: "ArrowRight", code: "ArrowRight", altKey: true }, app: "nav.forward", editor: "move by syntax unit" },
  { combo: "BrowserBack", init: { key: "BrowserBack", code: "BrowserBack" }, app: null },
  { combo: "BrowserForward", init: { key: "BrowserForward", code: "BrowserForward" }, app: null },
];

const keydown = (init: KeyboardEventInit) => new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });

let target: HTMLElement;
let uninstall: () => void;
beforeEach(() => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
  target = document.createElement("div");
  document.body.append(target);
  uninstall = installBrowserKeyGuard(window);
});
afterEach(() => {
  uninstall();
  vi.restoreAllMocks();
  document.body.innerHTML = "";
  window.getSelection()?.removeAllRanges();
});

test("browser_keys_table: the table lists every guarded key, in order, and says truly who handles it", () => {
  expect(TABLE.map((r) => r.combo)).toEqual(BROWSER_KEYS);
  for (const row of TABLE) {
    const takers = KEYMAP_ACTIONS.filter((a) =>
      effectiveShortcuts(a.id, {}, false).some((spec) => matchShortcut(keydown(row.init), spec)),
    ).map((a) => a.id);
    if (row.app === null) expect(takers, row.combo).toEqual([]);
    else expect(takers, row.combo).toContain(row.app);
    expect(isBrowserKey(keydown(row.init)), row.combo).toBe(true);
  }
});

test("browser_keys_cancelled_last: each one's browser action is cancelled, after every handler saw it uncancelled", () => {
  for (const row of TABLE) {
    const seen: boolean[] = [];
    // Where CodeMirror listens (the focused element), and an app shortcut added after the guard.
    const inner = (e: Event) => seen.push(e.defaultPrevented);
    const app = (e: Event) => seen.push(e.defaultPrevented);
    target.addEventListener("keydown", inner);
    window.addEventListener("keydown", app);
    const ev = keydown(row.init);
    target.dispatchEvent(ev);
    target.removeEventListener("keydown", inner);
    window.removeEventListener("keydown", app);
    expect(seen, row.combo).toEqual([false, false]);
    expect(ev.defaultPrevented, row.combo).toBe(true);
  }
});

test("browser_keys_by_position: a letter is matched by the key typed and by its position (non-Latin layouts)", () => {
  const ev = keydown({ key: "к", code: "KeyR", ctrlKey: true });
  target.dispatchEvent(ev);
  expect(ev.defaultPrevented).toBe(true);
});

test("other_keys_untouched: editing, the app's other keys and plain typing keep their default", () => {
  for (const init of [
    { key: "c", code: "KeyC", ctrlKey: true },
    { key: "v", code: "KeyV", ctrlKey: true },
    { key: "x", code: "KeyX", ctrlKey: true },
    { key: "a", code: "KeyA", ctrlKey: true },
    { key: "z", code: "KeyZ", ctrlKey: true },
    { key: "y", code: "KeyY", ctrlKey: true },
    { key: "t", code: "KeyT", ctrlKey: true },
    { key: "F", code: "KeyF", ctrlKey: true, shiftKey: true },
    { key: "f", code: "KeyF" },
    { key: "r", code: "KeyR" },
    { key: "Enter", code: "Enter" },
    { key: "F6", code: "F6" },
    { key: "ArrowLeft", code: "ArrowLeft" },
    { key: "ArrowLeft", code: "ArrowLeft", ctrlKey: true },
    { key: "f", code: "KeyF", altKey: true },
    { key: "r", code: "KeyR", metaKey: true },
  ]) {
    const ev = keydown(init);
    target.dispatchEvent(ev);
    expect(ev.defaultPrevented, JSON.stringify(init)).toBe(false);
  }
});

test("sql_editor_keys_still_act: CodeMirror, which skips a cancelled keydown, still runs its own Ctrl+F, F3, Ctrl+G, Ctrl+U", () => {
  const ran: string[] = [];
  const cmd = (name: string) => () => {
    ran.push(name);
    return true;
  };
  const view = new EditorView({
    state: EditorState.create({
      doc: "select 1",
      extensions: keymap.of([
        { key: "Mod-f", run: cmd("find") },
        { key: "F3", run: cmd("find next"), shift: cmd("find previous") },
        { key: "Mod-g", run: cmd("find next"), shift: cmd("find previous") },
        { key: "Mod-u", run: cmd("undo selection") },
      ]),
    }),
    parent: target,
  });
  try {
    for (const row of TABLE.filter((r) => r.editor && r.app === null)) {
      ran.length = 0;
      // CodeMirror names Shift+letter by its keyCode, as a real keydown has it.
      const code = row.init.code ?? "";
      const keyCode = code.startsWith("Key") ? code.charCodeAt(3) : code === "F3" ? 114 : 0;
      const ev = keydown({ ...row.init, keyCode });
      view.contentDOM.dispatchEvent(ev);
      expect(ran, row.combo).toEqual([row.editor]);
      expect(ev.defaultPrevented, row.combo).toBe(true);
    }
    ran.length = 0;
    view.contentDOM.dispatchEvent(keydown({ key: "f", code: "KeyF", ctrlKey: true }));
    expect(ran).toEqual(["find"]);
  } finally {
    view.destroy();
  }
});

test("stopped_event: a handler that stops a key owns it; the guard's leftover cancels nothing else", () => {
  const stop = (e: Event) => e.stopPropagation();
  target.addEventListener("keydown", stop);
  const stopped = keydown({ key: "p", code: "KeyP", ctrlKey: true });
  target.dispatchEvent(stopped);
  target.removeEventListener("keydown", stop);
  expect(stopped.defaultPrevented).toBe(false);
  const typed = keydown({ key: "a", code: "KeyA" });
  target.dispatchEvent(typed);
  expect(typed.defaultPrevented).toBe(false);
  const again = keydown({ key: "p", code: "KeyP", ctrlKey: true });
  target.dispatchEvent(again);
  expect(again.defaultPrevented).toBe(true);
});

test("uninstalled: the guard removed, F5 keeps its default", () => {
  uninstall();
  const ev = keydown({ key: "F5", code: "F5" });
  target.dispatchEvent(ev);
  expect(ev.defaultPrevented).toBe(false);
  uninstall = () => {};
});

test("context_menu: the webview's menu is cancelled outside text, kept in fields, the editor and over selected text", () => {
  const stop = installContextMenuGuard(window);
  try {
    const menu = (el: Element) => {
      let seen: boolean | null = null;
      const own = (e: Event) => (seen = e.defaultPrevented);
      el.addEventListener("contextmenu", own);
      const ev = new MouseEvent("contextmenu", { bubbles: true, cancelable: true });
      el.dispatchEvent(ev);
      el.removeEventListener("contextmenu", own);
      return { prevented: ev.defaultPrevented, seen };
    };
    const label = document.createElement("span");
    label.textContent = "users";
    target.append(label);
    // An app handler sees it uncancelled (it opens its own menu), then the native one is cancelled.
    expect(menu(label)).toEqual({ prevented: true, seen: false });
    const input = document.createElement("input");
    const editable = document.createElement("div");
    editable.setAttribute("contenteditable", "true");
    const inEditable = document.createElement("span");
    editable.append(inEditable);
    target.append(input, editable);
    expect(menu(input).prevented).toBe(false);
    expect(menu(inEditable).prevented).toBe(false);
    const range = document.createRange();
    range.selectNodeContents(label);
    window.getSelection()?.addRange(range);
    expect(menu(label).prevented).toBe(false);
  } finally {
    stop();
  }
});
