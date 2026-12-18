import {
  type CompletionContext,
  type CompletionResult,
  autocompletion,
  closeCompletion,
  startCompletion,
} from "@codemirror/autocomplete";
import { toggleLineComment } from "@codemirror/commands";
import { StreamLanguage } from "@codemirror/language";
import { Prec } from "@codemirror/state";
import { EditorView, keymap } from "@codemirror/view";
import CodeMirror from "@uiw/react-codemirror";
import { ChevronDown, CircleStop, Copy, Eraser, Play } from "lucide-react";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useEffectiveShortcut, useEffectiveShortcuts } from "../../lib/keymap";
import { ariaShortcut, formatShortcut } from "../../lib/platform";
import { isModalOpen, matchCombination, matchShortcut } from "../../lib/shortcuts";
import { strings } from "../../lib/strings";
import { useResolvedDark } from "../../lib/theme";
import { tip } from "../../lib/tooltip";
import { toAppError } from "../../lib/errors";
import { onModalOpen } from "../../lib/useModalFocus";
import { useChrome } from "../../stores/chrome";
import { useSettings } from "../../stores/settings";
import { type Tab, type Workspace, useWorkspaces } from "../../stores/workspaces";
import {
  CM_COMPLETION_KEYMAP,
  CM_DEFAULT_KEYMAP,
  EDITOR_REGION,
  buildEditorTheme,
  editorFontStyle,
  highlight,
  insertAtCursor,
} from "../editor/SqlEditor";
import { MenuButton } from "../grid/MenuButton";
import { ConfirmRunDialog } from "../safety/ConfirmRunDialog";
import { copyText } from "../sidebar/sqlActions";
import { usePaneFocused } from "../workspace/paneContext";
import { useLiveEnv } from "../workspace/useLiveEnv";
import { inertText } from "./formatReply";
import { REDIS_COMMANDS } from "./redisCommands";
import {
  type OutputEntry,
  type PendingConfirmation,
  dismissConfirmation,
  outputText,
  schemaName,
  useConsoleRun,
} from "./useConsoleRun";
import { useSyncRef } from "../../lib/useSyncRef";

const S = strings.console;
const SAVE_DEBOUNCE_MS = 300;

/** A toolbar button without its text colour (one colour per class string, #129). */
const btnBase =
  "flex h-6 shrink-0 items-center justify-center gap-1 rounded-md border border-pill-border bg-btn px-2 text-sm outline-none hover:bg-seg-sel focus-visible:focus-ring aria-expanded:bg-seg-sel disabled:text-icon-dim disabled:hover:bg-btn";
const btn = `${btnBase} text-text`;

// ---- Editor: one command per line, `#` comments, command names completed. ----

/**
 * Colours only (comment lines, the first word, quoted strings, numbers): what a line means
 * is the backend's to say. A `#` opens a comment at the start of a line only, like the
 * backend reads it.
 */
const redisLanguage = StreamLanguage.define<{ first: boolean }>({
  startState: () => ({ first: true }),
  token(stream, state) {
    if (stream.sol()) state.first = true;
    if (stream.eatSpace()) return null;
    if (state.first && stream.peek() === "#") {
      stream.skipToEnd();
      return "lineComment";
    }
    const first = state.first;
    state.first = false;
    const quote = stream.peek();
    if (quote === '"' || quote === "'") {
      stream.next();
      for (let c = stream.next(); c !== undefined && c !== quote; c = stream.next()) if (c === "\\") stream.next();
      return "string";
    }
    stream.eatWhile(/[^\s"']/);
    if (first) return "keyword";
    return /^[-+]?\d+(\.\d+)?$/.test(stream.current()) ? "number" : null;
  },
  languageData: { commentTokens: { line: "#" } },
});

const COMMAND_OPTIONS = REDIS_COMMANDS.map((label) => ({ label, type: "keyword" }));

/** Completes the first word of a line with a command name (never an argument). */
export function consoleCompletionSource(ctx: CompletionContext): CompletionResult | null {
  const line = ctx.state.doc.lineAt(ctx.pos);
  const word = /^[ \t]*([A-Za-z_.-]*)$/.exec(line.text.slice(0, ctx.pos - line.from));
  if (!word || (word[1] === "" && !ctx.explicit)) return null;
  return { from: ctx.pos - word[1].length, options: COMMAND_OPTIONS, validFor: /^[A-Za-z_.-]*$/ };
}

/** The line Run Current runs, in the token the SQL editor gives its current statement. */
const activeLineTheme = EditorView.theme({ ".cm-activeLine": { backgroundColor: "var(--sql-current)" } });

const pressed = (e: KeyboardEvent, specs: readonly string[]) => specs.some((s) => matchShortcut(e, s));

type RunMode = "current" | "all";

interface EditorProps {
  value: string;
  onChange: (value: string) => void;
  /** editor.run ("current") / editor.runAll ("all"), bound while the editor has the focus. */
  onRun: (mode: RunMode) => void;
  onView: (view: EditorView | null) => void;
}

/** The console's CodeMirror editor: the SQL editor's theme, keymap and focus scope, without SQL. */
function ConsoleEditor({ value, onChange, onRun, onView }: EditorProps) {
  const runRef = useRef(onRun);
  useSyncRef(runRef, onRun);
  const viewCb = useRef(onView);
  useSyncRef(viewCb, onView);
  const viewRef = useRef<EditorView | null>(null);
  useEffect(() => () => viewCb.current(null), []);
  const keys = {
    run: useEffectiveShortcuts("editor.run"),
    runAll: useEffectiveShortcuts("editor.runAll"),
    comment: useEffectiveShortcuts("editor.comment"),
    complete: useEffectiveShortcuts("editor.complete"),
  };
  const keysRef = useRef(keys);
  useSyncRef(keysRef, keys);
  // A modal opening over the editor closes an open completion (its popup would stay above it).
  useEffect(
    () =>
      onModalOpen(() => {
        if (viewRef.current) closeCompletion(viewRef.current);
      }),
    [],
  );
  const dark = useResolvedDark();
  const fontFamily = useSettings((s) => s.settings.editorFontFamily);
  const fontSize = useSettings((s) => s.settings.editorFontSize);
  const extensions = useMemo(
    () => [
      redisLanguage,
      autocompletion({ override: [consoleCompletionSource], defaultKeymap: false }),
      EDITOR_REGION,
      EditorView.contentAttributes.of({ "aria-label": S.editorLabel }),
      buildEditorTheme(dark),
      activeLineTheme,
      highlight,
      EditorView.lineWrapping,
      Prec.highest(
        keymap.of([
          {
            any: (view, e) => {
              if (isModalOpen()) return false;
              const k = keysRef.current;
              // Holding a combination acts once: its repeats are swallowed, not passed on.
              if (e.repeat) {
                return [k.run, k.runAll, k.comment, k.complete].some((specs) => specs.some((s) => matchCombination(e, s)));
              }
              if (pressed(e, k.run)) {
                runRef.current("current");
                return true;
              }
              if (pressed(e, k.runAll)) {
                runRef.current("all");
                return true;
              }
              if (pressed(e, k.comment)) return toggleLineComment(view);
              if (pressed(e, k.complete)) return startCompletion(view);
              return false;
            },
          },
        ]),
      ),
      Prec.highest(keymap.of(CM_COMPLETION_KEYMAP)),
      keymap.of(CM_DEFAULT_KEYMAP),
    ],
    [dark],
  );
  return (
    <CodeMirror
      value={value}
      height="100%"
      style={editorFontStyle(fontFamily, fontSize)}
      theme="none"
      extensions={extensions}
      basicSetup={{
        lineNumbers: true,
        foldGutter: false,
        highlightActiveLine: true,
        autocompletion: false,
        defaultKeymap: false,
        completionKeymap: false,
        foldKeymap: false,
      }}
      onChange={onChange}
      onCreateEditor={(view) => {
        viewRef.current = view;
        viewCb.current(view);
      }}
    />
  );
}

// ---- Output: a virtualized log of inert text rows. ----

/** Height of a row of the log, in px (entry heads and reply lines alike). */
const ROW_PX = 20;
/** Rows drawn above and below the visible ones. */
const OVERSCAN = 10;
/** The height assumed before the log is laid out (and where nothing is: tests). */
const FALLBACK_HEIGHT = 600;

type Row =
  | { kind: "dropped" }
  | { kind: "head"; entry: OutputEntry }
  | { kind: "line"; entry: OutputEntry; text: string };

function OutputLog({ entries, dropped }: { entries: OutputEntry[]; dropped: number }) {
  const box = useRef<HTMLDivElement>(null);
  const [top, setTop] = useState(0);
  const [height, setHeight] = useState(FALLBACK_HEIGHT);
  /** The view follows new output while it shows the end of the log. */
  const stick = useRef(true);

  // Where each entry starts, in rows: a note is its lines, a reply its head then its lines.
  const lead = dropped > 0 ? 1 : 0;
  const starts = useMemo(() => {
    const out = new Array<number>(entries.length + 1);
    let at = lead;
    for (let i = 0; i < entries.length; i++) {
      out[i] = at;
      at += entries[i].lines.length + (entries[i].kind === "note" ? 0 : 1);
    }
    out[entries.length] = at;
    return out;
  }, [entries, lead]);
  const total = starts[entries.length];

  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const measure = () => setHeight(el.clientHeight || FALLBACK_HEIGHT);
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  useLayoutEffect(() => {
    const el = box.current;
    // A cleared log follows its next output again.
    if (total === 0) stick.current = true;
    if (!el || !stick.current) return;
    const end = Math.max(0, total * ROW_PX - height);
    el.scrollTop = end;
    setTop(end);
  }, [total, height]);

  const first = Math.max(0, Math.floor(top / ROW_PX) - OVERSCAN);
  const last = Math.min(total, Math.ceil((top + height) / ROW_PX) + OVERSCAN);
  const rows: { at: number; row: Row }[] = [];
  if (first < last) {
    // The entry holding row `first` (binary search), then on from there.
    let lo = 0;
    let hi = entries.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (starts[mid + 1] <= first) lo = mid + 1;
      else hi = mid;
    }
    if (lead === 1 && first === 0) rows.push({ at: 0, row: { kind: "dropped" } });
    for (let i = lo; i < entries.length && starts[i] < last; i++) {
      const e = entries[i];
      const head = e.kind === "note" ? 0 : 1;
      for (let at = Math.max(first, starts[i]); at < Math.min(last, starts[i + 1]); at++) {
        const offset = at - starts[i];
        rows.push({ at, row: head === 1 && offset === 0 ? { kind: "head", entry: e } : { kind: "line", entry: e, text: e.lines[offset - head] } });
      }
    }
  }

  return (
    <div
      ref={box}
      role="log"
      // Not a live region: a busy console would talk over itself. A batch's end is said once,
      // by the tab's status line.
      aria-live="off"
      aria-label={S.outputLabel}
      tabIndex={0}
      onScroll={(e) => {
        const el = e.currentTarget;
        setTop(el.scrollTop);
        stick.current = el.scrollTop + (el.clientHeight || height) >= total * ROW_PX - 2 * ROW_PX;
      }}
      className="h-full overflow-auto bg-surface font-mono text-sm outline-none focus-visible:focus-ring-inset"
    >
      {total === 0 ? (
        <p className="p-3 font-sans text-muted">{S.outputEmpty}</p>
      ) : (
        <div style={{ height: total * ROW_PX, position: "relative", minWidth: "max-content" }}>
          <div style={{ position: "absolute", top: first * ROW_PX, left: 0, minWidth: "100%" }}>
            {rows.map(({ at, row }) => (
              <OutputRow key={at} row={row} dropped={dropped} />
            ))}
          </div>
        </div>
      )}
    </div>
  );
}

const rowStyle = { height: ROW_PX, lineHeight: `${ROW_PX}px` };

/** One row. Everything from a reply is a text node: React escapes it, nothing is parsed. */
function OutputRow({ row, dropped }: { row: Row; dropped: number }) {
  if (row.kind === "dropped") {
    return (
      <div data-row="dropped" style={rowStyle} className="overflow-hidden px-3 whitespace-pre text-muted">
        {S.droppedNote(dropped)}
      </div>
    );
  }
  const { entry } = row;
  if (row.kind === "head") {
    return (
      <div data-row="head" style={rowStyle} className="flex gap-3 overflow-hidden border-t border-grid-sep px-3 whitespace-pre text-muted">
        <span>{entry.line === null ? "" : S.lineLabel(entry.line)}</span>
        <span>{entry.type}</span>
        {entry.elapsedMs !== null && <span>{S.elapsed(entry.elapsedMs)}</span>}
      </div>
    );
  }
  const colour = entry.kind === "error" ? "text-danger-text" : entry.kind === "note" ? "text-muted" : "text-text";
  return (
    // Clipped to its own height: stacked combining marks must not paint over the rows around it.
    <div data-row={entry.kind} style={rowStyle} className={`overflow-hidden px-3 whitespace-pre ${colour}`}>
      {row.text}
    </div>
  );
}

// ---- The confirmation: the lines the backend named, as typed. ----

/** A batch of more lines than this lists only the lines to confirm (every one of them). */
const MAX_LISTED_LINES = 200;
/** Characters shown of a line that needs no confirmation: its start and its end. */
const MAX_OTHER_LINE_CHARS = 2_000;

/** A line that needs no confirmation: whole, or its head and its tail around a marked cut. */
function shortened(text: string): string {
  if (text.length <= MAX_OTHER_LINE_CHARS) return inertText(text);
  const half = MAX_OTHER_LINE_CHARS / 2;
  return inertText(text.slice(0, half)) + S.confirm.cut(text.length - 2 * half) + inertText(text.slice(-half));
}

/**
 * What the confirmation lists: **every line the backend wants confirmed, whole** (a batch
 * with too many or too long ones never gets here: `confirmationRefusal`), and the other lines
 * of the batch when it is short. Text goes through `inertText`: a pasted line cannot hide a
 * character or reorder what is read before it is confirmed.
 */
export function confirmationView(pending: PendingConfirmation) {
  const flagged = new Set(pending.flagged);
  const total = pending.sent.length;
  const listAll = total <= MAX_LISTED_LINES;
  const shown = pending.sent.flatMap((_, i) => (listAll || flagged.has(i) ? [i] : []));
  const at = new Map(shown.map((index, position) => [index, position]));
  const positions = (indices: number[]) => indices.flatMap((i) => (at.has(i) ? [at.get(i) as number] : []));
  return {
    statements: shown.map((i) => (flagged.has(i) ? inertText(pending.sent[i]) : shortened(pending.sent[i]))),
    labels: shown.map((i) => S.lineLabel(pending.batch[i].line)),
    flagged: positions(pending.flagged),
    dangerous: positions(pending.dangerous),
    note: listAll ? undefined : S.confirm.onlyFlagged(shown.length, total),
  };
}

// ---- The tab. ----

/** No element has the focus (its owner was just removed): a new editor may take it. */
function focusIsIdle(): boolean {
  const el = document.activeElement;
  return !el || el === document.body || el.hasAttribute("data-tab-content");
}

type QueryTabT = Extract<Tab, { kind: "query" }>;

function currentTab(wsId: string, tabId: string): QueryTabT | null {
  const t = useWorkspaces
    .getState()
    .workspaces.find((w) => w.id === wsId)
    ?.tabs.find((x) => x.id === tabId);
  return t?.kind === "query" ? t : null;
}

/** The lines of `text`, split like CodeMirror splits a document. */
const linesOf = (text: string) => text.split(/\r\n?|\n/);

interface Props {
  workspace: Workspace;
  tab: QueryTabT;
}

/**
 * The command console of a key-value workspace (Redis): a query tab whose text is commands,
 * one per line, and whose output is their replies. The backend classifies, guards and runs
 * (`useConsoleRun`); this component only says which lines of the editor to send and shows
 * what came back.
 *
 * The text stays in `tab.sql` for the life of the tab (a tab switch, a change of pane) but is
 * not saved with the session (`stores/session.ts`): a console line may hold a password and
 * the interface cannot tell which one does.
 */
export function RedisConsoleTab({ workspace, tab }: Props) {
  const wsId = workspace.id;
  const tabId = tab.id;
  const consoleRun = useConsoleRun(workspace, tab);
  const { running, pending, problems } = consoleRun;
  const env = useLiveEnv(workspace);
  const [text, setText] = useState(tab.sql);
  const textRef = useRef(tab.sql);
  const viewRef = useRef<EditorView | null>(null);
  const rootRef = useRef<HTMLDivElement>(null);
  const saveTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const paneFocused = usePaneFocused();
  const paneFocusedRef = useRef(paneFocused);
  useSyncRef(paneFocusedRef, paneFocused);

  const flush = useCallback(() => {
    if (saveTimer.current) {
      clearTimeout(saveTimer.current);
      saveTimer.current = null;
    }
    useWorkspaces.getState().updateTab(wsId, tabId, { sql: textRef.current });
  }, [wsId, tabId]);

  // A remount (the tab changed pane) starts from the text the old editor flushed on its way out.
  useEffect(() => {
    const sql = currentTab(wsId, tabId)?.sql;
    if (sql === undefined || sql === textRef.current) return;
    textRef.current = sql;
    setText(sql);
  }, [wsId, tabId]);

  // Keep pending text when the tab unmounts (tab switch, change of pane).
  useEffect(
    () => () => {
      if (saveTimer.current) flush();
    },
    [flush],
  );

  // A confirmation left open when the tab leaves the screen is given up: the lines it holds
  // go with its dialog (nothing ran, and nothing can be confirmed later without being seen).
  useEffect(() => () => dismissConfirmation(tabId), [tabId]);

  const onChange = (v: string) => {
    if (notice) setNotice(null);
    textRef.current = v;
    setText(v);
    if (saveTimer.current) clearTimeout(saveTimer.current);
    saveTimer.current = setTimeout(flush, SAVE_DEBOUNCE_MS);
  };

  /** Every line of the editor, as typed. */
  const editorLines = () => linesOf(viewRef.current?.state.doc.toString() ?? textRef.current);

  /**
   * In-tab keys act only where the focus is: in a split view, a key pressed in the other
   * pane never runs this tab's text.
   */
  const focusInPane = () => {
    const root = rootRef.current;
    const pane = root?.closest("[data-pane]") ?? root;
    return !!pane && pane.contains(document.activeElement);
  };

  /** "current": the cursor's line, or every line the selection touches; "all": the whole text. */
  const runMode = (mode: RunMode) => {
    const doc = viewRef.current?.state.doc;
    if (mode === "all" || !doc) return void consoleRun.run(editorLines(), 1);
    const sel = viewRef.current!.state.selection.main;
    const from = doc.lineAt(sel.from).number;
    let to = doc.lineAt(sel.to).number;
    // A selection that ends at the very start of a line does not take that line.
    if (!sel.empty && to > from && sel.to === doc.line(to).from) to -= 1;
    const lines: string[] = [];
    for (let n = from; n <= to; n++) lines.push(doc.line(n).text);
    void consoleRun.run(lines, from);
  };
  const runModeRef = useRef(runMode);
  useSyncRef(runModeRef, runMode);
  const runFromKeys = (mode: RunMode) => {
    if (paneFocusedRef.current && focusInPane()) runModeRef.current(mode);
  };
  // Running disables the button that was pressed: the focus goes to the editor, not <body>.
  const runFromToolbar = (mode: RunMode) => {
    runMode(mode);
    viewRef.current?.focus();
  };

  // ---- Sidebar requests (History): insert at the cursor, run the whole tab. ----
  const insert = (commands: string) => {
    const view = viewRef.current;
    if (view) return insertAtCursor(view, commands);
    onChange(textRef.current + commands);
  };
  const insertRef = useRef(insert);
  useSyncRef(insertRef, insert);
  const insertRequest = useChrome((s) => s.editorInserts[tabId]);
  useEffect(() => {
    const commands = useChrome.getState().takeInsert(tabId);
    if (commands !== null) insertRef.current(commands);
  }, [insertRequest, tabId]);
  const runRequest = useChrome((s) => s.runRequests[tabId]);
  useEffect(() => {
    if (useChrome.getState().takeRun(tabId)) runModeRef.current("all");
  }, [runRequest, tabId]);

  const copy = async () => {
    try {
      await copyText(outputText(tabId));
      setNotice(S.copied);
    } catch (e) {
      setNotice(S.copyFailed(toAppError(e).message));
    }
  };

  const runShortcut = useEffectiveShortcut("editor.run");
  const runAllShortcut = useEffectiveShortcut("editor.runAll");
  const dbName = inertText(consoleRun.db !== null ? schemaName(consoleRun.db) : (workspace.currentSchema ?? ""));
  const confirmation = useMemo(() => (pending ? confirmationView(pending) : null), [pending]);

  return (
    <div ref={rootRef} className="flex h-full min-h-0 flex-col">
      <div
        role="group"
        aria-label={S.toolbarLabel}
        className="flex h-9 shrink-0 items-center gap-1.5 border-b border-grid-sep bg-bottom px-2"
      >
        {dbName !== "" && (
          <span
            data-console-db=""
            className="rounded-md border border-pill-border bg-pill px-2 font-mono text-sm text-text"
            {...tip(S.dbLabel(dbName))}
          >
            <span aria-hidden="true">{dbName}</span>
            <span className="sr-only">{S.dbLabel(dbName)}</span>
          </span>
        )}
        {/* What runs now: shown, not announced (it changes with every command). */}
        <span data-console-running="" className="min-w-0 truncate text-sm text-muted">
          {running ? (consoleRun.runningLine !== null ? S.running(consoleRun.runningLine) : S.runningBatch) : ""}
        </span>
        {/* Mounted empty: a live region announces what changes in it, not its own arrival. */}
        <span role="status" className="min-w-0 truncate text-sm text-muted">
          {notice}
        </span>
        {/* The end of a batch, said once (the log is not a live region). */}
        <span role="status" className="sr-only">
          {consoleRun.announce}
        </span>
        <span className="ml-auto" />
        <button type="button" className={btn} onClick={() => void copy()}>
          <Copy aria-hidden size={14} strokeWidth={1.6} />
          {S.copy}
        </button>
        <button type="button" className={btn} onClick={consoleRun.clear}>
          <Eraser aria-hidden size={14} strokeWidth={1.6} />
          {S.clear}
        </button>
        {running && (
          <button
            type="button"
            className={`${btnBase} text-danger-text`}
            onClick={() => {
              consoleRun.cancel();
              viewRef.current?.focus();
            }}
          >
            <CircleStop aria-hidden size={14} strokeWidth={1.6} />
            {S.cancel}
          </button>
        )}
        <div className="flex">
          <button
            type="button"
            className={`${btn} rounded-r-none`}
            {...tip(S.runCurrentHint, formatShortcut(runShortcut))}
            aria-keyshortcuts={ariaShortcut(runShortcut)}
            onClick={() => runFromToolbar("current")}
            disabled={running}
          >
            <Play aria-hidden size={13} strokeWidth={1.8} />
            {S.runCurrent}
          </button>
          <MenuButton
            label={S.runMenu}
            title={S.runMenu}
            menuLabel={S.runMenuLabel}
            align="end"
            disabled={running}
            className={`${btn} -ml-px rounded-l-none px-1`}
            items={[
              { label: S.runCurrent, shortcut: runShortcut, onSelect: () => runFromToolbar("current") },
              { label: S.runAll, shortcut: runAllShortcut, onSelect: () => runFromToolbar("all") },
            ]}
          >
            <ChevronDown aria-hidden size={13} strokeWidth={1.8} />
          </MenuButton>
        </div>
      </div>
      <div className="min-h-0 flex-1 basis-2/5">
        <ConsoleEditor
          value={text}
          onChange={onChange}
          onRun={runFromKeys}
          onView={(v) => {
            viewRef.current = v;
            if (!v) return;
            // Opened by the user (Ctrl+T, palette): the editor takes the focus (#39). A modal
            // that holds the focus keeps it; an idle focus is not taken from the other pane.
            const wanted = useWorkspaces.getState().focusTabId === tabId;
            if (wanted) useWorkspaces.getState().clearFocusTab();
            const inModal = document.activeElement?.closest('[role="dialog"], [aria-modal="true"]');
            if ((wanted && !inModal) || (focusIsIdle() && paneFocusedRef.current)) v.focus();
          }}
        />
      </div>
      {/* Always mounted: an alert is announced when its content arrives. */}
      <div className={`flex shrink-0 items-start gap-2 bg-surface px-3 text-sm ${problems.length > 0 ? "border-t border-border py-1.5" : ""}`}>
        <div role="alert" aria-label={S.alertsLabel} className="min-w-0 flex-1 text-danger-text">
          {problems.length > 0 && (
            <ul className="flex max-h-32 flex-col gap-0.5 overflow-auto">
              {problems.map((p, i) => (
                <li key={i} className="break-words">
                  {p.line === null ? p.text : S.lineProblem(p.line, p.text)}
                </li>
              ))}
              {/* Said only when it is known; else that part of the batch may have gone. */}
              <li className="text-muted">{consoleRun.nothingSent ? S.nothingSent : S.maybeSent}</li>
            </ul>
          )}
        </div>
        {problems.length > 0 && (
          <button type="button" className={btn} onClick={consoleRun.dismissProblems}>
            {S.dismissAlerts}
          </button>
        )}
      </div>
      <div className="min-h-0 flex-1 basis-3/5 border-t border-border">
        <OutputLog entries={consoleRun.entries} dropped={consoleRun.dropped} />
      </div>
      {pending && confirmation && (
        <ConfirmRunDialog
          connectionName={workspace.name}
          envTag={env.envTag}
          safeMode={env.mode}
          statements={confirmation.statements}
          flagged={confirmation.flagged}
          dangerous={confirmation.dangerous}
          labels={confirmation.labels}
          note={confirmation.note}
          onCancel={consoleRun.dismiss}
          onRun={() => consoleRun.confirm(editorLines())}
        />
      )}
    </div>
  );
}
