// The keys a text field uses for editing (#377): a leaf module (no store, no React), so the
// shortcut dispatcher (./shortcuts) and the keymap registry (Settings' note) share one table.

/**
 * The kind of field the focus is in: a single-line text input, a multi-line one (textarea,
 * contenteditable, the SQL editor), or a `<select>` (its arrows and type-ahead only). A
 * read-only field keeps its caret moves, selection and copy, not its edits.
 */
/** The platforms whose text fields differ: macOS, Windows, Linux (and the other Unixes). */
export type TextOs = "mac" | "windows" | "linux";

export interface TextField {
  kind: "line" | "multiline" | "select";
  readOnly: boolean;
}

/**
 * A key press with its modifiers, as the grammar names keys: one uppercase letter (by the
 * layout's letter, or its US position on a non-Latin layout, like the shortcuts), a printable
 * character, or a named key (`ArrowLeft`, `Backspace`, `Home`, `Insert`…).
 */
export interface KeyCombo {
  key: string;
  ctrl: boolean;
  meta: boolean;
  alt: boolean;
  shift: boolean;
  /**
   * The press types a character (a plain key, Shift, AltGr, macOS's Option): `typesCharacter`
   * for a keydown, the platform's rule for a spec.
   */
  typed: boolean;
}

const ARROWS = new Set(["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"]);
const LINE_ENDS = new Set(["Home", "End"]);
const PAGES = new Set(["PageUp", "PageDown"]);
const DELETES = new Set(["Backspace", "Delete"]);

/**
 * Off macOS, Ctrl + these letters: select all and copy move nothing; the others edit. Ctrl+Y
 * (redo) is Windows': GTK and the Linux engines redo with Ctrl+Shift+Z.
 */
const CTRL_NAV_LETTERS = new Set(["A", "C"]);
const CTRL_EDIT_LETTERS = new Set(["V", "X", "Z"]);
/** On macOS, ⌘ + these letters (no ⌘Y: redo is ⌘⇧Z). */
const CMD_EDIT_LETTERS = new Set(["V", "X", "Z"]);
/**
 * macOS's Emacs-style keys of every text field (Cocoa's standard key bindings): Ctrl+A / E
 * (line start / end), B / F (character), P / N (line) move, with Shift they select; Ctrl+D / H
 * (delete forward / back), K (kill to the line end), Y (yank), O (open a line), T (transpose)
 * edit; Ctrl+V scrolls a page.
 */
const EMACS_MOVES = new Set(["A", "E", "B", "F", "P", "N"]);
const EMACS_EDITS = new Set(["D", "H", "K", "Y", "O", "T"]);

/** One printable character (not a named key). */
const isCharacter = (key: string) => [...key].length === 1;

type Use = "none" | "move" | "edit";

/**
 * What a text field does with `c` on its platform: `move` (caret, selection, select all,
 * copy: a read-only field keeps those too), `edit` (types, deletes, pastes, cuts, undoes,
 * Enter in a multi-line field), or `none` (the key is free for a shortcut).
 */
function fieldUse(c: KeyCombo, multiline: boolean, os: TextOs): Use {
  const mac = os === "mac";
  const { key, ctrl, meta, alt } = c;
  if (c.typed) return "edit";
  // Plain keys, Shift or not.
  if (!ctrl && !meta && !alt) {
    if (ARROWS.has(key) || LINE_ENDS.has(key)) return "move";
    if (PAGES.has(key)) return multiline ? "move" : "none";
    if (DELETES.has(key)) return "edit";
    if (key === "Enter") return multiline ? "edit" : "none";
    if (key === "Insert") return !mac && c.shift ? "edit" : "none"; // Shift+Insert pastes
    return "none";
  }
  if (mac) {
    // ⌘ (Shift or not): line / document start and end, delete to the line start, select
    // all, copy, paste, cut, undo, redo.
    if (meta && !ctrl && !alt) {
      if (ARROWS.has(key)) return "move";
      if (DELETES.has(key)) return "edit";
      if (c.shift) return key === "Z" ? "edit" : "none";
      if (key === "A" || key === "C") return "move";
      return CMD_EDIT_LETTERS.has(key) ? "edit" : "none";
    }
    // ⌥ (Shift or not): by word / paragraph, delete a word.
    if (alt && !ctrl && !meta) {
      if (ARROWS.has(key)) return "move";
      return DELETES.has(key) ? "edit" : "none";
    }
    // ⌘⌃Space opens the character viewer (emoji), which types into the field.
    if (ctrl && meta && !alt && !c.shift && key === "Space") return "edit";
    if (ctrl && !meta && !alt) {
      if (EMACS_MOVES.has(key)) return "move";
      if (c.shift) return "none";
      if (key === "V") return "move";
      return EMACS_EDITS.has(key) ? "edit" : "none";
    }
    return "none";
  }
  // Linux and Windows. Alt+Backspace is Windows' old undo.
  if (os === "windows" && alt && !ctrl && !meta && !c.shift && key === "Backspace") return "edit";
  if (!ctrl || meta || alt) return "none";
  // Ctrl (Shift or not): by word, document start / end; delete a word.
  if (ARROWS.has(key) || LINE_ENDS.has(key)) return "move";
  if (DELETES.has(key)) return "edit";
  if (c.shift) return key === "Z" || key === "V" ? "edit" : "none"; // redo, paste as plain text
  if (key === "Insert") return "move"; // copy
  if (CTRL_NAV_LETTERS.has(key)) return "move";
  if (key === "Y") return os === "windows" ? "edit" : "none";
  return CTRL_EDIT_LETTERS.has(key) ? "edit" : "none";
}

/**
 * Does a focused `field` use `c` for editing text, so that no app shortcut may take it there
 * (#377)? A `<select>` keeps its plain arrows, Home / End, Page Up / Down and type-ahead; a
 * read-only field its moves, select all and copy; a writable one every key of `fieldUse`.
 */
export function fieldKeepsCombo(c: KeyCombo, field: TextField, os: TextOs): boolean {
  if (field.kind === "select") {
    if (c.typed && !c.ctrl && !c.meta) return true; // type-ahead
    const plain = !c.ctrl && !c.meta && !c.alt && !c.shift;
    return plain && (ARROWS.has(c.key) || LINE_ENDS.has(c.key) || PAGES.has(c.key));
  }
  const use = fieldUse(c, field.kind === "multiline", os);
  return use === "move" || (use === "edit" && !field.readOnly);
}

/**
 * Does a writable multi-line field (a textarea, the SQL editor) keep valid spec `spec` for
 * editing on `os` (Mod = Cmd on macOS, Ctrl elsewhere)? `always`: whatever the layout;
 * `layout`: off macOS a Ctrl+Alt character, which is AltGr: kept where the layout types a
 * character there (AltGr+E is "€" on AZERTY), not on a US layout; null: never. Settings tells
 * the user such a binding acts outside text fields (only, or on some layouts).
 */
export function specEditsText(spec: string, os: TextOs): "always" | "layout" | null {
  const mac = os === "mac";
  const parts = spec.split("+");
  const key = parts.pop() as string;
  const has = (m: string) => parts.includes(m);
  const ctrl = has("Ctrl") || (!mac && has("Mod"));
  const meta = has("Meta") || (mac && has("Mod"));
  const alt = has("Alt");
  const character = isCharacter(key) || key === "Space";
  // AltGr off macOS: a character only on the layouts that put one there.
  const altGr = !mac && character && ctrl && alt && !meta;
  // A character key types with no modifier, and with Option on macOS.
  const typed = altGr || (character && !meta && !ctrl && (mac || !alt));
  const combo: KeyCombo = { key: key.length === 1 ? key.toUpperCase() : key, ctrl, meta, alt, shift: has("Shift"), typed };
  if (!fieldKeepsCombo(combo, { kind: "multiline", readOnly: false }, os)) return null;
  return altGr ? "layout" : "always";
}
