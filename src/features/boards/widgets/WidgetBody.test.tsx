import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { strings } from "../../../lib/strings";
import { TIP_ATTR, TIP_OVERFLOW_ATTR } from "../../../lib/tooltip";
import type { CellValue, ResultSet, StatementOutcome, Widget, WidgetKind, WidgetOptions } from "../../../lib/types";
import type { DataGridProps } from "../../grid/DataGrid";
import { MAX_WIDGET_ROWS } from "../limits";
import type { Sample } from "../types";
import { WidgetBody } from "./WidgetBody";

const w = strings.widgets;

// The grid is a canvas (not testable in jsdom): the test reads what it is given.
let grid: DataGridProps | null = null;
let gridThrows = false;
vi.mock("../../grid/DataGrid", () => ({
  DataGrid: (p: DataGridProps) => {
    if (gridThrows) throw new Error("the grid failed");
    grid = p;
    return <div data-testid="grid" />;
  },
}));

/** jsdom lays nothing out: a ResizeObserver that reports the frame's size at once. */
let frame = { width: 480, height: 260 };
class FrameObserver {
  constructor(private readonly report: ResizeObserverCallback) {}
  observe(target: Element) {
    this.report([{ target, contentRect: frame } as unknown as ResizeObserverEntry], this as unknown as ResizeObserver);
  }
  unobserve() {}
  disconnect() {}
}

const savedTz = process.env.TZ;
const onWindows = process.platform === "win32";
beforeEach(() => {
  grid = null;
  gridThrows = false;
  frame = { width: 480, height: 260 };
  vi.stubGlobal("ResizeObserver", FrameObserver);
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  if (savedTz === undefined) delete process.env.TZ;
  else process.env.TZ = savedTz;
});

const NULL: CellValue = { t: "null" };
const int = (v: number): CellValue => ({ t: "int", v });
const text = (v: string): CellValue => ({ t: "text", v });

const result = (columns: string[], rows: CellValue[][], truncated = false): ResultSet => ({
  columns: columns.map((name) => ({ name, typeName: "" })),
  rows,
  truncated,
});
const outcome = (r: ResultSet | null): StatementOutcome => ({ result: r, rowsAffected: null, elapsedMs: 3 });
const widget = (kind: WidgetKind, o: Partial<WidgetOptions> = {}, refreshSecs: number | null = null): Widget => ({
  id: "w1",
  title: "Sales",
  kind,
  sql: "SELECT 1",
  refreshSecs,
  layout: { x: 0, y: 0, w: 6, h: 4 },
  options: { labelColumn: null, valueColumns: [], xAxis: "column", ...o },
});

const sales = result(
  ["region", "revenue", "margin"],
  [
    [text("North"), int(1200), int(300)],
    [text("South"), int(800), NULL],
  ],
);

const body = (wd: Widget, o: StatementOutcome | null, samples: Sample[] = []) =>
  render(<WidgetBody widget={wd} outcome={o} samples={samples} />);
const notes = () => within(screen.getByRole("list", { name: w.notes })).getAllByRole("listitem").map((n) => n.textContent);

test("value_widget_shows_number_and_detail", () => {
  const r = result(["region", "orders"], [[text("North"), int(1234567)], [text("South"), int(2)]]);
  const view = body(widget("value", { labelColumn: "region" }), outcome(r));
  expect(screen.getByText("1,234,567")).toBeInTheDocument();
  expect(screen.getByText("North")).toBeInTheDocument();
  // The other rows are not shown, and nothing is announced.
  expect(screen.queryByText("South")).toBeNull();
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
  expect(screen.queryByRole("alert")).toBeNull();
  // No detail unless a label column is chosen.
  view.rerender(<WidgetBody widget={widget("value")} outcome={outcome(r)} samples={[]} />);
  expect(screen.getByText("1,234,567")).toBeInTheDocument();
  expect(screen.queryByText("North")).toBeNull();
});

test("value_widget_survives_any_cell", () => {
  const one = (cell: CellValue) => body(widget("value"), outcome(result(["v"], [[cell]])));
  // Beyond 2^53: every digit, grouped.
  one({ t: "bigInt", v: "9223372036854775807" });
  expect(screen.getByText("9,223,372,036,854,775,807")).toBeInTheDocument();
  one({ t: "decimal", v: "-0.10" });
  expect(screen.getByText("-0.10")).toBeInTheDocument();
  one({ t: "float", v: -0 });
  expect(screen.getByText("0")).toBeInTheDocument();
  one(text("NaN"));
  expect(screen.getByText("NaN")).toBeInTheDocument();
  // A text that looks like a number (a year, a code) is shown as written, not grouped.
  one(text("2024"));
  expect(screen.getByText("2024")).toBeInTheDocument();
  expect(screen.queryByText("2,024")).toBeNull();
  one(int(2024));
  expect(screen.getByText("2,024")).toBeInTheDocument();
  one(NULL);
  expect(screen.getByText(strings.grid.nullText)).toBeInTheDocument();
  one({ t: "bytes", v: { len: 4, hexPreview: "deadbeef" } });
  expect(screen.getByText(strings.grid.binary(4, "deadbeef"))).toBeInTheDocument();
  one({ t: "json", v: '{"a":[1,2]}' });
  expect(screen.getByText('{"a":[1,2]}')).toBeInTheDocument();

  // Markup in a value is text, never elements; a link is not clickable.
  const hostile = '<img src=x onerror="alert(1)"> https://example.com/?q=<script>';
  const { container } = one(text(hostile));
  expect(screen.getByText(hostile)).toBeInTheDocument();
  expect(container.querySelector("img, script, a, [style*='url']")).toBeNull();

  // A very long value is cut on screen and whole (up to its cap) in a tooltip shown when cut.
  const long = "x".repeat(5000);
  const shown = one(text(long)).container.querySelector(`[${TIP_OVERFLOW_ATTR}]`)!;
  expect(shown.textContent!.length).toBeLessThanOrEqual(1001);
  expect(shown.getAttribute(TIP_ATTR)).toBe(shown.textContent);
  expect(shown.className).toContain("line-clamp-3");
});

test("table_widget_uses_the_grid", () => {
  body(widget("table"), outcome(sales));
  expect(screen.getByTestId("grid")).toBeInTheDocument();
  expect(grid!.data).toBe(sales);
  // Read-only: no editing hooks, and the query orders the rows (no header sort).
  expect(grid!.sortable).toBe(false);
  expect(grid!.editing).toBeUndefined();
  expect(grid!.onSort).toBeUndefined();
  expect(screen.queryByRole("list", { name: w.notes })).toBeNull();
});

test("table_rows_are_capped", () => {
  // The backend cuts at MAX_WIDGET_ROWS; the grid never gets more, whatever arrives.
  const rows = Array.from({ length: MAX_WIDGET_ROWS + 5 }, (_, i) => [int(i)]);
  body(widget("table"), outcome(result(["n"], rows)));
  expect(grid!.data.rows).toHaveLength(MAX_WIDGET_ROWS);
  expect(notes()).toEqual([w.truncated(MAX_WIDGET_ROWS)]);
});

test("chart_widget_toggles_to_a_table", async () => {
  const user = userEvent.setup();
  body(widget("bar"), outcome(sales));
  // The chart: an image named after the widget and its summary, at the size of the frame.
  const chart = screen.getByRole("img", { name: strings.charts.label("Sales", strings.charts.barSummary(2, 2)) });
  expect(chart.getAttribute("width")).toBe("480");
  expect(screen.queryByRole("table")).toBeNull();
  // Two series: the legend names them.
  const legend = screen.getByRole("list", { name: strings.charts.legend });
  expect(within(legend).getAllByRole("listitem").map((i) => i.textContent)).toEqual(["revenue", "margin"]);

  const toggle = screen.getByRole("button", { name: w.showData });
  await user.click(toggle);
  expect(screen.queryByRole("img")).toBeNull();
  const table = screen.getByRole("table", { name: w.chartData("Sales") });
  expect(within(table).getAllByRole("columnheader").map((h) => h.textContent)).toEqual(["region", "revenue", "margin"]);
  expect(within(table).getAllByRole("rowheader").map((h) => h.textContent)).toEqual(["North", "South"]);
  expect(within(table).getAllByRole("cell").map((c) => c.textContent)).toEqual(["1,200", "300", "800", strings.charts.noValue]);
  // The table scrolls inside the widget, in a named region the keyboard reaches.
  const region = screen.getByRole("region", { name: w.chartData("Sales") });
  expect(region).toContainElement(table);
  expect(region.tabIndex).toBe(0);
  expect(region.className).toContain("overflow-auto");
  // The same button, still focused, now leads back to the chart.
  expect(toggle).toHaveFocus();
  expect(toggle).toHaveAccessibleName(w.showChart);
  await user.keyboard("{Enter}");
  expect(screen.getByRole("img")).toBeInTheDocument();
  expect(screen.queryByRole("table")).toBeNull();
});

test("line_widget_draws_a_line_chart", () => {
  const r = result(["day", "visits"], [[{ t: "temporal", v: "2026-12-08" }, int(5)], [{ t: "temporal", v: "2026-12-09" }, int(7)]]);
  body(widget("line"), outcome(r));
  expect(screen.getByRole("img", { name: strings.charts.label("Sales", strings.charts.lineSummary(2, 1)) })).toBeInTheDocument();
});

test("chart_follows_the_frame_size", () => {
  frame = { width: 301.6, height: 0 };
  const view = body(widget("bar"), outcome(sales));
  // No height yet: nothing is drawn (and nothing throws).
  expect(screen.queryByRole("img")).toBeNull();
  view.unmount();
  frame = { width: 301.6, height: 180.2 };
  body(widget("bar"), outcome(sales));
  const chart = screen.getByRole("img");
  expect(chart.getAttribute("width")).toBe("301");
  expect(chart.parentElement!.style.height).toBe("180px");
});

test("refresh_time_chart_shows_local_time", async () => {
  process.env.TZ = "Asia/Tokyo";
  const t0 = Date.UTC(2026, 11, 8, 5, 0, 0); // 14:00 in Tokyo
  const samples: Sample[] = [
    { at: t0, columns: ["connections", "queries"], row: [int(10), int(300)] },
    { at: t0 + 5000, columns: ["connections", "queries"], row: [int(12), int(310)] },
  ];
  const line = widget("line", { xAxis: "refreshTime" }, 5);
  // The last result has no row: the samples are still drawn.
  body(line, outcome(result(["connections", "queries"], [])), samples);
  expect(screen.getByRole("img", { name: strings.charts.label("Sales", strings.charts.lineSummary(2, 2)) })).toBeInTheDocument();
  await userEvent.setup().click(screen.getByRole("button", { name: w.showData }));
  const times = screen.getAllByRole("rowheader").map((h) => h.textContent);
  const local = (ms: number) => {
    const d = new Date(ms);
    const p = (n: number) => String(n).padStart(2, "0");
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
  };
  expect(times).toEqual([local(t0), local(t0 + 5000)]);
  if (!onWindows) expect(times[0]).toBe("2026-12-08 14:00:00");
  expect(screen.getAllByRole("columnheader").map((h) => h.textContent)).toEqual([w.refreshTime, "connections", "queries"]);
});

test("empty_result_says_no_rows", () => {
  for (const kind of ["value", "table", "bar", "line"] as const) {
    const view = body(widget(kind), outcome(result(["region", "revenue"], [])));
    expect(screen.getByRole("status")).toHaveTextContent(w.noRows);
    expect(screen.queryByTestId("grid")).toBeNull();
    expect(screen.queryByRole("img")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
    view.unmount();
  }
});

test("states_without_a_result", () => {
  // Not answered yet: a status, whatever the kind.
  for (const kind of ["value", "table", "bar", "line"] as const) {
    const view = body(widget(kind), null);
    expect(screen.getByRole("status")).toHaveTextContent(w.noData);
    view.unmount();
  }
  const sampled = body(widget("line", { xAxis: "refreshTime" }, 5), outcome(sales), []);
  expect(screen.getByRole("status")).toHaveTextContent(w.noData);
  sampled.unmount();
  // A statement without a result set cannot be shown: an alert.
  const view = body(widget("table"), { result: null, rowsAffected: 0, elapsedMs: 1 });
  expect(screen.getByRole("alert")).toHaveTextContent(w.noResultSet);
  expect(screen.getByRole("status")).toBeEmptyDOMElement();
  // The live region is the same element when rows arrive, then leave: its text changes.
  const status = screen.getByRole("status");
  view.rerender(<WidgetBody widget={widget("table")} outcome={outcome(result(["n"], []))} samples={[]} />);
  expect(screen.getByRole("status")).toBe(status);
  expect(status).toHaveTextContent(w.noRows);
  expect(screen.queryByRole("alert")).toBeNull();
  view.rerender(<WidgetBody widget={widget("table")} outcome={outcome(sales)} samples={[]} />);
  expect(screen.getByRole("status")).toBe(status);
  expect(status).toBeEmptyDOMElement();
});

test("truncated_result_shows_a_note", () => {
  const rows = Array.from({ length: MAX_WIDGET_ROWS }, (_, i) => [text(`r${i}`), int(i)]);
  const cut = outcome(result(["name", "n"], rows, true));
  for (const kind of ["value", "table", "line"] as const) {
    const view = body(widget(kind), cut);
    expect(notes()).toEqual([w.truncated(MAX_WIDGET_ROWS)]);
    view.unmount();
  }
  expect(w.truncated(MAX_WIDGET_ROWS)).toBe("Showing the first 1,000 rows");
  // A whole result: no note.
  body(widget("table"), outcome(sales));
  expect(screen.queryByRole("list", { name: w.notes })).toBeNull();
});

test("missing_columns_and_ignored_values_are_noted", () => {
  const r = result(["region", "revenue", "state"], [[text("North"), int(1), text("open")], [text("South"), int(2), text("closed")]]);
  const chart = body(widget("bar", { valueColumns: ["revenue", "state", "profit"] }), outcome(r));
  expect(screen.getByRole("img")).toBeInTheDocument();
  expect(notes()).toEqual([w.missingColumns(["profit"]), w.ignoredValues(2)]);
  // A note may be cut: it is whole in its tooltip.
  const note = screen.getByText(w.ignoredValues(2));
  expect(note.getAttribute(TIP_ATTR)).toBe(w.ignoredValues(2));
  expect(note.hasAttribute(TIP_OVERFLOW_ATTR)).toBe(true);
  chart.unmount();
  // Nothing numeric to draw: said in the status, with the reason in the notes.
  const none = body(widget("line", { valueColumns: ["profit"] }), outcome(r));
  expect(screen.getByRole("status")).toHaveTextContent(w.noNumbers);
  expect(screen.queryByRole("img")).toBeNull();
  expect(notes()).toEqual([w.missingColumns(["profit"])]);
  none.unmount();
  // A value widget never shows another column than the chosen one.
  body(widget("value", { valueColumns: ["profit"] }), outcome(r));
  expect(screen.getByRole("status")).toHaveTextContent(w.noValue);
  expect(screen.queryByText("1")).toBeNull();
  expect(notes()).toEqual([w.missingColumns(["profit"])]);
});

test("a_body_that_fails_to_draw_says_so", () => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  gridThrows = true;
  const view = render(
    <>
      <WidgetBody widget={widget("table")} outcome={outcome(sales)} samples={[]} />
      <WidgetBody widget={widget("value")} outcome={outcome(sales)} samples={[]} />
    </>,
  );
  // The widget that failed says so; the one next to it still shows its value.
  expect(screen.getByRole("alert")).toHaveTextContent(w.renderFailed);
  expect(screen.getByText("1,200")).toBeInTheDocument();
  // The next result is drawn again.
  gridThrows = false;
  view.rerender(
    <>
      <WidgetBody widget={widget("table")} outcome={outcome(sales)} samples={[]} />
      <WidgetBody widget={widget("value")} outcome={outcome(sales)} samples={[]} />
    </>,
  );
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.getByTestId("grid")).toBeInTheDocument();
});
