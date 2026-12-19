import { completionStatus } from "@codemirror/autocomplete";
import { history, undo } from "@codemirror/commands";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { tags as t } from "@lezer/highlight";
import { fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, expect, onTestFinished, test, vi } from "vitest";
import { act, useRef } from "react";
import { useSettings, DEFAULT_SETTINGS } from "../../stores/settings";
import { focusScopeOf, useAction } from "../../lib/keymap";
import { applyTheme } from "../../lib/theme";
import { useModalFocus } from "../../lib/useModalFocus";
import { startCompletion } from "@codemirror/autocomplete";
import {
  CM_COMPLETION_KEYMAP,
  SqlEditor,
  buildEditorTheme,
  editorThemeSpec,
  insertAtCursor,
  sqlHighlightStyle,
} from "./SqlEditor";
import { splitStatements, statementAt } from "./splitStatements";

// CodeMirror measures text ranges (a pick scrolls the cursor into view), which jsdom does not lay out.
if (!Range.prototype.getClientRects) {
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  Range.prototype.getBoundingClientRect = () => new DOMRect();
}

test("editor theme takes background and text from the tokens", () => {
  expect(editorThemeSpec["&"]).toMatchObject({
    backgroundColor: "var(--surface)",
    color: "var(--text)",
  });
  expect(editorThemeSpec[".cm-scroller"].backgroundColor).toBe("var(--surface)");
  expect(editorThemeSpec[".cm-content"]).toMatchObject({
    backgroundColor: "var(--surface)",
    color: "var(--text)",
  });
  expect(editorThemeSpec[".cm-gutters"].backgroundColor).toBe("var(--surface-2)");
  expect(JSON.stringify(editorThemeSpec)).not.toMatch(/#[0-9a-f]{3,8}\b|rgb\(/i);
  // The selected completion: white on the deeper accent (4.0:1 on --accent, #107).
  expect(editorThemeSpec[".cm-tooltip-autocomplete ul li[aria-selected]"]).toEqual({
    backgroundColor: "var(--accent-strong)",
    color: "var(--accent-contrast)",
  });
  // Its type icon is opaque there (CodeMirror draws it at 60 %, ≈3:1 on the fill).
  expect(editorThemeSpec[".cm-tooltip-autocomplete ul li[aria-selected] .cm-completionIcon"]).toEqual({ opacity: 1 });
  expect(buildEditorTheme(true)).toBeDefined();
});

afterEach(() => {
  vi.unstubAllGlobals();
  delete document.documentElement.dataset.theme;
  useSettings.setState({ settings: DEFAULT_SETTINGS });
});

function mount() {
  return render(<SqlEditor value="select 1" onChange={() => {}} dialect="postgres" onRun={() => {}} />);
}

test("editor follows data-theme while the OS is light", async () => {
  vi.stubGlobal("matchMedia", () => ({
    matches: false,
    addEventListener: () => {},
    removeEventListener: () => {},
  }));
  const { container } = mount();
  const editorClass = () => container.querySelector(".cm-editor")?.className;
  const light = editorClass();
  expect(light).toBeDefined();
  await act(async () => applyTheme("dark"));
  // CodeMirror's dark base theme adds its own scoped class to the editor element.
  expect(editorClass()).not.toBe(light);
});

test("the editor font comes from CSS variables set on its container, never from built CSS", async () => {
  // Static rules: the theme never contains the user's text.
  expect(editorThemeSpec[".cm-scroller"].fontFamily).toBe("var(--editor-font-family, var(--font-mono))");
  expect(editorThemeSpec["&"].fontSize).toBe("var(--editor-font-size, var(--text-md))");
  const { container } = mount();
  const host = () => container.firstElementChild as HTMLElement;
  expect(host().style.getPropertyValue("--editor-font-family")).toBe("");
  await act(async () =>
    useSettings.setState({
      settings: { ...DEFAULT_SETTINGS, editorFontSize: 20, editorFontFamily: '"Fira Code", monospace' },
    }),
  );
  expect(host().style.getPropertyValue("--editor-font-family")).toBe('"Fira Code", monospace');
  expect(host().style.getPropertyValue("--editor-font-size")).toBe("20px");
  expect(host()).toContainElement(container.querySelector(".cm-editor") as HTMLElement);
  const css = Array.from(document.querySelectorAll("style"))
    .map((s) => s.textContent ?? "")
    .join("\n");
  expect(css).not.toContain("Fira Code");
});

test("an invalid font family is never applied", async () => {
  const { container } = mount();
  await act(async () =>
    useSettings.setState({
      settings: { ...DEFAULT_SETTINGS, editorFontFamily: "x; } .a { color: red" },
    }),
  );
  const host = container.firstElementChild as HTMLElement;
  expect(host.style.getPropertyValue("--editor-font-family")).toBe("");
  const css = Array.from(document.querySelectorAll("style"))
    .map((s) => s.textContent ?? "")
    .join("\n");
  // (CodeMirror's own base CSS has a `color: red`, so look for the injected text itself.)
  expect(css).not.toContain("x; }");
  expect(css).not.toMatch(/\.a\s*\{/);
});

test("insertAtCursor is one undo step", () => {
  const view = new EditorView({
    state: EditorState.create({ doc: "select 1;\n", selection: { anchor: 10 }, extensions: [history()] }),
  });
  insertAtCursor(view, "select 2");
  expect(view.state.doc.toString()).toBe("select 1;\nselect 2");
  expect(view.state.selection.main.head).toBe(18);
  undo(view);
  expect(view.state.doc.toString()).toBe("select 1;\n");
  // A selection is replaced by the inserted text.
  view.dispatch({ selection: { anchor: 0, head: 6 } });
  insertAtCursor(view, "SELECT");
  expect(view.state.doc.toString()).toBe("SELECT 1;\n");
  view.destroy();
});

test("run, run all, format and comment follow the keymap: a custom run combination replaces Mod+Enter", async () => {
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  const onRun = vi.fn();
  const { container } = render(<SqlEditor value="select 1" onChange={() => {}} dialect="postgres" onRun={onRun} />);
  const content = container.querySelector(".cm-content") as HTMLElement;
  const view = EditorView.findFromDOM(content);
  if (!view) throw new Error("no editor");
  const press = (init: KeyboardEventInit & { keyCode: number }) =>
    act(() => {
      fireEvent.keyDown(view.contentDOM, init);
    });
  const ENTER = { key: "Enter", code: "Enter", keyCode: 13 };

  press({ ...ENTER, ctrlKey: true });
  expect(onRun).toHaveBeenLastCalledWith("current");
  press({ ...ENTER, ctrlKey: true, shiftKey: true });
  expect(onRun).toHaveBeenLastCalledWith("all");
  // Holding the combination runs once.
  press({ ...ENTER, ctrlKey: true, repeat: true });
  expect(onRun).toHaveBeenCalledTimes(2);
  expect(view.state.doc.toString()).toBe("select 1");

  await act(async () =>
    useSettings.setState({
      settings: { ...DEFAULT_SETTINGS, keymap: { "editor.run": "Alt+Enter", "editor.comment": "Mod+Shift+7" } },
    }),
  );
  onRun.mockClear();
  press({ ...ENTER, metaKey: true });
  press({ ...ENTER, ctrlKey: true });
  expect(onRun).not.toHaveBeenCalled();
  press({ ...ENTER, altKey: true });
  expect(onRun).toHaveBeenCalledWith("current");
  press({ key: "/", code: "Slash", keyCode: 191, ctrlKey: true });
  expect(view.state.doc.toString()).not.toMatch(/^-- select 1/);
  press({ key: "&", code: "Digit7", keyCode: 55, ctrlKey: true, shiftKey: true });
  expect(view.state.doc.toString()).toMatch(/^-- select 1/);
});

test("ctrl_space_in_editor_stays_completion: Ctrl+Space in the editor opens the completion", async () => {
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  const completion = vi.fn(() => ({ from: 0, options: [{ label: "select" }] }));
  const { container } = render(
    <SqlEditor value="sel" onChange={() => {}} dialect="postgres" onRun={() => {}} completionSource={completion} />,
  );
  const view = EditorView.findFromDOM(container.querySelector(".cm-content") as HTMLElement);
  if (!view) throw new Error("no editor");
  act(() => view.dispatch({ selection: { anchor: 3 } }));
  expect(completionStatus(view.state)).toBeNull();
  const event = new KeyboardEvent("keydown", { key: " ", code: "Space", keyCode: 32, ctrlKey: true, bubbles: true, cancelable: true });
  act(() => {
    view.contentDOM.dispatchEvent(event);
  });
  // CodeMirror took it (its completion keymap) and started the completion.
  expect(event.defaultPrevented).toBe(true);
  expect(completionStatus(view.state)).not.toBeNull();
  await waitFor(() => expect(completion).toHaveBeenCalled());
});

test("an open completion closes when a modal opens over the editor (#42, Save query)", async () => {
  const completion = vi.fn(() => ({ from: 0, options: [{ label: "select" }] }));
  function Modal() {
    const ref = useRef<HTMLDivElement>(null);
    useModalFocus(ref);
    return (
      <div ref={ref} role="dialog" aria-modal="true" aria-label="Save query">
        <input aria-label="Name" />
      </div>
    );
  }
  const { container, rerender } = render(
    <SqlEditor value="sel" onChange={() => {}} dialect="postgres" onRun={() => {}} completionSource={completion} />,
  );
  const view = EditorView.findFromDOM(container.querySelector(".cm-content") as HTMLElement);
  if (!view) throw new Error("no editor");
  act(() => view.dispatch({ selection: { anchor: 3 } }));
  act(() => {
    startCompletion(view);
  });
  await waitFor(() => expect(completionStatus(view.state)).toBe("active"));
  rerender(
    <>
      <SqlEditor value="sel" onChange={() => {}} dialect="postgres" onRun={() => {}} completionSource={completion} />
      <Modal />
    </>,
  );
  expect(completionStatus(view.state)).toBeNull();
});

test("editor_format_alternate: Ctrl+Shift+F formats too, in the editor's shortcut region", async () => {
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  const { container } = render(<SqlEditor value="select 1" onChange={() => {}} dialect="postgres" onRun={() => {}} />);
  // The region the keymap's precedence reads (spec §5.5 #90): the text, not the panels.
  expect(container.querySelector(".cm-content")).toHaveAttribute("data-shortcut-scope", "editor");
  expect(container.querySelector(".cm-editor")).not.toHaveAttribute("data-shortcut-scope");
  const view = EditorView.findFromDOM(container.querySelector(".cm-content") as HTMLElement);
  if (!view) throw new Error("no editor");
  const event = new KeyboardEvent("keydown", {
    key: "F",
    code: "KeyF",
    keyCode: 70,
    ctrlKey: true,
    shiftKey: true,
    bubbles: true,
    cancelable: true,
  });
  act(() => {
    view.contentDOM.dispatchEvent(event);
  });
  expect(event.defaultPrevented).toBe(true);
  await waitFor(() => expect(view.state.doc.toString()).toBe("SELECT\n  1"));
  // A field of the editor's panels (its search panel) is outside the region: there the app
  // keys act (Ctrl+Shift+F searches the sidebar).
  const panelField = document.createElement("input");
  view.dom.appendChild(panelField);
  expect(focusScopeOf(view.contentDOM)).toBe("editor");
  expect(focusScopeOf(panelField)).toBeNull();
});

test("editor_complete_rebinds: a custom completion key replaces Ctrl+Space", async () => {
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  onTestFinished(() => useSettings.setState({ settings: DEFAULT_SETTINGS }));
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "editor.complete": "Alt+Space" } } });
  const completion = vi.fn(() => ({ from: 0, options: [{ label: "select" }] }));
  const { container } = render(
    <SqlEditor value="sel" onChange={() => {}} dialect="postgres" onRun={() => {}} completionSource={completion} />,
  );
  const view = EditorView.findFromDOM(container.querySelector(".cm-content") as HTMLElement);
  if (!view) throw new Error("no editor");
  act(() => view.dispatch({ selection: { anchor: 3 } }));
  const press = (mods: KeyboardEventInit) => {
    const event = new KeyboardEvent("keydown", { key: " ", code: "Space", keyCode: 32, bubbles: true, cancelable: true, ...mods });
    act(() => {
      view.contentDOM.dispatchEvent(event);
    });
    return event;
  };
  expect(press({ ctrlKey: true }).defaultPrevented).toBe(false);
  expect(completionStatus(view.state)).toBeNull();
  expect(press({ altKey: true }).defaultPrevented).toBe(true);
  expect(completionStatus(view.state)).not.toBeNull();
});

test("completion_keys_never_start_it: no CodeMirror key starts the completion (Ctrl-Space, macOS Alt-` / Alt-i)", () => {
  // Starting it is editor.complete's: a custom editor binding on Alt+I (macOS) is not taken.
  expect(CM_COMPLETION_KEYMAP.some((b) => b.run === startCompletion)).toBe(false);
  expect(CM_COMPLETION_KEYMAP.map((b) => b.key ?? b.mac)).not.toContain("Alt-i");
  // The list's own keys stay.
  expect(CM_COMPLETION_KEYMAP.map((b) => b.key)).toEqual(expect.arrayContaining(["Escape", "ArrowDown", "Enter"]));
});

test("ctrl_space_opens_completion: Ctrl+Space opens the list every time, also after Escape or a pick", async () => {
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  const completion = vi.fn(() => ({ from: 0, options: [{ label: "select" }, { label: "set" }] }));
  const { container } = render(
    <SqlEditor value="se" onChange={() => {}} dialect="postgres" onRun={() => {}} completionSource={completion} />,
  );
  const view = EditorView.findFromDOM(container.querySelector(".cm-content") as HTMLElement);
  if (!view) throw new Error("no editor");
  act(() => view.dispatch({ selection: { anchor: 2 } }));
  const ctrlSpace = () => {
    const event = new KeyboardEvent("keydown", { key: " ", code: "Space", keyCode: 32, ctrlKey: true, bubbles: true, cancelable: true });
    act(() => {
      view.contentDOM.dispatchEvent(event);
    });
    return event;
  };
  for (let round = 0; round < 3; round++) {
    const event = ctrlSpace();
    expect(event.defaultPrevented).toBe(true);
    await waitFor(() => expect(completionStatus(view.state)).toBe("active"));
    // Escape closes the list; the next Ctrl+Space opens it again.
    act(() => {
      fireEvent.keyDown(view.contentDOM, { key: "Escape", code: "Escape", keyCode: 27 });
    });
    expect(completionStatus(view.state)).toBeNull();
  }
  // A pick (Enter) inserts the option and closes the list; Ctrl+Space opens it again.
  ctrlSpace();
  await waitFor(() => expect(completionStatus(view.state)).toBe("active"));
  // CodeMirror ignores an Enter in the first moments of a list (its interaction delay).
  await new Promise((r) => setTimeout(r, 120));
  act(() => {
    fireEvent.keyDown(view.contentDOM, { key: "Enter", code: "Enter", keyCode: 13 });
  });
  expect(view.state.doc.toString()).toBe("select");
  expect(completionStatus(view.state)).toBeNull();
  expect(ctrlSpace().defaultPrevented).toBe(true);
  await waitFor(() => expect(completionStatus(view.state)).toBe("active"));
  expect(completion.mock.calls.length).toBeGreaterThanOrEqual(5);
});

test("editor_colors_follow_theme: the SQL colours are the --sql-* tokens (dark / light), never literal colours", async () => {
  // The highlight style names tokens only, by role (§5.1: keywords, functions, numbers,
  // strings, comments); quoted identifiers stay plain text.
  const colorOf = (tag: unknown) =>
    sqlHighlightStyle.specs.find((s) => (Array.isArray(s.tag) ? s.tag : [s.tag]).includes(tag))?.color;
  expect(colorOf(t.keyword)).toBe("var(--sql-keyword)");
  expect(colorOf(t.standard(t.name))).toBe("var(--sql-function)");
  expect(colorOf(t.number)).toBe("var(--sql-number)");
  expect(colorOf(t.string)).toBe("var(--sql-string)");
  expect(colorOf(t.lineComment)).toBe("var(--sql-comment)");
  expect(colorOf(t.blockComment)).toBe("var(--sql-comment)");
  expect(colorOf(t.special(t.string))).toBe("var(--text)");
  expect(JSON.stringify(sqlHighlightStyle.specs.map(({ tag, ...style }) => style))).not.toMatch(/#[0-9a-f]{3,8}\b|rgb\(/i);
  // Selection and the statement under the cursor (§5.1 "sélection", "requête courante").
  expect(JSON.stringify(editorThemeSpec)).toContain("var(--sql-selection)");
  expect(editorThemeSpec[".cm-currentStatement"].backgroundColor).toBe("var(--sql-current)");

  // The values and their contrast in both themes: tokens.test.ts (sql_editor_contrast).

  // In the editor: a keyword is drawn with the class whose rule is the keyword token.
  const { container } = render(<SqlEditor value="select 1 -- note" onChange={() => {}} dialect="postgres" onRun={() => {}} />);
  const rules = () =>
    Array.from(document.querySelectorAll("style"))
      .map((s) => s.textContent ?? "")
      .join("\n");
  await waitFor(() => {
    const keyword = [...container.querySelectorAll(".cm-line span")].find((s) => s.textContent === "select");
    expect(keyword).toBeDefined();
    const cls = [...(keyword as Element).classList];
    expect(cls.some((c) => new RegExp(`\\.${c}\\s*\\{[^}]*var\\(--sql-keyword\\)`).test(rules()))).toBe(true);
  });
});

test("the statement under the cursor is highlighted, not while a selection is made", () => {
  const { container } = render(
    <SqlEditor value={"select 1;\nselect\n  2;\nselect 3"} onChange={() => {}} dialect="postgres" onRun={() => {}} />,
  );
  const view = EditorView.findFromDOM(container.querySelector(".cm-content") as HTMLElement);
  if (!view) throw new Error("no editor");
  const current = () => [...container.querySelectorAll(".cm-line.cm-currentStatement")].map((l) => l.textContent);
  act(() => view.dispatch({ selection: { anchor: 13 } })); // in "select\n  2"
  expect(current()).toEqual(["select", "  2;"]);
  act(() => view.dispatch({ selection: { anchor: view.state.doc.length } }));
  expect(current()).toEqual(["select 3"]);
  act(() => view.dispatch({ selection: { anchor: 0, head: 4 } }));
  expect(current()).toEqual([]);
});

test("SQL Server: the band covers everything Run Current sends, never less", () => {
  // T-SQL needs no `;` between statements and the splitter cuts nowhere else: with the cursor
  // on `select 1`, the DELETE runs too. The band is what shows it (also outside safe mode).
  const sql = [
    "select 0;",
    "select 1",
    "delete from t",
    ";",
    "IF @ok = 1",
    "BEGIN",
    "  select 2;",
    "  delete from u;",
    "END;",
    "GO",
    "select 3",
    "drop table v",
  ].join("\n");
  const { container } = render(<SqlEditor value={sql} onChange={() => {}} dialect="sqlServer" onRun={() => {}} />);
  const view = EditorView.findFromDOM(container.querySelector(".cm-content") as HTMLElement);
  if (!view) throw new Error("no editor");
  const current = () => [...container.querySelectorAll(".cm-line.cm-currentStatement")].map((l) => l.textContent);
  /** Puts the cursor in `text`; returns the text Run Current would send from there (QueryTab's `runMode`). */
  const cursorIn = (text: string) => {
    const at = sql.indexOf(text) + 2;
    act(() => view.dispatch({ selection: { anchor: at } }));
    const sent = statementAt(splitStatements(sql, "sqlServer"), at)?.text ?? "";
    // Whatever the case: every line of what is sent is in the band.
    expect(current().join("\n"), text).toContain(sent);
    return sent;
  };
  for (const line of ["select 1", "delete from t"]) {
    expect(cursorIn(line), line).toBe("select 1\ndelete from t");
    expect(current(), line).toEqual(["select 1", "delete from t"]);
  }
  // A block: every line of it, from its IF to its END, wherever the cursor is inside.
  for (const line of ["IF @ok", "BEGIN", "select 2", "delete from u", "END;"]) {
    expect(cursorIn(line), line).toBe("IF @ok = 1\nBEGIN\n  select 2;\n  delete from u;\nEND");
    expect(current(), line).toEqual(["IF @ok = 1", "BEGIN", "  select 2;", "  delete from u;", "END;"]);
  }
  // After the GO line: the rest of that batch, and nothing of the one before.
  expect(cursorIn("select 3")).toBe("select 3\ndrop table v");
  expect(current()).toEqual(["select 3", "drop table v"]);
});

test("the band starts at the statement's first code line: a comment after the previous `;` is not banded", () => {
  const { container } = render(
    <SqlEditor value={"select 1; -- note\n/* more */\nselect 2"} onChange={() => {}} dialect="postgres" onRun={() => {}} />,
  );
  const view = EditorView.findFromDOM(container.querySelector(".cm-content") as HTMLElement);
  if (!view) throw new Error("no editor");
  const current = () => [...container.querySelectorAll(".cm-line.cm-currentStatement")].map((l) => l.textContent);
  act(() => view.dispatch({ selection: { anchor: view.state.doc.length } }));
  expect(current()).toEqual(["select 2"]);
  act(() => view.dispatch({ selection: { anchor: 3 } }));
  expect(current()).toEqual(["select 1; -- note"]);
});

test("MySQL: an executable comment is code, the band starts at it (#156)", () => {
  const { container } = render(
    <SqlEditor
      value={"select 1; -- dump header\n/* plain */\n/*!40101 SET NAMES utf8 */;\n-- note\n/*!50003 SET @a = 1 */\nselect 2"}
      onChange={() => {}}
      dialect="mySql"
      onRun={() => {}}
    />,
  );
  const view = EditorView.findFromDOM(container.querySelector(".cm-content") as HTMLElement);
  if (!view) throw new Error("no editor");
  const current = () => [...container.querySelectorAll(".cm-line.cm-currentStatement")].map((l) => l.textContent);
  act(() => view.dispatch({ selection: { anchor: view.state.doc.toString().indexOf("SET NAMES") } }));
  expect(current()).toEqual(["/*!40101 SET NAMES utf8 */;"]);
  act(() => view.dispatch({ selection: { anchor: view.state.doc.length } }));
  expect(current()).toEqual(["/*!50003 SET @a = 1 */", "select 2"]);
});

test("editor_keys_act_inside_their_own_dialog: off behind a dialog, on in the dialog that holds the editor, off again under one more", () => {
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  const onRun = vi.fn();
  const editor = <SqlEditor value="select 1" onChange={() => {}} dialect="postgres" onRun={onRun} />;
  const { container, rerender } = render(
    <>
      <div role="dialog" aria-modal="true" aria-label="Widget">
        {editor}
      </div>
    </>,
  );
  const view = EditorView.findFromDOM(container.querySelector(".cm-content") as HTMLElement);
  if (!view) throw new Error("no editor");
  const run = () =>
    act(() => {
      fireEvent.keyDown(view.contentDOM, { key: "Enter", code: "Enter", keyCode: 13, ctrlKey: true });
    });
  run();
  expect(onRun).toHaveBeenCalledTimes(1);
  // A confirmation opens over the dialog: the editor is behind it.
  rerender(
    <>
      <div role="dialog" aria-modal="true" aria-label="Widget">
        {editor}
      </div>
      <div role="dialog" aria-modal="true" aria-label="Confirm" />
    </>,
  );
  run();
  expect(onRun).toHaveBeenCalledTimes(1);
  // A dialog kept hidden does not count (`isModalOpen`'s rule).
  rerender(
    <>
      <div role="dialog" aria-modal="true" aria-label="Widget">
        {editor}
      </div>
      <div hidden>
        <div role="dialog" aria-modal="true" aria-label="Confirm" />
      </div>
    </>,
  );
  run();
  expect(onRun).toHaveBeenCalledTimes(2);
});

test("host_extensions_are_added_to_the_editor: after its own, without replacing them", () => {
  const attrs = EditorView.contentAttributes.of({ "aria-labelledby": "query-label" });
  const { container } = render(
    <SqlEditor value="select 1" onChange={() => {}} dialect="postgres" onRun={() => {}} extensions={attrs} />,
  );
  const content = container.querySelector(".cm-content") as HTMLElement;
  expect(content).toHaveAttribute("aria-labelledby", "query-label");
  // Still the editor's region for the keymap.
  expect(focusScopeOf(content)).toBe("editor");
});

test("current_statement_highlight_clickhouse: the band follows the server's statements", () => {
  // `#x` is no comment and `$x$…$x$` hides its `;`: the band covers what Run Current sends.
  const sql = "select 1 # a; b\n;\nselect $x$;\n$x$;\nselect 2 #x;\nselect 3";
  const { container } = render(<SqlEditor value={sql} onChange={() => {}} dialect="clickHouse" onRun={() => {}} />);
  const view = EditorView.findFromDOM(container.querySelector(".cm-content") as HTMLElement);
  if (!view) throw new Error("no editor");
  const current = () => [...container.querySelectorAll(".cm-line.cm-currentStatement")].map((l) => l.textContent);
  act(() => view.dispatch({ selection: { anchor: sql.indexOf("$x$;") + 1 } }));
  expect(current()).toEqual(["select $x$;", "$x$;"]);
  act(() => view.dispatch({ selection: { anchor: sql.indexOf("2 #x") } }));
  expect(current()).toEqual(["select 2 #x;"]);
  act(() => view.dispatch({ selection: { anchor: 3 } }));
  expect(current()).toEqual(["select 1 # a; b"]);
});

test("text_editing_keys_stay_in_editor (#377): a global action rebound to Ctrl+A or a typed character leaves it to the editor; Run still fires", async () => {
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("Linux x86_64");
  onTestFinished(() => spy.mockRestore());
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "query.new": "Mod+A", "database.open": "Ctrl+Alt+E" } } });
  onTestFinished(() => useSettings.setState({ settings: DEFAULT_SETTINGS }));
  const newQuery = vi.fn();
  const openDb = vi.fn();
  function Host({ onRun }: { onRun: () => void }) {
    useAction("query.new", newQuery);
    useAction("database.open", openDb);
    return <SqlEditor value="select 1" onChange={() => {}} dialect="postgres" onRun={onRun} />;
  }
  const onRun = vi.fn();
  const { container } = render(<Host onRun={onRun} />);
  const view = EditorView.findFromDOM(container.querySelector(".cm-content") as HTMLElement);
  if (!view) throw new Error("no editor");
  const press = (init: KeyboardEventInit & { keyCode: number }, altGraph = false) =>
    act(() => {
      const e = new KeyboardEvent("keydown", { bubbles: true, cancelable: true, ...init });
      Object.defineProperty(e, "keyCode", { value: init.keyCode });
      if (altGraph) Object.defineProperty(e, "getModifierState", { value: (k: string) => k === "AltGraph" });
      view.contentDOM.dispatchEvent(e);
    });
  // Ctrl+A selects the whole text (CodeMirror's select all), the action stays quiet.
  press({ key: "a", code: "KeyA", keyCode: 65, ctrlKey: true });
  expect(newQuery).not.toHaveBeenCalled();
  expect(view.state.selection.main.from).toBe(0);
  expect(view.state.selection.main.to).toBe("select 1".length);
  // AltGr+E types "€" (Windows reports Ctrl + Alt): no Ctrl+Alt+E action.
  press({ key: "€", code: "KeyE", keyCode: 69, ctrlKey: true, altKey: true }, true);
  expect(openDb).not.toHaveBeenCalled();
  // The editor's own keys still act: Run on Mod+Enter.
  press({ key: "Enter", code: "Enter", keyCode: 13, ctrlKey: true });
  expect(onRun).toHaveBeenCalledWith("current");
  // Outside the editor the bindings act.
  act(() => {
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "a", code: "KeyA", ctrlKey: true }));
  });
  expect(newQuery).toHaveBeenCalledTimes(1);
});

test("dead_key_in_editor (#377): macOS Option+E (a dead key) bound as a shortcut starts its accent in the editor, acts outside", () => {
  const spy = vi.spyOn(navigator, "platform", "get").mockReturnValue("MacIntel");
  onTestFinished(() => spy.mockRestore());
  useSettings.setState({ settings: { ...DEFAULT_SETTINGS, keymap: { "database.open": "Alt+E" } } });
  onTestFinished(() => useSettings.setState({ settings: DEFAULT_SETTINGS }));
  const openDb = vi.fn();
  function Host() {
    useAction("database.open", openDb);
    return <SqlEditor value="select 1" onChange={() => {}} dialect="postgres" onRun={() => {}} />;
  }
  const { container } = render(<Host />);
  const content = container.querySelector(".cm-content") as HTMLElement;
  const init = { key: "Dead", code: "KeyE", altKey: true, bubbles: true, cancelable: true };
  const e = new KeyboardEvent("keydown", init);
  act(() => {
    content.dispatchEvent(e);
  });
  expect(openDb).not.toHaveBeenCalled();
  expect(e.defaultPrevented).toBe(false);
  act(() => {
    window.dispatchEvent(new KeyboardEvent("keydown", init));
  });
  expect(openDb).toHaveBeenCalledTimes(1);
});
