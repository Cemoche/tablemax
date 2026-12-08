import { render, screen, within } from "@testing-library/react";
import { expect, test } from "vitest";
import { strings } from "../../../lib/strings";
import { MAX_BARS, MAX_VALUE_COLUMNS } from "../limits";
import { BarChart } from "./BarChart";
import type { ChartData } from "./types";

const sales: ChartData = {
  xKind: "category",
  xLabel: "region",
  series: [
    {
      name: "revenue",
      points: [
        { x: "North", y: 10 },
        { x: "South", y: 20 },
        { x: "East", y: 5 },
      ],
    },
    {
      name: "cost",
      points: [
        { x: "North", y: 4 },
        { x: "South", y: 8 },
        { x: "East", y: 3 },
      ],
    },
  ],
};

const chart = () => screen.getByRole("img");
const bars = (series: number) => [...chart().querySelectorAll<SVGRectElement>(`rect[data-series="${series}"]`)];
const num = (el: Element, attr: string) => Number(el.getAttribute(attr));

test("draws_one_bar_per_category_and_series", () => {
  render(<BarChart data={sales} width={400} height={240} title="Sales" />);
  expect(chart().querySelectorAll("rect[data-series]")).toHaveLength(6);
  // Series colours from the tokens, by class: chart-1, chart-2.
  for (const b of bars(0)) expect(b).toHaveClass("fill-chart-1");
  for (const b of bars(1)) expect(b).toHaveClass("fill-chart-2");
  // Grouped: categories left to right, the series side by side inside each group.
  const [r, c] = [bars(0), bars(1)];
  for (let i = 0; i < 3; i++) {
    expect(num(r[i], "x") + num(r[i], "width")).toBeLessThanOrEqual(num(c[i], "x"));
    if (i > 0) expect(num(r[i], "x")).toBeGreaterThan(num(c[i - 1], "x"));
  }
  // Taller value, taller bar.
  expect(num(r[1], "height")).toBeGreaterThan(num(r[0], "height"));
  // Category names under the axis.
  const labels = [...chart().querySelectorAll('text[data-tick="x"]')].map((t) => t.textContent);
  expect(labels).toEqual(["North", "South", "East"]);
});

test("negative_values_go_below_the_axis", () => {
  const data: ChartData = {
    ...sales,
    series: [
      sales.series[0],
      {
        name: "margin",
        points: [
          { x: "North", y: 6 },
          { x: "South", y: -6 },
          { x: "East", y: null },
        ],
      },
    ],
  };
  render(<BarChart data={data} width={400} height={240} title="Sales" />);
  const zero = chart().querySelector('line[data-axis="zero"]')!;
  expect(zero).toHaveClass("stroke-chart-axis");
  const axisY = num(zero, "y1");
  const [north, south] = bars(1);
  // A positive bar rests on the zero line, a negative one hangs from it.
  expect(num(north, "y") + num(north, "height")).toBeCloseTo(axisY);
  expect(num(south, "y")).toBeCloseTo(axisY);
  expect(num(south, "height")).toBeGreaterThan(0);
  // NULL draws no bar.
  expect(bars(1)).toHaveLength(2);
  // Zero is on the value axis even when every value is positive.
  const ticks = [...chart().querySelectorAll('text[data-tick="y"]')].map((t) => t.textContent);
  expect(ticks).toContain("0");
  expect(ticks).toContain("-10");
});

test("has_an_image_role_and_summary", () => {
  expect(strings.charts.barSummary(12, 2)).toBe("Bar chart, 12 categories, 2 series");
  expect(strings.charts.barSummary(1, 1)).toBe("Bar chart, 1 category, 1 series");
  render(<BarChart data={sales} width={400} height={240} title="Sales" />);
  const svg = screen.getByRole("img", { name: strings.charts.label("Sales", strings.charts.barSummary(3, 2)) });
  expect(svg.tagName.toLowerCase()).toBe("svg");
  // The whole chart fits the size the widget measured, legend included.
  expect(num(svg, "width")).toBe(400);
  expect(num(svg, "height")).toBeLessThan(240);
  expect(num(svg, "height")).toBeGreaterThan(150);
  // No colour written in the markup: tokens through classes only; grid and text too.
  expect(svg.outerHTML).not.toMatch(/#[0-9a-f]{3,8}\b|rgba?\(|hsla?\(|fill="(?!none)|stroke="(?!none)/i);
  expect(svg.querySelector("line.stroke-chart-grid")).not.toBeNull();
  for (const t of svg.querySelectorAll("text")) expect(t).toHaveClass("fill-text-2");
  // No animation.
  expect(svg.querySelector("animate, animateTransform, set")).toBeNull();
  expect(svg.outerHTML).not.toMatch(/animate-|transition/);
});

test("legend_names_each_series", () => {
  render(<BarChart data={sales} width={400} height={240} title="Sales" />);
  const legend = screen.getByRole("list", { name: strings.charts.legend });
  const items = within(legend).getAllByRole("listitem");
  expect(items.map((i) => i.textContent)).toEqual(["revenue", "cost"]);
  // Each name next to a sample of its colour (decorative: the name carries the meaning).
  items.forEach((item, i) => {
    const sample = item.querySelector("svg")!;
    expect(sample).toHaveAttribute("aria-hidden", "true");
    expect(sample.querySelector(`.fill-chart-${i + 1}`)).not.toBeNull();
  });
});

test("seven_series_draw_six: one token per series, MAX_VALUE_COLUMNS fits the six colours", () => {
  expect(MAX_VALUE_COLUMNS).toBeLessThanOrEqual(6);
  const many: ChartData = {
    xKind: "category",
    xLabel: "k",
    series: Array.from({ length: 7 }, (_, i) => ({ name: `s${i + 1}`, points: [{ x: "a", y: i + 1 }] })),
  };
  render(<BarChart data={many} width={400} height={240} title="" />);
  expect(chart().querySelectorAll("rect[data-series]")).toHaveLength(6);
  expect(screen.getByRole("img", { name: strings.charts.barSummary(1, 6) })).toBeInTheDocument();
});

test("many_categories_thin_their_labels", () => {
  const data: ChartData = {
    xKind: "category",
    xLabel: "name",
    series: [
      {
        name: "n",
        points: Array.from({ length: 100 }, (_, i) => ({ x: `customer number ${i + 1}`, y: i })),
      },
    ],
  };
  render(<BarChart data={data} width={300} height={200} title="" />);
  expect(chart().querySelectorAll("rect[data-series]")).toHaveLength(100);
  const labels = [...chart().querySelectorAll('text[data-tick="x"]')];
  expect(labels.length).toBeGreaterThan(0);
  expect(labels.length).toBeLessThan(10);
  // Never overlapping, inside the chart (about 6.5 px per character at 11 px).
  const extents = labels.map((l) => {
    const w = Array.from(l.textContent ?? "").length * 6.5;
    const x = num(l, "x");
    return l.getAttribute("text-anchor") === "middle" ? [x - w / 2, x + w / 2] : [x, x + w];
  });
  extents.forEach(([a, b], i) => {
    expect(a).toBeGreaterThanOrEqual(0);
    expect(b).toBeLessThanOrEqual(300);
    if (i > 0) expect(a).toBeGreaterThanOrEqual(extents[i - 1][1]);
  });
  // A label that cannot fit whole ends with an ellipsis.
  render(
    <BarChart
      data={{ ...data, series: [{ name: "n", points: [{ x: "a rather long category name", y: 1 }, { x: "b", y: 2 }] }] }}
      width={120}
      height={200}
      title="cut"
    />,
  );
  const cut = screen.getByRole("img", { name: /^cut:/ }).querySelector('text[data-tick="x"]')!;
  expect(cut.textContent).toMatch(new RegExp(`${strings.charts.ellipsis}$`));
});

// Robustness against database data (#419 review): the chart caps and cuts what it is given.

/** Text and attributes a broken number would leave in the markup. */
const BROKEN = /NaN|Infinity|e[+-]\d+[KMBT]/;

test("huge_inputs_are_capped: 200,000 points draw at most MAX_BARS bars, without throwing", () => {
  const points = Array.from({ length: 200_000 }, (_, i) => ({ x: `c${i}`, y: (i % 50) - 10 }));
  const second = points.map((p) => ({ ...p, y: p.y * 2 }));
  render(
    <BarChart
      data={{ xKind: "category", xLabel: "k", series: [{ name: "a", points }, { name: "b", points: second }] }}
      width={400}
      height={240}
      title=""
    />,
  );
  expect(bars(0)).toHaveLength(MAX_BARS);
  expect(bars(1)).toHaveLength(MAX_BARS);
  expect(screen.getByRole("img", { name: strings.charts.barSummary(MAX_BARS, 2) })).toBeInTheDocument();
});

test("long_labels_render_fast: 1,000 labels of 200,000 characters and a 1 MB series name", () => {
  // Warm-up: module and renderer start-up are not what this measures.
  const { unmount } = render(<BarChart data={sales} width={400} height={240} title="" />);
  unmount();
  const long = "x".repeat(200_000);
  const data: ChartData = {
    xKind: "category",
    xLabel: "k",
    series: [{ name: "n".repeat(1_000_000), points: Array.from({ length: 1000 }, (_, i) => ({ x: long, y: i })) }],
  };
  const start = performance.now();
  render(<BarChart data={data} width={400} height={240} title="" />);
  expect(performance.now() - start).toBeLessThan(1000);
  // Cut before drawing: the legend, its tooltip and the axis labels stay short.
  const legend = screen.getByRole("list", { name: strings.charts.legend });
  expect(legend.outerHTML.length).toBeLessThan(2000);
  for (const t of chart().querySelectorAll("text")) expect(t.textContent!.length).toBeLessThanOrEqual(201);
});

test("extreme_values_draw_no_nan: huge and tiny finite values keep every attribute and label finite", () => {
  for (const ys of [
    [1e308, -1e308],
    [Number.MAX_VALUE],
    [-Number.MAX_VALUE, Number.MAX_VALUE],
    [5e-324],
    [5e-324, 1e-310],
    [1e300, 1],
  ]) {
    const { container, unmount } = render(
      <BarChart
        data={{ xKind: "category", xLabel: "k", series: [{ name: "n", points: ys.map((y, i) => ({ x: `c${i}`, y })) }] }}
        width={400}
        height={240}
        title=""
      />,
    );
    expect(container.innerHTML, String(ys)).not.toMatch(BROKEN);
    expect(container.querySelectorAll("rect[data-series]"), String(ys)).toHaveLength(ys.length);
    unmount();
  }
});
