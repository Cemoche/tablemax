import { afterEach, expect, test } from "vitest";
import { strings } from "../../lib/strings";
import type { CellValue, ResultSet, StatementOutcome, Widget, WidgetKind, WidgetOptions } from "../../lib/types";
import { formatTime } from "./charts/scale";
import { MAX_BARS, MAX_SAMPLES, MAX_VALUE_COLUMNS, MAX_WIDGET_ROWS } from "./limits";
import type { Sample } from "./types";
import { groupThousands, numericValue, resolveColumns, temporalMs, toChartData, valueOf } from "./widgetData";

const w = strings.widgets;

const NULL: CellValue = { t: "null" };
const int = (v: number): CellValue => ({ t: "int", v });
const float = (v: number): CellValue => ({ t: "float", v });
const text = (v: string): CellValue => ({ t: "text", v });
const decimal = (v: string): CellValue => ({ t: "decimal", v });
const bigInt = (v: string): CellValue => ({ t: "bigInt", v });
const temporal = (v: string): CellValue => ({ t: "temporal", v });

const result = (columns: string[], rows: CellValue[][], truncated = false): ResultSet => ({
  columns: columns.map((name) => ({ name, typeName: "" })),
  rows,
  truncated,
});
const outcome = (r: ResultSet | null): StatementOutcome => ({ result: r, rowsAffected: null, elapsedMs: 3 });
const options = (o: Partial<WidgetOptions> = {}): WidgetOptions => ({
  labelColumn: null,
  valueColumns: [],
  xAxis: "column",
  ...o,
});
const widget = (kind: WidgetKind, o: Partial<WidgetOptions> = {}, refreshSecs: number | null = null): Widget => ({
  id: "w1",
  title: "Sales",
  kind,
  sql: "SELECT 1",
  refreshSecs,
  layout: { x: 0, y: 0, w: 6, h: 4 },
  options: options(o),
});

const savedTz = process.env.TZ;
const onWindows = process.platform === "win32";
afterEach(() => {
  // Assigning undefined would store the string "undefined".
  if (savedTz === undefined) delete process.env.TZ;
  else process.env.TZ = savedTz;
});

test("numeric_values_from_every_cell_kind", () => {
  expect(numericValue(int(42))).toBe(42);
  expect(numericValue(float(-1.5))).toBe(-1.5);
  expect(numericValue(bigInt("9223372036854775807"))).toBe(9223372036854775807);
  expect(numericValue(decimal("12.30"))).toBe(12.3);
  // MySQL's SHOW GLOBAL STATUS gives its numbers as text.
  expect(numericValue(text("1024"))).toBe(1024);
  expect(numericValue(text(" -0.5e3 "))).toBe(-500);
  expect(numericValue(text(".5"))).toBe(0.5);
  // Not entirely a finite number: no value.
  for (const s of ["", " ", "12 apples", "0x10", "1,024", "NaN", "Infinity", "-Infinity", "1e999", "--1", "1.2.3", "٣"]) {
    expect(numericValue(text(s)), JSON.stringify(s)).toBeNull();
  }
  expect(numericValue(decimal("NaN"))).toBeNull();
  expect(numericValue(float(Number.NaN))).toBeNull();
  expect(numericValue(float(Number.POSITIVE_INFINITY))).toBeNull();
  // Negative zero is zero.
  expect(Object.is(numericValue(float(-0)), 0)).toBe(true);
  expect(Object.is(numericValue(text("-0")), 0)).toBe(true);
  // The other kinds never count, whatever they look like.
  expect(numericValue(NULL)).toBeNull();
  expect(numericValue({ t: "bool", v: true })).toBeNull();
  expect(numericValue({ t: "longText", v: { preview: "12", len: 20000 } })).toBeNull();
  expect(numericValue({ t: "bytes", v: { len: 2, hexPreview: "3132" } })).toBeNull();
  expect(numericValue({ t: "json", v: "12" })).toBeNull();
  expect(numericValue(temporal("2026"))).toBeNull();
  // A huge text is refused without being scanned as a number.
  expect(numericValue(text("9".repeat(1_000_000)))).toBeNull();
});

test("default_columns_label_then_numbers", () => {
  const r = result(
    ["id", "region", "revenue", "note", "margin"],
    [[int(1), text("North"), decimal("10.5"), text("ok"), float(0.2)]],
  );
  // The label is the first column that is not a number; the values are the other numeric ones.
  expect(resolveColumns(r, options(), "bar")).toEqual({ label: 1, values: [0, 2, 4], missing: [] });
  expect(resolveColumns(r, options(), "line")).toEqual({ label: 1, values: [0, 2, 4], missing: [] });
  // Only numbers: the first column is the label.
  const numbers = result(["x", "y", "z"], [[int(1), int(2), text("3")]]);
  expect(resolveColumns(numbers, options(), "bar")).toEqual({ label: 0, values: [1, 2], missing: [] });
  // At most MAX_VALUE_COLUMNS value columns.
  const wide = result(
    ["name", ...Array.from({ length: 9 }, (_, i) => `v${i}`)],
    [[text("a"), ...Array.from({ length: 9 }, (_, i) => int(i))]],
  );
  expect(resolveColumns(wide, options(), "bar").values).toEqual([1, 2, 3, 4, 5, 6]);
  expect(resolveColumns(wide, options(), "bar").values).toHaveLength(MAX_VALUE_COLUMNS);
  // A NULL in the first row does not hide a numeric column: its first value decides.
  const late = result(["day", "revenue"], [[text("Mon"), NULL], [text("Tue"), int(5)]]);
  expect(resolveColumns(late, options(), "bar")).toEqual({ label: 0, values: [1], missing: [] });
  // Value: the first numeric column of the first row, else the first column; no label unless chosen.
  expect(resolveColumns(r, options(), "value")).toEqual({ label: null, values: [0], missing: [] });
  const words = result(["a", "b"], [[text("x"), text("y")]]);
  expect(resolveColumns(words, options(), "value")).toEqual({ label: null, values: [0], missing: [] });
  // "Time of refresh": no label column (X is the time), every numeric column is a series.
  expect(resolveColumns(r, options({ xAxis: "refreshTime", labelColumn: "region" }), "line")).toEqual({
    label: null,
    values: [0, 2, 4],
    missing: [],
  });
  // A table shows every column: nothing to resolve.
  expect(resolveColumns(r, options({ labelColumn: "nope" }), "table")).toEqual({ label: null, values: [], missing: [] });
  // No column, no row: nothing, without throwing.
  expect(resolveColumns(result([], []), options(), "bar")).toEqual({ label: null, values: [], missing: [] });
  expect(resolveColumns(result([], []), options(), "value")).toEqual({ label: null, values: [], missing: [] });
});

test("named_columns_missing_are_reported", () => {
  const r = result(["region", "revenue", "margin"], [[text("North"), int(10), int(2)]]);
  expect(resolveColumns(r, options({ labelColumn: "region", valueColumns: ["margin", "revenue"] }), "bar")).toEqual({
    label: 0,
    values: [2, 1],
    missing: [],
  });
  // A missing label falls back to the automatic one (a chart needs an X); missing values are
  // dropped, never replaced by other columns.
  expect(resolveColumns(r, options({ labelColumn: "area", valueColumns: ["margin", "profit", "profit"] }), "bar")).toEqual({
    label: 0,
    values: [2],
    missing: ["area", "profit"],
  });
  expect(resolveColumns(r, options({ valueColumns: ["profit"] }), "line")).toEqual({ label: 0, values: [], missing: ["profit"] });
  expect(resolveColumns(r, options({ labelColumn: "area", valueColumns: ["profit"] }), "value")).toEqual({
    label: null,
    values: [],
    missing: ["area", "profit"],
  });
  // Names match exactly; the first of two columns with the same name wins.
  const twice = result(["id", "id", "ID"], [[int(1), int(2), int(3)]]);
  expect(resolveColumns(twice, options({ labelColumn: "ID", valueColumns: ["id"] }), "bar")).toEqual({
    label: 2,
    values: [0],
    missing: [],
  });
});

test("bar_categories_capped_at_100", () => {
  const rows = Array.from({ length: 250 }, (_, i) => [text(`c${i}`), int(i)]);
  const { data, notes } = toChartData(widget("bar"), outcome(result(["name", "n"], rows)), []);
  expect(data!.xKind).toBe("category");
  expect(data!.xLabel).toBe("name");
  expect(data!.series).toHaveLength(1);
  expect(data!.series[0].name).toBe("n");
  expect(data!.series[0].points).toHaveLength(MAX_BARS);
  expect(data!.series[0].points[99]).toEqual({ x: "c99", y: 99 });
  expect(notes).toEqual([w.barsCapped(MAX_BARS, 250)]);
  // At the cap: no note.
  const exact = toChartData(widget("bar"), outcome(result(["name", "n"], rows.slice(0, MAX_BARS))), []);
  expect(exact.data!.series[0].points).toHaveLength(MAX_BARS);
  expect(exact.notes).toEqual([]);
});

test("bar_series_values_gaps_and_ignored_cells", () => {
  const r = result(
    ["region", "revenue", "margin"],
    [
      [text("North"), int(10), text("n/a")],
      [NULL, NULL, decimal("2.5")],
      [int(7), bigInt("9007199254740993"), float(-0)],
    ],
  );
  const { data, notes } = toChartData(widget("bar", { labelColumn: "region", valueColumns: ["revenue", "margin", "tax"] }), outcome(r), []);
  // Categories are text, whatever the cell: NULL as the grid writes it, a number as written.
  expect(data!.series.map((s) => s.points.map((p) => p.x))).toEqual([
    ["North", strings.grid.nullText, "7"],
    ["North", strings.grid.nullText, "7"],
  ]);
  // Numbers stay numbers (the chart formats them); NULL is a gap; text that is not a number is left out.
  expect(data!.series[0].points.map((p) => p.y)).toEqual([10, null, 9007199254740993]);
  expect(data!.series[1].points.map((p) => p.y)).toEqual([null, 2.5, 0]);
  expect(notes).toEqual([w.missingColumns(["tax"]), w.ignoredValues(1)]);
});

test("line_x_kind_from_column_type", () => {
  const line = (rows: CellValue[][]) => toChartData(widget("line"), outcome(result(["x", "y"], rows)), []);
  // A date / time column: a time axis, the wall-clock time read as UTC (never shifted).
  process.env.TZ = "America/Los_Angeles";
  const time = line([
    [temporal("2026-12-08 14:00:00"), int(1)],
    [temporal("2026-12-08 14:00:01.250"), int(2)],
    [temporal("2026-12-09"), int(3)],
    [temporal("2026-12-08T15:30:00+02"), int(4)],
  ]);
  expect(time.data!.xKind).toBe("time");
  expect(time.data!.series[0].points.map((p) => formatTime(p.x as number))).toEqual([
    "2026-12-08 14:00:00",
    "2026-12-08 14:00:01.250",
    "2026-12-09 00:00:00",
    "2026-12-08 15:30:00",
  ]);
  // A numeric column: a number axis (text numbers too).
  const number = line([
    [text("10"), int(1)],
    [decimal("2.5"), int(2)],
  ]);
  expect(number.data!.xKind).toBe("number");
  expect(number.data!.series[0].points).toEqual([
    { x: 10, y: 1 },
    { x: 2.5, y: 2 },
  ]);
  // Anything else, or a mix: categories.
  const category = line([
    [text("Mon"), int(1)],
    [text("Tue"), int(2)],
  ]);
  expect(category.data!.xKind).toBe("category");
  expect(category.data!.series[0].points.map((p) => p.x)).toEqual(["Mon", "Tue"]);
  expect(line([[temporal("2026-12-08"), int(1)], [text("later"), int(2)]]).data!.xKind).toBe("category");
  // A time the chart cannot place (an interval, "infinity") keeps the column as categories.
  expect(line([[temporal("1 day 02:00:00"), int(1)]]).data!.xKind).toBe("category");
  expect(line([[temporal("infinity"), int(1)], [temporal("2026-12-08"), int(2)]]).data!.xKind).toBe("category");
  // On a number or time axis a row without X cannot be placed: left out, with a note.
  const holes = line([
    [int(1), int(1)],
    [NULL, int(2)],
    [int(3), int(3)],
  ]);
  expect(holes.data!.series[0].points).toEqual([
    { x: 1, y: 1 },
    { x: 3, y: 3 },
  ]);
  expect(holes.notes).toEqual([w.rowsWithoutX(1)]);
  // A line is not capped at MAX_BARS, only at the widget's row limit.
  const long = line(Array.from({ length: MAX_WIDGET_ROWS + 50 }, (_, i) => [int(i), int(i)]));
  expect(long.data!.series[0].points).toHaveLength(MAX_WIDGET_ROWS);
});

test("temporal_values_read_as_written", () => {
  expect(temporalMs("2026-12-08 14:00:00")).toBe(Date.UTC(2026, 11, 8, 14, 0, 0));
  expect(temporalMs("2026-12-08 14:00:00.5")).toBe(Date.UTC(2026, 11, 8, 14, 0, 0, 500));
  expect(temporalMs("2026-12-08 14:00:00.123456")).toBe(Date.UTC(2026, 11, 8, 14, 0, 0, 123));
  expect(temporalMs("2026-12-08")).toBe(Date.UTC(2026, 11, 8));
  // A zone is part of how the value is written, not a shift.
  expect(temporalMs("2026-12-08 14:00:00+05:30")).toBe(Date.UTC(2026, 11, 8, 14, 0, 0));
  expect(temporalMs("2026-12-08T14:00:00Z")).toBe(Date.UTC(2026, 11, 8, 14, 0, 0));
  // A time of day: on the first day of the epoch.
  expect(temporalMs("14:30:15")).toBe(((14 * 60 + 30) * 60 + 15) * 1000);
  expect(temporalMs("14:30:15.250-08")).toBe(((14 * 60 + 30) * 60 + 15) * 1000 + 250);
  // Years under 100 stay themselves.
  expect(new Date(temporalMs("0099-01-01")!).getUTCFullYear()).toBe(99);
  for (const s of ["", "infinity", "1 day", "2026-13-01", "2026-12-32", "2026-12-08 25:00:00", "-838:59:59", "0044-03-15 BC", "x".repeat(100_000)]) {
    expect(temporalMs(s), s.slice(0, 30)).toBeNull();
  }
});

const sample = (at: number, row: CellValue[], columns = ["connections", "state", "queries"]): Sample => ({ at, columns, row });

test("refresh_time_series_from_samples", () => {
  process.env.TZ = "Asia/Tokyo";
  const t0 = Date.UTC(2026, 11, 8, 5, 0, 0); // 14:00 in Tokyo
  const samples = [
    sample(t0, [int(10), text("ok"), text("300")]),
    sample(t0 + 5000, [int(12), text("ok"), NULL]),
    sample(t0 + 10000, [NULL, text("ok"), text("310")]),
  ];
  const line = widget("line", { xAxis: "refreshTime" }, 5);
  // The latest result is not needed: the series come from the samples.
  const { data, notes } = toChartData(line, null, samples);
  expect(notes).toEqual([]);
  expect(data!.xKind).toBe("time");
  expect(data!.xLabel).toBe(w.refreshTime);
  // One series per numeric column, named after it.
  expect(data!.series.map((s) => s.name)).toEqual(["connections", "queries"]);
  expect(data!.series[0].points.map((p) => p.y)).toEqual([10, 12, null]);
  expect(data!.series[1].points.map((p) => p.y)).toEqual([300, null, 310]);
  // X is the local time of each refresh, as a clock on this machine shows it.
  const xs = data!.series[0].points.map((p) => p.x as number);
  expect(xs[1] - xs[0]).toBe(5000);
  if (!onWindows) {
    expect(new Date(t0).getHours(), "Asia/Tokyo applies").toBe(14);
    expect(formatTime(xs[0])).toBe("2026-12-08 14:00:00");
  }
  expect(new Date(xs[0]).getUTCHours()).toBe(new Date(t0).getHours());

  // Chosen value columns, in the chosen order; a missing one is named.
  const chosen = toChartData(widget("line", { xAxis: "refreshTime", valueColumns: ["queries", "gone"] }, 5), null, samples);
  expect(chosen.data!.series.map((s) => s.name)).toEqual(["queries"]);
  expect(chosen.notes).toEqual([w.missingColumns(["gone"])]);
  // A value that is not a number is left out, with a note.
  const odd = toChartData(widget("line", { xAxis: "refreshTime", valueColumns: ["state", "connections"] }, 5), null, samples);
  expect(odd.data!.series[0].points.map((p) => p.y)).toEqual([null, null, null]);
  expect(odd.notes).toEqual([w.ignoredValues(3)]);
  // No sample yet: nothing to draw.
  expect(toChartData(line, null, [])).toEqual({ data: null, notes: [] });
  // Samples taken with other columns (the query changed) are not mixed in; never more than MAX_SAMPLES.
  const mixed = [sample(t0 - 5000, [int(1)], ["other"]), ...samples];
  expect(toChartData(line, null, mixed).data!.series[0].points).toHaveLength(3);
  const many = Array.from({ length: MAX_SAMPLES + 20 }, (_, i) => sample(t0 + i * 5000, [int(i), text("ok"), int(i)]));
  const capped = toChartData(line, null, many).data!;
  expect(capped.series[0].points).toHaveLength(MAX_SAMPLES);
  expect(capped.series[0].points[MAX_SAMPLES - 1].y).toBe(MAX_SAMPLES + 19);
});

test("long_pause_breaks_the_sampled_line", () => {
  const t0 = Date.UTC(2026, 11, 8, 12, 0, 0);
  const at = [0, 5000, 10000, 40000, 45000, 57500, 57500 + 12501];
  const samples = at.map((ms, i) => sample(t0 + ms, [int(i)], ["n"]));
  const { data } = toChartData(widget("line", { xAxis: "refreshTime" }, 5), null, samples);
  // More than 2.5 rates (12.5 s) between two samples: a gap between them; exactly 2.5 is not one.
  expect(data!.series[0].points.map((p) => p.y)).toEqual([0, 1, 2, null, 3, 4, 5, null, 6]);
  const xs = data!.series[0].points.map((p) => p.x as number);
  expect(xs[3]).toBeGreaterThan(xs[2]);
  expect(xs[3]).toBeLessThan(xs[4]);
  // Off (refreshed by hand): no rate, no gap.
  const manual = toChartData(widget("line", { xAxis: "refreshTime" }, null), null, samples);
  expect(manual.data!.series[0].points.map((p) => p.y)).toEqual([0, 1, 2, 3, 4, 5, 6]);
});

test("the sampled line's gap follows the rate the widget really runs at, not a stored number", () => {
  const t0 = Date.UTC(2026, 11, 8, 12, 0, 0);
  // One sample a second, as the scheduler runs a stored rate of 1 ms (never under 1 s).
  const samples = [0, 1000, 2000, 3000].map((ms, i) => sample(t0 + ms, [int(i)], ["n"]));
  const { data } = toChartData(widget("line", { xAxis: "refreshTime" }, 0.001), null, samples);
  expect(data!.series[0].points.map((p) => p.y)).toEqual([0, 1, 2, 3]);
  // A stored 3 s runs at 5 s: 12 s between two samples is under 2.5 rates, 13 s is over.
  const slow = [0, 12_000, 25_000].map((ms, i) => sample(t0 + ms, [int(i)], ["n"]));
  const three = toChartData(widget("line", { xAxis: "refreshTime" }, 3), null, slow);
  expect(three.data!.series[0].points.map((p) => p.y)).toEqual([0, 1, null, 2]);
});

test("value_uses_the_value_column_and_detail", () => {
  const r = result(
    ["region", "orders", "revenue"],
    [
      [text("North"), int(1234567), decimal("99.50")],
      [text("South"), int(2), decimal("1")],
    ],
  );
  // The first numeric column of the first row, grouped by thousands; no detail unless chosen.
  expect(valueOf(r, options())).toEqual({ text: "1,234,567", detail: null, placeholder: false });
  expect(valueOf(r, options({ labelColumn: "region", valueColumns: ["revenue"] }))).toEqual({
    text: "99.50",
    detail: "North",
    placeholder: false,
  });
  // No number in the first row: the first column, as text.
  expect(valueOf(result(["a", "b"], [[text("up"), text("since Monday")]]), options())!.text).toBe("up");
  // No row, no column, or a chosen column that is gone: no value.
  expect(valueOf(result(["a"], []), options())).toBeNull();
  expect(valueOf(result([], [[]]), options())).toBeNull();
  expect(valueOf(r, options({ valueColumns: ["gone"] }))).toBeNull();
});

test("decimal_text_keeps_exact_digits_for_value", () => {
  const one = (cell: CellValue) => valueOf(result(["v"], [[cell]]), options());
  // Beyond 2^53 and long decimals: every digit, never through a Number.
  expect(one(bigInt("9223372036854775807"))!.text).toBe("9,223,372,036,854,775,807");
  expect(one(bigInt("-9007199254740993"))!.text).toBe("-9,007,199,254,740,993");
  expect(one(decimal("1234567.1000"))!.text).toBe("1,234,567.1000");
  expect(one(decimal("0.000000000000000000001"))!.text).toBe("0.000000000000000000001");
  expect(one(decimal("123456789012345678901234567890.123456789"))!.text).toBe("123,456,789,012,345,678,901,234,567,890.123456789");
  expect(one(float(1234.5))!.text).toBe("1,234.5");
  expect(one(float(-0))!.text).toBe("0");
  // Values that are not plain digits show as written.
  expect(one(decimal("NaN"))!.text).toBe("NaN");
  expect(one(text("Infinity"))!.text).toBe("Infinity");
  expect(one(float(1e21))!.text).toBe("1e+21");
  // NULL and the empty string are placeholders, like in the grid.
  expect(one(NULL)).toEqual({ text: strings.grid.nullText, detail: null, placeholder: true });
  expect(one(text(""))).toEqual({ text: strings.grid.emptyText, detail: null, placeholder: true });
  expect(one({ t: "bool", v: false })!.text).toBe("false");
  // Binary, JSON and cut text: the grid's wording, on one line.
  expect(one({ t: "bytes", v: { len: 4, hexPreview: "deadbeef" } })!.text).toBe(strings.grid.binary(4, "deadbeef"));
  expect(one({ t: "json", v: '{\n  "a": 1\n}' })!.text).toBe('{ "a": 1 }');
  expect(one(text("a\nb"))!.text).toBe("a b");
  // A very long value is cut (with an ellipsis), quickly.
  const long = one({ t: "longText", v: { preview: "x".repeat(10_000), len: 5_000_000 } })!.text;
  expect(long.length).toBeLessThanOrEqual(1001);
  expect(long.endsWith(strings.charts.ellipsis)).toBe(true);
  const digits = one(decimal("9".repeat(131_072)))!.text;
  expect(digits.startsWith("99,999,999,")).toBe(true);
  expect(digits.length).toBeLessThanOrEqual(1001);
});

test("text_that_looks_like_a_number_is_shown_as_written", () => {
  /** One cell under a column of that declared type, as the driver names it. */
  const typed = (typeName: string, cell: CellValue) =>
    valueOf({ columns: [{ name: "v", typeName }], rows: [[cell]], truncated: false }, options())!.text;
  // A text column holds years, ids, zip codes, phone numbers: never grouped, whatever it looks like.
  for (const typeName of ["text", "varchar", "bpchar", "char", "TEXT", "VARCHAR(10)", ""]) {
    for (const written of ["2024", "007", "1e5", "75001", "-1234567.50", " 1024 ", "+33123456789"]) {
      expect(typed(typeName, text(written)), `${typeName || "(no type)"} ${written}`).toBe(written);
    }
  }
  // MySQL's status values are text too: shown as sent.
  expect(
    valueOf(
      result(["Variable_name", "Value"], [[text("Threads_connected"), text("12345")]]),
      options({ valueColumns: ["Value"], labelColumn: "Variable_name" }),
    ),
  ).toEqual({ text: "12345", detail: "Threads_connected", placeholder: false });
  // A text cell is never a number here, even under a numeric type name (no driver sends that).
  expect(typed("int4", text("2024"))).toBe("2024");
  // Integer, decimal, bigint and float columns: the driver types their cells, grouped.
  expect(typed("int4", int(2024))).toBe("2,024");
  expect(typed("int8", int(1234567))).toBe("1,234,567");
  expect(typed("int8", bigInt("9223372036854775807"))).toBe("9,223,372,036,854,775,807");
  expect(typed("bigint unsigned", bigInt("18446744073709551615"))).toBe("18,446,744,073,709,551,615");
  expect(typed("numeric", decimal("1234567.50"))).toBe("1,234,567.50");
  expect(typed("decimal", decimal("-1234.5"))).toBe("-1,234.5");
  expect(typed("float8", float(1234.5))).toBe("1,234.5");
  expect(typed("INTEGER", int(1024))).toBe("1,024");
  // SQLite gives no declared type to an expression (count(*)): the cell's own type decides.
  expect(typed("", int(1234567))).toBe("1,234,567");
  expect(typed("", float(1234.25))).toBe("1,234.25");
  // The detail line follows the same rule.
  const detail = (cell: CellValue) =>
    valueOf(result(["label", "n"], [[cell, int(1)]]), options({ labelColumn: "label", valueColumns: ["n"] }))!.detail;
  expect(detail(text("2024"))).toBe("2024");
  expect(detail(int(2024))).toBe("2,024");
});

test("thousands_are_grouped_on_the_digits", () => {
  expect(groupThousands("0")).toBe("0");
  expect(groupThousands("999")).toBe("999");
  expect(groupThousands("1000")).toBe("1,000");
  expect(groupThousands("-1234567.891")).toBe("-1,234,567.891");
  expect(groupThousands("+1234")).toBe("+1,234");
  for (const s of ["", "1e5", "1,234", ".5", "12.", "abc", "1 234"]) expect(groupThousands(s)).toBe(s);
});

test("charts_only_for_bar_and_line_with_numbers", () => {
  const r = result(["region", "revenue"], [[text("North"), int(1)]]);
  expect(toChartData(widget("value"), outcome(r), [])).toEqual({ data: null, notes: [] });
  expect(toChartData(widget("table"), outcome(r), [])).toEqual({ data: null, notes: [] });
  expect(toChartData(widget("bar"), null, [])).toEqual({ data: null, notes: [] });
  expect(toChartData(widget("bar"), outcome(null), [])).toEqual({ data: null, notes: [] });
  expect(toChartData(widget("bar"), outcome(result(["region", "revenue"], [])), [])).toEqual({ data: null, notes: [] });
  // No numeric column, or none of the chosen ones: nothing to draw, the notes say why.
  expect(toChartData(widget("bar"), outcome(result(["a", "b"], [[text("x"), text("y")]])), [])).toEqual({ data: null, notes: [] });
  expect(toChartData(widget("bar", { valueColumns: ["gone"] }), outcome(r), [])).toEqual({
    data: null,
    notes: [w.missingColumns(["gone"])],
  });
  // Only NULLs: nothing to draw either.
  expect(toChartData(widget("bar", { valueColumns: ["revenue"] }), outcome(result(["region", "revenue"], [[text("North"), NULL]])), []).data).toBeNull();
  // Rows shorter than the header (never sent, but data is data): no throw.
  const ragged = result(["region", "revenue", "margin"], [[text("North"), int(1)], []]);
  expect(() => toChartData(widget("bar", { valueColumns: ["revenue", "margin"] }), outcome(ragged), [])).not.toThrow();
  expect(() => valueOf(ragged, options({ valueColumns: ["margin"] }))).not.toThrow();
});
