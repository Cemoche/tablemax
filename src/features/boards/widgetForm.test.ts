import { expect, test } from "vitest";
import limits from "../../lib/board-limits.json";
import { strings } from "../../lib/strings";
import type { Widget, WidgetOptions } from "../../lib/types";
import {
  MAX_LISTED_COLUMNS,
  MAX_SQL_UNITS,
  applicableOptions,
  columnChoices,
  finishWidget,
  firstProblem,
  hasInvisible,
  isBlank,
  sameWidget,
  sqlBytes,
  widgetProblems,
  withKind,
  withValueColumn,
  withXAxis,
} from "./widgetForm";

const S = strings.widgetEditor;
const cp = (...points: number[]) => String.fromCodePoint(...points);

const options = (o: Partial<WidgetOptions> = {}): WidgetOptions => ({
  labelColumn: null,
  valueColumns: [],
  xAxis: "column",
  ...o,
});
const widget = (w: Partial<Widget> = {}): Widget => ({
  id: "w1",
  title: "Sales",
  kind: "bar",
  sql: "select 1",
  refreshSecs: null,
  layout: { x: 0, y: 0, w: 6, h: 4 },
  options: options(),
  ...w,
});

test("limits_come_from_the_shared_file: every number in a message is board-limits.json's", () => {
  const long = "x".repeat(limits.maxNameChars + 1);
  expect(widgetProblems(widget({ title: long })).title).toBe(S.titleTooLong(limits.maxNameChars + 1, limits.maxNameChars));
  expect(S.titleTooLong(121, limits.maxNameChars)).toContain(String(limits.maxNameChars));
  expect(widgetProblems(widget({ title: "x".repeat(limits.maxNameChars) })).title).toBeNull();

  const sql = "x".repeat(limits.maxSqlBytes + 1);
  expect(widgetProblems(widget({ sql })).sql).toBe(S.sqlTooLong(limits.maxSqlBytes + 1, limits.maxSqlBytes));
  expect(S.sqlTooLong(1, limits.maxSqlBytes)).toContain(limits.maxSqlBytes.toLocaleString("en-US"));
  expect(widgetProblems(widget({ sql: "x".repeat(limits.maxSqlBytes) })).sql).toBeNull();

  const seven = Array.from({ length: limits.maxValueColumns + 1 }, (_, i) => `c${i}`);
  expect(widgetProblems(widget({ options: options({ valueColumns: seven }) })).columns).toBe(
    S.tooManyValueColumns(limits.maxValueColumns),
  );
  expect(widgetProblems(widget({ options: options({ valueColumns: seven.slice(1) }) })).columns).toBeNull();

  const longName = "c".repeat(limits.maxColumnChars + 1);
  for (const o of [options({ labelColumn: longName }), options({ valueColumns: ["a", longName] })]) {
    expect(widgetProblems(widget({ options: o })).columns).toBe(S.columnNameTooLong(limits.maxColumnChars));
  }
  expect(S.columnNameTooLong(limits.maxColumnChars)).toContain(String(limits.maxColumnChars));
  expect(widgetProblems(widget({ options: options({ labelColumn: longName.slice(1) }) })).columns).toBeNull();

  expect(widgetProblems(widget(), limits.maxWidgets - 1).board).toBeNull();
  expect(widgetProblems(widget(), limits.maxWidgets).board).toBe(S.tooManyWidgets(limits.maxWidgets));
  expect(S.tooManyWidgets(limits.maxWidgets)).toContain(String(limits.maxWidgets));
  expect(MAX_SQL_UNITS).toBe(limits.maxSqlBytes);
});

test("sql_size_is_counted_in_utf8_bytes: not in UTF-16 units (#490's review)", () => {
  expect(sqlBytes("select 1")).toBe(8);
  expect(sqlBytes("é")).toBe(2);
  expect(sqlBytes("€")).toBe(3);
  expect(sqlBytes(cp(0x1f600))).toBe(4);
  // 30 000 units, 90 000 bytes: under the limit in units, over it in bytes.
  const euros = "€".repeat(30_000);
  expect(euros.length).toBeLessThan(limits.maxSqlBytes);
  expect(widgetProblems(widget({ sql: `select '${euros}'` })).sql).toBe(S.sqlTooLong(90_009, limits.maxSqlBytes));
  // Exactly at the limit, in bytes: accepted, as by the backend (`sql.len() > MAX_SQL_BYTES`).
  const fits = "é".repeat(limits.maxSqlBytes / 2);
  expect(sqlBytes(fits)).toBe(limits.maxSqlBytes);
  expect(widgetProblems(widget({ sql: fits })).sql).toBeNull();
  expect(widgetProblems(widget({ sql: `${fits} ` })).sql).not.toBeNull();
});

test("title_is_counted_in_code_points: as the backend's chars().count()", () => {
  const faces = cp(0x1f600).repeat(limits.maxNameChars);
  expect(faces.length).toBe(2 * limits.maxNameChars);
  expect(widgetProblems(widget({ title: faces })).title).toBeNull();
  expect(widgetProblems(widget({ title: faces + "x" })).title).toBe(
    S.titleTooLong(limits.maxNameChars + 1, limits.maxNameChars),
  );
});

test("empty_is_the_backends_empty: Rust's white space, not JavaScript's", () => {
  for (const blank of ["", " ", "\t\n ", cp(0x85), cp(0xa0), cp(0x2028), cp(0x3000)]) expect(isBlank(blank), JSON.stringify(blank)).toBe(true);
  // U+FEFF and U+200B are not white space for the backend.
  for (const text of ["a", cp(0xfeff), cp(0x200b)]) expect(isBlank(text), JSON.stringify(text)).toBe(false);
  expect(widgetProblems(widget({ title: "  " })).title).toBe(S.titleEmpty);
  expect(widgetProblems(widget({ sql: " \n " })).sql).toBe(S.sqlEmpty);
});

test("title_control_characters_are_refused_and_format_characters_only_noted", () => {
  for (const c of [cp(0), "\t", "\n", cp(0x7f), cp(0x9b)]) {
    expect(widgetProblems(widget({ title: `a${c}b` })).title, JSON.stringify(c)).toBe(S.titleControl);
  }
  // Bidirectional overrides and zero-width characters: the backend takes them, so does the dialog.
  for (const c of [cp(0x202e), cp(0x2066), cp(0x200b), cp(0xfeff)]) {
    expect(widgetProblems(widget({ title: `a${c}b` })).title, JSON.stringify(c)).toBeNull();
    expect(hasInvisible(`a${c}b`)).toBe(true);
  }
  expect(hasInvisible("Ventes d'été")).toBe(false);
});

test("refresh_is_off_or_one_of_the_choices: the message gives the lowest and highest rate", () => {
  expect(widgetProblems(widget({ refreshSecs: null })).refresh).toBeNull();
  for (const secs of limits.refreshChoices) expect(widgetProblems(widget({ refreshSecs: secs })).refresh).toBeNull();
  const lowest = Math.min(...limits.refreshChoices);
  const highest = Math.max(...limits.refreshChoices);
  const message = S.refreshNotAChoice(S.refreshEvery(lowest), S.refreshEvery(highest));
  for (const secs of [0, 3, highest + 1, 0.5, -1]) expect(widgetProblems(widget({ refreshSecs: secs })).refresh).toBe(message);
  expect(message).toContain("1 s");
  expect(message).toContain("30 min");
});

test("the_query_text_is_never_judged: a write passes every check made here", () => {
  for (const sql of ["delete from t", "drop table t; select 1", "select pg_terminate_backend(1)", "/*! drop table t */ select 1"]) {
    const p = widgetProblems(widget({ sql }));
    expect(firstProblem(p), sql).toBeNull();
  }
});

test("changing_kind_keeps_what_applies: and clears the rest", () => {
  const full = options({ labelColumn: "day", valueColumns: ["a", "b"], xAxis: "column" });
  // Bar and line read the same columns.
  expect(withKind(widget({ kind: "bar", options: full }), "line").options).toEqual(full);
  expect(withKind(widget({ kind: "line", options: full }), "bar").options).toEqual(full);
  // A value widget shows one value column, and keeps the label (its detail line).
  expect(withKind(widget({ kind: "bar", options: full }), "value").options).toEqual(
    options({ labelColumn: "day", valueColumns: ["a"] }),
  );
  // A table reads no column choice.
  expect(withKind(widget({ kind: "bar", options: full }), "table").options).toEqual(options());
  // "Time of refresh" is a line chart's (the backend refuses it elsewhere).
  const sampled = options({ valueColumns: ["a", "b"], xAxis: "refreshTime" });
  for (const kind of ["bar", "value", "table"] as const) {
    expect(withKind(widget({ kind: "line", options: sampled }), kind).options.xAxis, kind).toBe("column");
  }
  expect(withKind(widget({ kind: "line", options: sampled }), "bar").options.valueColumns).toEqual(["a", "b"]);
  // The rest of the widget is untouched.
  const before = widget({ kind: "bar", options: full, refreshSecs: 5 });
  expect(withKind(before, "table")).toEqual({ ...before, kind: "table", options: options() });
});

test("time_of_refresh_drops_the_label_column", () => {
  const w = widget({ kind: "line", options: options({ labelColumn: "day", valueColumns: ["a"] }) });
  expect(withXAxis(w, "refreshTime").options).toEqual(options({ valueColumns: ["a"], xAxis: "refreshTime" }));
  expect(withXAxis(withXAxis(w, "refreshTime"), "column").options).toEqual(options({ valueColumns: ["a"] }));
  // An empty name is no choice.
  expect(applicableOptions("bar", options({ labelColumn: "" })).labelColumn).toBeNull();
});

test("value_columns_keep_the_order_chosen", () => {
  let w = widget();
  w = withValueColumn(w, "b", true);
  w = withValueColumn(w, "a", true);
  w = withValueColumn(w, "b", true);
  expect(w.options.valueColumns).toEqual(["a", "b"]);
  expect(withValueColumn(w, "a", false).options.valueColumns).toEqual(["b"]);
});

test("finish_trims_the_title_and_leaves_the_query_as_typed", () => {
  const draft = widget({
    title: "  Sales  ",
    sql: "\n select 1 \n",
    kind: "table",
    options: options({ labelColumn: "x", valueColumns: ["a"], xAxis: "refreshTime" }),
  });
  const done = finishWidget(draft);
  expect(done.title).toBe("Sales");
  expect(done.sql).toBe("\n select 1 \n");
  expect(done.options).toEqual(options());
  expect(done.id).toBe(draft.id);
  expect(done.layout).toEqual(draft.layout);
  expect(finishWidget(done)).toEqual(done);
});

test("same_widget_compares_what_the_dialog_edits", () => {
  const a = widget();
  expect(sameWidget(a, widget())).toBe(true);
  expect(sameWidget(a, widget({ layout: { x: 1, y: 2, w: 3, h: 4 } }))).toBe(true);
  for (const other of [
    widget({ title: "Sales " }),
    widget({ kind: "line" }),
    widget({ sql: "select 2" }),
    widget({ refreshSecs: 5 }),
    widget({ options: options({ labelColumn: "a" }) }),
    widget({ options: options({ valueColumns: ["a"] }) }),
    widget({ kind: "line", options: options({ xAxis: "refreshTime" }) }),
  ]) {
    expect(sameWidget(a, other), JSON.stringify(other)).toBe(false);
  }
});

test("column_choices_list_the_result_then_what_is_chosen_and_missing", () => {
  const chosen = options({ labelColumn: "gone", valueColumns: ["b", "also gone"] });
  // No result yet: only what is chosen, so that it can be taken out.
  expect(columnChoices(null, chosen).choices.map((c) => c.name)).toEqual(["gone", "b", "also gone"]);
  const { choices, cut } = columnChoices(["a", "b", "a", "", "c"], chosen);
  expect(cut).toBe(false);
  expect(choices).toEqual([
    { name: "a", missing: false },
    { name: "b", missing: false },
    { name: "c", missing: false },
    { name: "gone", missing: true },
    { name: "also gone", missing: true },
  ]);
  // A wide result is cut; a chosen column past the cut is still offered, and not called missing.
  const many = Array.from({ length: MAX_LISTED_COLUMNS + 50 }, (_, i) => `c${i}`);
  const wide = columnChoices(many, options({ valueColumns: [`c${MAX_LISTED_COLUMNS + 10}`] }));
  expect(wide.cut).toBe(true);
  expect(wide.choices).toHaveLength(MAX_LISTED_COLUMNS + 1);
  expect(wide.choices[wide.choices.length - 1]).toEqual({ name: `c${MAX_LISTED_COLUMNS + 10}`, missing: false });
});
