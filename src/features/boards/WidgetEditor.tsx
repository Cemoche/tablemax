import { EditorState, type Extension } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { type FormEvent, type KeyboardEvent, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import { isConfirmationRequired, isRefusalOfWidget, toAppError } from "../../lib/errors";
import { useEffectiveShortcut } from "../../lib/keymap";
import { ariaShortcut, formatShortcut } from "../../lib/platform";
import { isModalOpenOver } from "../../lib/shortcuts";
import { softDisabled } from "../../lib/softDisabled";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import type { AppError, StatementOutcome, Widget, WidgetKind, XAxis } from "../../lib/types";
import { isTopModal, useModalFocus } from "../../lib/useModalFocus";
import { type Workspace, sqlDialect } from "../../stores/workspaces";
import { safeLabel } from "../diagram/draw";
import { SqlEditor } from "../editor/SqlEditor";
import { useCatalogCompletion } from "../editor/useCatalogCompletion";
import { ConfirmRunDialog } from "../safety/ConfirmRunDialog";
import { ConfirmDialog } from "../workspace/ConfirmDialog";
import { useLiveEnv } from "../workspace/useLiveEnv";
import { MAX_SQL_BYTES, MAX_VALUE_COLUMNS, REFRESH_CHOICES } from "./limits";
import { sampleOf } from "./useBoardRunner";
import {
  MAX_LISTED_COLUMNS,
  MAX_SQL_UNITS,
  columnChoices,
  finishWidget,
  firstProblem,
  hasInvisible,
  maxValueColumns,
  sameWidget,
  sqlBytes,
  usesColumns,
  usesLabel,
  widgetProblems,
  withKind,
  withValueColumn,
  withXAxis,
} from "./widgetForm";
import { WidgetBody } from "./widgets/WidgetBody";

const S = strings.widgetEditor;

/** Characters of a backend or database message kept on screen. */
const MAX_MESSAGE_CHARS = 2000;
/** Characters of a title or a column name kept in a note or a choice. */
const MAX_NAME_SHOWN = 200;

/**
 * A text that comes from the backend, the database or `app.db`, ready for a text node: cut,
 * and its control, invisible and direction-changing characters shown as a mark.
 */
const shown = (text: string, max = MAX_MESSAGE_CHARS) => safeLabel(text, max);

const KINDS: readonly WidgetKind[] = ["value", "table", "bar", "line"];

/**
 * Refuses, before the text is parsed or drawn, any change that would take the editor's text
 * over `maxUnits` UTF-16 units (a text that only shrinks always passes); `onRefused` is told.
 * The refused text is never read: pasting megabytes costs nothing.
 */
export function lengthCap(maxUnits: number, onRefused: () => void): Extension {
  return EditorState.changeFilter.of((tr) => {
    const { length, newLength } = tr.changes;
    if (!tr.docChanged || newLength <= maxUnits || newLength <= length) return true;
    onRefused();
    return false;
  });
}

export interface WidgetEditorProps {
  /**
   * The board's workspace: its connection, database and schema are what the query completes
   * against, and its name, tag and safe mode are shown before a confirmed preview.
   */
  workspace: Workspace;
  /** The widget to edit, or a new one (`newWidget`, Task 12). Its id and layout are returned as given. */
  initial: Widget;
  /** The dialog's name ("Add Widget", "Edit Widget"). */
  title: string;
  /** The connection confirms every query (`confirmAll`): a preview asks first. */
  confirmEach: boolean;
  /**
   * Runs a preview on the board's read-only session (`BoardRunner.runAdHoc`); rejects with
   * an `AppError`. The dialog has no other way to run SQL.
   */
  run: (sql: string, confirmed: boolean) => Promise<StatementOutcome>;
  /**
   * Takes the edited widget. A returned promise keeps the dialog open and Save off until
   * it settles: resolved, the caller closes the dialog; rejected (an `AppError`, the
   * backend's refusal of the board), the reason is shown and the user's text is kept.
   * The user may leave meanwhile (Cancel or Escape, after a question): `onCancel` is then
   * called with the promise still pending, and whatever it answers later is ignored here.
   */
  onSave: (widget: Widget) => void | Promise<void>;
  /** Closes the dialog without saving (asked first when something changed). */
  onCancel: () => void;
  /** Widgets the board holds besides this one: one more than the limit is refused here. */
  otherWidgets?: number;
}

const focusRing = "outline-none focus-visible:focus-ring";
const focusRingInset = "outline-none focus-visible:focus-ring-inset";
const field = `h-7 rounded-md border border-pill-border bg-search px-2 text-text placeholder:text-text-2 ${focusRingInset}`;
const buttonBase = `h-7 shrink-0 rounded-md px-3 aria-disabled:opacity-50 ${focusRing}`;
const button = `${buttonBase} border border-pill-border bg-btn text-text hover:bg-seg-sel aria-disabled:hover:bg-btn`;
const primaryButton = `${buttonBase} bg-accent-strong text-accent-contrast`;
const check = `h-3.5 w-3.5 accent-accent-control ${focusRing}`;
const label = "font-medium text-text";
const note = "text-sm text-text-2";
const problem = "text-sm text-danger-text";

interface Preview {
  /** The text that ran. */
  sql: string;
  outcome: StatementOutcome;
  /** When it answered (ms since the Unix epoch). */
  at: number;
}

/**
 * The widget editor: title, type, query, refresh rate and, for the kinds that read
 * columns, which ones. It edits a copy and hands the result to `onSave`; it stores nothing
 * and never touches the board.
 *
 * The query runs on a schedule against the user's database, so nothing here decides that a
 * text is safe to run: "Run" goes through `run` (the board's read-only path, which
 * classifies the statement itself) and the save through `onSave` (the backend validates the
 * whole board). Their refusals are shown under the query, with the backend's reason, and
 * the text stays as typed. The dialog only enforces the limits of `board-limits.json`, with
 * the same numbers as the backend.
 *
 * Keys: Enter in a field presses Save, in the query it is a line break; the editor keeps its
 * own keymap (its run key previews) and its completion; Escape goes to the editor first (an
 * open completion, a selection), then closes the dialog, after a question when the widget
 * changed or when a save has not answered yet (the dialog can always be left). Modal: Tab
 * stays inside, the focus opens on the title and goes back to the opener.
 */
export function WidgetEditor({
  workspace,
  initial,
  title,
  confirmEach,
  run,
  onSave,
  onCancel,
  otherWidgets = 0,
}: WidgetEditorProps) {
  const dialogRef = useRef<HTMLFormElement>(null);
  useModalFocus(dialogRef);
  const uid = useId();
  const id = (name: string) => `${uid}-${name}`;

  const [draft, setDraft] = useState(initial);
  const draftRef = useRef(draft);
  draftRef.current = draft;
  /** What "unchanged" means: the widget the dialog opened with, then the one last saved. */
  const baseline = useRef(initial);
  /** An empty field says so once the user has been in it, not when the dialog opens. */
  const [touched, setTouched] = useState({ title: false, sql: false });

  const propsRef = useRef({ run, onSave, onCancel });
  propsRef.current = { run, onSave, onCancel };
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  const titleRef = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => {
    // Typing replaces a new widget's default title.
    titleRef.current?.select();
  }, []);

  // ---- The query field ----
  const dialect = sqlDialect(workspace);
  const completionSource = useCatalogCompletion(workspace);
  const [view, setView] = useState<EditorView | null>(null);
  /** The last edit was refused by the size limit (nothing was inserted). */
  const [notInserted, setNotInserted] = useState(false);
  const queryLabelId = `${uid}-query-label`;
  const queryDescribedBy = `${uid}-query-hint ${uid}-query-messages`;
  const fieldExtensions = useMemo<Extension>(
    () => [
      lengthCap(MAX_SQL_UNITS, () => setNotInserted(true)),
      EditorView.contentAttributes.of({ "aria-labelledby": queryLabelId, "aria-describedby": queryDescribedBy }),
    ],
    [queryLabelId, queryDescribedBy],
  );
  // A stored text over the limit never reaches the editor (it would be parsed and drawn).
  const editable = draft.sql.length <= MAX_SQL_UNITS;

  // ---- Preview ----
  const [running, setRunning] = useState(false);
  const runningRef = useRef(false);
  const [preview, setPreview] = useState<Preview | null>(null);
  /** The columns of the last result (they stay listed when a later run fails). */
  const [resultColumns, setResultColumns] = useState<string[] | null>(null);
  const [runError, setRunError] = useState<AppError | null>(null);
  /** The text waiting for the user's confirmation, exactly as it will be sent. */
  const [confirmSql, setConfirmSql] = useState<string | null>(null);

  // ---- Save ----
  const [saving, setSaving] = useState(false);
  const savingRef = useRef(false);
  /** Why the last save failed; `ofWidget`: the backend named this widget as the one at fault. */
  const [saveError, setSaveError] = useState<{ error: AppError; ofWidget: boolean } | null>(null);
  /** The draft the last successful save sent: not sent twice. */
  const [savedDraft, setSavedDraft] = useState<Widget | null>(null);
  const savedRef = useRef<Widget | null>(null);
  /** The question over the dialog: discard the changes, or leave a save that has not answered. */
  const [asking, setAsking] = useState<"discard" | "saving" | null>(null);

  const finished = useMemo(() => finishWidget(draft), [draft]);
  const problems = widgetProblems(finished, otherWidgets);
  const blocking = firstProblem(problems);
  const titleProblem = problems.title === S.titleEmpty && !touched.title ? null : problems.title;
  const sqlProblem = problems.sql === S.sqlEmpty && !touched.sql ? null : problems.sql;
  /**
   * The backend refused this widget. The dialog checks the rest itself (title, sizes, refresh
   * rate, columns), so the reason is about the query: it is shown under it. A refusal of
   * another widget, of an overlap or of the board is not the query's: next to the buttons.
   */
  const saveRefusal = saveError?.ofWidget ? saveError.error : null;
  const sqlInvalid = sqlProblem !== null || runError !== null || saveRefusal !== null;
  useEffect(() => {
    // CodeMirror only manages the attributes it set itself.
    if (sqlInvalid) view?.contentDOM.setAttribute("aria-invalid", "true");
    else view?.contentDOM.removeAttribute("aria-invalid");
  }, [view, sqlInvalid]);

  const change = (next: Widget) => setDraft(next);

  const execute = (sql: string, confirmed: boolean) => {
    if (runningRef.current) return;
    runningRef.current = true;
    setRunning(true);
    setRunError(null);
    propsRef.current.run(sql, confirmed).then(
      (outcome) => {
        runningRef.current = false;
        if (!alive.current) return;
        setRunning(false);
        setPreview({ sql, outcome, at: Date.now() });
        setResultColumns(outcome.result?.columns.map((c) => c.name) ?? []);
      },
      (e) => {
        runningRef.current = false;
        if (!alive.current) return;
        setRunning(false);
        const error = toAppError(e);
        // The board tab was left or closed: nothing to show.
        if (error.kind === "cancelled") return;
        // The backend wants this text confirmed (the connection's safe mode): ask, then send it again.
        if (isConfirmationRequired(error) && !confirmed) {
          setConfirmSql(sql);
          return;
        }
        setPreview(null);
        setRunError(error);
      },
    );
  };

  const requestRun = () => {
    const sql = draftRef.current.sql;
    if (widgetProblems(finishWidget(draftRef.current)).sql !== null) {
      setTouched((t) => ({ ...t, sql: true }));
      return;
    }
    if (runningRef.current) return;
    if (confirmEach) setConfirmSql(sql);
    else execute(sql, false);
  };

  const submit = () => {
    if (savingRef.current) return;
    const sent = draftRef.current;
    const widget = finishWidget(sent);
    if (firstProblem(widgetProblems(widget, otherWidgets)) !== null) {
      setTouched({ title: true, sql: true });
      return;
    }
    // Saved, and nothing changed since.
    if (savedRef.current === sent) return;
    savingRef.current = true;
    setSaving(true);
    setSaveError(null);
    // The answer came: nobody is asked to wait for it any more.
    const answered = () => setAsking((a) => (a === "saving" ? null : a));
    const failed = (e: unknown) => {
      savingRef.current = false;
      if (!alive.current) return;
      setSaving(false);
      answered();
      const error = toAppError(e);
      setSaveError({ error, ofWidget: isRefusalOfWidget(error, widget.title) });
    };
    let answer: void | Promise<void>;
    try {
      answer = propsRef.current.onSave(widget);
    } catch (e) {
      failed(e);
      return;
    }
    Promise.resolve(answer).then(() => {
      savingRef.current = false;
      savedRef.current = sent;
      baseline.current = sent;
      if (!alive.current) return;
      setSaving(false);
      answered();
      setSavedDraft(sent);
    }, failed);
  };

  const requestClose = () => {
    // A save that has not answered never holds the dialog: the user may leave it, once told
    // what that means. Its late answer is then nobody's (the dialog is gone).
    if (savingRef.current) setAsking("saving");
    else if (sameWidget(draftRef.current, baseline.current)) propsRef.current.onCancel();
    else setAsking("discard");
  };
  const closeRef = useRef(requestClose);
  closeRef.current = requestClose;

  useEffect(() => {
    const onKey = (e: globalThis.KeyboardEvent) => {
      // Already taken: the editor closed its completion or dropped a selection, a tooltip closed.
      if (e.key !== "Escape" || e.defaultPrevented) return;
      // A dialog over this one (its question, its confirmation, the window's close question)
      // answers its own Escape: only the topmost dialog does.
      const form = dialogRef.current;
      if (!form || !isTopModal(form) || isModalOpenOver(form)) return;
      // Taken: nothing behind the dialog closes on the same press.
      e.preventDefault();
      if (!e.repeat) closeRef.current();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const onFormKeyDown = (e: KeyboardEvent<HTMLFormElement>) => {
    if (e.key !== "Enter") return;
    // The editor's Enter is the editor's (a line break, a completion, its run key).
    if ((e.target as Element).closest(".cm-editor")) return;
    // A held Enter presses nothing twice, and Enter with a modifier is not a submit.
    if (e.repeat || e.ctrlKey || e.metaKey || e.altKey) e.preventDefault();
  };

  const runShortcut = useEffectiveShortcut("editor.run");
  const env = useLiveEnv(workspace);

  const { choices, cut } = useMemo(() => columnChoices(resultColumns, draft.options), [resultColumns, draft.options]);
  const columnLabel = (c: { name: string; missing: boolean }) => {
    const name = shown(c.name, MAX_NAME_SHOWN);
    return c.missing && resultColumns !== null ? S.notInResult(name) : name;
  };
  const kind = draft.kind;
  const valueLimit = maxValueColumns(kind);
  const valuesFull = draft.options.valueColumns.length >= valueLimit;

  const samples = useMemo(() => {
    if (!preview || finished.kind !== "line" || finished.options.xAxis !== "refreshTime") return [];
    const sample = sampleOf(preview.outcome, finished, preview.at);
    return sample ? [sample] : [];
  }, [preview, finished]);

  const runOff = running ? S.running : problems.sql;
  const saveOff = saving ? S.saving : (blocking ?? (savedDraft === draft ? S.saved : null));
  const refreshValue = draft.refreshSecs === null ? "off" : String(draft.refreshSecs);
  const refreshRates =
    draft.refreshSecs === null || REFRESH_CHOICES.includes(draft.refreshSecs)
      ? REFRESH_CHOICES
      : [...REFRESH_CHOICES, draft.refreshSecs];

  return (
    <div className="fixed inset-0 z-modal flex items-center justify-center bg-bg/70">
      <form
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={id("heading")}
        noValidate
        onSubmit={(e: FormEvent) => {
          e.preventDefault();
          submit();
        }}
        onKeyDown={onFormKeyDown}
        className="flex h-[80vh] w-[64rem] max-w-[90vw] flex-col overflow-hidden rounded-xl border border-pill-border bg-content text-text shadow-lg"
      >
        <div className="flex h-12 shrink-0 items-center border-b border-sep bg-win px-4">
          <h2 id={id("heading")} className="min-w-0 truncate font-semibold">
            {shown(title, MAX_NAME_SHOWN)}
          </h2>
        </div>

        <div className="flex min-h-0 flex-1">
          <div className="flex w-1/2 min-w-0 flex-col gap-3 overflow-auto border-r border-sep p-4">
            <div className="flex shrink-0 flex-col gap-1">
              <label htmlFor={id("title")} className={label}>
                {S.titleLabel}
              </label>
              <input
                ref={titleRef}
                id={id("title")}
                autoFocus
                autoComplete="off"
                spellCheck={false}
                value={draft.title}
                aria-invalid={titleProblem !== null || undefined}
                aria-describedby={id("title-messages")}
                onChange={(e) => {
                  setTouched((t) => ({ ...t, title: true }));
                  change({ ...draft, title: e.target.value });
                }}
                onBlur={() => setTouched((t) => ({ ...t, title: true }))}
                className={field}
              />
              <div id={id("title-messages")}>
                {titleProblem !== null && (
                  <p role="alert" className={problem}>
                    {titleProblem}
                  </p>
                )}
                {titleProblem === null && hasInvisible(finished.title) && (
                  <p className={`break-words ${note}`}>{S.titleInvisible(shown(finished.title, MAX_NAME_SHOWN))}</p>
                )}
              </div>
            </div>

            <div className="flex shrink-0 flex-wrap items-start gap-x-6 gap-y-3">
              <fieldset className="flex flex-col gap-1">
                <legend className={`mb-1 ${label}`}>{S.typeLabel}</legend>
                <div className="flex h-7 items-center gap-3">
                  {KINDS.map((k) => (
                    <label key={k} className="flex items-center gap-1.5">
                      <input
                        type="radio"
                        name={id("kind")}
                        checked={kind === k}
                        onChange={() => change(withKind(draft, k))}
                        className={check}
                      />
                      {S.kind[k]}
                    </label>
                  ))}
                </div>
              </fieldset>

              <div className="flex flex-col gap-1">
                <label htmlFor={id("refresh")} className={`mb-1 ${label}`}>
                  {S.refreshLabel}
                </label>
                <select
                  id={id("refresh")}
                  value={refreshValue}
                  aria-invalid={problems.refresh !== null || undefined}
                  aria-describedby={id("refresh-messages")}
                  onChange={(e) =>
                    change({ ...draft, refreshSecs: e.target.value === "off" ? null : Number(e.target.value) })
                  }
                  className={field}
                >
                  <option value="off">{S.refreshOff}</option>
                  {refreshRates.map((secs) => (
                    <option key={secs} value={String(secs)}>
                      {S.refreshEvery(secs)}
                    </option>
                  ))}
                </select>
                <div id={id("refresh-messages")}>
                  {problems.refresh !== null && (
                    <p role="alert" className={problem}>
                      {problems.refresh}
                    </p>
                  )}
                </div>
              </div>
            </div>

            <div className="flex min-h-56 flex-1 flex-col gap-1">
              <div className="flex shrink-0 items-end gap-3">
                {/* Not a <label>: the field is CodeMirror's content, named by aria-labelledby. */}
                <span id={queryLabelId} className={label} onClick={() => view?.focus()}>
                  {S.queryLabel}
                </span>
                <span className="flex-1" />
                <button
                  type="button"
                  className={button}
                  aria-busy={running || undefined}
                  aria-keyshortcuts={ariaShortcut(runShortcut)}
                  {...tip(runOff ?? S.runHint, runOff === null ? formatShortcut(runShortcut) : null)}
                  {...softDisabled(runOff !== null, requestRun)}
                >
                  {running ? S.running : S.run}
                </button>
              </div>
              <div
                className="min-h-0 flex-1 overflow-hidden rounded-md border border-pill-border has-[:focus-visible]:focus-ring-inset"
              >
                {editable ? (
                  <SqlEditor
                    value={draft.sql}
                    onChange={(sql) => {
                      setNotInserted(false);
                      setTouched((t) => ({ ...t, sql: true }));
                      // From the latest draft: the editor keeps this callback across renders.
                      setDraft((d) => ({ ...d, sql }));
                    }}
                    dialect={dialect}
                    onRun={requestRun}
                    completionSource={completionSource}
                    onView={setView}
                    extensions={fieldExtensions}
                  />
                ) : (
                  <div className="flex h-full flex-col items-start gap-2 p-3">
                    <p className={note}>{S.sqlTooLongToEdit(sqlBytes(draft.sql), MAX_SQL_BYTES)}</p>
                    <button
                      type="button"
                      className={button}
                      onClick={() => {
                        setTouched((t) => ({ ...t, sql: true }));
                        change({ ...draft, sql: "" });
                      }}
                    >
                      {S.sqlClear}
                    </button>
                  </div>
                )}
              </div>
              <p id={`${uid}-query-hint`} className={`shrink-0 ${note}`}>
                {S.queryHint}
              </p>
              <div id={`${uid}-query-messages`} className="flex shrink-0 flex-col gap-1">
                {sqlProblem !== null && (
                  <p role="alert" className={problem}>
                    {sqlProblem}
                  </p>
                )}
                {notInserted && (
                  <p role="alert" className={problem}>
                    {S.sqlNotInserted(MAX_SQL_BYTES)}
                  </p>
                )}
                {runError !== null && (
                  <p role="alert" className={`max-h-24 overflow-auto whitespace-pre-wrap break-words ${problem}`}>
                    {(runError.kind === "invalid" ? S.previewRefused : S.previewFailed)(shown(runError.message))}
                  </p>
                )}
                {saveRefusal !== null && (
                  <p role="alert" className={`max-h-24 overflow-auto whitespace-pre-wrap break-words ${problem}`}>
                    {S.saveFailed(shown(saveRefusal.message))}
                  </p>
                )}
              </div>
            </div>
          </div>

          <div className="flex w-1/2 min-w-0 flex-col gap-3 overflow-auto p-4">
            <section aria-labelledby={id("preview")} className="flex shrink-0 flex-col gap-1">
              <h3 id={id("preview")} className={label}>
                {S.previewLabel}
              </h3>
              <div className="flex h-64 flex-col overflow-hidden rounded-md border border-pill-border bg-content">
                {preview !== null ? (
                  <WidgetBody widget={finished} outcome={preview.outcome} samples={samples} />
                ) : (
                  !running && <p className={`m-auto px-3 text-center ${note}`}>{S.previewEmpty}</p>
                )}
              </div>
              {/* Always mounted: a live region announces what changes in it. */}
              <p role="status" className={note}>
                {running ? S.running : preview !== null && preview.sql !== draft.sql ? S.previewStale : ""}
              </p>
            </section>

            {usesColumns(kind) && (
              <section aria-labelledby={id("columns")} className="flex shrink-0 flex-col gap-2">
                <h3 id={id("columns")} className={label}>
                  {S.columnsLabel}
                </h3>
                <div id={id("columns-problem")}>
                  {problems.columns !== null && (
                    <p role="alert" className={problem}>
                      {problems.columns}
                    </p>
                  )}
                </div>
                {resultColumns === null && <p className={note}>{S.columnsHint}</p>}
                {cut && <p className={note}>{S.columnsCut(MAX_LISTED_COLUMNS)}</p>}

                {kind === "line" && (
                  <div className="flex flex-col gap-1">
                    <label htmlFor={id("x-axis")}>{S.xAxisLabel}</label>
                    <select
                      id={id("x-axis")}
                      value={draft.options.xAxis}
                      aria-describedby={id("x-axis-hint")}
                      onChange={(e) => change(withXAxis(draft, e.target.value as XAxis))}
                      className={`${field} max-w-64`}
                    >
                      <option value="column">{S.xAxisColumn}</option>
                      <option value="refreshTime">{S.xAxisRefreshTime}</option>
                    </select>
                    <p id={id("x-axis-hint")} className={note}>
                      {draft.options.xAxis === "refreshTime" ? S.xAxisRefreshTimeHint : ""}
                    </p>
                  </div>
                )}

                {usesLabel(kind, draft.options.xAxis) && (
                  <div className="flex flex-col gap-1">
                    <label htmlFor={id("label-column")}>{S.labelColumn}</label>
                    <select
                      id={id("label-column")}
                      value={String(choices.findIndex((c) => c.name === draft.options.labelColumn))}
                      aria-invalid={problems.columns !== null || undefined}
                      aria-describedby={`${id("columns-problem")} ${id("missing-hint")}`}
                      onChange={(e) =>
                        change({
                          ...draft,
                          options: { ...draft.options, labelColumn: choices[Number(e.target.value)]?.name ?? null },
                        })
                      }
                      className={`${field} max-w-64`}
                    >
                      <option value="-1">{S.automatic}</option>
                      {choices.map((c, i) => (
                        <option key={c.name} value={String(i)}>
                          {columnLabel(c)}
                        </option>
                      ))}
                    </select>
                  </div>
                )}

                {kind === "value" ? (
                  <div className="flex flex-col gap-1">
                    <label htmlFor={id("value-column")}>{S.valueColumn}</label>
                    <select
                      id={id("value-column")}
                      value={String(choices.findIndex((c) => c.name === draft.options.valueColumns[0]))}
                      aria-invalid={problems.columns !== null || undefined}
                      aria-describedby={`${id("columns-problem")} ${id("missing-hint")}`}
                      onChange={(e) => {
                        const name = choices[Number(e.target.value)]?.name;
                        change({ ...draft, options: { ...draft.options, valueColumns: name ? [name] : [] } });
                      }}
                      className={`${field} max-w-64`}
                    >
                      <option value="-1">{S.automatic}</option>
                      {choices.map((c, i) => (
                        <option key={c.name} value={String(i)}>
                          {columnLabel(c)}
                        </option>
                      ))}
                    </select>
                  </div>
                ) : (
                  <fieldset
                    className="flex flex-col gap-1"
                    aria-invalid={problems.columns !== null || undefined}
                    aria-describedby={`${id("columns-problem")} ${id("value-columns-hint")} ${id("missing-hint")}`}
                  >
                    <legend className="mb-1">{S.valueColumns}</legend>
                    <p id={id("value-columns-hint")} className={note}>
                      {S.valueColumnsHint(MAX_VALUE_COLUMNS)}
                    </p>
                    <div className="flex max-h-40 flex-col gap-1 overflow-auto p-0.5">
                      {choices.map((c) => {
                        const on = draft.options.valueColumns.includes(c.name);
                        // At the limit the others are off: still focusable, they say why (#110).
                        const off = !on && valuesFull;
                        return (
                          <label key={c.name} className="flex min-w-0 items-center gap-1.5">
                            <input
                              type="checkbox"
                              checked={on}
                              aria-disabled={off || undefined}
                              onChange={(e) => {
                                if (!off) change(withValueColumn(draft, c.name, e.target.checked));
                              }}
                              className={`shrink-0 ${check}`}
                            />
                            <span className="min-w-0 break-words">{columnLabel(c)}</span>
                          </label>
                        );
                      })}
                    </div>
                  </fieldset>
                )}
                <p id={id("missing-hint")} className={note}>
                  {S.missingHint}
                </p>
              </section>
            )}
          </div>
        </div>

        <div className="flex min-h-12 shrink-0 items-center gap-3 border-t border-sep bg-win px-4 py-2">
          <div className="min-w-0 flex-1">
            {problems.board !== null && (
              <p role="alert" className={problem}>
                {problems.board}
              </p>
            )}
            {saveError !== null && saveRefusal === null && (
              <p role="alert" className={`max-h-16 overflow-auto break-words ${problem}`}>
                {S.saveFailed(shown(saveError.error.message))}
              </p>
            )}
          </div>
          <button type="button" className={button} onClick={requestClose}>
            {S.cancel}
          </button>
          <button
            type="submit"
            className={primaryButton}
            aria-busy={saving || undefined}
            aria-describedby={id("save-why")}
            {...tip(saveOff)}
            {...softDisabled(saveOff !== null)}
          >
            {saving ? S.saving : S.save}
          </button>
          <span id={id("save-why")} className="sr-only">
            {saveOff ?? ""}
          </span>
        </div>
      </form>

      {confirmSql !== null && (
        <ConfirmRunDialog
          connectionName={workspace.name}
          envTag={env.envTag}
          safeMode={env.mode}
          statements={[confirmSql]}
          flagged={[0]}
          onRun={() => {
            const sql = confirmSql;
            setConfirmSql(null);
            execute(sql, true);
          }}
          onCancel={() => setConfirmSql(null)}
        />
      )}
      {asking !== null && (
        <ConfirmDialog
          title={asking === "saving" ? S.leaveSavingTitle : S.discardTitle}
          message={asking === "saving" ? S.leaveSavingBody : S.discardBody}
          confirmLabel={asking === "saving" ? S.leaveSavingConfirm : S.discardConfirm}
          cancelLabel={asking === "saving" ? S.leaveSavingCancel : S.discardCancel}
          onConfirm={() => {
            setAsking(null);
            propsRef.current.onCancel();
          }}
          onCancel={() => setAsking(null)}
        />
      )}
    </div>
  );
}
