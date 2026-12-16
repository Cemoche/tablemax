// The pure keymap registry: a leaf module (strings and platform only, no store or feature),
// so the settings store and bounds.ts can use it. React hooks live in ./keymap.
import { isMac, isWindows } from "./platform";
import { strings } from "./strings";
import { type TextOs, specEditsText } from "./textEditingKeys";
import type { Capabilities } from "./types";

/**
 * Where a shortcut acts (orchestrator ruling a, controller ruling B-R1):
 * - `global`: anywhere in the window; it shadows every other scope.
 * - `queryTab` / `tableTab`: the active SQL tab / table tab. They are never both active,
 *   so they share combinations (Mod+S saves a query, commits a table).
 * - `editor`: the SQL editor, which lives inside a query tab: its keymap fires first and
 *   the query tab's window listener then sees the same keydown, so it conflicts with
 *   `queryTab` as well as with itself and `global`.
 * - `filterBar`: the filter bar of a table tab, while the focus is in it (Task 6). It
 *   handles its keys itself and stops them there, so inside the bar they win over the
 *   table tab's (Mod+I adds a filter row there, a table row elsewhere, spec §5.3): it
 *   conflicts only with itself and `global`.
 * - `connectionList`: the connections screen (Task 8). No workspace view is on screen
 *   then, so it shares combinations with the tab scopes (Mod+F searches the list there and
 *   opens the filters of a table tab): it conflicts only with itself and `global`.
 */
export type ShortcutScope = "global" | "queryTab" | "tableTab" | "editor" | "filterBar" | "connectionList";

/**
 * The actions that have a shortcut. The ids are also listed, in this order, in
 * `keymap-actions.json`, which `src-tauri/src/settings.rs` checks `KEYMAP_ACTION_IDS`
 * against (each side has a test asserting its list equals that file). Palette actions with
 * a shortcut use the same id.
 */
type Spec = {
  scope: ShortcutScope;
  defaultShortcut: string;
  /**
   * More default combinations of the action, bound with the default (spec §5.5: for
   * layouts where `[` / `]` need AltGr). A keymap entry lists the action's combinations
   * (`keymapEntrySpecs`): Settings changes one of them at a time (#156); an entry of one
   * combination replaces all of them.
   */
  alternates?: readonly string[];
  /**
   * macOS's own default and alternates, when they differ. Off macOS Ctrl+Alt is AltGr on
   * many layouts (Windows always, Linux layouts with a third level): a Ctrl+Alt combination
   * types a character there (or is taken for one), so only macOS may use ⌘⌥.
   */
  mac?: { defaultShortcut?: string; alternates?: readonly string[] };
  /**
   * Actions of another scope this one deliberately shares combinations with: inside its
   * focus scope (see `FOCUS_SCOPES`) this action wins, elsewhere the other one acts, so the
   * pair is no conflict (spec §5.3: Ctrl+Shift+F formats in the editor, searches the
   * sidebar elsewhere). Declared on the inner action only.
   */
  shadows?: readonly string[];
  /**
   * Other scopes whose own actions this one fires along with, besides those `scopesOverlap`
   * gives its scope: the read-only results grid of a SQL tab reads these grid actions too
   * (DataGrid's keydown and Glide's activateCell, #141), so they conflict with the
   * `queryTab` actions. Only with that scope's own actions: the editor's keys never reach
   * the grid, nor the grid's the editor. DataGrid.test.tsx checks the list against the keys
   * the results grid takes.
   */
  alsoIn?: readonly ShortcutScope[];
  /**
   * The capability of the feature the action belongs to. While no engine of this build offers
   * it (`isActionListed`), Settings does not list the action and the README does not document
   * it: a default build shows no trace of a feature it does not have (release audit of
   * v0.2.0-beta.1). Its combinations stay reserved all the same (`conflictFor` still finds
   * them, Settings names their owner as a later feature): a binding made meanwhile would
   * collide with the action the day its feature ships.
   */
  capability?: keyof Capabilities;
};

const SPECS = {
  "query.new": { scope: "global", defaultShortcut: "Mod+T" },
  "tab.close": { scope: "global", defaultShortcut: "Mod+W" },
  // Ctrl+Tab keeps the most-recent order (TabSwitcher); the alternates move in tab bar
  // order (spec §5.3: Ctrl+[ / Ctrl+], and §5.5: Ctrl+PageUp / PageDown for AltGr layouts).
  "tab.next": { scope: "global", defaultShortcut: "Ctrl+Tab", alternates: ["Mod+]", "Mod+PageDown"] },
  "tab.previous": { scope: "global", defaultShortcut: "Ctrl+Shift+Tab", alternates: ["Mod+[", "Mod+PageUp"] },
  "palette.all": { scope: "global", defaultShortcut: "Mod+P" },
  "settings.open": { scope: "global", defaultShortcut: "Mod+," },
  "query.save": { scope: "queryTab", defaultShortcut: "Mod+S" },
  "history.toggle": { scope: "global", defaultShortcut: "Mod+Shift+H" },
  "editor.run": { scope: "editor", defaultShortcut: "Mod+Enter" },
  "editor.runAll": { scope: "editor", defaultShortcut: "Mod+Shift+Enter" },
  // Spec §5.3 (Beautify ⌘I; "Ctrl+Shift+F reste aussi"): Mod+Shift+F formats while the
  // editor has the focus and searches the sidebar elsewhere (#90 precedence).
  "editor.format": {
    scope: "editor",
    defaultShortcut: "Mod+I",
    alternates: ["Mod+Shift+F"],
    shadows: ["sidebar.search"],
  },
  "editor.comment": { scope: "editor", defaultShortcut: "Mod+/" },
  "grid.commit": { scope: "tableTab", defaultShortcut: "Mod+S" },
  // Spec §5.3: Ctrl+Space as TablePlus Linux (literal Ctrl: Cmd+Space is Spotlight on macOS),
  // and Space in the grid (a fixed key of DataGrid: the grammar needs a modifier). Ctrl+I
  // is the spec's add row key (Task 6).
  "grid.rowDetails": { scope: "tableTab", defaultShortcut: "Ctrl+Space", alsoIn: ["queryTab"] },
  // Spec §5.3: Alt+1 / Alt+2, and Ctrl+Alt+[ / ] (TablePlus ⌃⌘[ / ]) on macOS only, as ⌘⌥[ / ]
  // (Ctrl+Mod would be Ctrl+[ elsewhere): off macOS Ctrl+Alt is AltGr (#102).
  "grid.viewData": { scope: "tableTab", defaultShortcut: "Alt+1", mac: { alternates: ["Mod+Alt+["] } },
  "grid.viewStructure": { scope: "tableTab", defaultShortcut: "Alt+2", mac: { alternates: ["Mod+Alt+]"] } },
  // #103: the third view. [ / ] are a pair with no third key, so Alt+3 alone (Option+3 on
  // macOS, matched by physical key like Alt+1 / Alt+2).
  "grid.viewIndex": { scope: "tableTab", defaultShortcut: "Alt+3" },
  // #90: Ctrl++ (Shift+= on US / AZERTY; QWERTZ's unshifted "+" key is Shift+= too, #132)
  // and the numpad's + / − too. AZERTY's "-" is the Digit6 key, which stays tab.goto6 (the
  // digit row is digits, #105): Ctrl+- is the ")" key there (the Minus position) and the
  // keypad's −.
  "font.increase": { scope: "global", defaultShortcut: "Mod+=", alternates: ["Mod+Shift+=", "Mod+NumpadAdd"] },
  "font.decrease": { scope: "global", defaultShortcut: "Mod+-", alternates: ["Mod+NumpadSubtract"] },
  "database.open": { scope: "global", defaultShortcut: "Mod+K" },
  "editor.open": { scope: "global", defaultShortcut: "Mod+E" },
  "workspace.reload": { scope: "global", defaultShortcut: "Mod+R" },
  "workspace.previous": { scope: "global", defaultShortcut: "Mod+Shift+[", alternates: ["Mod+Shift+PageUp"] },
  "workspace.next": { scope: "global", defaultShortcut: "Mod+Shift+]", alternates: ["Mod+Shift+PageDown"] },
  "sidebar.toggle": { scope: "global", defaultShortcut: "Mod+0" },
  "sidebar.search": { scope: "global", defaultShortcut: "Mod+Shift+F" },
  // Task 4: back / forward in the workspace's history; in a table tab showing its rows, back
  // first goes along the foreign key trail (the former `grid.back`).
  "nav.back": { scope: "global", defaultShortcut: "Alt+ArrowLeft" },
  "nav.forward": { scope: "global", defaultShortcut: "Alt+ArrowRight" },
  "tab.goto1": { scope: "global", defaultShortcut: "Mod+1" },
  "tab.goto2": { scope: "global", defaultShortcut: "Mod+2" },
  "tab.goto3": { scope: "global", defaultShortcut: "Mod+3" },
  "tab.goto4": { scope: "global", defaultShortcut: "Mod+4" },
  "tab.goto5": { scope: "global", defaultShortcut: "Mod+5" },
  "tab.goto6": { scope: "global", defaultShortcut: "Mod+6" },
  "tab.goto7": { scope: "global", defaultShortcut: "Mod+7" },
  "tab.goto8": { scope: "global", defaultShortcut: "Mod+8" },
  "tab.goto9": { scope: "global", defaultShortcut: "Mod+9" },
  // Task 5, grid keys: DataGrid matches them in its own keydown, so they act only while the
  // grid has the focus (never in a field, the editor or the cell editor). Enter (Quick
  // Look), Space (row details) and Delete (delete rows) are fixed keys of the grid.
  // The SQL tab's results grid reads grid.rowDetails, grid.setValue and grid.copyCells too
  // (`alsoIn`, #141).
  "grid.setValue": { scope: "tableTab", defaultShortcut: "Alt+Enter", alsoIn: ["queryTab"] },
  "grid.copyCells": { scope: "tableTab", defaultShortcut: "Mod+Shift+C", alsoIn: ["queryTab"] },
  "grid.duplicateRows": { scope: "tableTab", defaultShortcut: "Mod+D" },
  "grid.deleteRows": { scope: "tableTab", defaultShortcut: "Mod+Backspace" },
  // Task 6, the bottom bar (spec §5.3). + Row, Filters and Columns act in the table tab
  // but not in a text field; the page keys only while the grid has the focus (DataGrid
  // matches them, so Mod+← / Mod+→ keep their word moves in fields).
  "grid.addRow": { scope: "tableTab", defaultShortcut: "Mod+I" },
  "grid.filters": { scope: "tableTab", defaultShortcut: "Mod+F" },
  // TablePlus ⌘⌥F on macOS; Alt+F elsewhere, where Ctrl+Alt+F is AltGr+F (#102).
  "grid.columns": { scope: "tableTab", defaultShortcut: "Alt+F", mac: { defaultShortcut: "Mod+Alt+F" } },
  "grid.previousPage": { scope: "tableTab", defaultShortcut: "Mod+ArrowLeft" },
  "grid.nextPage": { scope: "tableTab", defaultShortcut: "Mod+ArrowRight" },
  // The filter bar (FilterBar matches them while the focus is in it).
  "filters.toggle": { scope: "filterBar", defaultShortcut: "Mod+B" },
  "filters.add": { scope: "filterBar", defaultShortcut: "Mod+I" },
  "filters.remove": { scope: "filterBar", defaultShortcut: "Mod+Shift+I" },
  "filters.applyAll": { scope: "filterBar", defaultShortcut: "Mod+Enter" },
  "filters.applyAllOr": { scope: "filterBar", defaultShortcut: "Mod+Shift+Enter" },
  // #103: Up / Down between the rows, and jumps to the row's column and operator pickers.
  // macOS uses ⌘← / ⌘→ for the jumps; elsewhere Ctrl+← / Ctrl+→ stay word moves in the
  // value field, so Alt+C / Alt+O (layout letters).
  "filters.up": { scope: "filterBar", defaultShortcut: "Mod+ArrowUp" },
  "filters.down": { scope: "filterBar", defaultShortcut: "Mod+ArrowDown" },
  "filters.column": { scope: "filterBar", defaultShortcut: "Alt+C", mac: { defaultShortcut: "Mod+ArrowLeft" } },
  "filters.operator": { scope: "filterBar", defaultShortcut: "Alt+O", mac: { defaultShortcut: "Mod+ArrowRight" } },
  // Task 8 (spec §5.3 / §5.5): ⌘⇧K shows the connection list, ⌘N a new connection's form,
  // from anywhere; ⌘F searches the list while it is on screen.
  "connection.open": { scope: "global", defaultShortcut: "Mod+Shift+K" },
  "connection.new": { scope: "global", defaultShortcut: "Mod+N" },
  "connections.search": { scope: "connectionList", defaultShortcut: "Mod+F" },
  // #90, the rest of spec §5.3: Discard / Preview the pending changes of the table tab (the
  // toolbar's buttons), reload the table tab only (⌥⌘R; Alt+R off macOS, #102), reconnect a
  // disconnected workspace, and the editor's completion (literal Ctrl: Cmd+Space is
  // Spotlight; CodeMirror's own Ctrl-Space is replaced by it).
  "grid.discard": { scope: "tableTab", defaultShortcut: "Mod+Shift+Backspace" },
  "grid.preview": { scope: "tableTab", defaultShortcut: "Mod+Shift+P" },
  "tab.reload": { scope: "tableTab", defaultShortcut: "Alt+R", mac: { defaultShortcut: "Mod+Alt+R" } },
  "workspace.reconnect": { scope: "global", defaultShortcut: "Mod+Shift+R" },
  "editor.complete": { scope: "editor", defaultShortcut: "Ctrl+Space" },
  // Split view (spec §A.4 S8): split or close the split, and move to the other pane, on every
  // system. ⌘⌥[ / ] are Data / Structure on macOS and Ctrl+Alt is AltGr elsewhere, so F6 /
  // Shift+F6 (Windows' and GTK's next pane key). Global: bound outside the panes.
  "pane.split": { scope: "global", defaultShortcut: "Mod+Shift+D" },
  "pane.focusNext": { scope: "global", defaultShortcut: "F6" },
  "pane.focusPrevious": { scope: "global", defaultShortcut: "Shift+F6" },
  // The Process List (server admin spec §A.2): ⌘. as TablePlus, Ctrl+. elsewhere. No action,
  // grid, editor or clipboard key uses it (keymap.test.ts). WorkspaceView binds it only on a
  // connected workspace whose connection lists its processes; under a modal it does nothing,
  // so ⌘. never opens it from a dialog a macOS user means to cancel.
  // Not listed while no engine offers the Process List (capabilities.processes).
  "processes.open": { scope: "global", defaultShortcut: "Mod+.", capability: "processes" },
  // #738: the Table / JSON / Tree switch of a MongoDB collection tab, one key that cycles
  // forward (the arrows of the focused switch go back). Alt+V off macOS (V for
  // View; Alt+1 / 2 / 3 are the Data / Structure / Index views, Alt+R, Alt+F, Alt+C, Alt+O are
  // taken), Mod+Alt+V on macOS where Option+V types a character. No browser default uses
  // Alt+V in WebKitGTK, WKWebView or WebView2 (Alt+letter only opens a menu the webview does
  // not have).
  "documents.cycleView": {
    scope: "tableTab",
    defaultShortcut: "Alt+V",
    mac: { defaultShortcut: "Mod+Alt+V" },
    capability: "documents",
  },
} as const satisfies Record<keyof typeof strings.keymap, Spec>;

export type KeymapActionId = keyof typeof SPECS;

export interface KeymapAction {
  id: KeymapActionId;
  /** From `strings.keymap`. */
  label: string;
  scope: ShortcutScope;
  /** Canonical spec (see `isValidShortcut`) off macOS; `defaultShortcut()` gives each platform's. */
  defaultShortcut: string;
}

export const KEYMAP_ACTIONS: readonly KeymapAction[] = (Object.keys(SPECS) as KeymapActionId[]).map((id) => ({
  id,
  label: strings.keymap[id],
  scope: SPECS[id].scope,
  defaultShortcut: SPECS[id].defaultShortcut,
}));

/** The capability whose feature action `id` belongs to (`Spec.capability`), or null. */
export function actionCapability(id: KeymapActionId): keyof Capabilities | null {
  return (SPECS[id] as Spec).capability ?? null;
}

/**
 * Is action `id` shown to the user (Settings' Keymap section, the README's table): it belongs
 * to no feature behind a capability, or `offered(capability)` says that an engine of this
 * build offers it (`engineOffers` in stores/workspaces).
 */
export function isActionListed(id: KeymapActionId, offered: (capability: keyof Capabilities) => boolean): boolean {
  const capability = actionCapability(id);
  return capability === null || offered(capability);
}

/** The defaults off macOS (Linux, Windows); `defaultShortcut()` gives each platform's. */
export const DEFAULT_KEYMAP: Record<KeymapActionId, string> = Object.fromEntries(
  KEYMAP_ACTIONS.map((a) => [a.id, a.defaultShortcut]),
) as Record<KeymapActionId, string>;

/** The default combination of `id` on this platform (or on macOS / elsewhere with `mac`). */
export function defaultShortcut(id: KeymapActionId, mac: boolean = isMac()): string {
  const spec: Spec = SPECS[id];
  return (mac ? spec.mac?.defaultShortcut : undefined) ?? spec.defaultShortcut;
}

/** The default alternates of `id` on this platform (or on macOS / elsewhere with `mac`). */
function defaultAlternates(id: KeymapActionId, mac: boolean): readonly string[] {
  const spec: Spec = SPECS[id];
  return (mac ? spec.mac?.alternates : undefined) ?? spec.alternates ?? [];
}

const own = (o: object, k: string) => Object.prototype.hasOwnProperty.call(o, k);

export function isKeymapActionId(id: string): id is KeymapActionId {
  return own(SPECS, id);
}

/** Longest spec accepted (mirrors `KEYMAP_SPEC_MAX` in src-tauri/src/settings.rs). */
export const SHORTCUT_MAX = 32;
const MODIFIERS = new Set(["Mod", "Ctrl", "Meta", "Alt", "Shift"]);
const NAMED_KEYS = new Set([
  "Enter",
  "Tab",
  "Escape",
  "Space",
  "Backspace",
  "Delete",
  "ArrowUp",
  "ArrowDown",
  "ArrowLeft",
  "ArrowRight",
  "PageUp",
  "PageDown",
  "NumpadAdd",
  "NumpadSubtract",
]);
const FUNCTION_KEY = /^F([1-9]|1[0-2])$/;
const CHAR_KEY = /^[A-Z0-9,./;\-=[\]\\`]$/;

/**
 * The canonical shortcut grammar (mirrored by `is_valid_shortcut` in
 * src-tauri/src/settings.rs): `Modifier+…+Key`, modifiers among Mod, Ctrl, Meta, Alt,
 * Shift, each at most once, in any order; Key = one uppercase ASCII letter or digit, one
 * of `, . / ; - = [ ] \ \``, or a named key (Enter, Tab, Escape, Space, Backspace, Delete,
 * ArrowUp/Down/Left/Right, PageUp/PageDown, NumpadAdd/NumpadSubtract, F1–F12). At least one of Mod, Ctrl, Meta, Alt unless the key is
 * F1–F12 (Shift alone would take an uppercase letter or reverse Tab away from typing and focus
 * navigation); at most 32 characters. Everything it accepts, `matchShortcut` can match.
 */
export function isValidShortcut(spec: string): boolean {
  if (typeof spec !== "string" || spec.length === 0 || spec.length > SHORTCUT_MAX) return false;
  const parts = spec.split("+");
  const key = parts.pop() as string;
  const seen = new Set<string>();
  for (const m of parts) {
    if (!MODIFIERS.has(m) || seen.has(m)) return false;
    seen.add(m);
  }
  const fn = FUNCTION_KEY.test(key);
  if (!fn && !NAMED_KEYS.has(key) && !CHAR_KEY.test(key)) return false;
  return fn || [...seen].some((m) => m !== "Shift");
}

/**
 * Most combinations one keymap entry lists (mirrors `KEYMAP_COMBOS_MAX` in
 * src-tauri/src/settings.rs); an action has 3 at most by default.
 */
export const KEYMAP_COMBOS_MAX = 4;

/** A valid spec with its modifiers in a fixed order: two specs that only order them differently match. */
const sortedSpec = (spec: string): string => {
  const parts = spec.split("+");
  const key = parts.pop() as string;
  return [...parts.sort(), key].join("+");
};

/**
 * The combinations a keymap entry lists, main one first, or null when it is no valid entry
 * (#156; mirrors `is_valid_keymap_entry` in src-tauri/src/settings.rs): one spec, or several
 * separated by single spaces (no spec contains one), each in the grammar
 * (`isValidShortcut`), no two the same (modifiers in any order), at most `KEYMAP_COMBOS_MAX`.
 */
export function keymapEntrySpecs(entry: unknown): string[] | null {
  if (typeof entry !== "string") return null;
  if (entry === "") return []; // no shortcut (#432); an absent entry is the defaults
  const specs = entry.split(" ");
  if (specs.length > KEYMAP_COMBOS_MAX || !specs.every(isValidShortcut)) return null;
  return new Set(specs.map(sortedSpec)).size === specs.length ? specs : null;
}

/** The default combination of `id` followed by its default alternates. */
export function defaultShortcuts(id: KeymapActionId, mac: boolean = isMac()): string[] {
  return [defaultShortcut(id, mac), ...defaultAlternates(id, mac)];
}

/**
 * Every combination `id` answers to, main one first: its keymap entry's list when that is a
 * valid entry, else its default followed by its alternates.
 */
export function effectiveShortcuts(id: KeymapActionId, keymap: Record<string, string>, mac: boolean = isMac()): string[] {
  return (own(keymap, id) ? keymapEntrySpecs(keymap[id]) : null) ?? defaultShortcuts(id, mac);
}

/** The main combination `id` uses: the first of `effectiveShortcuts`. */
export function effectiveShortcut(id: KeymapActionId, keymap: Record<string, string>, mac: boolean = isMac()): string {
  return effectiveShortcuts(id, keymap, mac)[0] ?? ""; // "" = no shortcut (#432)
}

/**
 * The alternates of `id` that are bound: the combinations after its main one (for an action
 * whose alternates act differently from its main combination: `tab.next` / `tab.previous`).
 * An entry of one combination leaves none.
 */
export function alternateShortcuts(id: KeymapActionId, keymap: Record<string, string>, mac: boolean = isMac()): string[] {
  return effectiveShortcuts(id, keymap, mac).slice(1);
}

/**
 * The scopes that own a focus region: while the focus is inside the region (the element
 * carries `data-shortcut-scope="<scope>"`, see `FOCUS_SCOPE_ATTR`), an action of that scope
 * wins over any other action bound to the same keys, global ones included (spec §5.5
 * amendment #90). The grid needs no region: DataGrid matches its keys in its own keydown
 * and stops them there.
 */
export const FOCUS_SCOPES: readonly ShortcutScope[] = ["editor", "filterBar"];
/** The attribute that marks a focus region (`data-shortcut-scope`). */
export const FOCUS_SCOPE_ATTR = "data-shortcut-scope";

/** The actions of `scope`, in registry order. */
export function actionsOfScope(scope: ShortcutScope): KeymapActionId[] {
  return KEYMAP_ACTIONS.filter((a) => a.scope === scope).map((a) => a.id);
}

/**
 * The actions that also act in `scope` besides their own (`alsoIn`), in registry order:
 * `actionsAlsoIn("queryTab")` are the grid actions the SQL tab's results grid reads (#141).
 */
export function actionsAlsoIn(scope: ShortcutScope): KeymapActionId[] {
  return KEYMAP_ACTIONS.filter((a) => (SPECS[a.id] as Spec).alsoIn?.includes(scope) ?? false).map((a) => a.id);
}

/** Does one of `a` / `b` declare that it shadows the other inside its focus scope? */
export function shadowPair(a: KeymapActionId, b: KeymapActionId): boolean {
  const sa: Spec = SPECS[a];
  const sb: Spec = SPECS[b];
  return (sa.shadows?.includes(b) ?? false) || (sb.shadows?.includes(a) ?? false);
}

/** Two scopes can be active for the same keydown (see `ShortcutScope`). */
function scopesOverlap(a: ShortcutScope, b: ShortcutScope): boolean {
  if (a === b || a === "global" || b === "global") return true;
  // `filterBar` overlaps nothing else: it shadows the table tab inside the bar;
  // `connectionList` neither: no tab is on screen with the connection list.
  return (a === "editor" && b === "queryTab") || (a === "queryTab" && b === "editor");
}

/**
 * Can actions `a` and `b` fire on the same keydown: their scopes overlap, or one of them
 * also acts in the other's own scope (`alsoIn`, #141).
 */
function actionsOverlap(a: KeymapActionId, b: KeymapActionId): boolean {
  const sa: Spec = SPECS[a];
  const sb: Spec = SPECS[b];
  return (
    scopesOverlap(sa.scope, sb.scope) || (sa.alsoIn?.includes(sb.scope) ?? false) || (sb.alsoIn?.includes(sa.scope) ?? false)
  );
}

/** The physical combination of a valid spec, `Mod` resolved for the platform. */
function combination(spec: string, mac: boolean): string {
  const parts = spec.split("+");
  const key = parts.pop() as string;
  const mods = new Set(parts.map((m) => (m === "Mod" ? (mac ? "Meta" : "Ctrl") : m)));
  return [...["Ctrl", "Meta", "Alt", "Shift"].filter((m) => mods.has(m)), key].join("+");
}

/** Do two valid specs press the same physical keys on this platform (Mod = Cmd on macOS, Ctrl elsewhere)? */
export function sameCombination(a: string, b: string, mac: boolean = isMac()): boolean {
  return isValidShortcut(a) && isValidShortcut(b) && combination(a, mac) === combination(b, mac);
}

/** Do two lists hold the same combinations in the same order (`sameCombination`)? */
export function sameCombinations(a: readonly string[], b: readonly string[], mac: boolean = isMac()): boolean {
  return a.length === b.length && a.every((spec, i) => sameCombination(spec, b[i], mac));
}

/**
 * The keymap with combination `index` of `id` (0: its main one, then its alternates) set to
 * `spec` and the others kept (#156). The entry goes when the list is back to the defaults,
 * in whatever spelling.
 */
export function withCombination(
  keymap: Record<string, string>,
  id: KeymapActionId,
  index: number,
  spec: string,
  mac: boolean = isMac(),
): Record<string, string> {
  const current = effectiveShortcuts(id, keymap, mac);
  // An action with no shortcut (#432) takes the recorded one as its only combination.
  const specs = current.length === 0 && index === 0 ? [spec] : current.map((s, i) => (i === index ? spec : s));
  const next = { ...keymap };
  if (sameCombinations(specs, defaultShortcuts(id, mac), mac)) delete next[id];
  else next[id] = specs.join(" ");
  return next;
}

/**
 * The keymap with combination `index` of `id` removed and the others kept (#432): the entry
 * lists what is left, and an entry always wins over the defaults, so the removed default
 * does not come back. Removing the last one leaves the empty entry: the action has no
 * shortcut, which is not the same as no entry (the defaults); Reset deletes the entry. An
 * index outside the list returns the keymap as it was.
 */
export function withoutCombination(
  keymap: Record<string, string>,
  id: KeymapActionId,
  index: number,
  mac: boolean = isMac(),
): Record<string, string> {
  const specs = effectiveShortcuts(id, keymap, mac);
  if (index < 0 || index >= specs.length) return keymap;
  return { ...keymap, [id]: specs.filter((_, i) => i !== index).join(" ") };
}

/**
 * The action that would fire along with `id` if `id` used `spec`: another action whose
 * effective combination is the same physical keys (Mod = Cmd on macOS, Ctrl elsewhere) in
 * an overlapping scope (or a scope one of them also acts in, `alsoIn`). Null when there is
 * none or `spec` is not a valid spec.
 */
export function conflictFor(
  id: KeymapActionId,
  spec: string,
  keymap: Record<string, string>,
  mac: boolean = isMac(),
): KeymapActionId | null {
  if (!isValidShortcut(spec)) return null;
  const wanted = combination(spec, mac);
  for (const other of KEYMAP_ACTIONS) {
    if (other.id === id || !actionsOverlap(id, other.id) || shadowPair(id, other.id)) continue;
    if (effectiveShortcuts(other.id, keymap, mac).some((s) => combination(s, mac) === wanted)) return other.id;
  }
  return null;
}

/**
 * `conflictFor` on this platform, then on the other one (Mod = Cmd on macOS, Ctrl on
 * Linux/Windows): a keymap stays free of conflicts when the settings move to another
 * machine (Meta+T recorded on Linux is Mod+T on macOS). The Settings dialog checks with it.
 */
export function conflictAnywhere(
  id: KeymapActionId,
  spec: string,
  keymap: Record<string, string>,
): KeymapActionId | null {
  const mac = isMac();
  return conflictFor(id, spec, keymap, mac) ?? conflictFor(id, spec, keymap, !mac);
}

/**
 * The keys Glide's data grid handles itself while it has the focus (#149): Glide 6.0.3's
 * defaults with DataGrid's `keybindings`, as far as the grammar names them (DataGrid.test.tsx
 * checks the list against Glide). Glide stops them there, so a window listener of the bubble
 * phase never sees them. Escape counts with any modifier too (Glide's `any+Escape` clears the
 * selection). Plain keys, Shift-only ones and Home / End are outside the grammar.
 */
export const GRID_KEYS: readonly string[] = [
  "Mod+A", // select all
  "Mod+Enter", // scroll to the active cell
  // First / last row and column; select to them; move keeping the selection.
  ...["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"].flatMap((k) => [`Mod+${k}`, `Mod+Shift+${k}`, `Alt+${k}`]),
];

/** The scopes whose actions can be active while a data grid has the focus. */
const GRID_SCOPES: readonly ShortcutScope[] = ["global", "tableTab", "queryTab"];

/**
 * The grid actions DataGrid matches in its keydown, ahead of Glide's keybindings, in registry
 * order (DataGrid.test.tsx checks the list): `GRID_KEYS` stay free for them.
 */
export const GRID_KEYDOWN_ACTIONS: readonly KeymapActionId[] = [
  "grid.rowDetails",
  "grid.copyCells",
  "grid.duplicateRows",
  "grid.deleteRows",
  "grid.previousPage",
  "grid.nextPage",
];

/**
 * The actions whose window listener runs in the capture phase, before the focused grid sees
 * the key (navigation.ts, TableBottomBar, TableDataTab's Columns, AppToolbar's Reload), in
 * registry order (TableDataTab.test.tsx and AppToolbar.test.tsx check the list): `GRID_KEYS`
 * stay free for them.
 */
export const CAPTURE_PHASE_ACTIONS: readonly KeymapActionId[] = [
  "grid.viewData",
  "grid.viewStructure",
  "grid.viewIndex",
  "nav.back",
  "nav.forward",
  "grid.columns",
  "tab.reload",
  "documents.cycleView",
];

/** The actions that read their keys before Glide does. */
const BEFORE_GRID: ReadonlySet<KeymapActionId> = new Set([...GRID_KEYDOWN_ACTIONS, ...CAPTURE_PHASE_ACTIONS]);

/**
 * Would a focused data grid keep `spec` for itself, so that action `id` never fires there?
 * One of `GRID_KEYS` (Mod = Cmd on macOS, Ctrl elsewhere) or Escape with any modifier, for an
 * action that can be active around a grid (global, table tab, SQL tab) and reads its keys
 * after Glide (not `BEFORE_GRID`). Grid actions on Glide's activateCell (`grid.setValue`)
 * count as after it. False for an invalid spec.
 */
export function gridKeyFor(id: KeymapActionId, spec: string, mac: boolean = isMac()): boolean {
  const scope = SPECS[id].scope;
  if (!isValidShortcut(spec) || BEFORE_GRID.has(id) || !GRID_SCOPES.includes(scope)) return false;
  const wanted = combination(spec, mac);
  return wanted.endsWith("+Escape") || GRID_KEYS.some((k) => combination(k, mac) === wanted);
}

/** `gridKeyFor` on this platform or the other one, like `conflictAnywhere`. The Settings dialog checks with it. */
export function gridKeyAnywhere(id: KeymapActionId, spec: string): boolean {
  const mac = isMac();
  return gridKeyFor(id, spec, mac) || gridKeyFor(id, spec, !mac);
}

/**
 * The copy, cut and paste keys (#41). The grid (Glide's clipboard events), the SQL editor and
 * every text field act on them; an action bound to one cancels the keydown, so the clipboard
 * event never comes. Refused for every action.
 */
export const CLIPBOARD_KEYS: readonly string[] = ["Mod+C", "Mod+X", "Mod+V"];

/** Each spec, then the same with Shift (CodeMirror's moves select with Shift). */
const andShift = (specs: readonly string[]) =>
  specs.flatMap((s) => {
    const parts = s.split("+");
    parts.splice(-1, 0, "Shift");
    return [s, parts.join("+")];
  });

/** CodeMirror's keys in the SQL editor that the grammar names, on every platform. */
const EDITOR_KEYS_ALL = [
  // Search: find, find next / previous, select all matches, go to line, select next occurrence.
  "Mod+F",
  ...andShift(["F3", "Mod+G"]),
  "Mod+Shift+L",
  "Mod+Alt+G",
  "Mod+D",
  // History: undo, redo, undo the selection.
  "Mod+Z",
  "Mod+Shift+Z",
  "Mod+U",
  // Lint panel, next diagnostic.
  "Mod+Shift+M",
  "F8",
  // Move / copy the line, add a cursor above / below.
  ...andShift(["Alt+ArrowUp", "Alt+ArrowDown"]),
  "Mod+Alt+ArrowUp",
  "Mod+Alt+ArrowDown",
  // Indent the selection, go to the matching bracket.
  "Mod+Alt+\\",
  "Mod+Shift+\\",
  // Select all; delete a word (to the line's start / end on macOS).
  "Mod+A",
  "Mod+Backspace",
  "Mod+Delete",
  // Move by syntax unit / word (by word / to the line's start or end on macOS), Shift selects.
  ...andShift(["Alt+ArrowLeft", "Alt+ArrowRight", "Mod+ArrowLeft", "Mod+ArrowRight"]),
];

/**
 * The keys of CodeMirror's own keymap in the SQL editor (#41), as the grammar names them, on
 * macOS and elsewhere (Linux and Windows together): the search, history, lint and default
 * keymaps, less the keys SqlEditor drops for the app's (spec §5.5: Mod+Enter, Mod+I, Mod+/,
 * Mod+[ / ], Mod+Shift+K, Ctrl+Space; no fold keys). SqlEditor.keys.test.tsx checks the lists
 * against the editor's keymap. Plain keys and Shift-only ones are outside the grammar.
 */
export const EDITOR_KEYS: { readonly mac: readonly string[]; readonly other: readonly string[] } = {
  other: [
    ...EDITOR_KEYS_ALL,
    "Mod+Y", // redo
    "Alt+U", // redo the selection
    "Alt+L", // select the line
    "Alt+Shift+A", // block comment
    "Mod+M", // Tab moves the focus
  ],
  mac: [
    ...EDITOR_KEYS_ALL,
    "Mod+Shift+U",
    "Ctrl+L",
    "Alt+Shift+M",
    ...andShift(["Ctrl+ArrowLeft", "Ctrl+ArrowRight", "Mod+ArrowUp", "Mod+ArrowDown", "Ctrl+ArrowUp", "Ctrl+ArrowDown"]),
    "Alt+Backspace",
    "Alt+Delete",
    // Emacs-style moves and edits (Ctrl+Shift+A is also the block comment).
    ...andShift(["Ctrl+B", "Ctrl+F", "Ctrl+P", "Ctrl+N", "Ctrl+A", "Ctrl+E"]),
    ...["Ctrl+D", "Ctrl+H", "Ctrl+K", "Ctrl+Alt+H", "Ctrl+O", "Ctrl+T", "Ctrl+V"],
  ],
};

/**
 * The global and SQL tab actions that ignore the keys typed in a field or the SQL editor
 * (`skipInEditable`: navigation.ts), in registry order (WorkspaceView.test.tsx checks it): the
 * editor keeps its keys from them.
 */
export const SKIP_IN_EDITOR_ACTIONS: readonly KeymapActionId[] = ["nav.back", "nav.forward"];

/** The scopes whose actions can act while the SQL editor has the focus. */
const EDITOR_SCOPES: readonly ShortcutScope[] = ["editor", "global", "queryTab"];

/**
 * Would action `id` on `spec` take a key of CodeMirror's own from the SQL editor (#41)? One of
 * `EDITOR_KEYS` (this platform's list; Mod = Cmd on macOS, Ctrl elsewhere), for an action that
 * acts there: the editor's own (its keymap runs before CodeMirror's) and the global and SQL
 * tab ones (their window listener acts too) but `SKIP_IN_EDITOR_ACTIONS`. False for an invalid
 * spec.
 */
export function editorKeyFor(id: KeymapActionId, spec: string, mac: boolean = isMac()): boolean {
  const scope = SPECS[id].scope;
  if (!isValidShortcut(spec) || !EDITOR_SCOPES.includes(scope) || SKIP_IN_EDITOR_ACTIONS.includes(id)) return false;
  const wanted = combination(spec, mac);
  return EDITOR_KEYS[mac ? "mac" : "other"].some((k) => combination(k, mac) === wanted);
}

/** Who keeps a built-in key: the clipboard, a focused data grid, or the SQL editor. */
export type BuiltinKeyOwner = "clipboard" | "grid" | "editor";

/**
 * The built-in key `spec` would take from, or lose to, for action `id` on this platform (#41,
 * #149): a clipboard key (`CLIPBOARD_KEYS`, every action), a grid key (`gridKeyFor`), else an
 * editor key (`editorKeyFor`). Null when none, or for an invalid spec.
 */
export function builtinKeyFor(id: KeymapActionId, spec: string, mac: boolean = isMac()): BuiltinKeyOwner | null {
  if (!isValidShortcut(spec)) return null;
  const wanted = combination(spec, mac);
  if (CLIPBOARD_KEYS.some((k) => combination(k, mac) === wanted)) return "clipboard";
  if (gridKeyFor(id, spec, mac)) return "grid";
  return editorKeyFor(id, spec, mac) ? "editor" : null;
}

/** `builtinKeyFor` on this platform, then the other one, like `conflictAnywhere`. The Settings dialog checks with it. */
export function builtinKeyAnywhere(id: KeymapActionId, spec: string): BuiltinKeyOwner | null {
  const mac = isMac();
  return builtinKeyFor(id, spec, mac) ?? builtinKeyFor(id, spec, !mac);
}

/**
 * Does action `id` on `spec` stay out of text fields on this platform (#377)? `spec` is a key a
 * text field edits with (`specEditsText`: Ctrl / ⌘ + A C V X Z, word and line moves, macOS's
 * Emacs keys…), which the dispatcher leaves to a focused field whatever the binding: `always`,
 * or `layout` for an AltGr character off macOS (only where the layout types one there).
 * Settings says so under the row. Not for the editor's and the filter bar's own actions: their
 * region reads its keys itself, in its own fields. Null for an invalid spec.
 */
export function textFieldKeyFor(
  id: KeymapActionId,
  spec: string,
  os: TextOs = isMac() ? "mac" : isWindows() ? "windows" : "linux",
): "always" | "layout" | null {
  if (!isValidShortcut(spec) || FOCUS_SCOPES.includes(SPECS[id].scope)) return null;
  return specEditsText(spec, os);
}
