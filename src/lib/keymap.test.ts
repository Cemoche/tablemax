import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { DEFAULT_SETTINGS, useSettings } from "../stores/settings";
import fixture from "./keymap-actions.json";
import {
  DEFAULT_KEYMAP,
  KEYMAP_ACTIONS,
  actionCapability,
  isActionListed,
  type KeymapActionId,
  SKIP_IN_EDITOR_ACTIONS,
  actionsAlsoIn,
  builtinKeyAnywhere,
  builtinKeyFor,
  conflictAnywhere,
  alternateShortcuts,
  conflictFor,
  defaultShortcut,
  defaultShortcuts,
  editorKeyFor,
  effectiveShortcut,
  effectiveShortcuts,
  focusScopeOf,
  gridKeyAnywhere,
  gridKeyFor,
  isKeymapActionId,
  KEYMAP_COMBOS_MAX,
  keymapEntrySpecs,
  shadowingAction,
  isValidShortcut,
  withCombination,
  withoutCombination,
  useAction,
  useEffectiveShortcut,
  useEffectiveShortcuts,
} from "./keymap";
import { cleanKeymap } from "../features/settings/bounds";
import { ariaShortcut, formatShortcut } from "./platform";
import { __setNonLatinLayoutForTests, fieldKeepsKey, matchCombination, matchShortcut } from "./shortcuts";
import { tip } from "./tooltip";
import { specEditsText } from "./textEditingKeys";

beforeEach(() => {
  useSettings.setState({ settings: DEFAULT_SETTINGS, confirmed: DEFAULT_SETTINGS });
});

test("the registry's ids are the shared fixture, in order (src-tauri settings.rs checks the same file)", () => {
  expect(KEYMAP_ACTIONS.map((a) => a.id)).toEqual(fixture);
  expect(Object.keys(DEFAULT_KEYMAP)).toEqual(fixture);
});

test("the defaults are the combinations the code binds today", () => {
  expect(DEFAULT_KEYMAP).toEqual({
    "query.new": "Mod+T",
    "tab.close": "Mod+W",
    "tab.next": "Ctrl+Tab",
    "tab.previous": "Ctrl+Shift+Tab",
    "palette.all": "Mod+P",
    "settings.open": "Mod+,",
    "query.save": "Mod+S",
    "history.toggle": "Mod+Shift+H",
    "editor.run": "Mod+Enter",
    "editor.runAll": "Mod+Shift+Enter",
    "editor.format": "Mod+I",
    "editor.comment": "Mod+/",
    "grid.commit": "Mod+S",
    "grid.rowDetails": "Ctrl+Space",
    "grid.viewData": "Alt+1",
    "grid.viewStructure": "Alt+2",
    "grid.viewIndex": "Alt+3",
    "font.increase": "Mod+=",
    "font.decrease": "Mod+-",
    "database.open": "Mod+K",
    "editor.open": "Mod+E",
    "workspace.reload": "Mod+R",
    "workspace.previous": "Mod+Shift+[",
    "workspace.next": "Mod+Shift+]",
    "sidebar.toggle": "Mod+0",
    "sidebar.search": "Mod+Shift+F",
    "nav.back": "Alt+ArrowLeft",
    "nav.forward": "Alt+ArrowRight",
    "tab.goto1": "Mod+1",
    "tab.goto2": "Mod+2",
    "tab.goto3": "Mod+3",
    "tab.goto4": "Mod+4",
    "tab.goto5": "Mod+5",
    "tab.goto6": "Mod+6",
    "tab.goto7": "Mod+7",
    "tab.goto8": "Mod+8",
    "tab.goto9": "Mod+9",
    "grid.setValue": "Alt+Enter",
    "grid.copyCells": "Mod+Shift+C",
    "grid.duplicateRows": "Mod+D",
    "grid.deleteRows": "Mod+Backspace",
    "grid.addRow": "Mod+I",
    "grid.filters": "Mod+F",
    "grid.columns": "Alt+F",
    "grid.previousPage": "Mod+ArrowLeft",
    "grid.nextPage": "Mod+ArrowRight",
    "filters.toggle": "Mod+B",
    "filters.add": "Mod+I",
    "filters.remove": "Mod+Shift+I",
    "filters.applyAll": "Mod+Enter",
    "filters.applyAllOr": "Mod+Shift+Enter",
    "filters.up": "Mod+ArrowUp",
    "filters.down": "Mod+ArrowDown",
    "filters.column": "Alt+C",
    "filters.operator": "Alt+O",
    "connection.open": "Mod+Shift+K",
    "connection.new": "Mod+N",
    "connections.search": "Mod+F",
    "grid.discard": "Mod+Shift+Backspace",
    "grid.preview": "Mod+Shift+P",
    "tab.reload": "Alt+R",
    "workspace.reconnect": "Mod+Shift+R",
    "editor.complete": "Ctrl+Space",
    "pane.split": "Mod+Shift+D",
    "pane.focusNext": "F6",
    "pane.focusPrevious": "Shift+F6",
    "processes.open": "Mod+.",
    "documents.cycleView": "Alt+V",
  });
  const scope = (id: KeymapActionId) => KEYMAP_ACTIONS.find((a) => a.id === id)?.scope;
  expect(scope("query.new")).toBe("global");
  expect(scope("query.save")).toBe("queryTab");
  // Task 3: Ctrl+Shift+H opens the sidebar's History tab, from anywhere in a workspace.
  expect(scope("history.toggle")).toBe("global");
  expect(scope("editor.format")).toBe("editor");
  expect(scope("grid.commit")).toBe("tableTab");
  // Task 5: grid keys (the grid acts on them only while it has the focus).
  for (const id of ["grid.setValue", "grid.copyCells", "grid.duplicateRows", "grid.deleteRows"] as const) {
    expect(scope(id), id).toBe("tableTab");
  }
  // Task 4: Alt+← / Alt+→ walk the workspace's history (and first the foreign key trail of a
  // table tab, which `grid.back` did alone before).
  expect(scope("nav.back")).toBe("global");
  expect(scope("nav.forward")).toBe("global");
  expect(scope("tab.goto1")).toBe("global");
  expect(isKeymapActionId("grid.back")).toBe(false);
  // Task 6: the bottom bar's keys act in the table tab; the filter bar's only in the bar.
  for (const id of ["grid.addRow", "grid.filters", "grid.columns", "grid.previousPage", "grid.nextPage"] as const) {
    expect(scope(id), id).toBe("tableTab");
  }
  for (const id of [
    "filters.toggle",
    "filters.add",
    "filters.remove",
    "filters.applyAll",
    "filters.applyAllOr",
    "filters.up",
    "filters.down",
    "filters.column",
    "filters.operator",
  ] as const) {
    expect(scope(id), id).toBe("filterBar");
  }
  expect(scope("font.increase")).toBe("global");
  expect(scope("font.decrease")).toBe("global");
  expect(scope("database.open")).toBe("global");
  expect(scope("editor.open")).toBe("global");
  expect(scope("workspace.reload")).toBe("global");
  expect(scope("workspace.previous")).toBe("global");
  expect(scope("workspace.next")).toBe("global");
  expect(scope("sidebar.toggle")).toBe("global");
  expect(scope("sidebar.search")).toBe("global");
  // Task 8: the connection list from anywhere (§5.5), a new connection (§5.3 ⌘N); Ctrl+F
  // searches the list on the connections screen only (the grid keeps its Filters key).
  expect(scope("connection.open")).toBe("global");
  expect(scope("connection.new")).toBe("global");
  expect(scope("connections.search")).toBe("connectionList");
  // Split view (#264): the panes' actions act from anywhere in the workspace.
  for (const id of ["pane.split", "pane.focusNext", "pane.focusPrevious"] as const) expect(scope(id), id).toBe("global");
  for (const a of KEYMAP_ACTIONS) expect(a.label, a.id).not.toBe("");
});

test("every default is valid and no two defaults conflict, on either platform", () => {
  for (const mac of [false, true]) {
    for (const a of KEYMAP_ACTIONS) {
      for (const spec of effectiveShortcuts(a.id, {}, mac)) {
        expect(isValidShortcut(spec), `${a.id} ${spec}`).toBe(true);
        expect(conflictFor(a.id, spec, {}, mac), `${a.id} ${spec}`).toBeNull();
      }
    }
  }
});

test("pane_actions_have_no_conflict (#264): the split view keys are free in every scope, on either platform", () => {
  for (const mac of [false, true]) {
    for (const id of ["pane.split", "pane.focusNext", "pane.focusPrevious"] as const) {
      expect(effectiveShortcuts(id, {}, mac), `${id} mac=${mac}`).toEqual([defaultShortcut(id, mac)]);
      // Global overlaps every scope: no other action of any scope may use the same keys.
      expect(conflictFor(id, defaultShortcut(id, mac), {}, mac), `${id} mac=${mac}`).toBeNull();
      // Nor would a focused grid keep them.
      expect(gridKeyFor(id, defaultShortcut(id, mac), mac), `${id} mac=${mac}`).toBe(false);
    }
    expect(defaultShortcut("pane.split", mac)).toBe("Mod+Shift+D");
    expect(defaultShortcut("pane.focusNext", mac)).toBe("F6");
    expect(defaultShortcut("pane.focusPrevious", mac)).toBe("Shift+F6");
  }
  // Mod+D (duplicate rows) stays apart from Mod+Shift+D.
  expect(conflictFor("grid.duplicateRows", "Mod+Shift+D", {}, false)).toBe("pane.split");
  expect(conflictFor("grid.duplicateRows", "Mod+D", {}, false)).toBeNull();
});

test("processes_open_key_is_free: Mod+. is no other action's key in any scope, nor a grid, editor or clipboard key, on either platform", () => {
  expect(KEYMAP_ACTIONS.find((a) => a.id === "processes.open")?.scope).toBe("global");
  for (const mac of [false, true]) {
    // ⌘. on macOS as TablePlus, Ctrl+. elsewhere: one default, no alternate.
    expect(effectiveShortcuts("processes.open", {}, mac), `mac=${mac}`).toEqual(["Mod+."]);
    // Global overlaps every scope (the SQL editor, a table or SQL tab, the filter bar, the connection list).
    expect(conflictFor("processes.open", "Mod+.", {}, mac), `mac=${mac}`).toBeNull();
    // Neither Glide (a focused grid), CodeMirror (the SQL editor) nor the clipboard uses it.
    expect(gridKeyFor("processes.open", "Mod+.", mac), `mac=${mac}`).toBe(false);
    expect(editorKeyFor("processes.open", "Mod+.", mac), `mac=${mac}`).toBe(false);
    expect(builtinKeyFor("processes.open", "Mod+.", mac), `mac=${mac}`).toBeNull();
    // Shift+. is another key: Mod+Shift+. stays free for the user.
    expect(conflictFor("query.new", "Mod+Shift+.", {}, mac), `mac=${mac}`).toBeNull();
    expect(conflictFor("query.new", "Mod+.", {}, mac), `mac=${mac}`).toBe("processes.open");
  }
  const period = new KeyboardEvent("keydown", { key: ".", code: "Period", ctrlKey: true });
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  expect(matchShortcut(period, "Mod+.")).toBe(true);
});

test("hidden_actions: an action whose feature no engine offers is not listed, and still reserves its keys", () => {
  // The Process List is off for every engine of this build (capabilities.processes).
  expect(actionCapability("processes.open")).toBe("processes");
  expect(isActionListed("processes.open", () => false)).toBe(false);
  expect(isActionListed("processes.open", (cap) => cap === "processes")).toBe(true);
  // The documents view switch (#738) is behind the MongoDB flag's capability. These are the only
  // actions behind a capability: every other one is listed whatever is offered.
  expect(actionCapability("documents.cycleView")).toBe("documents");
  expect(KEYMAP_ACTIONS.filter((a) => actionCapability(a.id) !== null).map((a) => a.id)).toEqual([
    "processes.open",
    "documents.cycleView",
  ]);
  expect(KEYMAP_ACTIONS.filter((a) => !isActionListed(a.id, () => false)).map((a) => a.id)).toEqual([
    "processes.open",
    "documents.cycleView",
  ]);
  // Hidden, it keeps Mod+.: a binding made now would collide with it once the feature ships.
  for (const mac of [false, true]) {
    expect(conflictFor("history.toggle", "Mod+.", {}, mac), `mac=${mac}`).toBe("processes.open");
    expect(conflictAnywhere("history.toggle", "Mod+.", {}), `mac=${mac}`).toBe("processes.open");
  }
});

test("documents.cycleView (#738): Alt+V, Mod+Alt+V on macOS, in the table tab scope, conflicting with nothing", () => {
  expect(KEYMAP_ACTIONS.find((a) => a.id === "documents.cycleView")?.scope).toBe("tableTab");
  expect(effectiveShortcuts("documents.cycleView", {}, false)).toEqual(["Alt+V"]);
  expect(effectiveShortcuts("documents.cycleView", {}, true)).toEqual(["Mod+Alt+V"]);
  for (const mac of [false, true]) {
    const [spec] = effectiveShortcuts("documents.cycleView", {}, mac);
    expect(conflictFor("documents.cycleView", spec, {}, mac), `mac=${mac}`).toBeNull();
    expect(builtinKeyFor("documents.cycleView", spec, mac), `mac=${mac}`).toBeNull();
    expect(editorKeyFor("documents.cycleView", spec, mac), `mac=${mac}`).toBe(false);
  }
  // Hidden while MongoDB is off, but its keys stay reserved.
  expect(conflictFor("tab.next", "Alt+V", {}, false)).toBe("documents.cycleView");
});

test("shift_f6_is_valid (#264): Shift with a function key is a shortcut, and F6 / Shift+F6 match", () => {
  expect(isValidShortcut("Shift+F6")).toBe(true);
  expect(isValidShortcut("F6")).toBe(true);
  const ev = (shiftKey: boolean) => new KeyboardEvent("keydown", { key: "F6", code: "F6", shiftKey });
  expect(matchShortcut(ev(false), "F6")).toBe(true);
  expect(matchShortcut(ev(true), "F6")).toBe(false);
  expect(matchShortcut(ev(true), "Shift+F6")).toBe(true);
});

test("workspace_shortcuts_cycle: the workspace actions also answer to Mod+Shift+PageUp / PageDown", () => {
  expect(effectiveShortcuts("workspace.previous", {})).toEqual(["Mod+Shift+[", "Mod+Shift+PageUp"]);
  expect(effectiveShortcuts("workspace.next", {})).toEqual(["Mod+Shift+]", "Mod+Shift+PageDown"]);
  // A custom combination replaces the default and its alternates.
  expect(effectiveShortcuts("workspace.next", { "workspace.next": "Alt+N" })).toEqual(["Alt+N"]);
  // An alternate is taken like a default: nothing else may use it.
  expect(conflictFor("query.new", "Mod+Shift+PageUp", {}, false)).toBe("workspace.previous");
  expect(conflictFor("query.new", "Mod+Shift+PageUp", { "workspace.previous": "Alt+P" }, false)).toBeNull();
});

test("ctrl_brackets_and_pageup_cycle_tabs: the tab actions also answer to Mod+[ / ] and Mod+PageUp / PageDown", () => {
  expect(effectiveShortcuts("tab.previous", {})).toEqual(["Ctrl+Shift+Tab", "Mod+[", "Mod+PageUp"]);
  expect(effectiveShortcuts("tab.next", {})).toEqual(["Ctrl+Tab", "Mod+]", "Mod+PageDown"]);
  expect(alternateShortcuts("tab.next", {})).toEqual(["Mod+]", "Mod+PageDown"]);
  // A custom combination replaces the alternates as well.
  expect(alternateShortcuts("tab.next", { "tab.next": "Alt+N" })).toEqual([]);
  expect(alternateShortcuts("tab.next", { "tab.next": "nonsense" })).toEqual(["Mod+]", "Mod+PageDown"]);
  // Without Shift, Mod+[ is not the previous workspace (Mod+Shift+[).
  expect(conflictFor("workspace.previous", "Mod+Shift+[", {}, false)).toBeNull();
  expect(conflictFor("query.new", "Mod+[", {}, false)).toBe("tab.previous");
});

test("no_shortcut: useAction on an empty entry binds nothing and does not throw (#432)", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "workspace.next": "" } } });
  const handler = vi.fn();
  const { result } = renderHook(() => ({ keys: useEffectiveShortcuts("workspace.next"), key: useEffectiveShortcut("workspace.next") }));
  renderHook(() => useAction("workspace.next", handler));
  const press = (init: KeyboardEventInit) => window.dispatchEvent(new KeyboardEvent("keydown", init));
  press({ code: "BracketRight", ctrlKey: true, shiftKey: true });
  press({ code: "PageDown", ctrlKey: true, shiftKey: true });
  press({ key: "" });
  expect(handler).not.toHaveBeenCalled();
  expect(result.current).toEqual({ keys: [], key: "" });
});

test("useAction binds every effective combination of an action", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  const handler = vi.fn();
  renderHook(() => useAction("workspace.next", handler));
  const press = (init: KeyboardEventInit) => window.dispatchEvent(new KeyboardEvent("keydown", init));
  press({ code: "BracketRight", ctrlKey: true, shiftKey: true });
  press({ code: "PageDown", ctrlKey: true, shiftKey: true });
  expect(handler).toHaveBeenCalledTimes(2);
  act(() =>
    useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "workspace.next": "Alt+N" } } }),
  );
  press({ code: "PageDown", ctrlKey: true, shiftKey: true });
  expect(handler).toHaveBeenCalledTimes(2);
  press({ code: "KeyN", altKey: true });
  expect(handler).toHaveBeenCalledTimes(3);
});

test("the grammar accepts canonical ASCII specs", () => {
  for (const ok of [
    "Mod+K",
    "Ctrl+Shift+Tab",
    "Shift+Mod+F",
    "Meta+Alt+Ctrl+Shift+Z",
    "Mod+,",
    "Mod+.",
    "Mod+/",
    "Mod+;",
    "Mod+-",
    "Mod+=",
    "Mod+[",
    "Mod+]",
    "Mod+\\",
    "Mod+`",
    "Alt+1",
    "Ctrl+0",
    "Mod+Enter",
    "Alt+Tab",
    "Ctrl+Escape",
    "Ctrl+Space",
    "Mod+Backspace",
    "Mod+Delete",
    "Alt+ArrowUp",
    "Alt+ArrowDown",
    "Alt+ArrowLeft",
    "Alt+ArrowRight",
    "Ctrl+PageUp",
    "Mod+Shift+PageDown",
    "Mod+NumpadAdd",
    "Mod+NumpadSubtract",
    "F5",
    "F12",
    "Shift+F1",
  ]) {
    expect(isValidShortcut(ok), ok).toBe(true);
  }
});

test("the grammar rejects everything else", () => {
  for (const bad of [
    "",
    "K",
    "Enter",
    "1",
    "Mod",
    "Mod+",
    "+K",
    "Mod++",
    "Mod+k",
    "mod+K",
    "Cmd+K",
    "Mod+Mod+K",
    "Ctrl+Shift+Shift+K",
    "Mod-Enter",
    "Mod+KK",
    "Mod+F13",
    "Mod+F0",
    "F",
    "Mod+Home",
    "Mod+é",
    "Mod+ K",
    "Mod+K ",
    "Mod+<",
    "Mod+'",
    `Mod+"`,
    "Ctrl+Meta+Alt+Shift+Mod+ArrowRight+",
    `${"Ctrl+".repeat(6)}K`,
  ]) {
    expect(isValidShortcut(bad), JSON.stringify(bad)).toBe(false);
  }
  // 33 characters, otherwise valid shape.
  expect(isValidShortcut("Meta+Ctrl+Alt+Shift+Mod+Backspace")).toBe(false);
  expect(isValidShortcut("Meta+Ctrl+Alt+Shift+Mod+ArrowUp")).toBe(true);
});

test("Shift alone is not a modifier, except on a function key", () => {
  for (const bad of ["Shift+K", "Shift+Tab", "Shift+1", "Shift+Enter", "Shift+/", "Shift+ArrowUp", "Shift+PageUp", "PageDown", "NumpadAdd", "Shift+NumpadSubtract"]) {
    expect(isValidShortcut(bad), bad).toBe(false);
  }
  for (const ok of ["Shift+F5", "Mod+Shift+K", "Ctrl+Shift+Tab", "Alt+Shift+1", "Meta+Shift+Enter"]) {
    expect(isValidShortcut(ok), ok).toBe(true);
  }
  for (const spec of Object.values(DEFAULT_KEYMAP)) expect(isValidShortcut(spec), spec).toBe(true);
});

test("every grammar key is matched by matchShortcut", () => {
  const ev = (code: string, mods: Partial<KeyboardEvent> = {}) =>
    new KeyboardEvent("keydown", { code, ctrlKey: true, ...mods });
  expect(matchShortcut(ev("Backslash"), "Ctrl+\\")).toBe(true);
  expect(matchShortcut(ev("Backquote"), "Ctrl+`")).toBe(true);
  expect(matchShortcut(ev("Backspace"), "Ctrl+Backspace")).toBe(true);
  expect(matchShortcut(ev("Delete"), "Ctrl+Delete")).toBe(true);
  expect(matchShortcut(ev("Space"), "Ctrl+Space")).toBe(true);
  expect(matchShortcut(ev("F5", { ctrlKey: false }), "F5")).toBe(true);
  expect(matchShortcut(ev("ArrowLeft", { ctrlKey: false, altKey: true }), "Alt+ArrowLeft")).toBe(true);
  expect(matchShortcut(ev("Digit2", { ctrlKey: false, altKey: true }), "Alt+2")).toBe(true);
  expect(matchShortcut(ev("PageUp"), "Ctrl+PageUp")).toBe(true);
  expect(matchShortcut(ev("PageDown", { shiftKey: true }), "Ctrl+Shift+PageDown")).toBe(true);
  expect(matchShortcut(ev("NumpadAdd"), "Ctrl+NumpadAdd")).toBe(true);
  expect(matchShortcut(ev("NumpadSubtract"), "Ctrl+NumpadSubtract")).toBe(true);
  // The numpad's + is not the main row's = key, and the other way round.
  expect(matchShortcut(ev("NumpadAdd"), "Ctrl+=")).toBe(false);
  expect(matchShortcut(ev("Equal"), "Ctrl+NumpadAdd")).toBe(false);
});

test("effectiveShortcut takes a valid override and falls back on unknown or invalid entries", () => {
  expect(effectiveShortcut("query.new", {})).toBe("Mod+T");
  expect(effectiveShortcut("query.new", { "query.new": "Mod+Shift+N" })).toBe("Mod+Shift+N");
  expect(effectiveShortcut("query.new", { "query.new": "Mod-N" })).toBe("Mod+T");
  expect(effectiveShortcut("query.new", { "query.new": "" })).toBe(""); // no shortcut (#432), not the default
  expect(effectiveShortcut("query.new", { "query.newer": "Mod+N" })).toBe("Mod+T");
  expect(effectiveShortcut("query.new", { "query.new": 42 } as unknown as Record<string, string>)).toBe("Mod+T");
  // An inherited property is not an override.
  expect(effectiveShortcut("query.new", Object.create({ "query.new": "Mod+N" }))).toBe("Mod+T");
});

test("single_alternate_entry: an entry lists the action's combinations, main one first, separated by spaces (#156)", () => {
  expect(keymapEntrySpecs("Mod+K")).toEqual(["Mod+K"]);
  expect(keymapEntrySpecs("Ctrl+Tab Mod+J Mod+PageDown")).toEqual(["Ctrl+Tab", "Mod+J", "Mod+PageDown"]);
  for (const bad of [" ", "Mod+K ", " Mod+K", "Mod+K  Mod+J", "Mod+K Mod-J", "Mod+K,Mod+J", "Mod+J Mod+J", "Mod+Shift+J Shift+Mod+J", 42, null]) {
    expect(keymapEntrySpecs(bad), JSON.stringify(bad)).toBeNull();
  }
  const fkeys = (n: number) => Array.from({ length: n }, (_, i) => `F${i + 1}`).join(" ");
  expect(keymapEntrySpecs(fkeys(KEYMAP_COMBOS_MAX))).toHaveLength(KEYMAP_COMBOS_MAX);
  expect(keymapEntrySpecs(fkeys(KEYMAP_COMBOS_MAX + 1))).toBeNull();
  // Every action's defaults fit in one entry.
  for (const a of KEYMAP_ACTIONS) {
    for (const mac of [false, true]) {
      expect(effectiveShortcuts(a.id, {}, mac).length, a.id).toBeLessThanOrEqual(KEYMAP_COMBOS_MAX);
    }
  }
});

test("single_alternate_entry: the effective combinations are the entry's list; a single spec still replaces them all", () => {
  const keymap = { "tab.next": "Ctrl+Tab Mod+J Mod+PageDown" };
  expect(effectiveShortcuts("tab.next", keymap, false)).toEqual(["Ctrl+Tab", "Mod+J", "Mod+PageDown"]);
  expect(effectiveShortcut("tab.next", keymap, false)).toBe("Ctrl+Tab");
  expect(alternateShortcuts("tab.next", keymap, false)).toEqual(["Mod+J", "Mod+PageDown"]);
  expect(effectiveShortcuts("tab.next", { "tab.next": "Alt+N" }, false)).toEqual(["Alt+N"]);
  expect(alternateShortcuts("tab.next", { "tab.next": "Alt+N" }, false)).toEqual([]);
  // A bad list falls back on the defaults, as a bad spec does.
  expect(effectiveShortcuts("tab.next", { "tab.next": "Ctrl+Tab Mod-J" }, false)).toEqual(["Ctrl+Tab", "Mod+]", "Mod+PageDown"]);
});

test("single_alternate_rebind: withCombination changes one combination and keeps the others (#156)", () => {
  // An alternate: the main combination and the other alternate stay.
  expect(withCombination({}, "tab.next", 1, "Mod+J", false)).toEqual({ "tab.next": "Ctrl+Tab Mod+J Mod+PageDown" });
  // The main one, on top of an edited alternate.
  expect(withCombination({ "tab.next": "Ctrl+Tab Mod+J Mod+PageDown" }, "tab.next", 0, "Alt+N", false)).toEqual({
    "tab.next": "Alt+N Mod+J Mod+PageDown",
  });
  // Back to the defaults (spelled either way): the entry goes.
  expect(withCombination({ "tab.next": "Ctrl+Tab Mod+J Mod+PageDown", "query.new": "Mod+N" }, "tab.next", 1, "Ctrl+]", false)).toEqual(
    { "query.new": "Mod+N" },
  );
  // A one-combination action: the entry is that combination, as before.
  expect(withCombination({}, "query.new", 0, "Mod+Shift+N", false)).toEqual({ "query.new": "Mod+Shift+N" });
  expect(withCombination({ "query.new": "Mod+Shift+N" }, "query.new", 0, "Mod+T", false)).toEqual({});
  // An entry saved before #156 (one combination for all) is edited as the list it shows.
  expect(withCombination({ "tab.next": "Alt+N" }, "tab.next", 0, "Alt+M", false)).toEqual({ "tab.next": "Alt+M" });
});

test("isKeymapActionId knows the registry ids only", () => {
  expect(isKeymapActionId("editor.format")).toBe(true);
  expect(isKeymapActionId("connection.edit")).toBe(false);
  expect(isKeymapActionId("toString")).toBe(false);
});

test("the connection list's search shares Ctrl+F with the grid's filters, never with a global key", () => {
  expect(conflictFor("connections.search", "Mod+F", {}, false)).toBeNull();
  expect(conflictFor("grid.filters", "Mod+F", {}, false)).toBeNull();
  expect(conflictFor("connections.search", "Mod+K", {}, false)).toBe("database.open");
  expect(conflictFor("connection.new", "Mod+F", {}, false)).toBe("grid.filters");
});

test("a global combination conflicts with every scope", () => {
  // Mod+K opens a database (global).
  expect(conflictFor("grid.rowDetails", "Mod+K", {}, false)).toBe("database.open");
  expect(conflictFor("query.save", "Mod+K", {}, false)).toBe("database.open");
  expect(conflictFor("editor.run", "Mod+K", {}, false)).toBe("database.open");
  // ...and a global action takes nothing any scope already uses.
  expect(conflictFor("database.open", "Mod+I", {}, false)).toBe("editor.format");
  expect(conflictFor("database.open", "Ctrl+Space", {}, false)).toBe("grid.rowDetails");
  expect(conflictFor("database.open", "Mod+D", {}, false)).toBe("grid.duplicateRows");
  expect(conflictFor("database.open", "Mod+Enter", {}, false)).toBe("editor.run");
  expect(conflictFor("database.open", "Mod+T", {}, false)).toBe("query.new");
});

test("query tabs and table tabs never conflict with each other", () => {
  expect(conflictFor("query.save", "Mod+S", {}, false)).toBeNull();
  expect(conflictFor("grid.commit", "Mod+S", {}, false)).toBeNull();
  expect(conflictFor("query.save", "Alt+1", {}, false)).toBeNull();
  expect(conflictFor("grid.viewData", "Mod+Enter", {}, false)).toBeNull();
});

test("the same scope conflicts with itself", () => {
  expect(conflictFor("grid.viewData", "Alt+2", {}, false)).toBe("grid.viewStructure");
  expect(conflictFor("history.toggle", "Mod+S", {}, false)).toBe("query.save");
  expect(conflictFor("editor.runAll", "Mod+Enter", {}, false)).toBe("editor.run");
});

test("the editor conflicts with its query tab both ways (ruling B-R1), not with table tabs", () => {
  expect(conflictFor("editor.format", "Mod+S", {}, false)).toBe("query.save");
  expect(conflictFor("query.save", "Mod+Enter", {}, false)).toBe("editor.run");
  expect(conflictFor("editor.format", "Mod+I", {}, false)).toBeNull();
  expect(conflictFor("grid.rowDetails", "Mod+/", {}, false)).toBeNull();
  // Completion is Ctrl+Space in the editor (editor.complete, #90) and Ctrl+Space shows the
  // row details in a table tab (spec §5.3): never active together.
  expect(conflictFor("editor.complete", "Ctrl+Space", {}, false)).toBeNull();
  expect(conflictFor("grid.rowDetails", "Ctrl+Space", {}, false)).toBeNull();
  expect(conflictFor("editor.format", "Ctrl+Space", {}, false)).toBe("editor.complete");
  // Mod+I is + Row in a table tab (Task 6), still free for the editor's Beautify.
  expect(conflictFor("grid.rowDetails", "Mod+I", {}, false)).toBe("grid.addRow");
  // #90: Mod+Shift+F formats in the editor (which shadows the sidebar search there) and
  // searches the sidebar elsewhere: a declared pair, no conflict either way.
  expect(conflictFor("editor.format", "Mod+Shift+F", {}, false)).toBeNull();
  // The pair covers the editor's Beautify only: Mod+I is still + Row in a table tab.
  expect(conflictFor("sidebar.search", "Mod+I", {}, false)).toBe("grid.addRow");
  // Other actions still refuse it: the editor's own (Beautify has it), the rest the search's.
  expect(conflictFor("editor.run", "Mod+Shift+F", {}, false)).toBe("editor.format");
  expect(conflictFor("grid.commit", "Mod+Shift+F", {}, false)).toBe("sidebar.search");
});

test("results_grid_actions_conflict_with_query_tab (#141): grid keys the SQL results grid reads conflict with the SQL tab's", () => {
  // The read-only results grid of a SQL tab reads these grid actions too (DataGrid's keydown
  // and Glide's activateCell): the parity test in DataGrid.test.tsx pins the list.
  expect(actionsAlsoIn("queryTab")).toEqual(["grid.rowDetails", "grid.setValue", "grid.copyCells"]);
  const commitMoved = { "grid.commit": "Alt+S" };
  for (const id of ["grid.rowDetails", "grid.setValue", "grid.copyCells"] as const) {
    expect(conflictFor(id, "Mod+S", commitMoved, false), id).toBe("query.save");
    expect(conflictFor(id, "Mod+S", commitMoved, true), id).toBe("query.save");
  }
  // And the other way: query.save on one of their keys.
  expect(conflictFor("query.save", "Ctrl+Space", {}, false)).toBe("grid.rowDetails");
  expect(conflictFor("query.save", "Alt+Enter", {}, false)).toBe("grid.setValue");
  expect(conflictFor("query.save", "Mod+Shift+C", {}, false)).toBe("grid.copyCells");
  expect(conflictFor("query.save", "Alt+Enter", { "grid.setValue": "Alt+E" }, false)).toBeNull();
  // Ctrl+Space stays the editor's completion in the SQL tab once the row details move off it.
  expect(conflictFor("query.save", "Ctrl+Space", { "grid.rowDetails": "Alt+D" }, false)).toBe("editor.complete");
  // Grid actions of the table tab only still share keys with the SQL tab.
  expect(conflictFor("query.save", "Mod+D", {}, false)).toBeNull();
  expect(conflictFor("query.save", "Mod+Backspace", {}, false)).toBeNull();
  expect(conflictFor("grid.duplicateRows", "Mod+S", commitMoved, false)).toBeNull();
  expect(conflictFor("grid.commit", "Mod+S", {}, false)).toBeNull();
  // The editor's keys never reach the grid, nor the grid's the editor.
  expect(conflictFor("grid.rowDetails", "Ctrl+Space", {}, false)).toBeNull();
  expect(conflictFor("editor.complete", "Ctrl+Space", {}, false)).toBeNull();
  expect(conflictFor("editor.run", "Mod+Shift+C", {}, false)).toBeNull();
  expect(conflictFor("grid.setValue", "Mod+Enter", {}, false)).toBeNull();
});

test("grid_keys (#149): Glide's own keys are refused to the actions a focused grid would hide them from", () => {
  for (const mac of [false, true]) {
    // Global, table tab and SQL tab actions listening after the grid: select all, scroll to
    // the cell, the Ctrl / Alt / Ctrl+Shift arrows, and Escape with any modifier.
    for (const id of ["query.save", "grid.commit", "query.new", "palette.all", "grid.setValue"] as const) {
      for (const spec of ["Mod+A", "Mod+Enter", "Mod+ArrowUp", "Mod+Shift+ArrowLeft", "Alt+ArrowDown", "Ctrl+Alt+Escape"]) {
        expect(gridKeyFor(id, spec, mac), `${id} ${spec} mac=${mac}`).toBe(true);
      }
      expect(gridKeyFor(id, "Mod+Shift+A", mac), id).toBe(false);
      expect(gridKeyFor(id, "Alt+Enter", mac), id).toBe(false);
    }
    // Scopes the focus is never in while a grid has it.
    for (const id of ["editor.run", "filters.add", "connections.search"] as const) {
      expect(gridKeyFor(id, "Mod+A", mac), id).toBe(false);
    }
  }
  // Mod is Cmd on macOS: Ctrl+A is free there, Meta+A on Linux.
  expect(gridKeyFor("query.save", "Ctrl+A", true)).toBe(false);
  expect(gridKeyFor("query.save", "Meta+A", false)).toBe(false);
  expect(gridKeyAnywhere("query.save", "Ctrl+A")).toBe(true);
  expect(gridKeyAnywhere("query.save", "Meta+A")).toBe(true);
  expect(gridKeyAnywhere("query.save", "Mod+Shift+A")).toBe(false);
  expect(gridKeyFor("query.save", "Mod-A", false)).toBe(false);
  // The actions that read their keys before Glide's: DataGrid's keydown, or capture phase.
  const free = KEYMAP_ACTIONS.filter(
    (a) => ["global", "tableTab", "queryTab"].includes(a.scope) && !gridKeyFor(a.id, "Mod+A", false),
  ).map((a) => a.id);
  expect(free).toEqual([
    "grid.rowDetails",
    "grid.viewData",
    "grid.viewStructure",
    "grid.viewIndex",
    "nav.back",
    "nav.forward",
    "grid.copyCells",
    "grid.duplicateRows",
    "grid.deleteRows",
    "grid.columns",
    "grid.previousPage",
    "grid.nextPage",
    "tab.reload",
    "documents.cycleView",
  ]);
  // No default is a grid key for its action (Back is Alt+←, Previous page Ctrl+←).
  for (const mac of [false, true]) {
    for (const a of KEYMAP_ACTIONS) {
      for (const spec of effectiveShortcuts(a.id, {}, mac)) expect(gridKeyFor(a.id, spec, mac), `${a.id} ${spec}`).toBe(false);
    }
  }
});

test("editor_keys (#41): CodeMirror's own keys are refused to the actions that act in the SQL editor", () => {
  for (const mac of [false, true]) {
    // The editor's actions (its keymap runs first and wins) and the global and SQL tab ones
    // (their window listener acts after CodeMirror's): find, undo, select next occurrence.
    for (const id of ["editor.run", "editor.complete", "query.save", "query.new", "tab.next"] as const) {
      for (const spec of ["Mod+F", "Mod+Z", "Mod+D", "F3", "Mod+Shift+\\"]) {
        expect(editorKeyFor(id, spec, mac), `${id} ${spec} mac=${mac}`).toBe(true);
      }
      // Keys the editor gave up to the app's (spec §5.5) or never had.
      for (const spec of ["Mod+Enter", "Mod+I", "Mod+/", "Mod+[", "Mod+Shift+K", "Ctrl+Space", "Mod+J"]) {
        expect(editorKeyFor(id, spec, mac), `${id} ${spec} mac=${mac}`).toBe(false);
      }
    }
    // Scopes never active in the editor, and Back / Forward, which skip the keys typed there.
    for (const id of ["grid.commit", "grid.filters", "filters.add", "connections.search", "nav.back"] as const) {
      expect(editorKeyFor(id, "Mod+F", mac), id).toBe(false);
    }
  }
  expect(SKIP_IN_EDITOR_ACTIONS).toEqual(["nav.back", "nav.forward"]);
  // Per platform: CodeMirror's macOS keymap has Emacs moves on Ctrl, its Linux one Alt+L.
  expect(editorKeyFor("query.save", "Ctrl+B", true)).toBe(true);
  expect(editorKeyFor("query.save", "Ctrl+B", false)).toBe(false);
  expect(editorKeyFor("query.save", "Alt+L", false)).toBe(true);
  expect(editorKeyFor("query.save", "Alt+L", true)).toBe(false);
  // Ctrl+Shift+[ / ] (CodeMirror's fold keys off macOS) are the workspace keys: dropped.
  expect(editorKeyFor("query.save", "Mod+Shift+[", false)).toBe(false);
  expect(editorKeyFor("query.save", "Mod-F", false)).toBe(false);
});

test("builtin_keys (#41): the clipboard keys are refused to every action; grid before editor", () => {
  for (const mac of [false, true]) {
    for (const a of KEYMAP_ACTIONS) {
      for (const spec of ["Mod+C", "Mod+X", "Mod+V"]) expect(builtinKeyFor(a.id, spec, mac), `${a.id} ${spec}`).toBe("clipboard");
      expect(builtinKeyFor(a.id, "Mod+Shift+C", mac) === "clipboard", a.id).toBe(false);
    }
  }
  // Mod is Cmd on macOS: Ctrl+C copies on Linux only, so it is refused (the keymap may move).
  expect(builtinKeyFor("grid.commit", "Ctrl+C", true)).toBeNull();
  expect(builtinKeyAnywhere("grid.commit", "Ctrl+C")).toBe("clipboard");
  expect(builtinKeyFor("query.save", "Mod+A", false)).toBe("grid");
  expect(builtinKeyFor("editor.run", "Mod+A", false)).toBe("editor");
  expect(builtinKeyFor("editor.run", "Mod+F", false)).toBe("editor");
  expect(builtinKeyFor("grid.filters", "Mod+F", false)).toBeNull();
  expect(builtinKeyAnywhere("query.save", "Ctrl+B")).toBe("editor");
  expect(builtinKeyAnywhere("query.save", "Mod+J")).toBeNull();
  expect(builtinKeyAnywhere("query.save", "Cmd+C")).toBeNull();
  // No default is a built-in key for its action, on either platform, checked on both (the
  // recorder refuses with builtinKeyAnywhere, so Reset or a default re-recorded never is).
  for (const mac of [false, true]) {
    for (const a of KEYMAP_ACTIONS) {
      for (const spec of effectiveShortcuts(a.id, {}, mac)) {
        for (const on of [false, true]) expect(builtinKeyFor(a.id, spec, on), `${a.id} ${spec} mac=${mac} on mac=${on}`).toBeNull();
      }
    }
  }
});

test("Mod is resolved per platform: Mod+K is Ctrl+K on Linux, not on macOS", () => {
  expect(conflictFor("grid.rowDetails", "Ctrl+K", {}, false)).toBe("database.open");
  expect(conflictFor("grid.rowDetails", "Ctrl+K", {}, true)).toBeNull();
  expect(conflictFor("grid.rowDetails", "Meta+K", {}, true)).toBe("database.open");
  expect(conflictFor("grid.rowDetails", "Meta+K", {}, false)).toBeNull();
  // Modifier order does not matter.
  expect(conflictFor("editor.format", "Shift+Mod+Enter", {}, false)).toBe("editor.runAll");
});

test("conflicts use the effective combinations and ignore the action itself", () => {
  const keymap = { "database.open": "Mod+Shift+K" };
  expect(conflictFor("grid.rowDetails", "Mod+K", keymap, false)).toBeNull();
  expect(conflictFor("grid.rowDetails", "Mod+Shift+K", keymap, false)).toBe("database.open");
  expect(conflictFor("database.open", "Mod+K", {}, false)).toBeNull();
  // An invalid override falls back to the default, which still counts.
  expect(conflictFor("grid.rowDetails", "Mod+K", { "database.open": "bad" }, false)).toBe("database.open");
});

test("conflictAnywhere refuses a combination that conflicts on macOS or on Linux/Windows", () => {
  // Meta+T is free on Linux but is Mod+T (New query) on macOS.
  expect(conflictFor("database.open", "Meta+T", {}, false)).toBeNull();
  expect(conflictAnywhere("database.open", "Meta+T", {})).toBe("query.new");
  // Ctrl+K is free on macOS but is Mod+K (open a database) on Linux.
  expect(conflictFor("grid.rowDetails", "Ctrl+K", {}, true)).toBeNull();
  expect(conflictAnywhere("grid.rowDetails", "Ctrl+K", {})).toBe("database.open");
  // Free on both platforms.
  expect(conflictAnywhere("database.open", "Mod+Shift+J", {})).toBeNull();
  expect(conflictAnywhere("database.open", "Mod+K", {})).toBeNull();
});

test("an invalid combination has no conflict to report", () => {
  expect(conflictFor("grid.rowDetails", "Mod-K", {}, false)).toBeNull();
});

test("useEffectiveShortcut follows the settings' keymap", () => {
  const { result } = renderHook(() => useEffectiveShortcut("grid.commit"));
  expect(result.current).toBe("Mod+S");
  act(() =>
    useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "grid.commit": "Mod+Enter" } } }),
  );
  expect(result.current).toBe("Mod+Enter");
});

afterEach(() => {
  vi.restoreAllMocks();
});

test("useAction binds the effective combination: a custom one replaces the default", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  const handler = vi.fn();
  renderHook(() => useAction("database.open", handler));
  const press = (init: KeyboardEventInit) => window.dispatchEvent(new KeyboardEvent("keydown", init));
  press({ code: "KeyK", ctrlKey: true });
  expect(handler).toHaveBeenCalledTimes(1);
  act(() =>
    useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "database.open": "Alt+Space" } } }),
  );
  press({ code: "KeyK", ctrlKey: true });
  expect(handler).toHaveBeenCalledTimes(1);
  press({ code: "Space", altKey: true });
  expect(handler).toHaveBeenCalledTimes(2);
});

test("view_switch_alternates: Data / Structure also answer to ⌘⌥[ / ] on macOS only, Alt+1 / Alt+2 everywhere", () => {
  expect(effectiveShortcuts("grid.viewData", {}, true)).toEqual(["Alt+1", "Mod+Alt+["]);
  expect(effectiveShortcuts("grid.viewStructure", {}, true)).toEqual(["Alt+2", "Mod+Alt+]"]);
  // Off macOS Ctrl+Alt is AltGr (#102): no alternate.
  expect(effectiveShortcuts("grid.viewData", {}, false)).toEqual(["Alt+1"]);
  expect(effectiveShortcuts("grid.viewStructure", {}, false)).toEqual(["Alt+2"]);
  // #103: Index is Alt+3 on every platform (no third bracket key for ⌘⌥).
  expect(effectiveShortcuts("grid.viewIndex", {}, false)).toEqual(["Alt+3"]);
  expect(effectiveShortcuts("grid.viewIndex", {}, true)).toEqual(["Alt+3"]);
  expect(effectiveShortcuts("grid.viewData", { "grid.viewData": "Alt+D" }, true)).toEqual(["Alt+D"]);
  // Not the tab keys (Mod+[ / ]) nor the workspace keys (Mod+Shift+[ / ]).
  expect(conflictFor("grid.viewData", "Mod+Alt+[", {}, true)).toBeNull();
  expect(conflictFor("tab.previous", "Mod+Alt+[", {}, true)).toBe("grid.viewData");
  expect(conflictFor("tab.previous", "Mod+Alt+[", {}, false)).toBeNull();
});

test("no Ctrl+Alt default off macOS, where Ctrl+Alt is AltGr; ⌘⌥ stays on macOS (#102)", () => {
  const ctrlAlt = (spec: string, mac: boolean) => {
    const mods = spec.split("+").slice(0, -1).map((m) => (m === "Mod" ? (mac ? "Meta" : "Ctrl") : m));
    return mods.includes("Ctrl") && mods.includes("Alt");
  };
  for (const a of KEYMAP_ACTIONS) {
    for (const spec of effectiveShortcuts(a.id, {}, false)) expect(ctrlAlt(spec, false), `${a.id} ${spec}`).toBe(false);
  }
  expect(defaultShortcut("grid.columns", false)).toBe("Alt+F");
  expect(defaultShortcut("grid.columns", true)).toBe("Mod+Alt+F");
  expect(effectiveShortcut("grid.columns", {}, true)).toBe("Mod+Alt+F");
  expect(effectiveShortcut("grid.columns", { "grid.columns": "Alt+C" }, true)).toBe("Alt+C");
  // The Settings check holds across platforms: Alt+F recorded on macOS is Columns' elsewhere.
  expect(conflictAnywhere("grid.filters", "Alt+F", {})).toBe("grid.columns");
});

test("filter_bar_scope: the bar's keys shadow the table tab's inside the bar, never the editor's", () => {
  // Same keys, never both active: Mod+I adds a filter row in the bar, a table row elsewhere.
  expect(conflictFor("filters.add", "Mod+I", {}, false)).toBeNull();
  expect(conflictFor("grid.addRow", "Mod+I", {}, false)).toBeNull();
  // The editor (query tabs) runs with Mod+Enter / Mod+Shift+Enter; the bar applies with them.
  expect(conflictFor("filters.applyAll", "Mod+Enter", {}, false)).toBeNull();
  expect(conflictFor("editor.run", "Mod+Enter", {}, false)).toBeNull();
  // Inside the bar its own actions conflict with each other, and global keys win everywhere.
  expect(conflictFor("filters.add", "Mod+B", {}, false)).toBe("filters.toggle");
  expect(conflictFor("filters.toggle", "Mod+K", {}, false)).toBe("database.open");
  expect(conflictFor("database.open", "Mod+Shift+I", {}, false)).toBe("filters.remove");
  // Page keys: Mod+← / Mod+→ only in the grid (a text field keeps its word moves).
  expect(conflictFor("grid.columns", "Mod+ArrowLeft", {}, false)).toBe("grid.previousPage");
});

test("filter_row_keys: Up / Down and the column / operator jumps (#103), ⌘← / ⌘→ on macOS only", () => {
  expect(defaultShortcut("filters.up", false)).toBe("Mod+ArrowUp");
  expect(defaultShortcut("filters.down", true)).toBe("Mod+ArrowDown");
  // Off macOS Ctrl+← / Ctrl+→ are word moves in the value field: Alt+C / Alt+O instead.
  expect(defaultShortcut("filters.column", false)).toBe("Alt+C");
  expect(defaultShortcut("filters.operator", false)).toBe("Alt+O");
  expect(defaultShortcut("filters.column", true)).toBe("Mod+ArrowLeft");
  expect(defaultShortcut("filters.operator", true)).toBe("Mod+ArrowRight");
  // In the bar they shadow the grid's page keys (macOS), which only act in the grid.
  expect(conflictFor("filters.column", "Mod+ArrowLeft", {}, true)).toBeNull();
  expect(conflictFor("filters.up", "Mod+ArrowDown", {}, false)).toBe("filters.down");
});

/** An element inside a focus region (`data-shortcut-scope`), attached to the document. */
function inRegion(scope: string | null, tag = "button"): { el: HTMLElement; remove: () => void } {
  const region = document.createElement("div");
  if (scope) region.setAttribute("data-shortcut-scope", scope);
  const el = document.createElement(tag);
  region.appendChild(el);
  document.body.appendChild(region);
  return { el, remove: () => region.remove() };
}
const keydown = (el: HTMLElement, init: KeyboardEventInit) => {
  const e = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
  el.dispatchEvent(e);
  return e;
};

test("editor_precedence: Ctrl+Shift+F formats in the editor and searches the sidebar elsewhere", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  const search = vi.fn();
  renderHook(() => useAction("sidebar.search", search));
  const editor = inRegion("editor", "textarea");
  const outside = inRegion(null);
  const e = keydown(editor.el, { code: "KeyF", key: "F", ctrlKey: true, shiftKey: true });
  expect(search).not.toHaveBeenCalled();
  // Left alone: the editor's own keymap handles it (not prevented by the global action).
  expect(e.defaultPrevented).toBe(false);
  keydown(outside.el, { code: "KeyF", key: "F", ctrlKey: true, shiftKey: true });
  expect(search).toHaveBeenCalledTimes(1);
  // A custom Beautify gives Ctrl+Shift+F back to the sidebar search, even in the editor.
  act(() => useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "editor.format": "Alt+B" } } }));
  keydown(editor.el, { code: "KeyF", key: "F", ctrlKey: true, shiftKey: true });
  expect(search).toHaveBeenCalledTimes(2);
  editor.remove();
  outside.remove();
});

test("context_shortcuts_do_not_steal_text_input: a field's keys stay with its own scope", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  const addRow = vi.fn();
  const filters = vi.fn();
  const viewData = vi.fn();
  // As TableDataTab / TableBottomBar bind them.
  renderHook(() => {
    useAction("grid.addRow", addRow, { skipInEditable: true });
    useAction("grid.filters", filters, { skipInEditable: true });
    useAction("grid.viewData", viewData, { skipInEditable: true, capture: true, stopPropagation: true });
  });
  // Ctrl+I in the filter bar's value field adds a condition (the bar's key), not a row.
  const value = inRegion("filterBar", "input");
  keydown(value.el, { code: "KeyI", key: "i", ctrlKey: true });
  // Ctrl+F in the sidebar's search field is the field's (find), not the table's filters.
  const sidebarSearch = inRegion(null, "input");
  keydown(sidebarSearch.el, { code: "KeyF", key: "f", ctrlKey: true });
  // Alt+1 typed in the editor stays the editor's.
  const editor = inRegion("editor", "textarea");
  keydown(editor.el, { code: "Digit1", key: "1", altKey: true });
  expect(addRow).not.toHaveBeenCalled();
  expect(filters).not.toHaveBeenCalled();
  expect(viewData).not.toHaveBeenCalled();
  // The same keys outside a field act.
  const grid = inRegion(null, "div");
  keydown(grid.el, { code: "KeyI", key: "i", ctrlKey: true });
  keydown(grid.el, { code: "Digit1", key: "1", altKey: true });
  expect(addRow).toHaveBeenCalledTimes(1);
  expect(viewData).toHaveBeenCalledTimes(1);
  for (const r of [value, sidebarSearch, editor, grid]) r.remove();
});

test("filter_bar_precedence: a table tab key rebound to a filter bar key leaves it to the bar (capture phase too)", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "grid.viewData": "Mod+B" } } });
  const viewData = vi.fn();
  renderHook(() => useAction("grid.viewData", viewData, { skipInEditable: true, capture: true, stopPropagation: true }));
  const bar = inRegion("filterBar");
  const barKey = vi.fn();
  bar.el.addEventListener("keydown", barKey);
  const e = keydown(bar.el, { code: "KeyB", key: "b", ctrlKey: true });
  expect(viewData).not.toHaveBeenCalled();
  // Neither stopped nor prevented on its way: the bar sees it.
  expect(barKey).toHaveBeenCalledTimes(1);
  expect(e.defaultPrevented).toBe(false);
  // Outside the bar the custom binding acts.
  const outside = inRegion(null);
  keydown(outside.el, { code: "KeyB", key: "b", ctrlKey: true });
  expect(viewData).toHaveBeenCalledTimes(1);
  bar.remove();
  outside.remove();
});

test("shadowingAction: only a focus region's own actions shadow, and only on their keys", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  const editor = inRegion("editor", "textarea");
  const ev = (init: KeyboardEventInit) => {
    const e = new KeyboardEvent("keydown", init);
    Object.defineProperty(e, "target", { value: editor.el });
    return e;
  };
  expect(shadowingAction("sidebar.search", ev({ code: "KeyF", key: "F", ctrlKey: true, shiftKey: true }), {})).toBe(
    "editor.format",
  );
  expect(shadowingAction("database.open", ev({ code: "KeyK", key: "k", ctrlKey: true }), {})).toBeNull();
  // An action of the region's own scope is never shadowed.
  expect(shadowingAction("editor.run", ev({ code: "Enter", key: "Enter", ctrlKey: true }), {})).toBeNull();
  // An unknown region name is no focus scope.
  expect(focusScopeOf(editor.el)).toBe("editor");
  editor.el.parentElement?.setAttribute("data-shortcut-scope", "nonsense");
  expect(focusScopeOf(editor.el)).toBeNull();
  editor.remove();
});

/** A keydown on `el` with extra fields jsdom's constructor does not take (keyCode, AltGraph). */
const keydownWith = (
  el: HTMLElement,
  init: KeyboardEventInit,
  extra: { keyCode?: number; altGraph?: boolean } = {},
) => {
  const e = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
  if (extra.keyCode !== undefined) Object.defineProperty(e, "keyCode", { value: extra.keyCode });
  if (extra.altGraph) Object.defineProperty(e, "getModifierState", { value: (k: string) => k === "AltGraph" });
  el.dispatchEvent(e);
  return e;
};

/** The text fields of #377: an input, a textarea, a contenteditable (and an element inside one). */
function textFields(): { el: HTMLElement; remove: () => void }[] {
  const ce = inRegion(null, "div");
  ce.el.setAttribute("contenteditable", "true");
  const span = document.createElement("span");
  ce.el.appendChild(span);
  return [inRegion(null, "input"), inRegion(null, "textarea"), ce, { el: span, remove: () => {} }];
}

test("text_editing_keys_stay_in_fields (#377): a rebound action without skipInEditable leaves Ctrl+A to a text field", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "grid.rowDetails": "Mod+A" } } });
  const rowDetails = vi.fn();
  // As useRowDetail binds it: no skipInEditable.
  renderHook(() => useAction("grid.rowDetails", rowDetails));
  const fields = textFields();
  for (const f of fields) {
    const e = keydown(f.el, { code: "KeyA", key: "a", ctrlKey: true });
    expect(e.defaultPrevented, f.el.tagName).toBe(false);
  }
  expect(rowDetails).not.toHaveBeenCalled();
  // Outside a field the binding acts: on a button, a checkbox, a range.
  const button = inRegion(null, "button");
  keydown(button.el, { code: "KeyA", key: "a", ctrlKey: true });
  const checkbox = inRegion(null, "input");
  (checkbox.el as HTMLInputElement).type = "checkbox";
  keydown(checkbox.el, { code: "KeyA", key: "a", ctrlKey: true });
  const range = inRegion(null, "input");
  (range.el as HTMLInputElement).type = "range";
  keydown(range.el, { code: "KeyA", key: "a", ctrlKey: true });
  expect(rowDetails).toHaveBeenCalledTimes(3);
  for (const r of [...fields, button, checkbox, range]) r.remove();
});

test("text_editing_keys_stay_in_fields (#377): every text key of Linux / Windows, and the free ones still act", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  const fired = vi.fn();
  const textKeys: [string, KeyboardEventInit][] = [
    ["Mod+C", { code: "KeyC", key: "c", ctrlKey: true }],
    ["Mod+V", { code: "KeyV", key: "v", ctrlKey: true }],
    ["Mod+X", { code: "KeyX", key: "x", ctrlKey: true }],
    ["Mod+Z", { code: "KeyZ", key: "z", ctrlKey: true }],
    ["Mod+Shift+Z", { code: "KeyZ", key: "Z", ctrlKey: true, shiftKey: true }],
    ["Mod+ArrowLeft", { code: "ArrowLeft", key: "ArrowLeft", ctrlKey: true }],
    ["Mod+Shift+ArrowRight", { code: "ArrowRight", key: "ArrowRight", ctrlKey: true, shiftKey: true }],
    ["Mod+Backspace", { code: "Backspace", key: "Backspace", ctrlKey: true }],
    ["Mod+Delete", { code: "Delete", key: "Delete", ctrlKey: true }],
  ];
  for (const [spec] of textKeys) {
    useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "query.new": spec } } });
    const { unmount } = renderHook(() => useAction("query.new", fired));
    const input = inRegion(null, "input");
    const init = textKeys.find(([s]) => s === spec)![1];
    keydown(input.el, init);
    expect(fired, spec).not.toHaveBeenCalled();
    const outside = inRegion(null, "div");
    keydown(outside.el, init);
    expect(fired, spec).toHaveBeenCalledTimes(1);
    fired.mockClear();
    unmount();
    input.remove();
    outside.remove();
  }
  // Keys no field edits with keep acting there: the defaults Ctrl+W, Ctrl+S, Ctrl+Shift+F…
  useSettings.setState({ settings: DEFAULT_SETTINGS });
  const close = vi.fn();
  renderHook(() => useAction("tab.close", close));
  const input = inRegion(null, "input");
  const e = keydown(input.el, { code: "KeyW", key: "w", ctrlKey: true });
  expect(close).toHaveBeenCalledTimes(1);
  expect(e.defaultPrevented).toBe(true);
  input.remove();
});

test("text_editing_keys_layouts (#377): AZERTY's A key and a Russian layout's A position are Ctrl+A in a field too", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "grid.rowDetails": "Mod+A" } } });
  const rowDetails = vi.fn();
  renderHook(() => useAction("grid.rowDetails", rowDetails));
  const input = inRegion(null, "input");
  // AZERTY: the A key sits at US Q.
  keydown(input.el, { code: "KeyQ", key: "a", ctrlKey: true });
  // Russian: the A position types "ф".
  __setNonLatinLayoutForTests(true);
  keydown(input.el, { code: "KeyA", key: "ф", ctrlKey: true });
  expect(rowDetails).not.toHaveBeenCalled();
  const outside = inRegion(null, "div");
  keydown(outside.el, { code: "KeyA", key: "ф", ctrlKey: true });
  expect(rowDetails).toHaveBeenCalledTimes(1);
  input.remove();
  outside.remove();
});

test("altgr_in_fields (#377): a character typed with AltGr never fires a Ctrl+Alt binding in a field", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Win32");
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "query.new": "Ctrl+Alt+E" } } });
  const fired = vi.fn();
  renderHook(() => useAction("query.new", fired));
  const input = inRegion(null, "input");
  // Windows reports AltGr as Ctrl + Alt (+ AltGraph): AltGr+E types "€" on AZERTY / QWERTZ.
  const e = keydownWith(input.el, { code: "KeyE", key: "€", ctrlKey: true, altKey: true }, { altGraph: true });
  expect(e.defaultPrevented).toBe(false);
  // And without the AltGraph state, a non-ASCII character is AltGr's too.
  keydownWith(input.el, { code: "KeyE", key: "€", ctrlKey: true, altKey: true });
  expect(fired).not.toHaveBeenCalled();
  // A real Ctrl+Alt+E (US layout, no character) acts, in the field and outside.
  keydown(input.el, { code: "KeyE", key: "e", ctrlKey: true, altKey: true });
  expect(fired).toHaveBeenCalledTimes(1);
  input.remove();
});

test("composition_never_fires (#377): a press of an IME composition triggers no action, in a field or not", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  const fired = vi.fn();
  renderHook(() => useAction("tab.close", fired));
  const div = inRegion(null, "div");
  const input = inRegion(null, "input");
  for (const el of [div.el, input.el]) {
    expect(keydown(el, { code: "KeyW", key: "w", ctrlKey: true, isComposing: true }).defaultPrevented).toBe(false);
    expect(keydownWith(el, { code: "KeyW", key: "Process", ctrlKey: true }, { keyCode: 229 }).defaultPrevented).toBe(false);
  }
  expect(fired).not.toHaveBeenCalled();
  div.remove();
  input.remove();
});

test("read_only_fields (#377): a read-only field keeps its moves, select all and copy, not its edits", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "grid.rowDetails": "Mod+A", "query.new": "Mod+Z" } } });
  const rowDetails = vi.fn();
  const fired = vi.fn();
  renderHook(() => {
    useAction("grid.rowDetails", rowDetails);
    useAction("query.new", fired);
  });
  const input = inRegion(null, "input");
  (input.el as HTMLInputElement).readOnly = true;
  keydown(input.el, { code: "KeyA", key: "a", ctrlKey: true });
  keydown(input.el, { code: "KeyZ", key: "z", ctrlKey: true });
  expect(rowDetails).not.toHaveBeenCalled();
  expect(fired).toHaveBeenCalledTimes(1);
  input.remove();
});

test("text_editing_keys_mac (#377): ⌘A, ⌥←, ⌘⌫, the Emacs keys and Option's characters stay in a field on macOS", () => {
  vi.spyOn(navigator, "platform", "get").mockReturnValue("MacIntel");
  const fired = vi.fn();
  const textKeys: [string, KeyboardEventInit][] = [
    ["Mod+A", { code: "KeyA", key: "a", metaKey: true }],
    ["Mod+Shift+Z", { code: "KeyZ", key: "z", metaKey: true, shiftKey: true }],
    ["Mod+ArrowUp", { code: "ArrowUp", key: "ArrowUp", metaKey: true }],
    ["Mod+Backspace", { code: "Backspace", key: "Backspace", metaKey: true }],
    ["Alt+ArrowLeft", { code: "ArrowLeft", key: "ArrowLeft", altKey: true }],
    ["Alt+Backspace", { code: "Backspace", key: "Backspace", altKey: true }],
    ["Ctrl+E", { code: "KeyE", key: "e", ctrlKey: true }],
    ["Ctrl+Shift+A", { code: "KeyA", key: "A", ctrlKey: true, shiftKey: true }],
    ["Ctrl+K", { code: "KeyK", key: "k", ctrlKey: true }],
    // Option+C types "ç".
    ["Alt+C", { code: "KeyC", key: "ç", altKey: true }],
  ];
  for (const [spec, init] of textKeys) {
    useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "database.open": spec } } });
    const { unmount } = renderHook(() => useAction("database.open", fired));
    const textarea = inRegion(null, "textarea");
    keydown(textarea.el, init);
    expect(fired, spec).not.toHaveBeenCalled();
    const outside = inRegion(null, "div");
    keydown(outside.el, init);
    expect(fired, spec).toHaveBeenCalledTimes(1);
    fired.mockClear();
    unmount();
    textarea.remove();
    outside.remove();
  }
  // Ctrl+E is no text key off macOS: it acts in a field there.
  vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "database.open": "Ctrl+E" } } });
  renderHook(() => useAction("database.open", fired));
  const input = inRegion(null, "input");
  keydown(input.el, { code: "KeyE", key: "e", ctrlKey: true });
  expect(fired).toHaveBeenCalledTimes(1);
  input.remove();
});

test("text_field_specs (#377): specEditsText names the bindings text fields keep, AltGr ones by layout", () => {
  for (const spec of ["Mod+A", "Mod+Z", "Mod+Y", "Mod+ArrowLeft", "Mod+Backspace", "Alt+Backspace"]) {
    expect(specEditsText(spec, "windows"), spec).toBe("always");
  }
  // AltGr off macOS: a character only on the layouts that put one there.
  expect(specEditsText("Ctrl+Alt+E", "windows")).toBe("layout");
  expect(specEditsText("Ctrl+Alt+E", "linux")).toBe("layout");
  // Ctrl+Y is Windows' redo, not Linux's (Ctrl+Shift+Z); Alt+Backspace Windows' old undo.
  expect(specEditsText("Mod+Y", "linux")).toBeNull();
  expect(specEditsText("Alt+Backspace", "linux")).toBeNull();
  for (const spec of ["Mod+W", "Mod+S", "Mod+Shift+F", "Ctrl+Space", "Alt+1", "Alt+ArrowLeft", "Ctrl+E", "F6", "Mod+Shift+C"]) {
    expect(specEditsText(spec, "linux"), spec).toBeNull();
  }
  for (const spec of ["Mod+A", "Mod+ArrowLeft", "Alt+ArrowLeft", "Alt+1", "Alt+C", "Ctrl+E", "Ctrl+K", "Mod+Backspace", "Mod+Ctrl+Space"]) {
    expect(specEditsText(spec, "mac"), spec).toBe("always");
  }
  for (const spec of ["Mod+W", "Mod+Y", "Mod+Alt+F", "Ctrl+Space", "Mod+Shift+C", "Ctrl+Tab"]) {
    expect(specEditsText(spec, "mac"), spec).toBeNull();
  }
});

test("dead_keys_in_fields (#377): a dead key bound as a shortcut types its accent in a field, and acts outside", () => {
  const cases: [string, string, KeyboardEventInit, boolean][] = [
    // macOS Option+E: the acute accent's dead key.
    ["MacIntel", "Alt+E", { code: "KeyE", key: "Dead", altKey: true }, false],
    // Windows AltGr dead key (Ctrl + Alt + AltGraph), e.g. AltGr+7 = "`" on Polish / Czech layouts.
    ["Win32", "Ctrl+Alt+7", { code: "Digit7", key: "Dead", ctrlKey: true, altKey: true }, true],
  ];
  for (const [platform, spec, init, altGraph] of cases) {
    vi.spyOn(navigator, "platform", "get").mockReturnValue(platform);
    useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "query.new": spec } } });
    const fired = vi.fn();
    const { unmount } = renderHook(() => useAction("query.new", fired));
    for (const tag of ["input", "textarea"]) {
      const f = inRegion(null, tag);
      expect(keydownWith(f.el, init, { altGraph }).defaultPrevented, `${spec} ${tag}`).toBe(false);
      f.remove();
    }
    const ce = inRegion(null, "div");
    ce.el.setAttribute("contenteditable", "true");
    keydownWith(ce.el, init, { altGraph });
    expect(fired, spec).not.toHaveBeenCalled();
    keydownWith(ce.el.parentElement as HTMLElement, init, { altGraph });
    expect(fired, spec).toHaveBeenCalledTimes(1);
    ce.remove();
    unmount();
  }
});

test("ctrl_y_and_windows_keys (#377): Ctrl+Y and Alt+Backspace stay in a field on Windows only", () => {
  for (const [platform, kept] of [["Win32", true], ["Linux x86_64", false]] as const) {
    vi.spyOn(navigator, "platform", "get").mockReturnValue(platform);
    useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "query.new": "Mod+Y", "database.open": "Alt+Backspace" } } });
    const fired = vi.fn();
    const { unmount } = renderHook(() => {
      useAction("query.new", fired);
      useAction("database.open", fired);
    });
    const input = inRegion(null, "input");
    keydown(input.el, { code: "KeyY", key: "y", ctrlKey: true });
    keydown(input.el, { code: "Backspace", key: "Backspace", altKey: true });
    expect(fired, platform).toHaveBeenCalledTimes(kept ? 0 : 2);
    input.remove();
    unmount();
  }
});

/** The US key and code of a grammar key, for a synthetic keydown. */
const US_PUNCT_CODES: Record<string, string> = {
  ",": "Comma", ".": "Period", "/": "Slash", ";": "Semicolon", "-": "Minus", "=": "Equal",
  "[": "BracketLeft", "]": "BracketRight", "\\": "Backslash", "`": "Backquote",
};
function keydownOf(spec: string, os: "mac" | "windows" | "linux"): KeyboardEventInit {
  const parts = spec.split("+");
  const key = parts.pop() as string;
  const mac = os === "mac";
  const mod = (m: string) => parts.includes(m);
  const init: KeyboardEventInit = {
    ctrlKey: mod("Ctrl") || (!mac && mod("Mod")),
    metaKey: mod("Meta") || (mac && mod("Mod")),
    altKey: mod("Alt"),
    shiftKey: mod("Shift"),
  };
  if (/^[A-Z]$/.test(key)) return { ...init, key: key.toLowerCase(), code: `Key${key}` };
  if (/^[0-9]$/.test(key)) return { ...init, key, code: `Digit${key}` };
  if (key in US_PUNCT_CODES) return { ...init, key, code: US_PUNCT_CODES[key] };
  if (key === "Space") return { ...init, key: " ", code: "Space" };
  return { ...init, key, code: key };
}

/**
 * The default combinations a text field keeps for itself (#377), by platform, with why
 * nothing is lost: each must already be read where no text field has the focus. Keys are
 * pressed as on a US layout (macOS's Alt+1 / 2 / 3 type "¡ ™ £" on others, but the view keys
 * are skipInEditable).
 */
const DEFAULTS_LEFT_TO_FIELDS: Record<string, string> = {
  "linux grid.deleteRows Mod+Backspace":
    "DataGrid's own keydown: acts only while the grid (a canvas, no text field) has the focus",
  "linux grid.previousPage Mod+ArrowLeft":
    "DataGrid's own keydown: acts only while the grid (a canvas, no text field) has the focus",
  "linux grid.nextPage Mod+ArrowRight":
    "DataGrid's own keydown: acts only while the grid (a canvas, no text field) has the focus",
  "linux filters.up Mod+ArrowUp":
    "FilterBar's own onKeyDown: the bar reads it in its fields before any window listener",
  "linux filters.down Mod+ArrowDown":
    "FilterBar's own onKeyDown: the bar reads it in its fields before any window listener",
  "linux grid.discard Mod+Shift+Backspace":
    "AppToolbar binds it with skipInEditable: never in a field anyway",
  "windows grid.deleteRows Mod+Backspace":
    "DataGrid's own keydown: acts only while the grid (a canvas, no text field) has the focus",
  "windows grid.previousPage Mod+ArrowLeft":
    "DataGrid's own keydown: acts only while the grid (a canvas, no text field) has the focus",
  "windows grid.nextPage Mod+ArrowRight":
    "DataGrid's own keydown: acts only while the grid (a canvas, no text field) has the focus",
  "windows filters.up Mod+ArrowUp":
    "FilterBar's own onKeyDown: the bar reads it in its fields before any window listener",
  "windows filters.down Mod+ArrowDown":
    "FilterBar's own onKeyDown: the bar reads it in its fields before any window listener",
  "windows grid.discard Mod+Shift+Backspace":
    "AppToolbar binds it with skipInEditable: never in a field anyway",
  "mac grid.deleteRows Mod+Backspace":
    "DataGrid's own keydown: acts only while the grid (a canvas, no text field) has the focus",
  "mac grid.previousPage Mod+ArrowLeft":
    "DataGrid's own keydown: acts only while the grid (a canvas, no text field) has the focus",
  "mac grid.nextPage Mod+ArrowRight":
    "DataGrid's own keydown: acts only while the grid (a canvas, no text field) has the focus",
  "mac filters.up Mod+ArrowUp":
    "FilterBar's own onKeyDown: the bar reads it in its fields before any window listener",
  "mac filters.down Mod+ArrowDown":
    "FilterBar's own onKeyDown: the bar reads it in its fields before any window listener",
  "mac grid.discard Mod+Shift+Backspace":
    "AppToolbar binds it with skipInEditable: never in a field anyway",
  "mac nav.back Alt+ArrowLeft":
    "navigation.ts binds it with skipInEditable: never in a field anyway",
  "mac nav.forward Alt+ArrowRight":
    "navigation.ts binds it with skipInEditable: never in a field anyway",
  "mac filters.column Mod+ArrowLeft":
    "FilterBar's own onKeyDown: the bar reads it in its fields before any window listener",
  "mac filters.operator Mod+ArrowRight":
    "FilterBar's own onKeyDown: the bar reads it in its fields before any window listener",
};

test("defaults_left_to_fields (#377): which default combinations a text field keeps, on every platform and field kind", () => {
  const kinds: [string, () => HTMLElement][] = [
    ["input", () => document.createElement("input")],
    ["textarea", () => document.createElement("textarea")],
    ["select", () => document.createElement("select")],
    ["read-only input", () => Object.assign(document.createElement("input"), { readOnly: true })],
    [
      "contenteditable",
      () => {
        const d = document.createElement("div");
        d.setAttribute("contenteditable", "true");
        return d;
      },
    ],
  ];
  const kept = new Set<string>();
  for (const os of ["linux", "windows", "mac"] as const) {
    for (const a of KEYMAP_ACTIONS) {
      for (const spec of defaultShortcuts(a.id, os === "mac")) {
        for (const [, make] of kinds) {
          const el = make();
          document.body.appendChild(el);
          const e = new KeyboardEvent("keydown", { bubbles: true, ...keydownOf(spec, os) });
          Object.defineProperty(e, "target", { value: el });
          if (fieldKeepsKey(e, os)) kept.add(`${os} ${a.id} ${spec}`);
          el.remove();
        }
      }
    }
  }
  const unexpected = [...kept].filter((k) => !(k in DEFAULTS_LEFT_TO_FIELDS));
  expect(
    unexpected,
    "A default combination is a key text fields edit with: it will not act while a field has the focus. Decide: pick another default, or read it where no field has the focus (the component's own keydown, skipInEditable) and add it to DEFAULTS_LEFT_TO_FIELDS with the reason.",
  ).toEqual([]);
  expect([...kept].sort()).toEqual(Object.keys(DEFAULTS_LEFT_TO_FIELDS).sort());
});

test("remove_one_combination: withoutCombination drops one of several and keeps the rest (#432)", () => {
  // An alternate goes, the main one stays; the entry lists what is left.
  expect(withoutCombination({}, "tab.next", 1, false)).toEqual({ "tab.next": "Ctrl+Tab Mod+PageDown" });
  // The main one goes: the next one becomes the main combination.
  expect(effectiveShortcuts("tab.next", withoutCombination({}, "tab.next", 0, false), false)).toEqual(["Mod+]", "Mod+PageDown"]);
  // Removing again, from a saved entry; other actions untouched.
  expect(withoutCombination({ "tab.next": "Ctrl+Tab Mod+PageDown", "query.new": "Mod+N" }, "tab.next", 1, false)).toEqual({
    "tab.next": "Ctrl+Tab",
    "query.new": "Mod+N",
  });
  // The merge with the defaults does not bring the removed one back: the entry wins over them.
  const next = withoutCombination({}, "tab.next", 2, false);
  expect(effectiveShortcuts("tab.next", next, false)).toEqual(["Ctrl+Tab", "Mod+]"]);
  // It survives the validation a save and a reload go through (the stored string stays a valid entry).
  expect(keymapEntrySpecs(next["tab.next"])).toEqual(["Ctrl+Tab", "Mod+]"]);
  // An entry saved before #432 (one combination for all) loads as it did.
  expect(effectiveShortcuts("tab.next", { "tab.next": "Alt+N" }, false)).toEqual(["Alt+N"]);
  // A bad index changes nothing.
  expect(withoutCombination({}, "tab.next", 7, false)).toEqual({});
  // Re-adding is a rebind of the remaining list: Reset (deleting the entry) restores all defaults.
  expect(effectiveShortcuts("tab.next", {}, false)).toHaveLength(3);
});

test("no_shortcut: an empty entry means no shortcut, which is not the defaults (#432)", () => {
  expect(keymapEntrySpecs("")).toEqual([]);
  expect(keymapEntrySpecs(" ")).toBeNull();
  // Removing the last combination leaves the empty entry, not a deleted key.
  const none = withoutCombination({ "query.new": "Mod+Shift+N" }, "query.new", 0, false);
  expect(none).toEqual({ "query.new": "" });
  expect(withoutCombination({}, "query.new", 0, false)).toEqual({ "query.new": "" });
  // No entry: the defaults. Empty entry: nothing.
  expect(effectiveShortcuts("query.new", {}, false)).not.toEqual([]);
  expect(effectiveShortcuts("query.new", none, false)).toEqual([]);
  expect(effectiveShortcut("query.new", none, false)).toBe("");
  expect(alternateShortcuts("tab.next", { "tab.next": "" }, false)).toEqual([]);
  // A saved keymap with an empty entry survives the clean-up the store applies on load.
  expect(cleanKeymap({ "query.new": "", nope: "", "tab.next": " " })).toEqual({ "query.new": "" });
  // An action with no shortcut conflicts with nothing, and frees its old keys.
  expect(conflictFor("tab.close", "Mod+Shift+N", none, false)).toBeNull();
  expect(conflictFor("tab.close", "Mod+T", none, false)).toBeNull(); // the old default is free
  // Recording a combination on it makes that its only one.
  expect(withCombination(none, "query.new", 0, "Mod+Shift+N", false)).toEqual({ "query.new": "Mod+Shift+N" });
  // Nothing matches an empty spec, whatever the event, and nothing is displayed or announced.
  expect(matchCombination(new KeyboardEvent("keydown", { key: "" }), "")).toBe(false);
  expect(matchCombination(new KeyboardEvent("keydown", { key: "a" }), "")).toBe(false);
  expect(formatShortcut("")).toBe("");
  expect(ariaShortcut("")).toBeUndefined();
  expect(tip("Label", formatShortcut(""))).toEqual({ "data-tooltip": "Label" });
});
