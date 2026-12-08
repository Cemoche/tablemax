import type { KeyBinding } from "@codemirror/view";
import { type EditorView, keymap } from "@codemirror/view";
import { render } from "@testing-library/react";
import { expect, test } from "vitest";
import { EDITOR_KEYS, isValidShortcut } from "../../lib/keymap";
import { SqlEditor } from "./SqlEditor";

type Platform = "mac" | "linux" | "win";

/** The modifiers of a canonical spec, in this order. */
const ORDER = ["Mod", "Ctrl", "Meta", "Alt", "Shift"];

/**
 * A CodeMirror key name ("Shift-Mod-z", "Cmd-Alt-[", "Alt-A") as the grammar's physical
 * combination on `platform`, in canonical order: Mod is the platform's primary modifier (Cmd
 * on macOS, Ctrl elsewhere), Ctrl a literal Ctrl on macOS. An uppercase letter is pressed with
 * Shift (CodeMirror matches `e.key`).
 */
function fromCodeMirror(name: string, platform: Platform): string {
  const parts = name.split(/-(?!$)/);
  let key = parts.pop() as string;
  const mac = platform === "mac";
  const mods = new Set<string>();
  for (const m of parts) {
    if (/^(cmd|meta|m)$/i.test(m)) mods.add(mac ? "Mod" : "Meta");
    else if (/^a(lt)?$/i.test(m)) mods.add("Alt");
    else if (/^(c|ctrl|control)$/i.test(m)) mods.add(mac ? "Ctrl" : "Mod");
    else if (/^s(hift)?$/i.test(m)) mods.add("Shift");
    else if (/^mod$/i.test(m)) mods.add("Mod");
    else throw new Error(`unknown CodeMirror modifier ${m} in ${name}`);
  }
  if (key === " " || key === "Space") key = "Space";
  else if (key.length === 1) {
    if (/[A-Z]/.test(key)) mods.add("Shift");
    key = key.toUpperCase();
  }
  return [...ORDER.filter((m) => mods.has(m)), key].join("+");
}

/** A registry spec in the same canonical order. */
const canonical = (spec: string) => {
  const parts = spec.split("+");
  const key = parts.pop() as string;
  return [...ORDER.filter((m) => parts.includes(m)), key].join("+");
};

/** The keys of the editor's keymap on `platform` the grammar can name (CodeMirror's `b[platform] || b.key`). */
function editorKeys(bindings: readonly KeyBinding[], platforms: readonly Platform[]): string[] {
  const out = new Set<string>();
  for (const platform of platforms) {
    for (const b of bindings) {
      const name = b[platform] ?? b.key;
      if (!name) continue; // the app's own keys (one `any` handler)
      for (const n of b.shift ? [name, `Shift-${name}`] : [name]) {
        const spec = fromCodeMirror(n, platform);
        if (isValidShortcut(spec)) out.add(spec);
      }
    }
  }
  return [...out].sort();
}

test("editor_keys_parity (#41): EDITOR_KEYS are the keys of the SQL editor's CodeMirror keymap the grammar can name", () => {
  let view: EditorView | null = null;
  render(<SqlEditor value="select 1" onChange={() => {}} dialect="postgres" onRun={() => {}} onView={(v) => (view = v)} />);
  expect(view).not.toBeNull();
  const bindings = view!.state.facet(keymap).flat();
  expect(bindings.length).toBeGreaterThan(50);
  expect(editorKeys(bindings, ["mac"])).toEqual([...new Set(EDITOR_KEYS.mac.map(canonical))].sort());
  expect(editorKeys(bindings, ["linux", "win"])).toEqual([...new Set(EDITOR_KEYS.other.map(canonical))].sort());
  for (const spec of [...EDITOR_KEYS.mac, ...EDITOR_KEYS.other]) expect(isValidShortcut(spec), spec).toBe(true);
});
