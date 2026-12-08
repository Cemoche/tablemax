import { render, screen, within } from "@testing-library/react";
import { expect, test } from "vitest";
import { strings } from "../../../lib/strings";
import { MAX_WIDGET_ROWS } from "../limits";
import { LineChart } from "./LineChart";
import type { ChartData, ChartSeries } from "./types";

const series = (name: string, ys: (number | null)[], x: (i: number) => string | number = (i) => i): ChartSeries => ({
  name,
  points: ys.map((y, i) => ({ x: x(i), y })),
});

const chart = () => screen.getByRole("img");
const paths = () => [...chart().querySelectorAll<SVGPathElement>("path[data-line]")];
const markers = (s: number) => [...chart().querySelectorAll(`[data-marker][data-series="${s}"]`)];
/** The subpaths of a path: one per `M`. */
const moves = (p: Element) => (p.getAttribute("d") ?? "").match(/M/g)?.length ?? 0;

test("draws_a_path_per_series_with_distinct_markers", () => {
  const data: ChartData = {
    xKind: "number",
    xLabel: "n",
    series: [series("a", [1, 3, 2, 5, 4]), series("b", [2, 2, 3, 3, 4]), series("c", [5, 4, 3, 2, 1])],
  };
  render(<LineChart data={data} width={400} height={240} title="Load" />);
  expect(screen.getByRole("img", { name: strings.charts.label("Load", strings.charts.lineSummary(5, 3)) })).toBeInTheDocument();
  const ps = paths();
  expect(ps).toHaveLength(3);
  ps.forEach((p, i) => {
    expect(p).toHaveClass(`stroke-chart-${i + 1}`, "fill-none");
    expect(moves(p)).toBe(1);
  });
  // One marker per point, a different shape per series: not the colour alone.
  const shapes = [0, 1, 2].map((s) => {
    const m = markers(s);
    expect(m).toHaveLength(5);
    expect(new Set(m.map((e) => e.getAttribute("data-marker"))).size).toBe(1);
    return m[0].getAttribute("data-marker");
  });
  expect(new Set(shapes).size).toBe(3);
  // The first three series are solid.
  for (const p of ps) expect(p.getAttribute("stroke-dasharray")).toBeNull();
  // Legend: the name and a sample with the series' marker.
  const items = within(screen.getByRole("list", { name: strings.charts.legend })).getAllByRole("listitem");
  expect(items.map((i) => i.textContent)).toEqual(["a", "b", "c"]);
  items.forEach((item, i) => expect(item.querySelector(`[data-marker="${shapes[i]}"]`)).not.toBeNull());
  // Tokens only, no animation.
  expect(chart().outerHTML).not.toMatch(/#[0-9a-f]{3,8}\b|rgba?\(|fill="(?!none)|stroke="(?!none)/i);
  expect(chart().querySelector("animate, animateTransform, set")).toBeNull();
});

test("series_beyond_the_third_are_dashed_differently", () => {
  const data: ChartData = {
    xKind: "number",
    xLabel: "n",
    series: Array.from({ length: 6 }, (_, s) => series(`s${s}`, [s, s + 1, s + 2])),
  };
  render(<LineChart data={data} width={400} height={240} title="" />);
  const dashes = paths().map((p) => p.getAttribute("stroke-dasharray"));
  expect(dashes.slice(0, 3)).toEqual([null, null, null]);
  expect(dashes.slice(3).every((d) => d !== null)).toBe(true);
  expect(new Set(dashes.slice(3)).size).toBe(3);
  // Six series, six shapes.
  expect(new Set([0, 1, 2, 3, 4, 5].map((s) => markers(s)[0].getAttribute("data-marker"))).size).toBe(6);
});

test("null_values_break_the_line", () => {
  const data: ChartData = { xKind: "number", xLabel: "n", series: [series("a", [1, 2, null, 4, 5])] };
  const { unmount } = render(<LineChart data={data} width={400} height={240} title="" />);
  const [p] = paths();
  expect(moves(p)).toBe(2);
  expect(markers(0)).toHaveLength(4);
  unmount();
  // A lone point between two gaps still shows (a dot when markers are off).
  const lone: ChartData = { xKind: "number", xLabel: "n", series: [series("a", [1, null, 3, null, 5])] };
  render(<LineChart data={lone} width={400} height={240} title="" />);
  const [q] = paths();
  expect(moves(q)).toBe(3);
});

test("markers_stop_after_100_points", () => {
  const ys = Array.from({ length: 150 }, (_, i) => Math.sin(i / 10));
  render(<LineChart data={{ xKind: "number", xLabel: "n", series: [series("a", ys)] }} width={400} height={240} title="" />);
  expect(paths()).toHaveLength(1);
  expect(markers(0)).toHaveLength(0);
});

test("time_axis_labels", () => {
  const t0 = Date.UTC(2026, 11, 8, 14, 0, 0);
  const data: ChartData = {
    xKind: "time",
    xLabel: "created_at",
    series: [series("orders", [3, 5, 4, 6, 8, 7, 9, 8, 10], (i) => t0 + i * 15 * 60_000)],
  };
  const { unmount } = render(<LineChart data={data} width={600} height={240} title="" />);
  const labels = [...chart().querySelectorAll('text[data-tick="x"]')].map((t) => t.textContent);
  expect(labels).toContain("14:00");
  expect(labels).toContain("15:00");
  for (const l of labels) expect(l).toMatch(/^\d\d:\d\d$/);
  const sorted = paths()[0].getAttribute("d");
  unmount();
  // Unsorted times still draw left to right.
  const shuffled: ChartData = { ...data, series: [{ ...data.series[0], points: [...data.series[0].points].reverse() }] };
  render(<LineChart data={shuffled} width={600} height={240} title="" />);
  expect(paths()[0].getAttribute("d")).toBe(sorted);
});

test("category_axis_places_points_in_order", () => {
  const data: ChartData = { xKind: "category", xLabel: "day", series: [series("a", [1, 2, 3], (i) => ["Mon", "Tue", "Wed"][i])] };
  render(<LineChart data={data} width={400} height={240} title="" />);
  const labels = [...chart().querySelectorAll('text[data-tick="x"]')].map((t) => t.textContent);
  expect(labels).toEqual(["Mon", "Tue", "Wed"]);
  const xs = markers(0).map((m) => Number(m.getAttribute("data-x")));
  expect(xs[0]).toBeLessThan(xs[1]);
  expect(xs[1]).toBeLessThan(xs[2]);
});

// Robustness against database data (#419 review): the chart caps and cuts what it is given.

const BROKEN = /NaN|Infinity|e[+-]\d+[KMBT]/;

test("huge_series_render_capped: 200,000 points draw the first MAX_WIDGET_ROWS, without throwing", () => {
  const ys = Array.from({ length: 200_000 }, (_, i) => i % 100);
  render(<LineChart data={{ xKind: "number", xLabel: "n", series: [series("a", ys), series("b", ys)] }} width={400} height={240} title="" />);
  expect(screen.getByRole("img", { name: strings.charts.lineSummary(MAX_WIDGET_ROWS, 2) })).toBeInTheDocument();
  for (const p of paths()) expect(p.getAttribute("d")!.match(/[ML]/g)).toHaveLength(MAX_WIDGET_ROWS);
  const times = Array.from({ length: 200_000 }, (_, i) => i);
  render(<LineChart data={{ xKind: "time", xLabel: "t", series: [series("c", times, (i) => i * 1000)] }} width={400} height={240} title="t" />);
  expect(screen.getByRole("img", { name: strings.charts.label("t", strings.charts.lineSummary(MAX_WIDGET_ROWS, 1)) })).toBeInTheDocument();
});

test("long_labels_render_fast: 1,000 category labels of 200,000 characters and a 1 MB series name", () => {
  const { unmount } = render(<LineChart data={{ xKind: "number", xLabel: "n", series: [series("a", [1, 2])] }} width={400} height={240} title="" />);
  unmount();
  const long = "x".repeat(200_000);
  const data: ChartData = {
    xKind: "category",
    xLabel: "k",
    series: [series("n".repeat(1_000_000), Array.from({ length: 1000 }, (_, i) => i), () => long)],
  };
  const start = performance.now();
  render(<LineChart data={data} width={400} height={240} title="" />);
  expect(performance.now() - start).toBeLessThan(1000);
  expect(screen.getByRole("list", { name: strings.charts.legend }).outerHTML.length).toBeLessThan(2000);
  for (const t of chart().querySelectorAll("text")) expect(t.textContent!.length).toBeLessThanOrEqual(201);
});

test("extreme_values_draw_no_nan: huge and tiny finite values on either axis keep everything finite", () => {
  const cases: ChartData[] = [
    { xKind: "number", xLabel: "n", series: [series("a", [1e308, -1e308, Number.MAX_VALUE])] },
    { xKind: "number", xLabel: "n", series: [series("a", [5e-324, 1e-310, 5e-324])] },
    { xKind: "number", xLabel: "n", series: [series("a", [1, 2, 3], (i) => [-1e308, 0, 1e308][i])] },
    { xKind: "number", xLabel: "n", series: [series("a", [1, 2], (i) => [5e-324, 1e-310][i])] },
    { xKind: "time", xLabel: "t", series: [series("a", [1, 2, 3], (i) => [-Number.MAX_VALUE, 0, Number.MAX_VALUE][i])] },
    { xKind: "time", xLabel: "t", series: [series("a", [1, 2], (i) => [0, 8.64e15 + 1][i])] },
  ];
  for (const data of cases) {
    const { container, unmount } = render(<LineChart data={data} width={400} height={240} title="" />);
    expect(container.innerHTML, JSON.stringify(data.series[0].points)).not.toMatch(BROKEN);
    unmount();
  }
});
