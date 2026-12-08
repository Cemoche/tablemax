import { render, screen, within } from "@testing-library/react";
import { expect, test } from "vitest";
import { strings } from "../../../lib/strings";
import { TIP_ATTR, TIP_OVERFLOW_ATTR } from "../../../lib/tooltip";
import { MAX_WIDGET_ROWS } from "../limits";
import { ChartTable } from "./ChartTable";
import type { ChartData } from "./types";

const cells = (row: HTMLElement) => within(row).getAllByRole("cell").map((c) => c.textContent);

test("table_has_headers_and_every_point", () => {
  const data: ChartData = {
    xKind: "category",
    xLabel: "region",
    series: [
      {
        name: "revenue",
        points: [
          { x: "North", y: 1234567.5 },
          { x: "South", y: 20 },
          { x: "North", y: 3 },
        ],
      },
      {
        name: "margin",
        points: [
          { x: "North", y: -6 },
          { x: "South", y: null },
          { x: "North", y: 0.000125 },
        ],
      },
    ],
  };
  render(<ChartTable data={data} caption="Sales by region" />);
  const table = screen.getByRole("table", { name: "Sales by region" });
  expect(within(table).getAllByRole("columnheader").map((h) => h.textContent)).toEqual(["region", "revenue", "margin"]);
  const rows = within(table).getAllByRole("row").slice(1);
  // Every point, in order; a repeated label keeps its own row.
  expect(rows.map((r) => within(r).getByRole("rowheader").textContent)).toEqual(["North", "South", "North"]);
  expect(cells(rows[0])).toEqual(["1,234,567.5", "-6"]);
  expect(cells(rows[1])).toEqual(["20", strings.charts.noValue]);
  expect(cells(rows[2])).toEqual(["3", "0.000125"]);
});

test("time_and_number_rows_follow_the_axis", () => {
  const t0 = Date.UTC(2026, 11, 8, 14, 0, 0);
  // "Time of refresh": samples of two columns, one missing a point.
  const timed: ChartData = {
    xKind: "time",
    xLabel: "time",
    series: [
      {
        name: "connections",
        points: [
          { x: t0 + 5000, y: 12 },
          { x: t0, y: 10 },
        ],
      },
      { name: "queries", points: [{ x: t0, y: 300 }] },
    ],
  };
  render(<ChartTable data={timed} caption="Live" />);
  const rows = within(screen.getByRole("table", { name: "Live" })).getAllByRole("row").slice(1);
  expect(rows.map((r) => within(r).getByRole("rowheader").textContent)).toEqual([
    "2026-12-08 14:00:00",
    "2026-12-08 14:00:05",
  ]);
  expect(cells(rows[0])).toEqual(["10", "300"]);
  expect(cells(rows[1])).toEqual(["12", strings.charts.noValue]);

  const numbered: ChartData = { xKind: "number", xLabel: "size", series: [{ name: "n", points: [{ x: 10000, y: 1 }, { x: 2.5, y: 2 }] }] };
  render(<ChartTable data={numbered} caption="Sizes" />);
  const sized = within(screen.getByRole("table", { name: "Sizes" })).getAllByRole("row").slice(1);
  expect(sized.map((r) => within(r).getByRole("rowheader").textContent)).toEqual(["2.5", "10,000"]);
});

test("long_cells_are_cut_with_a_tooltip_and_rows_capped", () => {
  const long = "a very long region name ".repeat(20);
  const data: ChartData = {
    xKind: "category",
    xLabel: long,
    series: [{ name: long, points: Array.from({ length: 5000 }, (_, i) => ({ x: i === 0 ? long : `r${i}`, y: i })) }],
  };
  render(<ChartTable data={data} caption="Big" />);
  const table = screen.getByRole("table", { name: "Big" });
  const rows = within(table).getAllByRole("row").slice(1);
  expect(rows).toHaveLength(MAX_WIDGET_ROWS);
  // The full text stays in the table, cut on screen, whole in the tooltip.
  for (const cell of [...within(table).getAllByRole("columnheader"), within(rows[0]).getByRole("rowheader")]) {
    expect(cell.textContent).toBe(long);
    const text = cell.querySelector(`[${TIP_OVERFLOW_ATTR}]`)!;
    expect(text).toHaveClass("truncate");
    expect(text.getAttribute(TIP_ATTR)).toBe(long);
  }
});
