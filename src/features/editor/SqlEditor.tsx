import {
  type CompletionSource,
  autocompletion,
  closeCompletion,
  completionKeymap,
  startCompletion,
} from "@codemirror/autocomplete";
import { defaultKeymap, isolateHistory, toggleComment, toggleLineComment } from "@codemirror/commands";
import { HighlightStyle, LanguageSupport, syntaxHighlighting } from "@codemirror/language";
import { MSSQL, MySQL, PostgreSQL, type SQLDialect, SQLite } from "@codemirror/lang-sql";
import { EditorSelection as CmSelection, type Extension, Prec, RangeSetBuilder, type Text } from "@codemirror/state";
import { Decoration, type DecorationSet, EditorView, ViewPlugin, type ViewUpdate, keymap } from "@codemirror/view";
import { tags as t } from "@lezer/highlight";
import CodeMirror from "@uiw/react-codemirror";
import { type CSSProperties, useEffect, useMemo, useRef } from "react";
import { FOCUS_SCOPE_ATTR, useEffectiveShortcuts } from "../../lib/keymap";
import { isModalOpenOver, matchCombination, matchShortcut } from "../../lib/shortcuts";
import { strings } from "../../lib/strings";
import { useResolvedDark } from "../../lib/theme";
import { onModalOpen } from "../../lib/useModalFocus";
import { ClickHouse, clickHouseUnformattable } from "./clickhouseDialect";
import { registerEditorCommands } from "./editorCommands";
import { type Statement, delimiterAt, splitStatements, statementAt } from "./splitStatements";
import { isComment, tokenize } from "./sqlLexer";
import type { Dialect } from "../../lib/types";
import { useSettings } from "../../stores/settings";
import { isValidFontFamily } from "../settings/bounds";
import { useSyncRef } from "../../lib/useSyncRef";

export type RunMode = "current" | "all";
export interface EditorSelection {
  from: number;
  to: number;
  head: number;
}

interface Props {
  value: string;
  onChange: (value: string) => void;
  dialect: Dialect;
  /** editor.run ("current") / editor.runAll ("all"), bound while the editor has focus. */
  onRun: (mode: RunMode) => void;
  onSelectionChange?: (sel: EditorSelection) => void;
  /** Registers this editor's commands (toggle comment…) for the command palette. */
  tabId?: string;
  /** Replaces lang-sql's keyword completion (see `buildCompletionSource`). */
  completionSource?: CompletionSource | null;
  /** Non-blocking message for the user (a failed format). */
  onNotice?: (message: string) => void;
  /** The CodeMirror view once created (null on unmount), for insert/replace from panels. */
  onView?: (view: EditorView | null) => void;
  /**
   * More extensions of the host's own (a size limit, the field's ARIA attributes), after
   * the editor's. Keep the same value across renders: a new one reconfigures the editor.
   */
  extensions?: Extension;
}

// Mod-Enter (insertBlankLine), Mod-/ (toggleComment) and Mod-i (selectParentSyntax) are
// editor.run / editor.comment / editor.format's keys: dropped, so a rebound action leaves
// its old keys inert. Mod-[ / Mod-] (indentLess / indentMore) are tab.previous / tab.next's
// (spec §5.5: the tab keys win in the editor). Shift-Mod-k (deleteLine) is
// connection.open's key (#88): the app key wins, it must not delete a line on its way.
export const CM_DEFAULT_KEYMAP = defaultKeymap.filter(
  (b) => !["Mod-Enter", "Mod-/", "Mod-i", "Mod-[", "Mod-]", "Shift-Mod-k"].includes(b.key ?? ""),
);
// The completion list's keys (arrows, Enter, Escape…) without the keys that start it
// (Ctrl-Space, and Alt-` / Alt-i on macOS): starting it is editor.complete's (#90), so a
// rebound completion leaves them inert and they never take a custom editor binding.
export const CM_COMPLETION_KEYMAP = completionKeymap.filter((b) => b.run !== startCompletion);

/**
 * The editor's region for the keymap's precedence (spec §5.5 #90): its keys win in it. On
 * the text only, not on the whole editor: in CodeMirror's search panel the app keys act.
 */
export const EDITOR_REGION = EditorView.contentAttributes.of({ [FOCUS_SCOPE_ATTR]: "editor" });

/** Does `e` press one of `specs`? */
const pressed = (e: KeyboardEvent, specs: readonly string[]) => specs.some((s) => matchShortcut(e, s));

export const DIALECTS: Record<Dialect, SQLDialect> = {
  postgres: PostgreSQL,
  mySql: MySQL,
  sqlite: SQLite,
  sqlServer: MSSQL,
  clickHouse: ClickHouse,
};
const FORMAT_LANGUAGE = {
  postgres: "postgresql",
  mySql: "mysql",
  sqlite: "sqlite",
  sqlServer: "transactsql",
  clickHouse: "clickhouse",
} as const satisfies Record<Dialect, string>;

type Formatter = (typeof import("sql-formatter"))["format"];
let formatter: Promise<Formatter> | null = null;
/** sql-formatter is only needed on demand: load it on the first format. */
const loadFormatter = () => (formatter ??= import("sql-formatter").then((m) => m.format));

/** A MySQL `DELIMITER` client command line (sql-formatter knows nothing of it). */
const DELIMITER_LINE = /^\s*DELIMITER\s/im;

/**
 * Formats the selection, or the whole text when nothing is selected, with sql-formatter
 * (upper-case keywords) in ONE transaction, so a single undo restores the original. A text
 * sql-formatter cannot parse is left untouched and `onNotice` gets `formatFailed`. MySQL
 * text holding a `DELIMITER` line, or a selection inside a `DELIMITER` region, is not
 * formatted at all (sql-formatter would break the script): `onNotice` says so.
 */
export async function formatEditor(
  view: EditorView,
  dialect: Dialect,
  onNotice: (message: string) => void,
): Promise<void> {
  const state = view.state;
  const sel = state.selection.main;
  const [from, to] = sel.empty ? [0, state.doc.length] : [sel.from, sel.to];
  const source = state.sliceDoc(from, to);
  if (!source.trim()) return;
  if (
    dialect === "mySql" &&
    (DELIMITER_LINE.test(source) || delimiterAt(state.doc.toString(), from, dialect) !== ";")
  ) {
    onNotice(strings.query.formatDelimiter);
    return;
  }
  if (dialect === "clickHouse" && clickHouseUnformattable(source)) {
    onNotice(strings.query.formatClickHouse);
    return;
  }
  const format = await loadFormatter();
  // The text changed while sql-formatter loaded: formatting the old text would undo edits.
  if (view.state.doc !== state.doc) return;
  let out: string;
  try {
    out = format(source, { language: FORMAT_LANGUAGE[dialect], keywordCase: "upper" });
  } catch {
    onNotice(strings.query.formatFailed);
    return;
  }
  if (out === source) return;
  view.dispatch({
    changes: { from, to, insert: out },
    selection: sel.empty
      ? CmSelection.cursor(Math.min(sel.head, out.length))
      : CmSelection.range(from, from + out.length),
    annotations: isolateHistory.of("full"),
    userEvent: "input.format",
    scrollIntoView: true,
  });
}

/**
 * Inserts `text` at the cursor (replacing the selection) in ONE undoable transaction and
 * puts the cursor after it.
 */
export function insertAtCursor(view: EditorView, text: string): void {
  const sel = view.state.selection.main;
  view.dispatch({
    changes: { from: sel.from, to: sel.to, insert: text },
    selection: CmSelection.cursor(sel.from + text.length),
    annotations: isolateHistory.of("full"),
    userEvent: "input.paste",
    scrollIntoView: true,
  });
  view.focus();
}

// All colors come from the design tokens (they follow data-theme / the system color scheme).
// The user's font reaches the editor only through the --editor-font-family and
// --editor-font-size custom properties set on its container (CSSOM, never CSS text), so
// the theme rules stay static and a settings value can never add a CSS rule.
export const editorThemeSpec = {
  "&": {
    height: "100%",
    color: "var(--text)",
    backgroundColor: "var(--surface)",
    fontSize: "var(--editor-font-size, var(--text-md))",
  },
  ".cm-scroller": {
    fontFamily: "var(--editor-font-family, var(--font-mono))",
    backgroundColor: "var(--surface)",
  },
  ".cm-content": { caretColor: "var(--text)", color: "var(--text)", backgroundColor: "var(--surface)" },
  ".cm-line": { color: "var(--text)" },
  ".cm-cursor, .cm-dropCursor": { borderLeftColor: "var(--text)" },
  "&.cm-focused": { outline: "none" },
  "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection":
    { backgroundColor: "var(--sql-selection)" },
  // The statement Run Current would run (spec §5.1 "requête courante"), while nothing is
  // selected: a line background, so it never hides a selection.
  ".cm-currentStatement": { backgroundColor: "var(--sql-current)" },
  ".cm-gutters": {
    backgroundColor: "var(--surface-2)",
    color: "var(--text-muted)",
    border: "none",
    borderRight: "1px solid var(--border)",
  },
  ".cm-activeLineGutter": { backgroundColor: "var(--surface)", color: "var(--text)" },
  ".cm-tooltip": {
    backgroundColor: "var(--surface-2)",
    color: "var(--text)",
    border: "1px solid var(--border)",
  },
  ".cm-tooltip-autocomplete ul li[aria-selected]": {
    backgroundColor: "var(--accent-strong)",
    color: "var(--accent-contrast)",
  },
  // CodeMirror draws the type icons at 60 %: white at 60 % on --accent-strong is ≈3:1 (#107).
  ".cm-tooltip-autocomplete ul li[aria-selected] .cm-completionIcon": { opacity: 1 },
};

/** `dark` only selects CodeMirror's base theme; every color comes from the tokens. */
export const buildEditorTheme = (dark: boolean) => EditorView.theme(editorThemeSpec, { dark });

/**
 * The container style carrying the user's font. A family outside the safe grammar is
 * ignored (defence in depth: the settings store and the backend reject it already); an
 * empty one leaves the `--font-mono` fallback.
 */
export function editorFontStyle(fontFamily: string, fontSize?: number): CSSProperties {
  const vars: Record<string, string> = {};
  if (fontFamily && isValidFontFamily(fontFamily)) vars["--editor-font-family"] = fontFamily;
  if (fontSize && Number.isFinite(fontSize)) vars["--editor-font-size"] = `${fontSize}px`;
  return { height: "100%", ...vars } as CSSProperties;
}

/**
 * SQL colours of spec §5.1, by role, from the --sql-* tokens (dark / light in tokens.css):
 * keywords (types, booleans and NULL too), functions (the dialect's builtins), numbers,
 * strings, comments. Quoted identifiers are names: plain text, not strings.
 */
export const sqlHighlightStyle = HighlightStyle.define([
  { tag: [t.keyword, t.operatorKeyword, t.modifier, t.typeName, t.bool, t.null], color: "var(--sql-keyword)" },
  { tag: [t.standard(t.name), t.function(t.variableName)], color: "var(--sql-function)" },
  { tag: t.number, color: "var(--sql-number)" },
  { tag: t.string, color: "var(--sql-string)" },
  { tag: t.special(t.string), color: "var(--text)" },
  { tag: [t.lineComment, t.blockComment], color: "var(--sql-comment)" },
]);

export const highlight = syntaxHighlighting(sqlHighlightStyle);

/** Longer texts get no current-statement highlight: it splits the whole text on each edit. */
const CURRENT_STATEMENT_MAX = 200_000;
const currentStatementLine = Decoration.line({ class: "cm-currentStatement" });

/**
 * Highlights the lines of the statement Run Current would run (`statementAt` of the
 * cursor, as QueryTab's run): nothing while a selection is made (the selection runs).
 */
export function currentStatementHighlight(dialect: Dialect) {
  let split: { doc: Text; stmts: Statement[] } | null = null;
  const build = (view: EditorView): DecorationSet => {
    const { state } = view;
    const sel = state.selection.main;
    if (!sel.empty || state.doc.length > CURRENT_STATEMENT_MAX) return Decoration.none;
    if (split?.doc !== state.doc) split = { doc: state.doc, stmts: splitStatements(state.doc.toString(), dialect) };
    const stmt = statementAt(split.stmts, sel.head);
    if (!stmt) return Decoration.none;
    // A comment after the previous `;` belongs to this statement: the band starts at its
    // first code line. A MySQL executable comment (`/*! … */`) is code: the server runs it.
    const code = tokenize(state.sliceDoc(stmt.from, stmt.to), dialect).find(
      (tok) => !isComment(tok) || tok.executable,
    );
    const start = stmt.from + (code?.from ?? 0);
    const builder = new RangeSetBuilder<Decoration>();
    const last = state.doc.lineAt(stmt.to).number;
    for (let n = state.doc.lineAt(start).number; n <= last; n++) {
      const line = state.doc.line(n);
      builder.add(line.from, line.from, currentStatementLine);
    }
    return builder.finish();
  };
  return ViewPlugin.fromClass(
    class {
      decorations: DecorationSet;
      constructor(view: EditorView) {
        this.decorations = build(view);
      }
      update(u: ViewUpdate) {
        if (u.docChanged || u.selectionSet) this.decorations = build(u.view);
      }
    },
    { decorations: (v) => v.decorations },
  );
}

export function SqlEditor({
  value,
  onChange,
  dialect,
  onRun,
  onSelectionChange,
  tabId,
  completionSource,
  onNotice,
  onView,
  extensions: hostExtensions,
}: Props) {
  // Latest callbacks and inputs, so the extensions never have to be rebuilt for them.
  const runRef = useRef(onRun);
  useSyncRef(runRef, onRun);
  const completionRef = useRef(completionSource);
  useSyncRef(completionRef, completionSource);
  const noticeRef = useRef(onNotice);
  useSyncRef(noticeRef, onNotice);
  const viewCbRef = useRef(onView);
  useSyncRef(viewCbRef, onView);
  useEffect(() => () => viewCbRef.current?.(null), []);
  const dialectRef = useRef(dialect);
  useSyncRef(dialectRef, dialect);
  // The effective combinations, read by the keymap below through a ref: a keymap change
  // in the settings applies at once without rebuilding the extensions.
  const keys = {
    run: useEffectiveShortcuts("editor.run"),
    runAll: useEffectiveShortcuts("editor.runAll"),
    format: useEffectiveShortcuts("editor.format"),
    comment: useEffectiveShortcuts("editor.comment"),
    complete: useEffectiveShortcuts("editor.complete"),
  };
  const keysRef = useRef(keys);
  useSyncRef(keysRef, keys);

  const viewRef = useRef<EditorView | null>(null);
  // A modal opening over the editor (Save query, the palette…) closes an open completion:
  // its popup would stay drawn above the dialog (its blur may never come, #42).
  useEffect(
    () =>
      onModalOpen(() => {
        if (viewRef.current) closeCompletion(viewRef.current);
      }),
    [],
  );
  const formatRef = useRef(() => {
    const view = viewRef.current;
    if (view) void formatEditor(view, dialectRef.current, (m) => noticeRef.current?.(m));
  });
  useEffect(() => {
    if (!tabId) return;
    return registerEditorCommands(tabId, {
      focus: () => viewRef.current?.focus(),
      toggleComment: () => {
        const view = viewRef.current;
        if (!view) return;
        view.focus();
        toggleComment(view);
      },
      format: () => {
        viewRef.current?.focus();
        formatRef.current();
      },
    });
  }, [tabId]);

  const dark = useResolvedDark();
  const fontFamily = useSettings((s) => s.settings.editorFontFamily);
  const fontSize = useSettings((s) => s.settings.editorFontSize);
  const extensions = useMemo(
    () => [
      // The language without lang-sql's keyword completion: ours replaces it.
      new LanguageSupport(DIALECTS[dialect].language),
      autocompletion({
        override: [(ctx) => completionRef.current?.(ctx) ?? null],
        // Its keys come after the app keymap below, starting it left to editor.complete.
        defaultKeymap: false,
      }),
      EDITOR_REGION,
      buildEditorTheme(dark),
      highlight,
      currentStatementHighlight(dialect),
      EditorView.lineWrapping,
      Prec.highest(
        keymap.of([
          {
            // Matched like the app shortcuts (matchShortcut: letters as the layout types them).
            any: (view, e) => {
              // Behind a dialog the app keys are off; in the dialog that holds it they act.
              if (isModalOpenOver(view.dom)) return false;
              const k = keysRef.current;
              // Holding a combination acts once: its repeats are swallowed, not passed on.
              if (e.repeat) {
                return [k.run, k.runAll, k.format, k.comment, k.complete].some((specs) =>
                  specs.some((s) => matchCombination(e, s)),
                );
              }
              if (pressed(e, k.run)) {
                runRef.current("current");
                return true;
              }
              if (pressed(e, k.runAll)) {
                runRef.current("all");
                return true;
              }
              if (pressed(e, k.format)) {
                formatRef.current();
                return true;
              }
              if (pressed(e, k.comment)) return toggleLineComment(view);
              if (pressed(e, k.complete)) return startCompletion(view);
              return false;
            },
          },
        ]),
      ),
      // After the app keys (same precedence, later = lower): an app binding always wins.
      Prec.highest(keymap.of(CM_COMPLETION_KEYMAP)),
      keymap.of(CM_DEFAULT_KEYMAP),
      hostExtensions ?? [],
    ],
    [dialect, dark, hostExtensions],
  );

  return (
    <CodeMirror
      value={value}
      height="100%"
      style={editorFontStyle(fontFamily, fontSize)}
      aria-label={strings.query.editorLabel}
      theme="none"
      extensions={extensions}
      // No active-line band: the current statement is highlighted instead (§5.1).
      // The default and completion keymaps come filtered above (app keys win, #88 / #90).
      basicSetup={{
        lineNumbers: true,
        foldGutter: false,
        highlightActiveLine: false,
        autocompletion: false,
        defaultKeymap: false,
        completionKeymap: false,
        // No fold gutter, and Ctrl+Shift+[ / ] are the workspace keys off macOS (#41).
        foldKeymap: false,
      }}
      onChange={onChange}
      onCreateEditor={(view) => {
        viewRef.current = view;
        viewCbRef.current?.(view);
      }}
      onUpdate={(u) => {
        if (onSelectionChange && (u.selectionSet || u.docChanged)) {
          const r = u.state.selection.main;
          onSelectionChange({ from: r.from, to: r.to, head: r.head });
        }
      }}
    />
  );
}
