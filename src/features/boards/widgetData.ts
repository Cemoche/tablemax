// From a widget's result (or its "Time of refresh" samples) to what its body shows. Pure, and
// fed by a database: every function takes any cell, any size, and never throws.
// Spec 2026-12-08-tablemax-metrics-boards-design.md §4 "Widgets".
import { strings } from "../../lib/strings";
import type { CellValue, ResultSet, StatementOutcome, Widget, WidgetKind, WidgetOptions } from "../../lib/types";
import { cellContent } from "../grid/cellContent";
import { wallClock } from "./charts/scale";
import type { ChartData, ChartPoint, ChartSeries, XKind } from "./charts/types";
import { MAX_BARS, MAX_SAMPLES, MAX_VALUE_COLUMNS, MAX_WIDGET_ROWS } from "./limits";
import { refreshIntervalMs } from "./scheduler";
import type { Sample } from "./types";

/** A finite number written in full: digits, a decimal point, an exponent. Not hex, not "1,024". */
const NUMBER_TEXT = /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$/;
/** Longer than any number a chart can place (a longer one overflows a double anyway). */
const MAX_NUMBER_CHARS = 400;

function parseNumber(s: string): number | null {
  if (s.length > MAX_NUMBER_CHARS) return null;
  const t = s.trim();
  if (!NUMBER_TEXT.test(t)) return null;
  const n = Number(t);
  // Negative zero is zero.
  return Number.isFinite(n) ? n || 0 : null;
}

/**
 * The number a chart draws for a cell: integers, floats, decimals, and a text written
 * entirely as a finite number (MySQL's `SHOW GLOBAL STATUS` gives text); anything else, NULL
 * included, is `null`. Big integers and decimals lose digits here: a chart draws them, the
 * value widget shows them exactly (`valueOf`).
 */
export function numericValue(v: CellValue): number | null {
  switch (v.t) {
    case "int":
    case "float":
      return Number.isFinite(v.v) ? v.v || 0 : null;
    case "bigInt":
    case "decimal":
    case "text":
      return typeof v.v === "string" ? parseNumber(v.v) : null;
    default:
      return null;
  }
}

const isNull = (cell: CellValue | undefined): cell is undefined | { t: "null" } => !cell || cell.t === "null";

/** A column is numeric when its first value that is not NULL is a number. */
function isNumericColumn(result: ResultSet, col: number): boolean {
  const rows = Math.min(result.rows.length, MAX_WIDGET_ROWS);
  for (let r = 0; r < rows; r++) {
    const cell = result.rows[r]?.[col];
    if (!isNull(cell)) return numericValue(cell) !== null;
  }
  return false;
}

export interface ResolvedColumns {
  /** Index of the label column (categories, the X axis, the value widget's detail line). */
  label: number | null;
  /** Indices of the value columns, `MAX_VALUE_COLUMNS` at most. */
  values: number[];
  /** Columns named by the widget's options that the result does not have. */
  missing: string[];
}

/**
 * The columns a widget reads, from its options or by default.
 *
 * Bar and line: the label is the first column that is not numeric (else the first one), the
 * values are the other numeric columns. Line on "Time of refresh": no label (X is the time),
 * every numeric column is a value. Value: the first numeric column of the first row (else
 * the first column), and a label only when one is chosen. Table: nothing to resolve.
 *
 * A column named in the options and absent from the result goes to `missing`. A missing
 * label falls back to the default one; missing values are dropped, never replaced by other
 * columns (a widget must not show a number its author did not choose).
 */
export function resolveColumns(result: ResultSet, options: WidgetOptions, kind: WidgetKind): ResolvedColumns {
  const missing: string[] = [];
  if (kind === "table") return { label: null, values: [], missing };
  const names = result.columns.map((c) => c.name);
  const find = (name: string): number | null => {
    const i = names.indexOf(name);
    if (i < 0 && !missing.includes(name)) missing.push(name);
    return i < 0 ? null : i;
  };
  const sampled = kind === "line" && options.xAxis === "refreshTime";
  const numeric = names.map((_, i) =>
    kind === "value" ? !isNull(result.rows[0]?.[i]) && numericValue(result.rows[0][i]) !== null : isNumericColumn(result, i),
  );

  let label: number | null = null;
  if (!sampled) {
    if (options.labelColumn) label = find(options.labelColumn);
    if (label === null && kind !== "value" && names.length > 0) label = Math.max(0, numeric.indexOf(false));
  }

  let values: number[] = [];
  const chosen = options.valueColumns ?? [];
  if (chosen.length > 0) {
    // Twice the limit: enough to name what is missing, whatever the options hold.
    for (const name of chosen.slice(0, 2 * MAX_VALUE_COLUMNS)) {
      const i = find(name);
      if (i !== null && !values.includes(i)) values.push(i);
    }
  } else if (kind === "value") {
    if (names.length > 0) values = [Math.max(0, numeric.indexOf(true))];
  } else {
    numeric.forEach((isNumber, i) => {
      if (isNumber && i !== label) values.push(i);
    });
  }
  return { label, values: values.slice(0, MAX_VALUE_COLUMNS), missing };
}

/** A number written with plain digits: what thousands separators can be put into. */
const PLAIN_NUMBER = /^([+-]?)(\d+)(\.\d+)?$/;

/**
 * Thousands commas in a number's digits ("-1234567.50" → "-1,234,567.50"), working on the
 * text: every digit is kept, whatever the size. Anything else is returned as it is.
 */
export function groupThousands(digits: string): string {
  const m = PLAIN_NUMBER.exec(digits);
  if (!m) return digits;
  const [, sign, int, frac = ""] = m;
  const head = int.length % 3 || 3;
  const groups = [int.slice(0, head)];
  for (let i = head; i < int.length; i += 3) groups.push(int.slice(i, i + 3));
  return `${sign}${groups.join(",")}${frac}`;
}

/** Characters of a value, and of its detail line, kept for the screen (the rest is cut). */
const MAX_VALUE_CHARS = 1000;
const MAX_DETAIL_CHARS = 200;

/** `text` cut to `max` characters, with an ellipsis when cut (never inside a surrogate pair). */
function clip(text: string, max: number): string {
  if (text.length <= max) return text;
  const cut = text.slice(0, max);
  return (/[\uD800-\uDBFF]$/.test(cut) ? cut.slice(0, -1) : cut) + strings.charts.ellipsis;
}

/**
 * A cell as the value widget writes it: a number grouped by thousands, the rest like the grid.
 *
 * A number is a cell the driver typed as one (`int`, `float`, `bigInt`, `decimal`), which it
 * does from the column's declared type (PostgreSQL, MySQL, MariaDB) or, for SQLite, from the
 * stored value (an expression like `count(*)` has no declared type: `typeName` is empty).
 * A text is never grouped because it looks like a number: a text column holds years, ids,
 * zip codes and phone numbers, shown as written ("2024", "007").
 */
function display(cell: CellValue): { text: string; placeholder: boolean } {
  switch (cell.t) {
    case "bigInt":
    case "decimal":
      // Exact digits, as sent: never through a Number.
      return { text: groupThousands(String(cell.v)), placeholder: false };
    case "int":
    case "float":
      return { text: groupThousands(cellContent(cell).display), placeholder: false };
    default: {
      const c = cellContent(cell);
      return { text: c.display, placeholder: c.placeholder };
    }
  }
}

export interface WidgetValue {
  /** The value, ready for the screen. */
  text: string;
  /** The label column's cell, when the widget names one. */
  detail: string | null;
  /** NULL or the empty string: drawn dim, like the grid's placeholders. */
  placeholder: boolean;
}

/**
 * What a value widget shows: the value column of the first row (the other rows are not
 * read), and the label column's cell as a detail line when one is chosen. Numeric cells are
 * grouped by thousands, decimals and big integers on their digits (never through a `Number`);
 * a text is shown as written, even when it reads as a number. A very long value is cut.
 * `null`: no row, or no value column.
 */
export function valueOf(result: ResultSet, options: WidgetOptions): WidgetValue | null {
  const row = result.rows[0];
  if (!row) return null;
  const { label, values } = resolveColumns(result, options, "value");
  const cell = values.length > 0 ? row[values[0]] : undefined;
  if (!cell) return null;
  const shown = display(cell);
  const detail = label !== null ? row[label] : undefined;
  return {
    text: clip(shown.text, MAX_VALUE_CHARS),
    detail: detail ? clip(display(detail).text, MAX_DETAIL_CHARS) : null,
    placeholder: shown.placeholder,
  };
}

/** "2026-12-08", "2026-12-08 14:00:00.25", with "T" and a zone ("Z", "+02", "+05:30") or not. */
const DATE_TIME = /^(\d{4})-(\d{2})-(\d{2})(?:[ T](\d{2}):(\d{2})(?::(\d{2})(?:\.(\d{1,9}))?)?)?(?:Z|[+-]\d{2}(?::?\d{2}){0,2})?$/;
/** A time of day: "14:00", "14:00:00.25", with a zone or not. */
const TIME_OF_DAY = /^(\d{2}):(\d{2})(?::(\d{2})(?:\.(\d{1,9}))?)?(?:Z|[+-]\d{2}(?::?\d{2}){0,2})?$/;

const millis = (fraction: string | undefined) => (fraction ? Number(fraction.padEnd(3, "0").slice(0, 3)) : 0);

/**
 * A date / time cell as a chart's `time` X: its wall-clock time read as UTC, in ms (see
 * `ChartPoint`), so that the axis shows the value as written. A zone suffix is part of the
 * writing, not a shift. A time of day lands on the first day of the epoch. `null` for what
 * has no place on a time axis (intervals, "infinity", BC dates, invalid dates).
 */
export function temporalMs(value: string): number | null {
  if (typeof value !== "string" || value.length > 40) return null;
  const s = value.trim();
  const time = TIME_OF_DAY.exec(s);
  if (time) {
    const [h, mi, sec] = [Number(time[1]), Number(time[2]), Number(time[3] ?? 0)];
    if (h > 24 || mi > 59 || sec > 60) return null;
    return ((h * 60 + mi) * 60 + sec) * 1000 + millis(time[4]);
  }
  const m = DATE_TIME.exec(s);
  if (!m) return null;
  const [y, mo, d, h, mi, sec] = [1, 2, 3, 4, 5, 6].map((i) => Number(m[i] ?? 0));
  if (mo < 1 || mo > 12 || d < 1 || h > 24 || mi > 59 || sec > 60) return null;
  // setUTCFullYear: unlike Date.UTC, years 0 to 99 stay themselves.
  const date = new Date(0);
  date.setUTCFullYear(y, mo - 1, d);
  // February 31st would roll into March.
  if (date.getUTCMonth() !== mo - 1) return null;
  const ms = date.getTime() + ((h * 60 + mi) * 60 + sec) * 1000 + millis(m[7]);
  return Number.isFinite(ms) ? ms : null;
}

/** How a line's X column reads: times, numbers, or (anything else, or a mix) categories. */
function xKindOf(result: ResultSet, col: number, rows: number): XKind {
  let seen = false;
  let time = true;
  let number = true;
  for (let r = 0; r < rows && (time || number); r++) {
    const cell = result.rows[r]?.[col];
    if (isNull(cell)) continue;
    seen = true;
    if (time && !(cell.t === "temporal" && temporalMs(cell.v) !== null)) time = false;
    if (number && numericValue(cell) === null) number = false;
  }
  return !seen ? "category" : time ? "time" : number ? "number" : "category";
}

const categoryText = (cell: CellValue | undefined) => (cell ? cellContent(cell).display : strings.grid.nullText);

/** Counts what `y` leaves out: a value that is there and is not a number. */
function yOf(cell: CellValue | undefined, count: { ignored: number }): number | null {
  if (isNull(cell)) return null;
  const n = numericValue(cell);
  if (n === null) count.ignored += 1;
  return n;
}

const hasNumbers = (series: ChartSeries[]) => series.some((s) => s.points.some((p) => p.y !== null));

export interface WidgetChart {
  /** `null`: nothing to draw (no result, no row, no numeric value). */
  data: ChartData | null;
  /** What the chart leaves out or could not find, as sentences for the widget. */
  notes: string[];
}

/** A bar or line widget reading its result's columns. */
function fromColumns(widget: Widget, result: ResultSet): WidgetChart {
  const cols = resolveColumns(result, widget.options, widget.kind);
  const notes: string[] = [];
  if (cols.missing.length > 0) notes.push(strings.widgets.missingColumns(cols.missing));
  const label = cols.label;
  if (label === null || cols.values.length === 0) return { data: null, notes };

  // Never a label nor a point built beyond what the chart draws.
  const available = Math.min(result.rows.length, MAX_WIDGET_ROWS);
  const rows = widget.kind === "bar" ? Math.min(available, MAX_BARS) : available;
  if (widget.kind === "bar" && result.rows.length > MAX_BARS) notes.push(strings.widgets.barsCapped(MAX_BARS, result.rows.length));
  const xKind: XKind = widget.kind === "bar" ? "category" : xKindOf(result, label, rows);

  const count = { ignored: 0 };
  let withoutX = 0;
  const points: ChartPoint[][] = cols.values.map(() => []);
  for (let r = 0; r < rows; r++) {
    const row = result.rows[r] ?? [];
    const cell = row[label];
    let x: string | number | null;
    if (xKind === "category") x = categoryText(cell);
    else if (isNull(cell)) x = null;
    else x = xKind === "time" ? (cell.t === "temporal" ? temporalMs(cell.v) : null) : numericValue(cell);
    if (x === null) {
      // A number or time axis cannot place a row without X.
      withoutX += 1;
      continue;
    }
    cols.values.forEach((col, s) => points[s].push({ x, y: yOf(row[col], count) }));
  }
  if (count.ignored > 0) notes.push(strings.widgets.ignoredValues(count.ignored));
  if (withoutX > 0) notes.push(strings.widgets.rowsWithoutX(withoutX));

  const series = cols.values.map((col, s) => ({ name: result.columns[col].name, points: points[s] }));
  if (!hasNumbers(series)) return { data: null, notes };
  return { data: { xKind, xLabel: result.columns[label].name, series }, notes };
}

const sameColumns = (a: string[], b: string[]) => a === b || (a.length === b.length && a.every((name, i) => name === b[i]));

/** Two samples further apart than this many refresh rates: the board was paused, the line breaks. */
const GAP_RATES = 2.5;

/** A line widget on "Time of refresh": one point per sample and value column. */
function fromSamples(widget: Widget, samples: Sample[]): WidgetChart {
  const kept = samples.slice(-MAX_SAMPLES).filter((s) => Number.isFinite(s.at));
  const last = kept[kept.length - 1];
  if (!last) return { data: null, notes: [] };
  // Samples of another query (other columns) are not mixed in.
  const usable = kept.filter((s) => sameColumns(s.columns, last.columns));
  const readings: ResultSet = {
    columns: last.columns.map((name) => ({ name, typeName: "" })),
    rows: usable.map((s) => s.row),
    truncated: false,
  };
  const cols = resolveColumns(readings, widget.options, "line");
  const notes: string[] = [];
  if (cols.missing.length > 0) notes.push(strings.widgets.missingColumns(cols.missing));
  if (cols.values.length === 0) return { data: null, notes };

  // The rate the widget is really refreshed at (`refreshIntervalMs`: an offered rate, never
  // under the fastest), not the stored number: a rate the scheduler never runs at would
  // break the line at every sample.
  const rate = refreshIntervalMs(widget.refreshSecs);
  const maxGap = rate === null ? null : rate * GAP_RATES;
  const count = { ignored: 0 };
  const points: ChartPoint[][] = cols.values.map(() => []);
  let previous: { at: number; x: number } | null = null;
  for (const sample of usable) {
    // A real instant: shown as the local time of the refresh.
    const x = wallClock(sample.at);
    if (previous && maxGap !== null && sample.at - previous.at > maxGap) {
      const between = Math.round((previous.x + x) / 2);
      for (const p of points) p.push({ x: between, y: null });
    }
    cols.values.forEach((col, s) => points[s].push({ x, y: yOf(sample.row[col], count) }));
    previous = { at: sample.at, x };
  }
  if (count.ignored > 0) notes.push(strings.widgets.ignoredValues(count.ignored));

  const series = cols.values.map((col, s) => ({ name: last.columns[col], points: points[s] }));
  if (!hasNumbers(series)) return { data: null, notes };
  return { data: { xKind: "time", xLabel: strings.widgets.refreshTime, series }, notes };
}

/**
 * The chart of a bar or line widget (`data: null` for the other kinds).
 *
 * Bar: the label column gives the categories, as text, `MAX_BARS` at most (a note says so
 * beyond); one series per value column. Line on a column: the X axis follows the label
 * column (date / time → `time`, numbers → `number`, else categories). Line on "Time of
 * refresh": one series per value column over the samples (X = when each refresh ended, in
 * local time), broken where two samples are more than 2.5 refresh rates apart.
 *
 * Y values stay numbers (the chart formats and bounds them); NULL is a gap; a value that is
 * not a number is left out and counted in a note.
 */
export function toChartData(widget: Widget, outcome: StatementOutcome | null, samples: Sample[]): WidgetChart {
  if (widget.kind !== "bar" && widget.kind !== "line") return { data: null, notes: [] };
  if (widget.kind === "line" && widget.options.xAxis === "refreshTime") return fromSamples(widget, samples);
  const result = outcome?.result;
  if (!result || result.rows.length === 0) return { data: null, notes: [] };
  return fromColumns(widget, result);
}
