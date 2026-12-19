import { autocompletion, closeCompletion, startCompletion } from "@codemirror/autocomplete";
import { json } from "@codemirror/lang-json";
import { Prec } from "@codemirror/state";
import { EditorView, keymap, placeholder } from "@codemirror/view";
import CodeMirror, { ExternalChange } from "@uiw/react-codemirror";
import { ChevronDown, ChevronRight, CircleStop, Play, RotateCcw } from "lucide-react";
import { type FormEvent, type ReactNode, useEffect, useId, useLayoutEffect, useMemo, useRef } from "react";
import { useEffectiveShortcuts } from "../../lib/keymap";
import { isModalOpen, matchCombination, matchShortcut } from "../../lib/shortcuts";
import { strings } from "../../lib/strings";
import { useResolvedDark } from "../../lib/theme";
import { tip } from "../../lib/tooltip";
import type { DocumentQuery } from "../../lib/types";
import { onModalOpen } from "../../lib/useModalFocus";
import { type QueryDraft, type QueryField } from "../../stores/documentTabs";
import { useSettings } from "../../stores/settings";
import { CM_COMPLETION_KEYMAP, CM_DEFAULT_KEYMAP, EDITOR_REGION, editorFontStyle, editorThemeSpec, highlight } from "../editor/SqlEditor";
import { queryCompletionSource } from "./queryCompletion";
import { useSyncRef } from "../../lib/useSyncRef";

const S = strings.documents;

/** The JSON inputs, in the bar's order (the filter first, always shown; the others folded). */
const JSON_OPTIONS = ["project", "sort", "collation", "hint"] as const satisfies readonly QueryField[];
const NUMBER_OPTIONS = ["skip", "limit", "maxTimeMS"] as const satisfies readonly QueryField[];
type JsonField = "filter" | (typeof JSON_OPTIONS)[number];
type NumberField = (typeof NUMBER_OPTIONS)[number];

/** Field names the completion offers in each JSON input (operators in the filter only). */
const COMPLETES: Partial<Record<JsonField, { operators: boolean }>> = {
  filter: { operators: true },
  project: { operators: false },
  sort: { operators: false },
};

/**
 * The query the bar's texts make. The JSON inputs (filter, project, sort, collation, hint)
 * go as typed, untouched: the backend reads them (JSON5 as Extended JSON) and says what is
 * wrong. Only skip, limit and maxTimeMS are numbers on the wire: empty is "none" (the
 * backend's default time limit for maxTimeMS), else a whole number of 0 or more, which the
 * backend checks against its own bounds. A number that is not one comes back as an error
 * under its input, worded like the backend's, and nothing is sent.
 */
export function toQuery(draft: QueryDraft): { query: DocumentQuery } | { errors: Partial<Record<QueryField, string>> } {
  const errors: Partial<Record<QueryField, string>> = {};
  const count = (field: NumberField): number | null => {
    const t = draft[field].trim();
    if (t === "") return null;
    const n = /^\d+$/.test(t) ? Number(t) : Number.NaN;
    if (Number.isSafeInteger(n)) return n;
    errors[field] = S.notCount(field);
    return null;
  };
  const query: DocumentQuery = {
    filter: draft.filter,
    project: draft.project,
    sort: draft.sort,
    collation: draft.collation,
    hint: draft.hint,
    skip: count("skip"),
    limit: count("limit"),
    maxTimeMs: count("maxTimeMS"),
  };
  return Object.keys(errors).length > 0 ? { errors } : { query };
}

/** The editor look of a one-line input: the SQL editor's colours, its own height. */
const inputTheme = (dark: boolean) =>
  EditorView.theme(
    {
      ...editorThemeSpec,
      "&": {
        color: "var(--text)",
        backgroundColor: "transparent",
        fontSize: "var(--editor-font-size, var(--text-md))",
      },
      ".cm-scroller": {
        fontFamily: "var(--editor-font-family, var(--font-mono))",
        backgroundColor: "transparent",
        maxHeight: "7.5rem",
        overflow: "auto",
      },
      ".cm-content": { caretColor: "var(--text)", color: "var(--text)", backgroundColor: "transparent", padding: "3px 0" },
      ".cm-line": { color: "var(--text)", padding: "0 6px" },
      ".cm-placeholder": { color: "var(--text-2)" },
    },
    { dark },
  );

interface JsonInputProps {
  field: JsonField;
  labelId: string;
  errorId: string | undefined;
  value: string;
  onChange: (text: string) => void;
  onRun: () => void;
  completion?: { operators: boolean; fields: () => readonly string[]; onAsk: () => void };
  /** Each new value puts the focus here (the filter: Mod+F). */
  focusRequest?: number;
  /** The editor once created (null on unmount). */
  onView?: (view: EditorView | null) => void;
}

const pressed = (e: KeyboardEvent, specs: readonly string[]) => specs.some((s) => matchShortcut(e, s));

/**
 * One JSON input of the bar: a CodeMirror line (JSON colours, display only: what the text
 * means is the backend's to say). Enter or editor.run runs the query; editor.complete opens
 * the completion. A focus region of the editor scope, so those keys are its own here.
 */
function JsonInput({ field, labelId, errorId, value, onChange, onRun, completion, focusRequest = 0, onView }: JsonInputProps) {
  const onViewRef = useRef(onView);
  useSyncRef(onViewRef, onView);
  useEffect(() => () => onViewRef.current?.(null), []);
  const runRef = useRef(onRun);
  useSyncRef(runRef, onRun);
  const completionRef = useRef(completion);
  useSyncRef(completionRef, completion);
  const viewRef = useRef<EditorView | null>(null);
  // A text set from outside (Filter by this value, a recall, a header sort, Reset) shows at
  // once. The CodeMirror wrapper parks a new `value` while the user typed in the last 200
  // ticks of a 1 ms interval (seconds on Windows), then writes it without `onChange`: the bar
  // lagged behind the draft, and a key pressed meanwhile left them apart (#626). So any
  // value this input did not emit itself is written here, before the wrapper's own effect
  // looks; its own echoes still go through the wrapper untouched.
  const emitted = useRef(value);
  useLayoutEffect(() => {
    const view = viewRef.current;
    if (view && value !== emitted.current && value !== view.state.doc.toString()) {
      view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: value }, annotations: ExternalChange.of(true) });
    }
    emitted.current = value;
  }, [value]);
  const keys = { run: useEffectiveShortcuts("editor.run"), complete: useEffectiveShortcuts("editor.complete") };
  const keysRef = useRef(keys);
  useSyncRef(keysRef, keys);
  // A modal opening over the bar closes an open completion (its popup would stay above it).
  useEffect(
    () =>
      onModalOpen(() => {
        if (viewRef.current) closeCompletion(viewRef.current);
      }),
    [],
  );
  const seenFocus = useRef(focusRequest);
  useEffect(() => {
    if (focusRequest === seenFocus.current) return;
    seenFocus.current = focusRequest;
    viewRef.current?.focus();
  }, [focusRequest]);
  const dark = useResolvedDark();
  const fontFamily = useSettings((s) => s.settings.editorFontFamily);
  const fontSize = useSettings((s) => s.settings.editorFontSize);
  const hasCompletion = completion !== undefined;
  const operators = completion?.operators ?? false;
  const extensions = useMemo(
    () => [
      json(),
      highlight,
      inputTheme(dark),
      EditorView.lineWrapping,
      EDITOR_REGION,
      placeholder(S.placeholders[field]),
      EditorView.contentAttributes.of({
        "aria-labelledby": labelId,
        ...(errorId ? { "aria-describedby": errorId, "aria-invalid": "true" } : {}),
      }),
      ...(hasCompletion
        ? [
            autocompletion({
              override: [
                queryCompletionSource({
                  operators,
                  fields: () => completionRef.current?.fields() ?? [],
                  onAsk: () => completionRef.current?.onAsk(),
                }),
              ],
              defaultKeymap: false,
            }),
            Prec.highest(keymap.of(CM_COMPLETION_KEYMAP)),
          ]
        : []),
      Prec.high(
        keymap.of([
          {
            any: (view, e) => {
              if (isModalOpen()) return false;
              const k = keysRef.current;
              if (e.repeat) return [k.run, k.complete].some((specs) => specs.some((s) => matchCombination(e, s)));
              if (pressed(e, k.run)) {
                runRef.current();
                return true;
              }
              if (hasCompletion && pressed(e, k.complete)) return startCompletion(view);
              return false;
            },
          },
          {
            key: "Enter",
            run: () => {
              runRef.current();
              return true;
            },
          },
        ]),
      ),
      keymap.of(CM_DEFAULT_KEYMAP),
    ],
    [dark, field, labelId, errorId, hasCompletion, operators],
  );
  return (
    <CodeMirror
      value={value}
      style={{ ...editorFontStyle(fontFamily, fontSize), height: "auto" }}
      theme="none"
      extensions={extensions}
      basicSetup={{
        lineNumbers: false,
        foldGutter: false,
        highlightActiveLine: false,
        highlightActiveLineGutter: false,
        autocompletion: false,
        defaultKeymap: false,
        completionKeymap: false,
        foldKeymap: false,
        searchKeymap: false,
        lintKeymap: false,
      }}
      onChange={(text) => {
        emitted.current = text;
        onChange(text);
      }}
      onCreateEditor={(view) => {
        viewRef.current = view;
        onViewRef.current?.(view);
      }}
    />
  );
}

/** A 26 px control of the bar, the toolbar's look (spec §5.2). */
const btnBase =
  "flex h-6.5 shrink-0 items-center justify-center gap-1 rounded-md border border-pill-border bg-btn px-2 text-sm outline-none hover:bg-seg-sel focus-visible:focus-ring aria-expanded:bg-seg-sel";
const btn = `${btnBase} text-text`;
/** Find: the accent fill (white reads 4.5:1 on --accent-strong, #103). */
const findBtn =
  "flex h-6.5 shrink-0 items-center justify-center gap-1 rounded-md border border-accent-strong bg-accent-strong px-2.5 text-sm text-accent-contrast outline-none hover:bg-accent-strong focus-visible:focus-ring";
const fieldBox =
  "min-w-0 flex-1 rounded-md border border-pill-border bg-search focus-within:focus-ring-inset data-invalid:border-danger";
const numberInput =
  "h-6.5 w-full min-w-0 rounded-md border border-pill-border bg-search px-2 font-mono text-sm text-text outline-none placeholder:text-text-2 focus-visible:focus-ring-inset aria-invalid:border-danger";
const ICON = { size: 14, strokeWidth: 1.6, "aria-hidden": true } as const;

/**
 * A control that goes away while it holds the focus (Cancel once the page is in, Retry once
 * the query runs again) hands the focus to `fallback` first: never to the page. Layout
 * cleanup: the control is still there.
 */
export function useHandOffFocus<T extends HTMLElement>(fallback: () => void) {
  const ref = useRef<T>(null);
  const fb = useRef(fallback);
  useSyncRef(fb, fallback);
  useLayoutEffect(() => {
    const el = ref.current;
    return () => {
      if (el && el.contains(document.activeElement)) fb.current();
    };
  }, []);
  return ref;
}

/** Cancel, shown while a page loads; going away with the focus, it hands it to `onFocusAway`. */
function CancelButton({ onCancel, onFocusAway }: { onCancel: () => void; onFocusAway: () => void }) {
  const ref = useHandOffFocus<HTMLButtonElement>(onFocusAway);
  return (
    <button ref={ref} type="button" className={btn} {...tip(S.cancelHint)} onClick={onCancel}>
      <CircleStop {...ICON} />
      <span>{S.cancel}</span>
    </button>
  );
}

interface Props {
  draft: QueryDraft;
  onDraft: (patch: Partial<QueryDraft>) => void;
  /** Find (Enter in an input, or the button): the query of the bar's texts (`toQuery`). */
  onRun: (query: DocumentQuery) => void;
  /** Find with a number that is not one: nothing is sent, the errors go under their inputs. */
  onInvalid: (errors: Partial<Record<QueryField, string>>) => void;
  /** Reset: the bar emptied, and run. */
  onReset: () => void;
  onCancel: () => void;
  /** A page is loading: Cancel is offered. */
  running: boolean;
  /** The backend's "<field>: …" errors (and the bar's own), by input. */
  errors: Partial<Record<QueryField, string>>;
  optionsOpen: boolean;
  onOptionsOpen: (open: boolean) => void;
  /** The field names to complete (sampled fields and the columns seen). */
  fields: () => readonly string[];
  /** A completion was asked for: fetch the field sample (once). */
  onNeedFields: () => void;
  /** Each new value puts the focus in the filter. */
  focusFilter?: number;
  /** The History button and its popover (`QueryHistory`), next to Options. */
  history?: ReactNode;
}

/**
 * The query bar of a collection tab (MongoDB plan, Task 7): the filter, always shown, and
 * the options folded under it (projection, sort, collation, hint, skip, limit, maxTimeMS).
 * Its texts are the user's: kept as typed whatever the backend says, sent as typed. An error
 * the backend gives for one input shows under that input and describes it to a screen
 * reader (`aria-describedby`); a folded option with an error unfolds (the tab does it).
 */
export function QueryBar({
  draft,
  onDraft,
  onRun,
  onInvalid,
  onReset,
  onCancel,
  running,
  errors,
  optionsOpen,
  onOptionsOpen,
  fields,
  onNeedFields,
  focusFilter,
  history,
}: Props) {
  const id = useId();
  const labelId = (f: QueryField) => `${id}-${f}-label`;
  const inputId = (f: QueryField) => `${id}-${f}`;
  const errorId = (f: QueryField) => (errors[f] ? `${id}-${f}-error` : undefined);
  const optionsId = `${id}-options`;
  const filterView = useRef<EditorView | null>(null);
  const find = () => {
    const r = toQuery(draft);
    if ("errors" in r) onInvalid(r.errors);
    else onRun(r.query);
  };
  const submit = (e: FormEvent) => {
    e.preventDefault();
    find();
  };
  const set = (f: QueryField) => (text: string) => onDraft({ [f]: text });
  const optionsSet = [...JSON_OPTIONS, ...NUMBER_OPTIONS].filter((f) => draft[f].trim() !== "").length;
  const completion = (f: JsonField) =>
    COMPLETES[f] ? { operators: COMPLETES[f].operators, fields, onAsk: onNeedFields } : undefined;
  const error = (f: QueryField) =>
    errors[f] ? (
      <p id={errorId(f)} role="alert" className="mt-0.5 text-xs break-words whitespace-pre-wrap text-danger-text">
        {errors[f]}
      </p>
    ) : null;
  const jsonField = (f: JsonField, extra?: { focusRequest?: number; onView?: (v: EditorView | null) => void }) => (
    <div className="min-w-0">
      <div className="flex items-start gap-2">
        <span id={labelId(f)} className="w-20 shrink-0 pt-1 text-right text-sm text-text-2">
          {S.fields[f]}
        </span>
        <div className={fieldBox} data-invalid={errors[f] ? "" : undefined}>
          <JsonInput
            field={f}
            labelId={labelId(f)}
            errorId={errorId(f)}
            value={draft[f]}
            onChange={set(f)}
            onRun={find}
            completion={completion(f)}
            focusRequest={extra?.focusRequest}
            onView={extra?.onView}
          />
        </div>
      </div>
      <div className="pl-22">{error(f)}</div>
    </div>
  );

  return (
    <form
      role="search"
      aria-label={S.queryBar}
      onSubmit={submit}
      className="flex shrink-0 flex-col gap-1.5 border-b border-sep bg-content px-3 py-2"
    >
      <div className="flex items-start gap-2">
        <div className="min-w-0 flex-1">{jsonField("filter", {
            focusRequest: focusFilter,
            onView: (v) => {
              filterView.current = v;
            },
          })}</div>
        <button
          type="button"
          className={btn}
          aria-expanded={optionsOpen}
          aria-controls={optionsId}
          {...tip(S.optionsHint)}
          onClick={() => onOptionsOpen(!optionsOpen)}
        >
          {optionsOpen ? <ChevronDown {...ICON} /> : <ChevronRight {...ICON} />}
          <span>{optionsSet > 0 && !optionsOpen ? S.optionsSet(optionsSet) : S.options}</span>
        </button>
        {history}
        <button type="button" className={btn} {...tip(S.resetHint)} onClick={onReset}>
          <RotateCcw {...ICON} />
          <span>{S.reset}</span>
        </button>
        {running && <CancelButton onCancel={onCancel} onFocusAway={() => filterView.current?.focus()} />}
        <button type="submit" className={findBtn} {...tip(S.findHint)}>
          <Play {...ICON} />
          <span>{S.find}</span>
        </button>
      </div>
      <div id={optionsId} hidden={!optionsOpen} className="flex flex-col gap-1.5">
        {JSON_OPTIONS.map((f) => (
          <div key={f}>{jsonField(f)}</div>
        ))}
        <div className="flex flex-wrap items-start gap-x-4 gap-y-1.5">
          {NUMBER_OPTIONS.map((f) => (
            <div key={f} className="min-w-0">
              <div className="flex items-center gap-2">
                <label htmlFor={inputId(f)} className="w-20 shrink-0 text-right text-sm text-text-2">
                  {S.fields[f]}
                </label>
                <div className="w-32">
                  <input
                    id={inputId(f)}
                    type="text"
                    inputMode="numeric"
                    autoComplete="off"
                    spellCheck={false}
                    value={draft[f]}
                    placeholder={S.placeholders[f]}
                    aria-invalid={errors[f] ? true : undefined}
                    aria-describedby={errorId(f)}
                    onChange={(e) => set(f)(e.target.value)}
                    className={numberInput}
                  />
                </div>
              </div>
              <div className="pl-22">{error(f)}</div>
            </div>
          ))}
        </div>
      </div>
    </form>
  );
}
