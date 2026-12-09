// The widget editor's logic, without its dialog: what a kind keeps of the options, the
// widget the dialog returns, and the limits it enforces. Pure.
//
// The limits are the backend's (`boards.rs`, `widget_problem`), with the numbers of
// `src/lib/board-limits.json`: the dialog says them before the save does. Whether a query
// is a read is NOT decided here, by any rule: only the backend classifies SQL.
import { strings } from "../../lib/strings";
import type { Widget, WidgetKind, WidgetOptions, XAxis } from "../../lib/types";
import {
  MAX_COLUMN_CHARS,
  MAX_NAME_CHARS,
  MAX_SQL_BYTES,
  MAX_VALUE_COLUMNS,
  MAX_WIDGETS,
  REFRESH_CHOICES,
} from "./limits";

const S = strings.widgetEditor;

/**
 * Only white space, as Rust's `str::trim` sees it (the Unicode `White_Space` property): what
 * the backend calls an empty title or query. Not JavaScript's `trim`, which also takes U+FEFF
 * and leaves U+0085.
 */
const BLANK = /^[\t-\r \u0085\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]*$/;
export const isBlank = (text: string): boolean => BLANK.test(text);

/** A control character (general category Cc), Rust's `char::is_control`. */
const CONTROL = /\p{Cc}/u;

/**
 * Characters a title may hold (the backend takes them) that are invisible or reorder the
 * text around them: format characters (bidirectional overrides and isolates, zero-width
 * spaces and joiners…), line and paragraph separators, lone surrogates.
 */
const INVISIBLE = /[\p{Cf}\p{Zl}\p{Zp}\p{Cs}]/u;
export const hasInvisible = (text: string): boolean => INVISIBLE.test(text);

const encoder = new TextEncoder();
let lastCount: { sql: string; bytes: number } | null = null;
/**
 * A query's size as the backend counts it: UTF-8 bytes, not UTF-16 units. The last answer
 * is kept: the dialog asks again at every render, for the same text.
 */
export function sqlBytes(sql: string): number {
  if (lastCount?.sql !== sql) lastCount = { sql, bytes: encoder.encode(sql).length };
  return lastCount.bytes;
}

/**
 * The most UTF-16 units a query within `MAX_SQL_BYTES` can have (one byte per unit, all
 * ASCII): a longer text is over the limit whatever it holds, so the editor refuses it
 * without reading it.
 */
export const MAX_SQL_UNITS = MAX_SQL_BYTES;

/** Code points, as Rust's `chars().count()`. */
function codePoints(text: string): number {
  let n = 0;
  for (const _ of text) n++;
  return n;
}

/** Does the kind read a label column / value columns? A table shows the result as it is. */
export const usesColumns = (kind: WidgetKind): boolean => kind !== "table";
/** A sampled line has the time on X: no label column. */
export const usesLabel = (kind: WidgetKind, xAxis: XAxis): boolean =>
  usesColumns(kind) && !(kind === "line" && xAxis === "refreshTime");
/** A value widget shows one column; a chart draws up to `MAX_VALUE_COLUMNS`. */
export const maxValueColumns = (kind: WidgetKind): number =>
  kind === "table" ? 0 : kind === "value" ? 1 : MAX_VALUE_COLUMNS;

/**
 * The options `kind` can use, out of `options`: what still applies is kept, the rest is
 * cleared ("Time of refresh" is a line chart's, a table has no column choice, a value widget
 * shows its first value column).
 */
export function applicableOptions(kind: WidgetKind, options: WidgetOptions): WidgetOptions {
  const xAxis: XAxis = kind === "line" && options.xAxis === "refreshTime" ? "refreshTime" : "column";
  const chosen = options.valueColumns ?? [];
  return {
    labelColumn: usesLabel(kind, xAxis) ? options.labelColumn || null : null,
    // A chart keeps every chosen column, over the limit too: the count is then a problem
    // the user sees, not a silent cut.
    valueColumns: kind === "table" ? [] : kind === "value" ? chosen.slice(0, 1) : [...chosen],
    xAxis,
  };
}

/** `widget` as another kind. */
export const withKind = (widget: Widget, kind: WidgetKind): Widget => ({
  ...widget,
  kind,
  options: applicableOptions(kind, widget.options),
});

/** `widget` with another X axis ("Time of refresh" drops the label column). */
export const withXAxis = (widget: Widget, xAxis: XAxis): Widget => ({
  ...widget,
  options: applicableOptions(widget.kind, { ...widget.options, xAxis }),
});

/** `widget` with `name` added to (or taken out of) its value columns, in the order chosen. */
export function withValueColumn(widget: Widget, name: string, on: boolean): Widget {
  const rest = widget.options.valueColumns.filter((c) => c !== name);
  return { ...widget, options: { ...widget.options, valueColumns: on ? [...rest, name] : rest } };
}

/**
 * The widget the dialog returns for a draft: the title without the spaces around it and
 * the options its kind uses. The query is the user's text, untouched.
 */
export const finishWidget = (draft: Widget): Widget => ({
  ...draft,
  title: draft.title.trim(),
  options: applicableOptions(draft.kind, draft.options),
});

/** Did the user change anything the dialog edits? */
export function sameWidget(a: Widget, b: Widget): boolean {
  const key = (w: Widget) =>
    JSON.stringify([w.title, w.kind, w.sql, w.refreshSecs, w.options.labelColumn, w.options.valueColumns, w.options.xAxis]);
  return key(a) === key(b);
}

export interface WidgetProblems {
  title: string | null;
  sql: string | null;
  refresh: string | null;
  columns: string | null;
  /** Not this widget's own: the board is full. */
  board: string | null;
}

/**
 * What the backend would refuse in `widget` (as `finishWidget` returns it) for its title,
 * the size of its query, its refresh rate, its number of value columns and the length of a
 * chosen column's name, in the backend's
 * terms and with its numbers; and a board that would hold more than `MAX_WIDGETS` with it.
 * `null`: no problem. It says nothing of what the query does.
 */
export function widgetProblems(widget: Widget, otherWidgets = 0): WidgetProblems {
  let title: string | null = null;
  if (isBlank(widget.title)) title = S.titleEmpty;
  else {
    const chars = codePoints(widget.title);
    if (chars > MAX_NAME_CHARS) title = S.titleTooLong(chars, MAX_NAME_CHARS);
    else if (CONTROL.test(widget.title)) title = S.titleControl;
  }

  let sql: string | null = null;
  if (isBlank(widget.sql)) sql = S.sqlEmpty;
  else {
    const bytes = sqlBytes(widget.sql);
    if (bytes > MAX_SQL_BYTES) sql = S.sqlTooLong(bytes, MAX_SQL_BYTES);
  }

  const secs = widget.refreshSecs;
  const refresh =
    secs === null || REFRESH_CHOICES.includes(secs)
      ? null
      : S.refreshNotAChoice(S.refreshEvery(Math.min(...REFRESH_CHOICES)), S.refreshEvery(Math.max(...REFRESH_CHOICES)));

  const { labelColumn, valueColumns } = widget.options;
  let columns: string | null = null;
  if (valueColumns.length > MAX_VALUE_COLUMNS) columns = S.tooManyValueColumns(MAX_VALUE_COLUMNS);
  else if ([labelColumn ?? "", ...valueColumns].some((name) => codePoints(name) > MAX_COLUMN_CHARS))
    columns = S.columnNameTooLong(MAX_COLUMN_CHARS);
  const board = otherWidgets + 1 > MAX_WIDGETS ? S.tooManyWidgets(MAX_WIDGETS) : null;
  return { title, sql, refresh, columns, board };
}

/** The first problem, in the order of the form (what the Save button says when it is off). */
export const firstProblem = (p: WidgetProblems): string | null =>
  p.title ?? p.sql ?? p.refresh ?? p.columns ?? p.board;

/** Columns listed at most (a result may have thousands). */
export const MAX_LISTED_COLUMNS = 200;

export interface ColumnChoice {
  name: string;
  /** Chosen by the widget, and not in the last result. */
  missing: boolean;
}

/**
 * The columns the pickers offer: those of the last result (`null`: none yet), once each and
 * without the unnamed ones (a column is chosen by its name), then the chosen ones the result
 * does not have, so that they can always be seen and taken out.
 */
export function columnChoices(
  resultColumns: readonly string[] | null,
  options: WidgetOptions,
): { choices: ColumnChoice[]; cut: boolean } {
  const names = [...new Set(resultColumns ?? [])].filter((n) => n !== "");
  const cut = names.length > MAX_LISTED_COLUMNS;
  const listed = names.slice(0, MAX_LISTED_COLUMNS);
  const chosen = [options.labelColumn, ...options.valueColumns].filter((n): n is string => !!n);
  const choices: ColumnChoice[] = listed.map((name) => ({ name, missing: false }));
  for (const name of new Set(chosen)) {
    // A chosen column past the cut is in the result: listed, not missing.
    if (!listed.includes(name)) choices.push({ name, missing: !names.includes(name) });
  }
  return { choices, cut };
}
