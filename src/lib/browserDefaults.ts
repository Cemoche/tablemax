// What the webview would do by itself, as a web browser does, and TableMax must not: reload
// the page (pending edits silently dropped), open a find bar, a print or "save page" dialog,
// the page source, downloads or history, caret browsing, go back in the page history. The
// guards below only cancel the webview's default action; they never stop an event, so the
// app's own shortcuts (`keymapRegistry.ts`) and the SQL editor's keys act as before.

/**
 * The browser accelerator keys of WebView2 (Windows) that TableMax does not want, as
 * `[Ctrl+][Shift+][Alt+]Key` (a letter is matched by the character typed and by its key
 * position, like WebView2's virtual keys on non-Latin layouts). Some are also the app's own
 * shortcuts by default (Ctrl+R Reload, Ctrl+P Open anything, Ctrl+F filter or find, Ctrl+S,
 * Alt+← / Alt+→): the app's handler runs, the browser's action does not.
 *
 * Why in the page: Tauri 2.12.4 (pinned) does not pass WebView2's
 * `AreBrowserAcceleratorKeysEnabled` on (wry 0.57 has `with_browser_accelerator_keys`, but
 * tauri-runtime-wry 2.12 never calls it; later Tauri releases add
 * `WebviewWindowBuilder::browser_accelerator_keys`, which should replace this list). WebView2
 * runs a browser accelerator only when the page did not cancel the keydown. Zoom keys are off
 * already (Tauri's `zoom_hotkeys_enabled` is false by default), and the developer tools keys
 * do nothing in a release build. WebKitGTK (Linux) and WKWebView (macOS) have no such keys.
 */
export const BROWSER_KEYS: readonly string[] = [
  // Reload, hard reload.
  "F5",
  "Ctrl+F5",
  "Shift+F5",
  "Ctrl+R",
  "Ctrl+Shift+R",
  "BrowserRefresh",
  // Find on page, find next / previous.
  "Ctrl+F",
  "F3",
  "Shift+F3",
  "Ctrl+G",
  "Ctrl+Shift+G",
  // Print, save the page, view its source.
  "Ctrl+P",
  "Ctrl+Shift+P",
  "Ctrl+S",
  "Ctrl+U",
  // Downloads, history, caret browsing.
  "Ctrl+J",
  "Ctrl+H",
  "F7",
  // Back / forward in the page history.
  "Alt+ArrowLeft",
  "Alt+ArrowRight",
  "BrowserBack",
  "BrowserForward",
];

interface Combo {
  ctrl: boolean;
  shift: boolean;
  alt: boolean;
  key: string;
}

const parse = (spec: string): Combo => {
  const parts = spec.split("+");
  const key = parts.pop() as string;
  return { ctrl: parts.includes("Ctrl"), shift: parts.includes("Shift"), alt: parts.includes("Alt"), key };
};

const COMBOS: readonly Combo[] = BROWSER_KEYS.map(parse);

const matches = (e: KeyboardEvent, c: Combo): boolean => {
  if (e.ctrlKey !== c.ctrl || e.shiftKey !== c.shift || e.altKey !== c.alt || e.metaKey) return false;
  if (/^[A-Z]$/.test(c.key)) return e.key.toUpperCase() === c.key || e.code === `Key${c.key}`;
  return e.key === c.key;
};

/** Is `e` one of `BROWSER_KEYS`? */
export function isBrowserKey(e: KeyboardEvent): boolean {
  return COMBOS.some((c) => matches(e, c));
}

/**
 * Cancels `e`'s default action once every listener has seen it: from a listener added to
 * `win` now, which runs after all the others of the window's bubble phase (the last step of
 * the dispatch). Cancelling earlier would hide the key from code that ignores a cancelled
 * event: CodeMirror (the SQL editor's Ctrl+F, F3, Ctrl+G…) does. When a handler stops the
 * event on its way (it handled the key, and cancels it itself by this app's rules), the
 * listener is left behind and removes itself at the next event of that type, untouched.
 */
function cancelAtEnd(win: Window, type: "keydown" | "contextmenu", e: Event, pending: { fn: EventListener | null }) {
  if (pending.fn) win.removeEventListener(type, pending.fn);
  const last: EventListener = (ev) => {
    win.removeEventListener(type, last);
    if (pending.fn === last) pending.fn = null;
    if (ev === e) ev.preventDefault();
  };
  pending.fn = last;
  win.addEventListener(type, last);
}

/**
 * Cancels the webview's own action on `BROWSER_KEYS` (Windows: App installs it there only).
 * Returns the function that removes it.
 */
export function installBrowserKeyGuard(win: Window = window): () => void {
  const pending: { fn: EventListener | null } = { fn: null };
  const onKey = (e: KeyboardEvent) => {
    if (isBrowserKey(e)) cancelAtEnd(win, "keydown", e, pending);
  };
  win.addEventListener("keydown", onKey, true);
  return () => {
    win.removeEventListener("keydown", onKey, true);
    if (pending.fn) win.removeEventListener("keydown", pending.fn);
  };
}

/** A text field, the SQL editor or any editable element: their context menu edits text. */
const EDITABLE = 'input, textarea, [contenteditable=""], [contenteditable="true"], [contenteditable="plaintext-only"]';

/**
 * Cancels the webview's own context menu outside text: WebView2's has Back, Refresh, Save as
 * and Print, WebKitGTK's Back, Forward, Stop and Reload, and a reload drops pending edits.
 * Kept in a text field or the editor (cut, copy, paste) and over selected text (copy). The
 * app's own menus are unaffected: their handlers run first and cancel it themselves.
 * Every platform. Returns the function that removes it.
 */
export function installContextMenuGuard(win: Window = window): () => void {
  const pending: { fn: EventListener | null } = { fn: null };
  const onMenu = (e: MouseEvent) => {
    const target = e.target instanceof Element ? e.target : null;
    if (target?.closest(EDITABLE)) return;
    const selection = win.getSelection();
    if (selection && !selection.isCollapsed && selection.toString().trim() !== "") return;
    cancelAtEnd(win, "contextmenu", e, pending);
  };
  win.addEventListener("contextmenu", onMenu, true);
  return () => {
    win.removeEventListener("contextmenu", onMenu, true);
    if (pending.fn) win.removeEventListener("contextmenu", pending.fn);
  };
}
